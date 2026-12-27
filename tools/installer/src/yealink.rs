//! Yealink T5-series phones that run the stock firmware.  Their web
//! interface calls a JSON API: any call before the login names the model and
//! the version, and an upgrade takes a `.rom` file in chunks.  Stock 96.86.0.20
//! and later refuses a `.rom` that Yealink did not sign; there the installer
//! starts [`crate::t5x_migrate`]'s migration through the phone's auto
//! provisioning.

use std::fmt;
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow, bail};
use async_trait::async_trait;
use opendeskphone_state::FirmwareVersion;
use reqwest::header::{CONTENT_LENGTH, COOKIE, SET_COOKIE};
use reqwest::multipart::{Form, Part};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;

use crate::discovery;
use crate::family::{
    CredentialCheck, Device, Family, Firmware, Install, Login, Net, PasswordRefused, Progress,
    Target, Unconfirmed, origins,
};
use crate::migrate;
use crate::model::{ImageKind, Model};
use crate::neighbors::{self, Mac};
use crate::odp;
use crate::t5x_migrate;

pub struct YealinkStock {
    /// How long the phone may stay silent after the upload, or after the
    /// migration's restart.  A trial of Open Desk Phone that fails returns
    /// to stock after 5 minutes, and both systems take time to start.
    silence: Duration,
    /// Between searches for the phone at another address.
    search: Duration,
    /// Where to search; `None` for the local interfaces' subnets.
    places: Option<Vec<Target>>,
    /// The UDP port of the phone's auto provisioning, which takes the
    /// NOTIFY that starts the migration.
    pnp_port: u16,
    /// How long the phone may take from the first NOTIFY to the script.
    start_timeout: Duration,
    /// Where the backups of each migration go.
    backups: std::path::PathBuf,
}

impl Default for YealinkStock {
    fn default() -> Self {
        YealinkStock {
            silence: Duration::from_secs(8 * 60),
            search: Duration::from_secs(30),
            places: None,
            pnp_port: PNP_PORT,
            start_timeout: Duration::from_secs(2 * 60),
            backups: migrate::backups(),
        }
    }
}

impl YealinkStock {
    /// Returns once the phone with `mac` runs `version` at any address: Open
    /// Desk Phone does not take over stock's network settings.
    async fn moved(
        &self,
        net: &Net,
        mac: Option<Mac>,
        version: FirmwareVersion,
        progress: &Progress,
    ) -> String {
        let Some(mac) = mac else {
            return std::future::pending().await;
        };
        loop {
            sleep(self.search).await;
            let targets = self.places.clone().unwrap_or_else(|| {
                let own = discovery::own_addresses();
                let subnets = discovery::local_subnets().unwrap_or_default();
                subnets
                    .iter()
                    .flat_map(|s| discovery::hosts(s, &own))
                    .collect()
            });
            let found = odp::find(net, targets, &CancellationToken::new()).await;
            let ours = found
                .into_iter()
                .find(|d| d.firmware_version() == Some(version) && odp::has_mac(d, &[mac]));
            if let Some(d) = ours {
                progress.report(format!("Open Desk Phone answers at {}", d.endpoint), None);
                return version.dotted();
            }
        }
    }
}

const ID: &str = "yealink";
const USER: &str = "admin";
const DEFAULT_PASSWORD: &str = "admin";
const LOGIN: &str = "/api/auth/login";
const LOGOUT: &str = "/api/auth/logout";
const INFO: &str = "/api/common/info";
const BEFORE_UPGRADE: &str = "/api/upgrade/beforeupgrade";
const UPGRADE: &str = "/api/upgrade/upgrade";
const ASK_UPGRADE: &str = "/api/upgrade/askupgrade";
const REBOOT: &str = "/api/system/reboot";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// The phone stops its other programs first, which took a T54W 18 s.
const PREPARE_TIMEOUT: Duration = Duration::from_secs(2 * 60);
/// From version 85 on, the phone writes flash while it receives, and answers
/// a chunk once it has room for more.
const CHUNK_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// The phone of version 84 installs before it answers the last request.
const FINISH_TIMEOUT: Duration = Duration::from_secs(20 * 60);
const POLL: Duration = Duration::from_secs(2);
/// Where stock's `autoServer` listens for the NOTIFY of a provisioning
/// server.
const PNP_PORT: u16 = 5059;

#[derive(Debug, Deserialize)]
struct Answer {
    ret: String,
    #[serde(default)]
    data: Value,
    #[serde(default)]
    error: Value,
}

impl Answer {
    fn is_ok(&self) -> bool {
        self.ret == "ok"
    }

    fn error(&self, key: &str) -> Option<String> {
        text(&self.error, key)
    }

    /// `noauth` for a call that needs a login, `lock` after too many wrong
    /// passwords, and `error` for a wrong password.
    fn web_status(&self) -> Option<String> {
        self.error("webStatus")
    }

    fn message(&self) -> String {
        self.error("msg")
            .or_else(|| self.web_status())
            .unwrap_or_else(|| "no reason given".into())
    }
}

fn text(value: &Value, key: &str) -> Option<String> {
    match value.get(key)? {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// The error of an upgrade that the phone did not start, e.g., because
/// another one runs.
#[derive(Debug)]
struct NotStarted(String);

impl fmt::Display for NotStarted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the phone does not start an upgrade: {}", self.0)
    }
}

impl std::error::Error for NotStarted {}

/// The phone's web interface at `base`, e.g., `http://192.0.2.5`.
struct Web<'a> {
    http: &'a reqwest::Client,
    base: &'a str,
    cookie: String,
    token: String,
}

