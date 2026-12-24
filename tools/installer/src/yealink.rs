//! Yealink T5-series phones that run the stock firmware.  Their web
//! interface calls a JSON API: any call before the login names the model and
//! the version, and an upgrade takes a `.rom` file in chunks.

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
use crate::model::{ImageKind, Model};
use crate::neighbors::{self, Mac};
use crate::odp;

pub struct YealinkStock {
    /// How long the phone may stay silent after the upload.  A trial of Open
    /// Desk Phone that fails returns to stock after 5 minutes, and both
    /// systems take time to start.
    silence: Duration,
    /// Between searches for the phone at another address.
    search: Duration,
    /// Where to search; `None` for the local interfaces' subnets.
    places: Option<Vec<Target>>,
}

impl Default for YealinkStock {
    fn default() -> Self {
        YealinkStock {
            silence: Duration::from_secs(8 * 60),
            search: Duration::from_secs(30),
            places: None,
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

/// What keeps Open Desk Phone from running on a phone with the stock
/// `version`, e.g., 96.84.0.125.  The first number is the model's.
fn obstacle(version: &str) -> Option<&'static str> {
    let mut parts = version.split('.').skip(1).map(|p| p.parse::<u32>().ok());
    let mut next = || parts.next().flatten();
    match (next()?, next()?, next()?) {
        (87.., _, _) => Some("this version refuses firmware that Yealink did not sign"),
        (86, 0, 20..) | (86, 1.., _) => {
            Some("this version's boot loader starts only Yealink's firmware, so stock stays")
        }
        _ => None,
    }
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
        warning: version.as_deref().and_then(obstacle).map(Into::into),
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

    async fn install(&self, job: Install<'_>) -> anyhow::Result<String> {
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
        Err(match &device.warning {
            Some(warning) => anyhow!("{failed:#}; {warning}"),
            None => failed,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::fake::OpenDeskPhone;
    use crate::family::Step;
    use crate::image::Image;
    use crate::mock_yealink::{CHUNK_SIZE, MAC, Phone, Server};

    const VERSION: FirmwareVersion = FirmwareVersion::new(3, 5, 0);

    fn image() -> Image {
        let models = ["T53W", "T54W"];
        let rootfs = (0..10 * CHUNK_SIZE).map(|n| (n / 7) as u8).collect();
        let data = crate::image::tests::rom(&models, VERSION, rootfs);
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
        phone: Server,
        device: Device,
        steps: Arc<Mutex<Vec<Step>>>,
        progress: Progress,
    }

    impl Bench {
        async fn new(phone: Phone) -> Bench {
            let net = Net::new(Duration::from_millis(800)).unwrap();
            let phone = Server::start(phone, "3.5.0").await;
            let target = phone.target();
            let family = YealinkStock::default();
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
            }
        }

        async fn install(&self, login: Login, cancel: CancellationToken) -> anyhow::Result<String> {
            let job = Install {
                net: &self.net,
                device: &self.device,
                login: &login,
                image: &image(),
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
    }

    #[tokio::test]
    async fn installs() {
        for (version, hangs) in [
            ("96.84.0.125", false),
            ("96.84.0.125", true),
            ("96.85.0.5", false),
            ("96.86.0.5", false),
        ] {
            let bench = Bench::new(Phone {
                hangs,
                ..Phone::new(version)
            })
            .await;
            assert_eq!(bench.device.model, "T54W");
            assert_eq!(bench.device.version.as_deref(), Some(version));
            assert_eq!(bench.device.warning, None);

            let installed = bench.install(Login::Default, Default::default()).await;
            assert_eq!(installed.unwrap(), "3.5.0");
            assert_eq!(bench.phone.image(), image().data);
            assert_eq!(bench.phone.restarts(), 0);
            let steps = bench.steps.lock().unwrap();
            assert!(
                steps
                    .iter()
                    .any(|s| s.stage == "Uploading" && s.fraction == Some(1.0))
            );
        }
    }

    #[tokio::test]
    async fn checks_the_password() {
        let bench = Bench::new(Phone {
            password: "s3cret&+",
            ..Phone::new("96.86.0.5")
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
            let bench = Bench::new(Phone {
                refuses: Some(-12),
                ..Phone::new(version)
            })
            .await;
            let why = bench.refusal().await;
            assert!(why.contains("ROM header verification failed"), "{why}");
            // Its other programs run again only after a restart.
            assert_eq!(bench.phone.restarts(), 1);
        }
    }

    #[tokio::test]
    async fn warns_of_stock_that_cannot_start_it_and_installs_anyway() {
        let bench = Bench::new(Phone {
            starts_odp: false,
            ..Phone::new("96.86.0.45")
        })
        .await;
        let warning = bench.device.warning.clone().unwrap();
        let why = bench.refusal().await;
        assert_eq!(bench.phone.image(), image().data);
        assert!(why.starts_with("Open Desk Phone did not start"), "{why}");
        assert!(why.contains("stock firmware 96.86.0.45"), "{why}");
        assert!(why.ends_with(&warning), "{why}");
    }

    /// A phone whose address changes with Open Desk Phone, and where to
    /// search for the phone.
    async fn moving(places: Vec<Target>) -> Bench {
        let phone = Phone {
            moves: true,
            ..Phone::new("96.85.0.5")
        };
        Bench {
            family: YealinkStock {
                silence: Duration::from_secs(4),
                search: Duration::from_millis(500),
                places: Some(places),
            },
            ..Bench::new(phone).await
        }
    }

    #[tokio::test]
    async fn finds_the_phone_at_another_address() {
        let serve = |mac| {
            let odp = OpenDeskPhone::new("T54W", "3.5.0", false).with_mac(mac);
            crate::fake::serve(Arc::new(odp))
        };
        let (other, _other) = serve("80:5E:C0:00:00:01").await;
        let (phone, _phone) = serve(MAC).await;

        let bench = moving(vec![other.clone(), phone.clone()]).await;
        let installed = bench.install(Login::Default, Default::default()).await;
        assert_eq!(installed.unwrap(), "3.5.0");
        let found = format!("Open Desk Phone answers at http://{phone}");
        assert!(bench.steps.lock().unwrap().iter().any(|s| s.stage == found));

        let bench = moving(vec![other]).await;
        let lost = bench.install(Login::Default, Default::default()).await;
        assert!(lost.unwrap_err().is::<Unconfirmed>());
        assert_eq!(bench.phone.image(), image().data);
        assert_eq!(bench.phone.restarts(), 0);
    }

    #[tokio::test]
    async fn restarts_the_phone_when_canceled() {
        let bench = Bench::new(Phone::new("96.84.0.125")).await;
        let cancel = CancellationToken::new();
        let progress = {
            let cancel = cancel.clone();
            Progress::new(move |s| {
                if s.stage == "Uploading" && s.fraction > Some(0.5) {
                    cancel.cancel();
                }
            })
        };
        let bench = Bench { progress, ..bench };
        assert!(bench.install(Login::Default, cancel).await.is_err());
        assert_eq!(bench.phone.restarts(), 1);
    }

    #[test]
    fn knows_the_versions_that_do_not_start_it() {
        for version in ["96.84.0.125", "97.85.0.5", "96.86.0.5", "", "unknown"] {
            assert_eq!(obstacle(version), None, "{version}");
        }
        for version in ["96.86.0.20", "95.86.0.81", "96.87.0.15"] {
            assert!(obstacle(version).is_some(), "{version}");
        }
        assert_ne!(obstacle("96.86.0.20"), obstacle("96.87.0.15"));
    }
}