impl<'a> Web<'a> {
    fn new(http: &'a reqwest::Client, base: &'a str) -> Self {
        Web {
            http,
            base,
            cookie: String::new(),
            token: String::new(),
        }
    }

    fn authorized(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        // Versions 84 thru 86 take the token from the query, and version 87
        // from the header.
        request
            .query(&[("token", &self.token)])
            .header("X-CSRFToken", &self.token)
            .header(COOKIE, &self.cookie)
            .timeout(REQUEST_TIMEOUT)
    }

    fn post(&self, path: &str) -> reqwest::RequestBuilder {
        self.authorized(self.http.post(format!("{}{path}", self.base)))
    }

    /// A POST without a body, whose length stock's web server still wants to
    /// know.
    fn post_empty(&self, path: &str) -> reqwest::RequestBuilder {
        self.post(path).header(CONTENT_LENGTH, 0)
    }

    fn info(&self) -> reqwest::RequestBuilder {
        self.post(INFO).json(&json!({"idlist": ["wui"]}))
    }

    /// Logs in, and returns what the phone then says about itself.
    async fn login(&mut self, login: &Login) -> anyhow::Result<Value> {
        let password = match login {
            Login::Default => DEFAULT_PASSWORD,
            Login::Password(p) => p,
        };
        let r = self
            .post(LOGIN)
            .form(&[("username", USER), ("pwd", password)])
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;
        let cookies: Vec<_> = r
            .headers()
            .get_all(SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok()?.split(';').next())
            .collect();
        self.cookie = cookies.join("; ");
        let answer = read(r).await?;
        if !answer.is_ok() {
            let minutes = answer.error("lockTime").unwrap_or_default();
            match (answer.web_status().as_deref(), answer.message().as_str()) {
                (Some("lock"), _) => {
                    bail!("too many wrong passwords; the phone refuses logins for {minutes} min")
                }
                (_, "auth_err_user_busy") => bail!("another computer is logging in"),
                (Some("error"), _) => return Err(PasswordRefused.into()),
                (_, message) => bail!("the phone refused the login: {message}"),
            }
        }
        let info = answer_of(self.info()).await?;
        if !info.is_ok() {
            bail!("the phone does not describe itself: {}", info.message());
        }
        self.token = text(&info.data, "wui.common.token").context("the login gave no token")?;
        Ok(info.data)
    }

    async fn logout(&self) {
        if let Err(e) = answer_of(self.post_empty(LOGOUT)).await {
            log::debug!("{}: logout: {e:#}", self.base);
        }
    }

    /// Has the phone stop its other programs, which only a restart starts
    /// again.
    async fn prepare(&self) -> anyhow::Result<()> {
        let answer = answer_of(self.post_empty(BEFORE_UPGRADE).timeout(PREPARE_TIMEOUT))
            .await
            .context("preparing the upgrade")?;
        if !answer.is_ok() {
            return Err(NotStarted(answer.message()).into());
        }
        Ok(())
    }

    /// A request of the upload, whose steps are named `start`, `upload`, and
    /// `finish`.
    fn phase(&self, phase: &str, query: &[(&str, String)]) -> reqwest::RequestBuilder {
        self.post(UPGRADE)
            .query(&[("uType", "chunk"), ("phase", phase)])
            .query(query)
    }

    /// Sends the image, and returns the upload's ID.
    async fn upload(&self, image: &bytes::Bytes, progress: &Progress) -> anyhow::Result<String> {
        const STAGE: &str = "Uploading";
        progress.report(STAGE, Some(0.0));
        let mime = "application/octet-stream";
        let query = [
            ("mime_type", mime.to_string()),
            ("size", image.len().to_string()),
        ];
        let body = json!({"phase": "start", "mime_type": mime, "size": image.len()});
        let start = answer_of(self.phase("start", &query).json(&body)).await?;
        if !start.is_ok() {
            return Err(self.refusal(&start).await);
        }
        let uid = text(&start.data, "uid").context("the phone gave the upload no ID")?;
        let chunk_size = text(&start.data, "chunk_size")
            .and_then(|n| n.parse::<usize>().ok())
            .filter(|&n| n > 0)
            .context("the phone gave no chunk size")?;
        // One at a time, like the page of 96.86.0.5; other versions' pages
        // send two at a time.
        for offset in (0..image.len()).step_by(chunk_size) {
            let end = (offset + chunk_size).min(image.len());
            let part = Part::stream(image.slice(offset..end))
                .file_name("blob")
                .mime_str(mime)?;
            let query = [("uid", uid.clone()), ("start_offset", offset.to_string())];
            let request = self
                .phase("upload", &query)
                .timeout(CHUNK_TIMEOUT)
                .multipart(Form::new().part("chunk", part));
            let answer = answer_of(request).await.context("uploading")?;
            if !answer.is_ok() {
                return Err(self.refusal(&answer).await);
            }
            progress.report(STAGE, Some(end as f64 / image.len() as f64));
        }
        Ok(uid)
    }

    /// Ends the upload, and returns only when the phone refuses the image:
    /// one that installs the image can restart without an answer.
    async fn finish(&self, uid: &str) -> anyhow::Error {
        let request = self
            .phase("finish", &[("uid", uid.to_string())])
            .timeout(FINISH_TIMEOUT)
            .json(&json!({"phase": "finish", "uid": uid}));
        match answer_of(request).await {
            Ok(answer) if !answer.is_ok() => return self.refusal(&answer).await,
            Ok(_) => {}
            Err(e) => log::info!("{}: no answer to the end of the upload: {e:#}", self.base),
        }
        std::future::pending().await
    }

    async fn status(&self) -> anyhow::Result<Answer> {
        let url = format!("{}{ASK_UPGRADE}?noAutoJump=true", self.base);
        answer_of(self.authorized(self.http.get(url))).await
    }

    /// Why the phone answered `answer`: the upgrade's status has the reason.
    async fn refusal(&self, answer: &Answer) -> anyhow::Error {
        let status = self.status().await.ok();
        match status.and_then(|s| s.error("code")) {
            Some(code) => refused(&code),
            None => anyhow!("the phone refused the image: {}", answer.message()),
        }
    }

    /// Returns when the upgrade fails, or the phone restarts into its stock
    /// firmware, which does not know the session.
    async fn failure(&self) -> anyhow::Error {
        self.failure_or_silence(Duration::MAX).await
    }

    /// Like [`failure`](Self::failure), but also returns, with
    /// [`Unconfirmed`], once stock has not answered for `silence`.
    async fn failure_or_silence(&self, silence: Duration) -> anyhow::Error {
        let mut answered = Instant::now();
        loop {
            sleep(POLL).await;
            let status = match self.status().await {
                Ok(status) => status,
                Err(e) => {
                    log::debug!("{}: upgrade status: {e:#}", self.base);
                    if answered.elapsed() > silence {
                        return Unconfirmed(format!(
                            "the upload succeeded, but Open Desk Phone was not found within {} \
                             minutes; the phone may have another address",
                            silence.as_secs() / 60
                        ))
                        .into();
                    }
                    continue;
                }
            };
            answered = Instant::now();
            if let Some(code) = status.error("code") {
                return refused(&code);
            }
            if status.web_status().as_deref() == Some("noauth") {
                let version = status.error("firmware").unwrap_or_default();
                return anyhow!(
                    "Open Desk Phone did not start: the phone restarted into its stock firmware \
                     {version}"
                );
            }
        }
    }

    async fn restart(&self) {
        let request = self.post_empty(REBOOT).query(&[("forcereboot", "true")]);
        if let Err(e) = answer_of(request).await {
            log::warn!("{}: restarting the phone: {e:#}", self.base);
        }
    }
}

/// The phone's answer, whose HTTP status and content type say no more than
/// the JSON does.
async fn answer_of(request: reqwest::RequestBuilder) -> anyhow::Result<Answer> {
    let response = request.send().await.map_err(reqwest::Error::without_url)?;
    read(response).await
}

async fn read(response: reqwest::Response) -> anyhow::Result<Answer> {
    let status = response.status();
    let body = response
        .bytes()
        .await
        .map_err(reqwest::Error::without_url)?;
    serde_json::from_slice(&body).with_context(|| format!("unreadable answer, HTTP {status}"))
}

/// The error for a code of the upgrade's status, in the words of the stock
/// web interface.
fn refused(code: &str) -> anyhow::Error {
    let why = match code {
        "-1" => "I/O failed",
        "-2" => "out of memory",
        "-5" => "ROM invalid",
        "-6" => "device invalid",
        "-7" => "ROM version same",
        "-8" => "OEM version different",
        "-9" => "tool invalid",
        "-10" => "magic invalid",
        "-11" => "ROM header format invalid",
        "-12" => "ROM header verification failed",
        "-13" => "ROM block verification failed",
        "-14" => "ROM block data invalid",
        "-16" => "ROM version too low",
        "-17" => "hardware limit",
        "-18" => "software limit",
        "-19" => "decryption failed",
        "-98" => "data stream error",
        "-100" => "network error",
        _ => return anyhow!("the phone refused the image (code {code})"),
    };
    anyhow!("the phone refused the image: {why} (code {code})")
}

/// Whether stock `version`, e.g., 96.86.0.20, refuses a `.rom` that
/// Yealink did not sign, and has a U-Boot that starts only systems that
/// Yealink signed.  The first number is the model's.
fn signs(version: &str) -> bool {
    let mut parts = version.split('.').skip(1).map(|p| p.parse::<u32>().ok());
    let mut next = || parts.next().flatten();
    matches!(
        (next(), next(), next()),
        (Some(87..), _, _) | (Some(86), Some(0), Some(20..)) | (Some(86), Some(1..), _)
    )
}

/// The device that `info` describes, under the keys `phoneName` and
/// `firmware` after `prefix`.
fn device(target: &Target, base: &str, info: &Value, prefix: &str) -> Option<Device> {
    let get = |key| text(info, &format!("{prefix}{key}"));
    let model = Model::find(&get("phoneName")?).filter(|m| m.image == ImageKind::Rom)?;
    let version = get("firmware");
    Some(Device {
        family: ID,
        address: target.host,
        endpoint: base.into(),
        model: model.name.into(),
        firmware: Firmware::Stock,
        warning: None,
        version,
        mac: get("mac")
            .and_then(|m| m.parse::<Mac>().ok())
            .or_else(|| neighbors::mac_of(target.host))
            .map(|m| m.to_string()),
        hostname: None,
        blocked: None,
    })
}

#[async_trait]
impl Family for YealinkStock {
    fn id(&self) -> &'static str {
        ID
    }

    fn ports(&self) -> &'static [u16] {
        &[80, 443]
    }

    async fn detect(&self, net: &Net, target: &Target, open: &[u16]) -> Option<Device> {
        // The API works over HTTP even where the page redirects to HTTPS
        // (`transToHTTPS`), whose cipher suites rustls lacks.
        for base in origins(target, open) {
            let request = Web::new(&net.probe, &base)
                .info()
                .timeout(net.probe_timeout);
            let Ok(answer) = answer_of(request).await else {
                continue;
            };
            if let Some(found) = device(target, &base, &answer.error, "") {
                return Some(found);
            }
        }
        None
    }

    async fn check_credentials(
        &self,
        net: &Net,
        device: &Device,
        login: &Login,
    ) -> CredentialCheck {
        // The migration needs no login.
        if device.version.as_deref().is_some_and(signs) {
            return CredentialCheck::Unchecked(UNCHANGED.into());
        }
        let mut web = Web::new(&net.http, &device.endpoint);
        match web.login(login).await {
            Ok(info) => {
                web.logout().await;
                let target = Target {
                    host: device.address,
                    port: None,
                    scheme: None,
                };
                let found = self::device(&target, &device.endpoint, &info, "wui.device.");
                CredentialCheck::Works(found.unwrap_or_else(|| device.clone()))
            }
            Err(e) if e.is::<PasswordRefused>() => CredentialCheck::Refused,
            Err(e) => CredentialCheck::Unknown(format!("{e:#}")),
        }
    }

    fn install_notice(&self, device: &Device) -> Option<&'static str> {
        (device.firmware == Firmware::Stock && device.version.as_deref().is_some_and(signs))
            .then_some(
                "On stock 96.86.0.20 and later, the installer needs no password: it starts the \
                 installation through the phone's auto provisioning, and puts Open Desk Phone's \
                 boot loader in front of Yealink's.",
            )
    }

    async fn install(&self, job: Install<'_>) -> anyhow::Result<String> {
        if job.device.version.as_deref().is_some_and(signs) {
            return self.migrate(job).await;
        }
        let Install {
            net,
            device,
            login,
            image,
            progress,
            cancel,
            force,
        } = job;
        let version = crate::digium::image_version(device, image, force)?;
        let mut web = Web::new(&net.http, &device.endpoint);
        progress.report("Logging in", None);
        let info = tokio::select! {
            r = web.login(login) => r.context("logging in")?,
            () = cancel.cancelled() => bail!("canceled"),
        };
        let mac = text(&info, "wui.device.mac")
            .or_else(|| device.mac.clone())
            .and_then(|m| m.parse().ok());

        progress.report("Preparing the phone", None);
        let send = async {
            web.prepare().await?;
            tokio::select! {
                r = web.upload(&image.data, &progress) => r,
                e = web.failure() => Err(e),
            }
        };
        let sent = tokio::select! {
            r = send => r,
            () = cancel.cancelled() => Err(anyhow!("canceled")),
        };
        let uid = match sent {
            Ok(uid) => uid,
            Err(e) => {
                if !e.is::<NotStarted>() {
                    web.restart().await;
                }
                return Err(e);
            }
        };

        progress.report(format!("Installing {}", version.dotted()), None);
        let failed = tokio::select! {
            r = odp::wait_for(net, &device.endpoint, version, &progress) => return r,
            v = self.moved(net, mac, version, &progress) => return Ok(v),
            e = web.finish(&uid) => e,
            e = web.failure_or_silence(self.silence) => e,
            () = cancel.cancelled() => {
                bail!("canceled while the phone installs; it finishes by itself")
            }
        };
        if failed.is::<Unconfirmed>() {
            return Err(failed);
        }
        web.restart().await;
        Err(failed)
    }
}

const UNCHANGED: &str = "the installer needs no password on this stock version: it starts the \
                         installation through the phone's auto provisioning";

impl YealinkStock {
    /// Installs on a phone whose stock refuses the file, through the
    /// migration that the phone's auto provisioning starts
    /// ([`t5x_migrate`]).
    async fn migrate(&self, job: Install<'_>) -> anyhow::Result<String> {
        let Install {
            net,
            device,
            image,
            progress,
            cancel,
            force,
            ..
        } = job;
        let version = crate::digium::image_version(device, image, force)?;
        let carried =
            odp_t5x_migrate::carried(&image.data).with_context(|| image.file_name.clone())?;
        let files = t5x_migrate::Files {
            program: carried.program.into(),
            loader: carried.loader.into(),
            rom: image.data.clone(),
        };
        let backups = migrate::backup_dir(&self.backups, device);
        let installed = async {
            let mut session = t5x_migrate::Session::start(
                device.address,
                self.pnp_port,
                &files,
                &device.model,
                force,
                Some(backups.clone()),
                self.start_timeout,
            )
            .await?;
            session
                .run(device.address, self.pnp_port, &progress, &cancel)
                .await?;

            // The program restarts the phone, and the loader starts Open
            // Desk Phone from the other bank.
            let mac = device.mac.as_deref().and_then(|m| m.parse().ok());
            tokio::select! {
                r = odp::wait_for(net, &device.endpoint, version, &progress) => r,
                v = self.moved(net, mac, version, &progress) => Ok::<_, anyhow::Error>(v),
                e = self.back_to_stock(net, device, version, &progress) => Err(e),
                () = cancel.cancelled() => bail!("canceled while the phone restarts"),
            }
        }
        .await;
        if installed.is_err() {
            // The directory stays once it holds a backup.
            let _ = tokio::fs::remove_dir(&backups).await;
        }
        installed
    }

    /// The version of the stock firmware at `device`, while its web
    /// interface answers.
    async fn stock_at(net: &Net, phone: &Device) -> Option<String> {
        let target = Target {
            host: phone.address,
            port: None,
            scheme: None,
        };
        let request = Web::new(&net.probe, &phone.endpoint)
            .info()
            .timeout(net.probe_timeout);
        let answer = answer_of(request).await.ok()?;
        device(&target, &phone.endpoint, &answer.error, "").and_then(|d| d.version)
    }

    /// Waits for the phone to leave its stock firmware, then fails when
    /// stock answers again: the loader in front of stock's U-Boot hands the
    /// phone to U-Boot, which starts stock, when Open Desk Phone does not
    /// come up.  [`Unconfirmed`] when stock stays away.
    async fn back_to_stock(
        &self,
        net: &Net,
        device: &Device,
        version: FirmwareVersion,
        progress: &Progress,
    ) -> anyhow::Error {
        let started = Instant::now();
        let mut answering = true;
        loop {
            sleep(POLL).await;
            if let Some(stock) = Self::stock_at(net, device).await {
                if !answering {
                    progress.report(format!("Back, running stock {stock}"), None);
                    return anyhow!(
                        "Open Desk Phone did not start: the phone restarted into its stock \
                         firmware {stock}.  The steps the migration reported are in the \
                         installer's log, and Yealink's boot loader is backed up in {}",
                        self.backups.display()
                    );
                }
                if started.elapsed() >= self.start_timeout {
                    return anyhow!("the phone did not restart after the migration");
                }
                continue;
            }
            if answering {
                answering = false;
                progress.report(format!("Restarting into {}", version.dotted()), None);
            }
            if started.elapsed() > self.silence + self.start_timeout {
                return Unconfirmed(format!(
                    "the migration ended, but Open Desk Phone was not found within {} minutes; \
                     the phone may have another address",
                    self.silence.as_secs() / 60
                ))
                .into();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use buffa::Message as _;
    use odp_t5x_boot::loader::Header as LoaderHeader;
    use odp_t5x_migrate::protocol::{CONFIG, LOADER, ROM, Status, Step};
    use opendeskphone_ota::proto::image::Target as ImageTarget;
    use opendeskphone_yealink_image::{Block, BlockCipher, Kind, Rom};
    use rand::distr::{Alphanumeric, SampleString};
    use sha2::{Digest, Sha256};

    use super::*;
    use crate::fake::OpenDeskPhone;
    use crate::family::Step as Shown;
    use crate::image::Image;
    use crate::mock_yealink::{CHUNK_SIZE, MAC, Program, Run};

    const VERSION: FirmwareVersion = FirmwareVersion::new(3, 5, 0);
    /// The migration program, as a `.rom` carries it.
    const PROGRAM: &[u8] = &[9; 1500];

    fn hex(data: &[u8]) -> String {
        hex::encode(Sha256::digest(data))
    }

    /// The loader's image, as `t5x loader` makes it.
    fn loader() -> Vec<u8> {
        let body: Vec<u8> = (0..0x1000).map(|i| i as u8).collect();
        [LoaderHeader::build(&body).as_slice(), &body].concat()
    }

    fn rom(carried: bool) -> Vec<u8> {
        let rootfs = (0..10 * CHUNK_SIZE).map(|n| (n / 7) as u8).collect();
        let file = crate::image::tests::rom(&["T53W", "T54W"], VERSION, rootfs);
        if !carried {
            return file;
        }
        let mut rom = Rom::parse(&file).unwrap();
        let mut manifest =
            opendeskphone_ota::decode_manifest(&rom.block_mut("manifest").unwrap().data).unwrap();
        let mut blocks = Vec::new();
        for (name, target, data) in [
            (
                "t5x-boot0.img",
                ImageTarget::from(opendeskphone_ota::proto::Loader::default()),
                loader(),
            ),
            (
                "odp-t5x-migrate",
                ImageTarget::from(opendeskphone_ota::proto::MigrationProgram::default()),
                PROGRAM.to_vec(),
            ),
        ] {
            manifest.images.push(opendeskphone_ota::proto::Image {
                entry: name.into(),
                size: data.len() as u64,
                sha256: Sha256::digest(&data).to_vec(),
                target: Some(target),
                ..Default::default()
            });
            blocks.push(
                Block::new(
                    Kind::NAND_RAW,
                    0xff,
                    name,
                    "3.5.0.0",
                    BlockCipher::None,
                    data,
                )
                .unwrap(),
            );
        }
        rom.block_mut("manifest")
            .unwrap()
            .set_data(manifest.encode_to_vec());
        rom.blocks.splice(2..2, blocks);
        rom.encode().unwrap()
    }

    fn image(carried: bool) -> Image {
        let data = rom(carried);
        Image {
            file_name: "3_5_0_T5X_firmware.rom".into(),
            model: Model::find("T54W").unwrap(),
            version: Some(crate::image::verify(&data).unwrap().version),
            data: data.into(),
        }
    }

    struct Bench {
        family: YealinkStock,
        net: Net,
        phone: crate::mock_yealink::Server,
        device: Device,
        steps: Arc<Mutex<Vec<Shown>>>,
        progress: Progress,
        scratch: PathBuf,
    }

    impl Drop for Bench {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.scratch);
        }
    }

    impl Bench {
        async fn new(phone: crate::mock_yealink::Phone) -> Bench {
            Bench::with(phone, |family| family).await
        }

        /// A bench whose family `tune` changes before anything is detected.
        async fn with(
            phone: crate::mock_yealink::Phone,
            tune: impl FnOnce(YealinkStock) -> YealinkStock,
        ) -> Bench {
            let net = Net::new(Duration::from_millis(800)).unwrap();
            let phone = crate::mock_yealink::Server::start(phone, "3.5.0").await;
            let target = phone.target();
            let name = Alphanumeric.sample_string(&mut rand::rng(), 12);
            let scratch = std::env::temp_dir().join(format!("odp-installer-test-{name}"));
            std::fs::create_dir_all(&scratch).unwrap();
            let family = tune(YealinkStock {
                pnp_port: phone.pnp_port(),
                start_timeout: Duration::from_secs(4),
                backups: scratch.join("backups"),
                ..YealinkStock::default()
            });
            let device = family
                .detect(&net, &target, &[target.port.unwrap()])
                .await
                .unwrap();
            let (progress, steps) = crate::fake::progress();
            Bench {
                family,
                net,
                phone,
                device,
                steps,
                progress,
                scratch,
            }
        }

        async fn install(&self, login: Login, cancel: CancellationToken) -> anyhow::Result<String> {
            let carried = self.device.version.as_deref().is_some_and(signs);
            let image = image(carried);
            let job = Install {
                net: &self.net,
                device: &self.device,
                login: &login,
                image: &image,
                progress: self.progress.clone(),
                cancel,
                force: false,
            };
            tokio::time::timeout(Duration::from_secs(30), self.family.install(job))
                .await
                .unwrap()
        }

        async fn refusal(&self) -> String {
            let e = self.install(Login::Default, Default::default()).await;
            format!("{:#}", e.unwrap_err())
        }

        /// The backup directories of the migrations so far.
        fn migrations(&self) -> Vec<PathBuf> {
            let Ok(entries) = std::fs::read_dir(self.family.backups.join("")) else {
                return Vec::new();
            };
            entries.map(|entry| entry.unwrap().path()).collect()
        }
    }

    fn running(step: Step, text: &str) -> String {
        Status::Running {
            step,
            done: None,
            text: text.into(),
        }
        .to_string()
    }

    /// The migration program on a phone that all goes well for: it checks
    /// what it fetches, backs the partition `uboot` up, reports its steps,
    /// and restarts the phone into `odp`.
    fn program(odp: Arc<OpenDeskPhone>) -> Program {
        Arc::new(move |run: Run| {
            let odp = odp.clone();
            Box::pin(async move {
                assert_eq!(run.fetched().await.unwrap(), PROGRAM);
                assert_eq!(
                    run.arguments().to_vec(),
                    [
                        "--installer",
                        run.installer(),
                        "--model",
                        "T54W",
                        "--sha256",
                        &hex(PROGRAM)
                    ]
                );
                assert_eq!(run.get(LOADER).await.unwrap(), loader());
                assert_eq!(
                    run.backup("backup/mtd1-uboot.bin", b"uboot").await,
                    (200, hex(b"uboot"))
                );
                assert_eq!(
                    run.backup("backup/mtd1-uboot.oob", b"oob").await,
                    (200, hex(b"oob"))
                );
                for (step, text) in [
                    (Step::Check, "Checking the phone"),
                    (Step::Backup, "Backing up the boot loader"),
                    (Step::Loader, "Installing the boot loader"),
                    (Step::Firmware, "Installing Open Desk Phone"),
                ] {
                    assert_eq!(run.report(&running(step, text)).await, 200);
                }
                assert_eq!(run.report("firmware run 500 ").await, 200);
                assert_eq!(run.get(ROM).await.unwrap(), rom(true));
                assert_eq!(run.report("restart done").await, 200);
                run.restart_into(Some(odp));
                std::future::pending().await
            })
        })
    }

    fn names(steps: &[Shown]) -> Vec<&str> {
        steps.iter().map(|s| s.stage.as_str()).collect()
    }

    /// The stages in order, each once, however often it reported progress.
    fn stages(steps: &[Shown]) -> Vec<&str> {
        let mut stages: Vec<&str> = Vec::new();
        for stage in names(steps) {
            if stages.last() != Some(&stage) {
                stages.push(stage);
            }
        }
        stages
    }

    #[tokio::test]
    async fn installs() {
        for (version, hangs) in [
            ("96.84.0.125", false),
            ("96.84.0.125", true),
            ("96.85.0.5", false),
            ("96.86.0.5", false),
        ] {
            let bench = Bench::new(crate::mock_yealink::Phone {
                hangs,
                ..crate::mock_yealink::Phone::new(version)
            })
            .await;
            assert_eq!(bench.device.model, "T54W");
            assert_eq!(bench.device.version.as_deref(), Some(version));
            assert_eq!(bench.device.warning, None);

            let installed = bench.install(Login::Default, Default::default()).await;
            assert_eq!(installed.unwrap(), "3.5.0");
            assert_eq!(bench.phone.image(), image(false).data);
            assert_eq!(bench.phone.restarts(), 0);
            let steps = bench.steps.lock().unwrap();
            assert!(
                steps
                    .iter()
                    .any(|s| s.stage == "Uploading" && s.fraction == Some(1.0))
            );
            // Nothing went to the auto provisioning.
            assert!(bench.phone.did().is_empty());
        }
    }

    #[tokio::test]
    async fn installs_through_the_migration() {
        for version in ["96.86.0.20", "96.86.0.81", "96.87.0.22"] {
            let bench = Bench::new(crate::mock_yealink::Phone::new(version)).await;
            assert_eq!(bench.device.model, "T54W");
            assert_eq!(bench.device.warning, None);
            assert_eq!(
                bench
                    .family
                    .check_credentials(&bench.net, &bench.device, &Login::Default)
                    .await,
                CredentialCheck::Unchecked(UNCHANGED.into())
            );
            assert_eq!(
                bench.family.install_notice(&bench.device),
                Some(
                    "On stock 96.86.0.20 and later, the installer needs no password: it starts \
                     the installation through the phone's auto provisioning, and puts Open Desk \
                     Phone's boot loader in front of Yealink's."
                )
            );
            let odp = Arc::new(OpenDeskPhone::new("T54W", "3.5.0", false));
            bench.phone.set_program(program(odp));

            let installed = bench.install(Login::Default, Default::default()).await;
            let did = bench.phone.did();
            assert_eq!(installed.unwrap(), "3.5.0", "{version}");
            assert!(
                did.iter()
                    .any(|d| d.starts_with("NOTIFY http://") && d.ends_with(CONFIG)),
                "{did:#?}"
            );
            assert!(
                did.iter().any(|d| d.starts_with(
                    "ran: cp -af \"/config/openvpn\"/* \"/tmp/odp$(busybox nc 127.0.0.1 "
                )),
                "{did:#?}"
            );
            assert!(
                did.iter().any(|d| d.starts_with("tftp -g -r ")
                    && d.ends_with("/odp-t5x-migrate -l odp-t5x-migrate: 1500 bytes")),
                "{did:#?}"
            );
            assert!(
                did.iter()
                    .any(|d| d.starts_with("ran: ./odp-t5x-migrate --installer http://127.0.0.1:")),
                "{did:#?}"
            );
            // The command ran twice, as stock puts the name into two shell
            // commands, and the second run found the lock.
            assert_eq!(
                did.iter().filter(|d| *d == "read the script").count(),
                2,
                "{did:#?}"
            );
            assert!(
                did.iter()
                    .any(|d| d.starts_with("GET http://") && d.contains("|sh).tar: ")),
                "{did:#?}"
            );
            assert_eq!(
                did.last().unwrap(),
                "the lock held: the command did nothing",
                "{did:#?}"
            );
            let steps = bench.steps.lock().unwrap();
            assert!(
                steps
                    .iter()
                    .any(|s| s.stage == "Installing Open Desk Phone" && s.fraction == Some(0.5)),
                "{steps:?}"
            );
            assert_eq!(
                stages(&steps),
                [
                    "Waiting for the phone to run the installer's command",
                    "Sending the script",
                    "Sending the migration program",
                    "Checking the phone",
                    "Backing up the boot loader",
                    "Installing the boot loader",
                    "Installing Open Desk Phone",
                    "Restarting into 3.5.0",
                ],
                "{version}"
            );
            // The partition `uboot` is in the backup, in a directory of the
            // phone's own.
            let migrations = bench.migrations();
            let [backup] = &migrations[..] else {
                panic!("{migrations:?}")
            };
            assert_eq!(
                std::fs::read(backup.join("mtd1-uboot.bin")).unwrap(),
                b"uboot"
            );
            assert_eq!(
                std::fs::read(backup.join("mtd1-uboot.oob")).unwrap(),
                b"oob"
            );
            assert_eq!(bench.phone.restarts(), 0);
        }
    }

    #[tokio::test]
    async fn checks_the_password() {
        let bench = Bench::new(crate::mock_yealink::Phone {
            password: "s3cret&+",
            ..crate::mock_yealink::Phone::new("96.86.0.5")
        })
        .await;
        let check = |password: &str| {
            let login = Login::Password(password.into());
            let (family, net, device) = (&bench.family, &bench.net, &bench.device);
            async move { family.check_credentials(net, device, &login).await }
        };
        let CredentialCheck::Works(device) = check("s3cret&+").await else {
            panic!("the right password was refused");
        };
        assert_eq!(device.mac.as_deref(), Some(MAC));
        let refused = bench.install(Login::Default, Default::default()).await;
        assert!(refused.unwrap_err().is::<PasswordRefused>());
        assert_eq!(bench.phone.restarts(), 0);

        assert_eq!(check("admin").await, CredentialCheck::Refused);
        let CredentialCheck::Unknown(why) = check("admin").await else {
            panic!("the phone took another password after three wrong ones");
        };
        assert!(why.contains("3 min"), "{why}");
    }

    #[tokio::test]
    async fn reports_a_refused_image() {
        for version in ["96.84.0.125", "96.85.0.5"] {
            let bench = Bench::new(crate::mock_yealink::Phone {
                refuses: Some(-12),
                ..crate::mock_yealink::Phone::new(version)
            })
            .await;
            let why = bench.refusal().await;
            assert!(why.contains("ROM header verification failed"), "{why}");
            // Its other programs run again only after a restart.
            assert_eq!(bench.phone.restarts(), 1);
        }
    }

    /// A phone on stock `version` whose address changes with Open Desk
    /// Phone, and where to search for the phone.
    async fn moving(places: Vec<Target>, version: &'static str) -> Bench {
        Bench::with(
            crate::mock_yealink::Phone {
                moves: true,
                ..crate::mock_yealink::Phone::new(version)
            },
            |family| YealinkStock {
                silence: Duration::from_secs(4),
                search: Duration::from_millis(500),
                places: Some(places),
                ..family
            },
        )
        .await
    }

    #[tokio::test]
    async fn finds_the_phone_at_another_address() {
        let serve = |mac| {
            let odp = OpenDeskPhone::new("T54W", "3.5.0", false).with_mac(mac);
            crate::fake::serve(Arc::new(odp))
        };
        let (other, _other) = serve("80:5E:C0:00:00:01").await;
        let (phone, _phone) = serve(MAC).await;

        let bench = moving(vec![other.clone(), phone.clone()], "96.85.0.5").await;
        let installed = bench.install(Login::Default, Default::default()).await;
        assert_eq!(installed.unwrap(), "3.5.0");
        let found = format!("Open Desk Phone answers at http://{phone}");
        assert!(bench.steps.lock().unwrap().iter().any(|s| s.stage == found));

        let bench = moving(vec![other], "96.85.0.5").await;
        let lost = bench.install(Login::Default, Default::default()).await;
        assert!(lost.unwrap_err().is::<Unconfirmed>());
        assert_eq!(bench.phone.image(), image(false).data);
        assert_eq!(bench.phone.restarts(), 0);
    }

    #[tokio::test]
    async fn restarts_the_phone_when_canceled() {
        let mut bench = Bench::new(crate::mock_yealink::Phone::new("96.84.0.125")).await;
        let cancel = CancellationToken::new();
        let progress = {
            let cancel = cancel.clone();
            Progress::new(move |s| {
                if s.stage == "Uploading" && s.fraction > Some(0.5) {
                    cancel.cancel();
                }
            })
        };
        bench.progress = progress;
        assert!(bench.install(Login::Default, cancel).await.is_err());
        assert_eq!(bench.phone.restarts(), 1);
    }

    #[tokio::test]
    async fn reports_what_became_of_the_migration() {
        // The phone does not react: its auto provisioning is off.
        let bench = Bench::new(crate::mock_yealink::Phone {
            pnp: false,
            ..crate::mock_yealink::Phone::new("96.87.0.22")
        })
        .await;
        let why = bench.refusal().await;
        assert!(
            why.starts_with("the phone did not run the installer's command within 0 minutes"),
            "{why}"
        );
        assert!(why.contains("auto_provision.pnp_enable"), "{why}");
        assert!(bench.migrations().is_empty());

        // The program stops at a step.
        for (reports, why) in [
            (
                "loader fail the blocks at 0x0 do not read back at 0x0",
                "the migration stopped at its loader step: the blocks at 0x0 do not read back at \
                 0x0",
            ),
            (
                "exited-3",
                "the migration program exited with status 3 before it reported an outcome; its log is /tmp/odp-t5x-migrate.log on the phone",
            ),
            (
                "no-program",
                "the phone did not receive the migration program whole",
            ),
        ] {
            let bench = Bench::new(crate::mock_yealink::Phone::new("96.87.0.22")).await;
            let tell = reports.to_owned();
            bench.phone.set_program(Arc::new(move |run: Run| {
                let tell = tell.clone();
                Box::pin(async move {
                    if tell.contains(' ') {
                        assert_eq!(run.report(&tell).await, 200);
                    } else {
                        run.asks(&tell).await.unwrap_err();
                    }
                    std::future::pending().await
                })
            }));
            let got = bench.refusal().await;
            assert_eq!(got, why);
            assert!(bench.migrations().is_empty());
        }

        // The phone restarts into stock: the loader hands it to U-Boot.
        let bench = Bench::new(crate::mock_yealink::Phone::new("96.87.0.22")).await;
        bench.phone.set_program(Arc::new(|run: Run| {
            Box::pin(async move {
                assert_eq!(run.report("restart done").await, 200);
                run.restart_into(None);
                std::future::pending().await
            })
        }));
        let why = bench.refusal().await;
        assert!(
            why.starts_with(
                "Open Desk Phone did not start: the phone restarted into its stock firmware \
                 96.87.0.22."
            ),
            "{why}"
        );
        // The program made no backup before the restart, so the directory
        // goes.
        assert!(bench.migrations().is_empty());
    }

    #[tokio::test]
    async fn stops_the_migration_when_canceled() {
        let bench = Bench::new(crate::mock_yealink::Phone::new("96.87.0.22")).await;
        // While the phone has not reacted yet.
        let cancel = CancellationToken::new();
        cancel.cancel();
        let why = bench.install(Login::Default, cancel).await.unwrap_err();
        assert_eq!(
            why.to_string(),
            "canceled while the phone starts the migration program"
        );

        // Before the program's next step.
        let bench = Bench::new(crate::mock_yealink::Phone::new("96.87.0.22")).await;
        let cancel = CancellationToken::new();
        let tell = cancel.clone();
        bench.phone.set_program(Arc::new(move |run: Run| {
            let cancel = tell.clone();
            Box::pin(async move {
                assert_eq!(
                    run.report(&running(Step::Check, "Checking the phone"))
                        .await,
                    200
                );
                cancel.cancel();
                assert_eq!(run.report(&running(Step::Backup, "Backing up")).await, 409);
                assert_eq!(
                    run.report("check fail the installer stopped the migration; flash unchanged")
                        .await,
                    200
                );
            })
        }));
        let e = bench.install(Login::Default, cancel).await.unwrap_err();
        assert_eq!(
            e.to_string(),
            "the migration stopped at its check step: the installer stopped the migration; \
             flash unchanged"
        );
    }

    #[tokio::test]
    async fn takes_only_a_rom_that_carries_the_migration() {
        let bench = Bench::new(crate::mock_yealink::Phone::new("96.87.0.22")).await;
        let job = Install {
            net: &bench.net,
            device: &bench.device,
            login: &Login::Default,
            image: &image(false),
            progress: bench.progress.clone(),
            cancel: CancellationToken::new(),
            force: false,
        };
        let e = bench.family.install(job).await.unwrap_err();
        assert_eq!(
            format!("{e:#}"),
            "3_5_0_T5X_firmware.rom: the .rom file carries no boot loader for the partition `uboot`"
        );
        assert!(bench.phone.did().is_empty());
    }

    #[test]
    fn knows_the_stock_that_signs() {
        for version in [
            "96.84.0.125",
            "97.85.0.5",
            "96.86.0.5",
            "96.86.0.10",
            "",
            "unknown",
        ] {
            assert!(!signs(version), "{version}");
        }
        for version in [
            "96.86.0.20",
            "96.86.0.81",
            "96.86.1.0",
            "96.87.0.15",
            "96.87.0.22",
        ] {
            assert!(signs(version), "{version}");
        }
    }
}
