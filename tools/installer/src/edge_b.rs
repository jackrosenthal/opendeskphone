//! Poly Edge B10, B20, and B30 on their stock firmware.  The firmware's
//! web server takes HTTP Digest with the admin password, and takes no
//! settings change while that password is the factory default.  To run a
//! script on the phone, the installer turns on the XML app pages the phone
//! takes pushed to its web server and pushes two: one makes the phone
//! fetch the script and keep a copy of it, and the other makes the phone
//! copy that and run it as root.  A phone that takes no pushed page gets
//! the same two steps on its left line keys instead.  To install, the script
//! starts `odp-edge-b-migrate`, which moves the phone to Open Desk Phone's
//! boot loader and recovery system ([`crate::edge_b_migrate`]), and the
//! [`OpenDeskPhone`] family installs the firmware package there.

use std::fmt;
use std::future::Future;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow, bail};
use async_trait::async_trait;
use bytes::Bytes;
use digest_auth::AuthContext;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use rand::distr::{Alphanumeric, SampleString};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, SERVER, WWW_AUTHENTICATE};
use reqwest::{Method, StatusCode};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

use crate::edge_b_migrate::{Inputs, Session, backup_dir};
use crate::family::{
    CredentialCheck, Device, Family, Firmware, Install, Login, Net, PasswordRefused, Progress,
    Scheme, Target, origins,
};
use crate::image::{Carried, carried};
use crate::model::Model;
use crate::odp::OpenDeskPhone;
use crate::release::Images;
use crate::serve::{Fetch, Offer};

pub struct EdgeBStock {
    /// How long the installer waits for the phone to take a setting, to
    /// fetch the script, and for the script to say that it started.
    start_timeout: Duration,
    /// How long the installer waits for each key press.
    press_timeout: Duration,
    /// How long the installer leaves the phone between its fetch of the
    /// script and the command to run it.
    settle: Duration,
    /// How long the installer leaves the phone's application to start once
    /// the phone answers again after going away.  The phone can restart on
    /// a page pushed right as its web server answers again, and answers
    /// pushed pages with "not ready" for most of this time anyway.
    app_start: Duration,
    /// Where the backups of each migration go.
    backups: PathBuf,
}

impl Default for EdgeBStock {
    fn default() -> Self {
        EdgeBStock {
            start_timeout: Duration::from_secs(30),
            press_timeout: Duration::from_secs(10 * 60),
            settle: Duration::from_secs(2),
            app_start: Duration::from_secs(15),
            backups: crate::edge_b_migrate::backups(),
        }
    }
}

const ID: &str = "edge-b-stock";
/// What older stock firmware's web server says it is.  Later firmware's
/// names the phone, as `Poly Edge B10`.
const SERVER_NAME: &str = "OBi110";
const USER: &str = "admin";
/// The factory default.  The phone serves its settings pages only after the
/// password is changed.
const DEFAULT_PASSWORD: &str = "admin";
const PASSWORD_FILE: &str = "admin-password.txt";

const FRONT_PAGE: &str = "/";
const STATUS_PAGE: &str = "/DI_S_.xml";
const KEYS_PAGE: &str = "/LeftLineKeys_.xml";
/// The page that says whether the phone takes pushed XML app pages.
const XML_PAGE: &str = "/VS_1_X_FXS_1_.xml";
const SUBMIT_PAGE: &str = "/result.html";
const PASSWORD_PAGE: &str = "/webpwdconfig.htm";
const REBOOT_PAGE: &str = "/rebootgetconfig.htm";
/// Where the phone takes an XML app page pushed to it.
const PUSH_PAGE: &str = "/obihai-xml";

/// The release assets that the migration takes besides the model's firmware
/// package, named as [`Model::asset`] is.
const MIGRATE_ASSET: &str = "{version}_EDGE_B_migrate";
const LOADER_ASSET: &str = "{version}_EDGE_B_loader.zip";

/// The hashes that stand for parameters in the phone's web interface.
mod parameter {
    pub const ADMIN_PASSWORD: &str = "18e1f5b6";
    pub const VERSION: &str = "55e7b780";
    pub const MAC: &str = "2a810f26";
    /// Whether the phone takes XML app pages pushed to its web server, and
    /// the password they answer for.
    pub const PUSHED: &str = "ebbccc6c";
    pub const PUSHED_PASSWORD: &str = "13ce3361";
    /// The Function and the Number of each left line key entry, in the
    /// order of the phone's page for them.
    pub const KEY: [[&str; 2]; 8] = [
        ["df16fa30", "d8182533"],
        ["e3218b51", "c459fa14"],
        ["e72c1c72", "b09bcef5"],
        ["eb36ad93", "9cdda3d6"],
        ["ef413eb4", "891f78b7"],
        ["f34bcfd5", "75614d98"],
        ["f75660f6", "61a32279"],
        ["fb60f217", "4de4f75a"],
    ];
}

/// The value that gives a parameter its default.
const USE_DEFAULT: &str = "__default__";
/// Every byte but the ones a URL needs no escape for.
const ESCAPE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');
const ACTION_URL: &str = "Action URL";
/// Where the phone copies the script to, and runs it from.
const SCRIPT: &str = "/scratch/phone/usr/p.sh";
/// The Action URL that copies the script the phone kept to [`SCRIPT`] and
/// runs it, before `=` and the script's URL.
const RUN_SCRIPT: &str = "/usr/p.sh;sh /scratch/phone/usr/p.sh;";
/// The phone downloads at most this much of a file through an Action URL.
const MAX_SCRIPT: usize = 0x10_0000;
/// Of the values of whether the phone takes pushed pages, the one that has
/// the phone ask for a password first.
const PUSHED_WITH_PASSWORD: &str = "yes with authentication";
/// The value, and the default, by which the phone takes no pushed page.
const PUSHED_OFF: &str = "no";
/// What the phone's page shows for a password it will not show.
const HIDDEN: &str = "********";
/// For how many seconds the phone shows the page that fetches the script.
/// It drops the fetch if the page goes before the fetch is over.
const PAGE_TIMEOUT: u32 = 30;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const REBOOT_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// How often the installer asks again for a page the phone does not have
/// yet.
const AGAIN: Duration = Duration::from_millis(500);
const POLL: Duration = Duration::from_secs(1);

/// A parameter's value as a page of the phone's web interface shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Setting {
    Default,
    Set(String),
}

impl Setting {
    fn to_post(&self) -> &str {
        match self {
            Setting::Default => USE_DEFAULT,
            Setting::Set(value) => value,
        }
    }
}

fn text_between<'a>(text: &'a str, before: &str, after: &str) -> Option<&'a str> {
    text.split_once(before)?
        .1
        .split_once(after)
        .map(|(text, _)| text)
}

/// The model of a phone from the name it goes by, `Poly Edge B10`.
fn model_named(name: &str) -> Option<&'static str> {
    ["B10", "B20", "B30"].into_iter().find(|model| {
        name.trim()
            .eq_ignore_ascii_case(&format!("Poly Edge {model}"))
    })
}

/// The model of the host that answered a GET of its front page this way,
/// when it is a Poly Edge B on its stock firmware.  A phone with an admin
/// password answers with its Digest challenge; one without serves the page.
/// Both name the model.
fn model(answer: &Answer) -> Option<&'static str> {
    if !answer.server.as_deref().is_some_and(|server| {
        server.trim().eq_ignore_ascii_case(SERVER_NAME) || model_named(server).is_some()
    }) {
        return None;
    }
    let realm = answer
        .challenge
        .as_deref()
        .and_then(|challenge| text_between(challenge, "admin@", "\""));
    let title = text_between(&answer.body, "<title>", "</title>");
    [realm, title].into_iter().flatten().find_map(model_named)
}

/// The `current` and the `default` value of the parameter `hash` on a page
/// of the phone's web interface.  A parameter at its default has no
/// `current`.
fn value(page: &str, hash: &str) -> Option<(Option<String>, Option<String>)> {
    let page = roxmltree::Document::parse(page).ok()?;
    let value = page
        .descendants()
        .find(|node| node.has_tag_name("value") && node.attribute("hash") == Some(hash))?;
    Some((
        value.attribute("current").map(str::to_owned),
        value.attribute("default").map(str::to_owned),
    ))
}

fn setting(page: &str, hash: &str) -> Option<Setting> {
    value(page, hash).map(|(current, _)| current.map_or(Setting::Default, Setting::Set))
}

/// What the status page tells about the phone.
#[derive(Debug, PartialEq, Eq)]
struct Facts {
    version: String,
    mac: String,
}

/// What the status page tells, when the page is that page.
fn facts(status_page: &str) -> Option<Facts> {
    // A parameter the phone computes shows as `default` and as `current`.
    let shown = |hash| value(status_page, hash).and_then(|(current, default)| current.or(default));
    Some(Facts {
        version: shown(parameter::VERSION)?,
        mac: shown(parameter::MAC)?,
    })
}

/// Whether the phone served the form for changing the default admin
/// password, which it serves in place of every settings page until then.
fn asks_for_new_password(page: &str) -> bool {
    page.contains("Change Password From Default Factory Setting")
}

/// The body of a settings POST, which gives each parameter by its hash.
/// The phone decodes the body twice, so a value cannot contain a percent
/// sign.
fn settings_post(settings: &[(&str, &str)]) -> String {
    let mut body = String::from("ParameterList=");
    for (setting, (hash, value)) in settings.iter().enumerate() {
        if setting > 0 {
            body.push('&');
        }
        body.push_str(hash);
        body.push('=');
        body.extend(utf8_percent_encode(value, ESCAPE));
    }
    body
}

/// How the phone took a settings POST: whether it needs a reboot to take
/// effect, or what the phone says went wrong.
fn submitted(reply: &str) -> Result<bool, String> {
    if reply.contains("Configuration Update Successful") {
        return Ok(reply.contains("reboot system"));
    }
    let heading = text_between(reply, "<font class=\"font1\">", "</font>")
        .unwrap_or_default()
        .trim();
    let message = text_between(reply, "style=\"text-align:left;\">", "</td>")
        .unwrap_or_default()
        .trim();
    Err(match (heading.is_empty(), message.is_empty()) {
        (false, false) => format!("{heading}: {message}"),
        (false, true) => heading.to_owned(),
        _ => "the phone did not take the settings".to_owned(),
    })
}

/// The XML app page that makes the phone fetch `url` and keep a copy of
/// what it fetched: an image menu that shows it.
fn fetching(url: &str) -> String {
    format!(
        "<qZ.jIPPhoneImageMenu timeout=\"{PAGE_TIMEOUT}\"><Image>{url}</Image></qZ.jIPPhoneImageMenu>"
    )
}

/// The XML app page that makes the phone run the Action URL `action`.
fn running(action: &str) -> String {
    format!("<qZ.jIPPhoneExecute><ExecuteItem URI=\"{action}\"/></qZ.jIPPhoneExecute>")
}

/// What the phone says came of each command of a pushed page.
fn results(answer: &str) -> Vec<&str> {
    answer
        .match_indices("result=\"")
        .map(|(at, _)| text_between(&answer[at..], "result=\"", "\"").unwrap_or_default())
        .collect()
}

/// The command by which the script says that the phone runs it: the stock
/// firmware's TFTP client, which reads the token file at `path` from the
/// installer.  The stock firmware has no `wget`.
fn report(marker: &Offer, path: &str) -> String {
    let host = match marker.tftp.ip() {
        IpAddr::V6(v6) => format!("[{v6}]"),
        v4 => v4.to_string(),
    };
    format!(
        "/usr/bin/tftp -g -r {path} -l /dev/null {host} {}",
        marker.tftp.port()
    )
}

/// The script the phone runs: it removes its copy at [`SCRIPT`], which the
/// shell reads on from the open file, tells the installer that the phone
/// runs it, then runs the payload.
fn script(report: &str, payload: &str) -> String {
    format!(
        "#!/bin/sh\n# Written by the Open Desk Phone installer.\nrm -f {SCRIPT}\n{report}\n{payload}"
    )
}

/// What a host answered a request without a login.
struct Answer {
    status: StatusCode,
    server: Option<String>,
    challenge: Option<String>,
    body: String,
}

/// Sends a GET without a login.
async fn fetch(http: &reqwest::Client, url: &str) -> Option<Answer> {
    let response = http.get(url).send().await.ok()?;
    let status = response.status();
    let header = |name| {
        response
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
    };
    let (server, challenge) = (header(SERVER), header(WWW_AUTHENTICATE));
    let body = response.text().await.ok()?;
    Some(Answer {
        status,
        server,
        challenge,
        body,
    })
}

#[derive(Debug)]
enum Error {
    /// The phone refused the password a request answered for.
    Password,
    /// The phone locked the admin account after failed logins.
    Locked,
    Unexpected(String),
    Http(StatusCode),
    Transport(reqwest::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Password => f.write_str("the phone refused the password"),
            Error::Locked => f.write_str("the phone locked the admin account after failed logins"),
            Error::Unexpected(why) => f.write_str(why),
            Error::Http(status) => write!(f, "the phone answered HTTP {status}"),
            Error::Transport(e) => write!(f, "{e}"),
        }
    }
}

impl From<Error> for anyhow::Error {
    fn from(e: Error) -> Self {
        match e {
            // Said the way the installer's other families say it, so that
            // the installer asks for another password.
            Error::Password => anyhow::Error::new(PasswordRefused),
            e => anyhow::Error::msg(e),
        }
    }
}

/// What the phone answered, for a visit; `what` says what the installer
/// was doing.
fn said<T>(answer: Result<T, Error>, what: &'static str) -> anyhow::Result<T> {
    answer.map_err(|e| anyhow::Error::from(e).context(what))
}

/// What a request carries.
enum Content {
    Nothing,
    Settings(String),
    /// A new admin password, with the current one in `Phone::password`.
    NewPassword(String),
    /// An XML app page.
    Page(String),
}

/// The web server of one phone, with the admin password that opens it.
#[derive(Clone)]
struct Phone<'a> {
    http: &'a reqwest::Client,
    base: &'a str,
    password: String,
}

async fn accepted(response: reqwest::Response) -> Result<String, Error> {
    let status = response.status();
    let body = response.text().await.map_err(Error::Transport)?;
    match status {
        StatusCode::OK => Ok(body),
        StatusCode::FORBIDDEN if body.contains("Account has been locked") => Err(Error::Locked),
        StatusCode::FORBIDDEN => Err(Error::Password),
        _ => Err(Error::Http(status)),
    }
}

impl Phone<'_> {
    /// Sends a request, logging in when the phone asks for it, and answers
    /// with the page the phone serves.
    async fn page(&self, method: Method, path: &str, content: &Content) -> Result<String, Error> {
        self.request(method, path, content, &self.password, Some(REQUEST_TIMEOUT))
            .await
    }

    /// Pushes an XML app page to the phone, which `password` answers for
    /// when the phone asks.  Without a timeout, the request waits as long
    /// as the page's commands take: the phone answers once they are over.
    async fn push(
        &self,
        page: &str,
        password: &str,
        timeout: Option<Duration>,
    ) -> Result<String, Error> {
        self.request(
            Method::POST,
            PUSH_PAGE,
            &Content::Page(page.into()),
            password,
            timeout,
        )
        .await
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        content: &Content,
        password: &str,
        timeout: Option<Duration>,
    ) -> Result<String, Error> {
        let mut authorization = None;
        for _ in 0..3 {
            let response = self
                .build(
                    method.clone(),
                    path,
                    content,
                    authorization.as_deref(),
                    timeout,
                )
                .send()
                .await
                .map_err(Error::Transport)?;
            if response.status() != StatusCode::UNAUTHORIZED {
                return accepted(response).await;
            }
            let mut prompt = response
                .headers()
                .get(WWW_AUTHENTICATE)
                .and_then(|value| value.to_str().ok())
                .ok_or_else(|| Error::Unexpected("a 401 answer without a Digest challenge".into()))
                .and_then(|challenge| {
                    digest_auth::parse(challenge).map_err(|e| {
                        Error::Unexpected(format!(
                            "a Digest challenge the installer cannot read: {e}"
                        ))
                    })
                })?;
            let login = AuthContext::new_with_method(
                USER,
                password.to_owned(),
                path,
                None::<&[u8]>,
                digest_auth::HttpMethod::from(method.as_str()),
            );
            authorization = Some(
                prompt
                    .respond(&login)
                    .map_err(|e| {
                        Error::Unexpected(format!("no answer to the Digest challenge: {e}"))
                    })?
                    .to_header_string(),
            );
        }
        Err(Error::Unexpected(
            "the phone keeps asking for a login it refuses".into(),
        ))
    }

    fn build(
        &self,
        method: Method,
        path: &str,
        content: &Content,
        authorization: Option<&str>,
        timeout: Option<Duration>,
    ) -> reqwest::RequestBuilder {
        let mut request = self.http.request(method, format!("{}{path}", self.base));
        if let Some(timeout) = timeout {
            request = request.timeout(timeout);
        }
        if let Some(authorization) = authorization {
            request = request.header(AUTHORIZATION, authorization);
        }
        match content {
            Content::Nothing => request,
            Content::Settings(body) => request
                .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(body.clone()),
            Content::NewPassword(new) => request.multipart(
                reqwest::multipart::Form::new()
                    .text("oldadminpwd", self.password.clone())
                    .text("newadminpwd", new.clone())
                    .text("confirmadminpwd", new.clone()),
            ),
            Content::Page(page) => request
                .header(CONTENT_TYPE, "application/xml")
                .body(page.clone()),
        }
    }

    async fn get(&self, path: &str) -> Result<String, Error> {
        self.page(Method::GET, path, &Content::Nothing).await
    }

    /// The status the phone answers an empty pushed page with, sent without
    /// a login.
    async fn push_status(&self) -> Result<StatusCode, Error> {
        let response = self
            .build(
                Method::POST,
                PUSH_PAGE,
                &Content::Nothing,
                None,
                Some(REQUEST_TIMEOUT),
            )
            .send()
            .await
            .map_err(Error::Transport)?;
        Ok(response.status())
    }

    /// Changes settings; answers whether the phone needs a reboot for them
    /// to take effect.
    async fn submit(&self, settings: &[(&str, &str)]) -> Result<bool, Error> {
        let reply = self
            .page(
                Method::POST,
                SUBMIT_PAGE,
                &Content::Settings(settings_post(settings)),
            )
            .await?;
        submitted(&reply).map_err(Error::Unexpected)
    }
}

/// What the installer changed on a phone, to put back.
#[derive(Clone, Default)]
struct Changes {
    /// The Function and the Number of each left line key entry.
    keys: Option<Vec<Setting>>,
    /// The installer put a password in place of the default one.
    password: bool,
    /// Whether the phone took pushed XML app pages and the password they
    /// answered for.
    push: Option<(Setting, Setting)>,
}

impl Changes {
    fn is_empty(&self) -> bool {
        self.keys.is_none() && !self.password && self.push.is_none()
    }

    /// The settings to post to put back all but the admin password.
    fn settings(&self) -> Vec<(&'static str, &str)> {
        let mut settings = Vec::new();
        if let Some(keys) = &self.keys {
            for (hash, value) in parameter::KEY.iter().flatten().zip(keys) {
                settings.push((*hash, value.to_post()));
            }
        }
        if let Some((pushed, password)) = &self.push {
            settings.push((parameter::PUSHED, pushed.to_post()));
            settings.push((parameter::PUSHED_PASSWORD, password.to_post()));
        }
        settings
    }
}

/// Waits until the phone has fetched the whole of `offer`; `what` names the
/// file in the error.
async fn fetched(
    offer: &mut Offer,
    what: &str,
    timeout: Duration,
    cancel: &CancellationToken,
) -> anyhow::Result<()> {
    let left = tokio::time::sleep(timeout);
    tokio::pin!(left);
    loop {
        tokio::select! {
            fetch = offer.fetch() => {
                if matches!(fetch, Fetch::Sent { .. }) {
                    return Ok(());
                }
            }
            () = &mut left => bail!(
                "the phone did not fetch {what} within {} seconds",
                timeout.as_secs()
            ),
            () = cancel.cancelled() => bail!("canceled"),
        }
    }
}

async fn pause(duration: Duration, cancel: &CancellationToken) -> anyhow::Result<()> {
    tokio::select! {
        () = tokio::time::sleep(duration) => Ok(()),
        () = cancel.cancelled() => bail!("canceled"),
    }
}

/// Logs why a phone cannot be set up for pushed pages.
fn cannot<T>(endpoint: &str, why: impl fmt::Display) -> Option<T> {
    log::info!("{endpoint}: pushed XML app pages stay off: {why}");
    None
}

/// Writes `password` to a new file at `path` that only the user can read.
async fn keep(path: &Path, password: &str) -> std::io::Result<()> {
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options.open(path).await?;
    file.write_all(format!("{password}\n").as_bytes()).await?;
    file.sync_all().await
}

fn password(login: &Login) -> &str {
    match login {
        Login::Default => DEFAULT_PASSWORD,
        Login::Password(password) => password,
    }
}

#[async_trait]
impl Family for EdgeBStock {
    fn id(&self) -> &'static str {
        ID
    }

    fn ports(&self) -> &'static [u16] {
        &[80, 443]
    }

    async fn detect(&self, net: &Net, target: &Target, open: &[u16]) -> Option<Device> {
        for base in origins(target, open) {
            let Some(answer) = fetch(&net.probe, &format!("{base}{FRONT_PAGE}")).await else {
                continue;
            };
            let Some(model) = model(&answer) else {
                continue;
            };
            // Only a phone without an admin password serves its status page
            // to a request without a login.
            let facts = match answer.status {
                StatusCode::OK => fetch(&net.probe, &format!("{base}{STATUS_PAGE}"))
                    .await
                    .and_then(|page| facts(&page.body)),
                _ => None,
            };
            return Some(Device {
                family: ID,
                address: target.host,
                endpoint: base,
                model: model.into(),
                firmware: Firmware::Stock,
                version: facts.as_ref().map(|facts| facts.version.clone()),
                mac: facts.as_ref().map(|facts| facts.mac.clone()),
                hostname: None,
                blocked: None,
                warning: None,
            });
        }
        None
    }

    async fn check_credentials(
        &self,
        net: &Net,
        device: &Device,
        login: &Login,
    ) -> CredentialCheck {
        let phone = Phone {
            http: &net.http,
            base: &device.endpoint,
            password: password(login).to_owned(),
        };
        let page = match phone.get(STATUS_PAGE).await {
            Ok(page) => page,
            Err(Error::Password) => return CredentialCheck::Refused,
            Err(Error::Locked) => {
                return CredentialCheck::Unknown(format!(
                    "{}; try again in a few minutes",
                    Error::Locked
                ));
            }
            Err(e) => return CredentialCheck::Unknown(e.to_string()),
        };
        match facts(&page) {
            Some(facts) => CredentialCheck::Works(Device {
                version: Some(facts.version),
                mac: Some(facts.mac),
                ..device.clone()
            }),
            None if asks_for_new_password(&page) => CredentialCheck::Works(device.clone()),
            None => CredentialCheck::Unknown(
                "the phone served a page in place of its status page".into(),
            ),
        }
    }

    async fn install(&self, job: Install<'_>) -> anyhow::Result<String> {
        let Install {
            net,
            device,
            login,
            image,
            images,
            progress,
            cancel,
            force,
        } = job;
        let model = image.model;
        let program = extra(
            images,
            model,
            MIGRATE_ASSET,
            "the migration program",
            &progress,
            &cancel,
        )
        .await?;
        let package = extra(
            images,
            model,
            LOADER_ASSET,
            "the loader package",
            &progress,
            &cancel,
        )
        .await?;
        let recovery = carried(&image.data, Carried::Recovery)
            .with_context(|| image.file_name.clone())?
            .with_context(|| format!("{} carries no recovery image", image.file_name))?;
        let loader = carried(&package, Carried::Loader)
            .context("the loader package")?
            .context("the loader package carries no loader")?;
        let backups = backup_dir(&self.backups, device);
        let mut session = Session::start(
            device.address,
            model.name,
            force,
            Inputs {
                program,
                loader,
                recovery,
            },
            backups.clone(),
        )
        .await?;
        let payload = session.payload().to_owned();
        let visit = self.run_script(
            net,
            device,
            login,
            &payload,
            &backups,
            session.after(),
            progress.clone(),
            cancel.clone(),
        );
        let migrated = session.run(visit, &progress, &cancel).await;
        drop(session);
        if migrated.is_err() {
            // Fails, keeping the directory, once a backup is in it.
            let _ = tokio::fs::remove_dir(&backups).await;
        }
        migrated?;

        progress.report("Restarting into the recovery system", None);
        let recovered = recovered(net, device, &cancel).await?;
        log::info!(
            "{}: the recovery system answers at {}",
            device.endpoint,
            recovered.endpoint
        );
        OpenDeskPhone
            .install(Install {
                net,
                device: &recovered,
                // A phone fresh from its stock firmware has no Open Desk
                // Phone settings, so the recovery system takes the default
                // password.
                login: &Login::Default,
                image,
                images,
                progress,
                cancel,
                force,
            })
            .await
    }
}

/// A file that the migration takes besides the firmware package; `what`
/// names the file.
async fn extra(
    images: &Images,
    model: &Model,
    name: &str,
    what: &str,
    progress: &Progress,
    cancel: &CancellationToken,
) -> anyhow::Result<Bytes> {
    let stage = format!("Downloading {what}");
    let downloaded = |f: f64| progress.report(stage.as_str(), Some(f));
    tokio::select! {
        r = images.extra(model, name, &downloaded) => r.with_context(|| format!("getting {what}")),
        () = cancel.cancelled() => bail!("canceled"),
    }
}

/// Waits until Open Desk Phone answers where the phone's stock web server
/// did.
async fn recovered(
    net: &Net,
    device: &Device,
    cancel: &CancellationToken,
) -> anyhow::Result<Device> {
    let url = reqwest::Url::parse(&device.endpoint).with_context(|| device.endpoint.clone())?;
    let target = Target {
        host: device.address,
        port: url.port(),
        scheme: Some(match url.scheme() {
            "https" => Scheme::Https,
            _ => Scheme::Http,
        }),
    };
    let start = Instant::now();
    while start.elapsed() < REBOOT_TIMEOUT {
        tokio::select! {
            () = tokio::time::sleep(POLL) => {}
            () = cancel.cancelled() => bail!(
                "canceled while the phone restarts into Open Desk Phone's recovery system"
            ),
        }
        if let Some(found) = OpenDeskPhone.detect(net, &target, &[]).await {
            return Ok(found);
        }
    }
    bail!(
        "the phone did not come back with Open Desk Phone's recovery system at {} within {} \
         minutes; the recovery system shows the phone's address on its screen",
        device.address,
        REBOOT_TIMEOUT.as_secs() / 60
    )
}

/// What the phone does once the work that a script's payload starts on it
/// is over.
pub enum After {
    /// It runs on, so the installer restarts the phone's application for it
    /// to take its old settings back.
    RunsOn,
    /// It restarts by itself, and takes its old settings back then.
    Restarts,
}

/// What the installer serves for a visit.
struct Served {
    /// The token file the script reads over TFTP to say that it runs.
    marker: Offer,
    /// The script.
    script: Offer,
    /// The page a line key makes the phone fetch, which makes it fetch the
    /// script.
    page: Offer,
    /// The Action URL that copies the script and runs it.
    run: String,
}

/// One visit to a phone, to run a script on it.
struct Visit<'a> {
    net: &'a Net,
    device: &'a Device,
    phone: Phone<'a>,
    password_file: PathBuf,
    changes: Changes,
    progress: &'a Progress,
    start_timeout: Duration,
    press_timeout: Duration,
    settle: Duration,
    app_start: Duration,
    /// Why the phone will answer the visit no more: the phone went away and
    /// did not come back.
    gone: Option<String>,
}

impl EdgeBStock {
    /// Makes the phone run `payload`, a shell script, as root, then puts the
    /// phone's settings back.  A phone that takes no pushed page needs two
    /// line keys pressed instead, and `progress` says when.
    ///
    /// The phone's web server answers the push that runs the script only
    /// once the script is over, and answers nothing else meanwhile, so a
    /// pushed script is over before this answers.
    ///
    /// On a phone whose admin password is still the default, the installer
    /// sets a password of its own for the visit, because the phone takes no
    /// settings change until then.  Before the phone takes that password,
    /// the installer writes it to [`PASSWORD_FILE`] in `dir`, readable only
    /// by the user, so that the user can log in however the installer stops;
    /// the installer removes the file once it has put the default back.
    ///
    /// The phone takes its settings for pushed pages only as its
    /// application starts, and Linux sometimes restarts with the
    /// application, which would cut short the work that the payload started.
    /// So the installer posts the old settings once the script is over, and
    /// once `after` answers, restores the admin password and, for a phone
    /// that runs on, restarts the application.  An `Ok` means that the phone
    /// has its settings back, in effect unless the phone restarts by itself.
    #[allow(clippy::too_many_arguments)]
    pub async fn run_script(
        &self,
        net: &Net,
        device: &Device,
        login: &Login,
        payload: &str,
        dir: &Path,
        after: impl Future<Output = After>,
        progress: Progress,
        cancel: CancellationToken,
    ) -> anyhow::Result<()> {
        let mut visit = Visit {
            net,
            device,
            phone: Phone {
                http: &net.http,
                base: &device.endpoint,
                password: password(login).to_owned(),
            },
            password_file: dir.join(PASSWORD_FILE),
            changes: Changes::default(),
            progress: &progress,
            start_timeout: self.start_timeout,
            press_timeout: self.press_timeout,
            settle: self.settle,
            app_start: self.app_start,
            gone: None,
        };
        let started = visit.start_script(payload, &cancel).await;
        if visit.changes.is_empty() {
            return started;
        }
        visit
            .progress
            .report("Restoring the phone's settings", None);
        // A script that did not start leaves nothing to wait for.
        let restored = match started {
            Ok(()) => visit.restore(after).await,
            Err(_) => visit.restore(std::future::ready(After::RunsOn)).await,
        };
        if restored.is_ok() {
            log::info!("{}: settings restored", device.endpoint);
        }
        match (started, restored) {
            (Ok(()), Ok(())) => Ok(()),
            (Err(started), Ok(())) => Err(started),
            (Err(started), Err(restored)) => Err(anyhow!("{started:#}; {restored:#}")),
            (Ok(()), Err(restored)) => Err(restored),
        }
    }
}

impl<'a> Visit<'a> {
    async fn start_script(
        &mut self,
        payload: &str,
        cancel: &CancellationToken,
    ) -> anyhow::Result<()> {
        self.open().await?;
        let mut files = self.serve(payload).await?;
        if self.pushed(&mut files, cancel).await? {
            return Ok(());
        }
        self.pressed(&mut files, cancel).await
    }

    /// Gets the phone ready for a visit.  A phone with the default admin
    /// password serves its settings pages only once the password is
    /// changed.
    async fn open(&mut self) -> anyhow::Result<()> {
        let status = said(
            self.phone.get(STATUS_PAGE).await,
            "reading the phone's status page",
        )?;
        if !asks_for_new_password(&status) {
            return Ok(());
        }
        self.progress
            .report("Changing the admin password from the default", None);
        let new = Alphanumeric.sample_string(&mut rand::rng(), 20);
        keep(&self.password_file, &new)
            .await
            .with_context(|| format!("writing {}", self.password_file.display()))?;
        let reply = said(
            self.phone
                .page(
                    Method::POST,
                    PASSWORD_PAGE,
                    &Content::NewPassword(new.clone()),
                )
                .await,
            "changing the admin password from the default",
        )?;
        if !reply.contains("Admin Password Has Been Updated") {
            bail!("the phone did not change its admin password")
        }
        self.phone.password = new;
        self.changes.password = true;
        let status = said(
            self.phone.get(STATUS_PAGE).await,
            "reading the phone's status page",
        )?;
        if facts(&status).is_none() {
            bail!("the phone's status page tells neither its version nor its address")
        }
        Ok(())
    }

    async fn serve(&self, payload: &str) -> anyhow::Result<Served> {
        // A directory of the visit's own: two phones at once, and an
        // earlier visit's copy that the phone may still hold, cannot mix.
        let token = Alphanumeric.sample_string(&mut rand::rng(), 12);
        let files = &self.net.files;
        let (address, port) = (self.device.address, 0);
        let marker_path = format!("/{token}/started");
        let marker = files
            .offer(address, port, &marker_path, Bytes::new())
            .await?;
        let script = script(&report(&marker, &marker_path), payload);
        anyhow::ensure!(
            script.len() <= MAX_SCRIPT,
            "the script is {} bytes, and the phone downloads at most {MAX_SCRIPT} bytes",
            script.len()
        );
        let script = files
            .offer(
                address,
                port,
                &format!("/{token}/p.sh"),
                Bytes::copy_from_slice(script.as_bytes()),
            )
            .await?;
        let page = fetching(&script.url);
        let page = files
            .offer(
                address,
                port,
                &format!("/{token}/menu.xml"),
                Bytes::copy_from_slice(page.as_bytes()),
            )
            .await?;
        let run = format!("install:{RUN_SCRIPT}={}", script.url);
        Ok(Served {
            marker,
            script,
            page,
            run,
        })
    }

    /// Makes the phone run the script by pushing pages to its web server;
    /// answers `false` when the phone takes no pushed page, which only the
    /// first page can show.
    async fn pushed(
        &mut self,
        files: &mut Served,
        cancel: &CancellationToken,
    ) -> anyhow::Result<bool> {
        let Some(secret) = self.turns_on_push().await? else {
            return Ok(false);
        };
        self.progress
            .report("Pushing the page that fetches the script", None);
        let page = fetching(&files.script.url);
        let (page, secret) = (&page, &secret);
        // A setting takes effect shortly after the phone takes it, and
        // until then the phone has no page to push to.  A phone fresh from a
        // reboot answers "not ready" until all of its subsystems are up.
        let by = Instant::now() + self.start_timeout;
        let ready_by = Instant::now() + REBOOT_TIMEOUT;
        let taken = loop {
            let answer = self
                .reaching(
                    |phone| async move { phone.push(page, secret, Some(REQUEST_TIMEOUT)).await },
                )
                .await;
            match answer {
                Ok(answer) if answer.trim() == "Successful" => break true,
                Err(Error::Http(StatusCode::NOT_FOUND)) if Instant::now() < by => {
                    pause(AGAIN, cancel).await?;
                }
                Ok(answer) if answer.starts_with("not ready") && Instant::now() < ready_by => {
                    pause(POLL, cancel).await?;
                }
                Err(e) if self.gone.is_some() => {
                    return said(Err(e), "pushing the page that fetches the script");
                }
                Err(e) => {
                    log::info!(
                        "{}: the phone takes no pushed page: {e}",
                        self.device.endpoint
                    );
                    break false;
                }
                Ok(answer) => {
                    log::info!(
                        "{}: the phone answers a pushed page with {answer:?}",
                        self.device.endpoint
                    );
                    break false;
                }
            }
        };
        if !taken {
            return Ok(false);
        }
        fetched(
            &mut files.script,
            "the script after the pushed page",
            self.start_timeout,
            cancel,
        )
        .await?;
        // The phone keeps its copy of the script only once the fetch is
        // over, and the command finds the script only there.
        pause(self.settle, cancel).await?;
        self.progress.report("Starting the script", None);
        let command = running(&files.run);
        let mut push = Box::pin(self.phone.push(&command, secret, None));
        let starting = tokio::time::sleep(self.start_timeout);
        tokio::pin!(starting);
        let mut started = false;
        let mut answer = None;
        loop {
            if started && answer.is_some() {
                break;
            }
            tokio::select! {
                result = &mut push, if answer.is_none() => {
                    match &result {
                        // The page that fetches the script went through a moment ago.
                        Err(e @ Error::Http(_)) if !started => {
                            bail!("the phone did not take the page that runs the script: {e}")
                        }
                        // Whether the script runs stays open, so the installer starts it in no other way.
                        Err(e) if !started => bail!(
                            "the phone's answer to the page that runs the script went missing: {e}"
                        ),
                        Err(e) => log::warn!(
                            "{}: the phone's answer to the page that runs the script went \
                             missing: {e}",
                            self.device.endpoint
                        ),
                        Ok(_) => {}
                    }
                    answer = Some(result);
                }
                fetch = files.marker.fetch(), if !started => {
                    if matches!(fetch, Fetch::Sent { .. }) {
                        started = true;
                        self.script_started();
                    }
                }
                () = cancel.cancelled() => bail!("canceled"),
                () = &mut starting, if !started => {
                    if let Some(Ok(answer)) = &answer {
                        anyhow::ensure!(
                            results(answer) == ["200 OK"],
                            "the phone did not take the command to run the script: it answered \
                             {answer:?}"
                        );
                    }
                    bail!(
                        "the phone took the command, but the script did not report that it \
                         started within {} seconds: its copy of the script may not have been in \
                         place, or its report did not reach the installer over TFTP, on UDP \
                         port {}",
                        self.start_timeout.as_secs(),
                        files.marker.tftp.port()
                    );
                }
            }
        }
        Ok(true)
    }

    /// Turns on pushed XML app pages with a password of the installer's
    /// own; answers the password, or `None` when the phone cannot be set up
    /// for pushed pages.
    async fn turns_on_push(&mut self) -> anyhow::Result<Option<String>> {
        let endpoint = &self.device.endpoint;
        let page = match self.phone.get(XML_PAGE).await {
            Ok(page) => page,
            Err(Error::Http(status)) => {
                return Ok(cannot(
                    endpoint,
                    format!("its settings page answers HTTP {status}"),
                ));
            }
            Err(e) => return Err(e.into()),
        };
        let (Some(pushed), Some(password)) = (
            setting(&page, parameter::PUSHED),
            setting(&page, parameter::PUSHED_PASSWORD),
        ) else {
            return Ok(cannot(
                endpoint,
                "its settings page does not say whether it takes them",
            ));
        };
        if matches!(&password, Setting::Set(p) if p == HIDDEN) {
            return Ok(cannot(
                endpoint,
                "the phone keeps a password for them of its own",
            ));
        }
        let secret = Alphanumeric.sample_string(&mut rand::rng(), 20);
        self.progress
            .report("Turning on pushed XML app pages", None);
        // Noted before the POST, so that a phone that takes the POST and
        // not the settings is put back all the same.
        self.changes.push = Some((pushed, password));
        let settings = [
            (parameter::PUSHED, PUSHED_WITH_PASSWORD),
            (parameter::PUSHED_PASSWORD, secret.as_str()),
        ];
        let reboot = match self.phone.submit(&settings).await {
            Ok(reboot) => reboot,
            Err(Error::Http(status)) => {
                return Ok(cannot(
                    endpoint,
                    format!("it answers HTTP {status} to the settings"),
                ));
            }
            Err(Error::Unexpected(why)) => {
                return Ok(cannot(
                    endpoint,
                    format!("it did not take the settings: {why}"),
                ));
            }
            Err(e) => return Err(e.into()),
        };
        // The phone can leave a posted parameter out and still say it took
        // the settings.  It shows the password only as hidden.
        let page = said(
            self.phone.get(XML_PAGE).await,
            "reading the phone's XML app settings",
        )?;
        if setting(&page, parameter::PUSHED) != Some(Setting::Set(PUSHED_WITH_PASSWORD.into()))
            || !matches!(
                setting(&page, parameter::PUSHED_PASSWORD),
                Some(Setting::Set(_))
            )
        {
            return Ok(cannot(endpoint, "it did not take the settings"));
        }
        if reboot {
            self.restart().await?;
        }
        Ok(Some(secret))
    }

    /// Makes the phone run the script from its left line keys, which the
    /// one at the phone presses; `progress` says when.
    async fn pressed(
        &mut self,
        files: &mut Served,
        cancel: &CancellationToken,
    ) -> anyhow::Result<()> {
        let keys = said(self.get(KEYS_PAGE).await, "reading the line keys")?;
        self.changes.keys = Some(
            parameter::KEY
                .iter()
                .flatten()
                .map(|hash| {
                    setting(&keys, hash).with_context(|| {
                        format!(
                            "the phone's page for the line keys does not show the parameter {hash}"
                        )
                    })
                })
                .collect::<Result<_, _>>()?,
        );
        // The two line keys show two of the eight entries at a time, four
        // pages behind the phone's Page key.  Every odd entry sits behind
        // the upper line key and every even one behind the lower, whichever
        // page the phone shows.
        let fetch = files.page.url.clone();
        let settings: Vec<(&str, &str)> = parameter::KEY
            .iter()
            .enumerate()
            .flat_map(|(entry, [function, number])| {
                let action = if entry % 2 == 0 { &fetch } else { &files.run };
                [(*function, ACTION_URL), (*number, action.as_str())]
            })
            .collect();
        self.progress.report("Setting the line keys", None);
        // The phone may leave a posted parameter out and still say it took
        // the settings.
        let took = said(self.submit(&settings).await, "setting the line keys")?;
        let keys = said(self.get(KEYS_PAGE).await, "reading the line keys")?;
        anyhow::ensure!(
            settings
                .iter()
                .all(|(hash, value)| setting(&keys, hash) == Some(Setting::Set((*value).into()))),
            "the phone did not put the Action URLs on its line keys"
        );
        if took {
            self.restart().await?;
        }
        self.progress.wait_for_user(
            "Press line key 1 on the phone",
            format!(
                "On the {} at {}, press line key 1, the upper button to the left of the screen: \
                 the phone fetches the installer's script.",
                self.device.model, self.device.address
            ),
        );
        fetched(
            &mut files.script,
            "the script after a press of line key 1",
            self.press_timeout,
            cancel,
        )
        .await?;
        pause(self.settle, cancel).await?;
        self.progress.wait_for_user(
            "Press line key 2 on the phone",
            "Press line key 2, under line key 1: the phone runs the script.".to_owned(),
        );
        fetched(
            &mut files.marker,
            "the script's report after a press of line key 2",
            self.press_timeout,
            cancel,
        )
        .await?;
        self.script_started();
        Ok(())
    }

    fn script_started(&self) {
        log::info!(
            "{}: the phone runs the installer's script",
            self.device.endpoint
        );
        self.progress.report("The phone runs the script", None);
    }

    /// Restarts the phone's application, obiapp, which takes changed
    /// settings as it starts, and waits until the phone's stock firmware
    /// answers again.  Linux sometimes restarts with obiapp.
    async fn restart(&mut self) -> anyhow::Result<()> {
        const WHAT: &str = "restarting the phone's application";
        self.progress
            .report("Restarting the phone's application", None);
        let start = Instant::now();
        let reply = match self
            .phone
            .page(Method::POST, REBOOT_PAGE, &Content::Nothing)
            .await
        {
            // The phone restarts already.
            Err(Error::Transport(e)) => {
                log::info!("{}: the phone is away: {e}", self.device.endpoint);
                return said(self.back(start + REBOOT_TIMEOUT).await, WHAT);
            }
            reply => said(reply, WHAT)?,
        };
        let message = text_between(&reply, "style=\"text-align:left;\">", "</td>")
            .unwrap_or_default()
            .trim()
            .to_owned();
        if message.contains("in use") {
            bail!("the phone is in a call, and restarts its application when the call ends")
        }
        if !reply.contains("Rebooting System") {
            bail!("the phone did not restart its application: {message}")
        }
        let status = format!("{}{STATUS_PAGE}", self.phone.base);
        // The web server may answer for a while before obiapp stops.
        while start.elapsed() < Duration::from_secs(30) {
            tokio::time::sleep(POLL).await;
            if fetch(&self.net.probe, &status).await.is_none() {
                return said(self.back(start + REBOOT_TIMEOUT).await, WHAT);
            }
        }
        Ok(())
    }

    /// Waits for the phone, which went away, to answer with its stock
    /// firmware again, until `until`, then for its application to start.
    async fn back(&mut self, until: Instant) -> Result<(), Error> {
        let front = format!("{}{FRONT_PAGE}", self.phone.base);
        while Instant::now() < until {
            tokio::time::sleep(POLL).await;
            if fetch(&self.net.probe, &front)
                .await
                .is_some_and(|answer| model(&answer).is_some())
            {
                tokio::time::sleep(self.app_start).await;
                return Ok(());
            }
        }
        let why = format!(
            "the phone did not come back with its stock firmware within {} minutes",
            REBOOT_TIMEOUT.as_secs() / 60
        );
        self.gone = Some(why.clone());
        Err(Error::Unexpected(why))
    }

    /// Makes `request` of the phone, and once the phone is back, makes the
    /// request again each time the phone went away before answering.  A
    /// phone that answers right after two failures in a row did not go away,
    /// so the second failure stands.
    async fn reaching<T, F>(&mut self, mut request: impl FnMut(Phone<'a>) -> F) -> Result<T, Error>
    where
        F: Future<Output = Result<T, Error>>,
    {
        let mut until = None;
        let mut answered = false;
        loop {
            if let Some(why) = &self.gone {
                return Err(Error::Unexpected(why.clone()));
            }
            let e = match request(self.phone.clone()).await {
                Err(Error::Transport(e)) => e,
                answer => return answer,
            };
            log::info!("{}: no answer: {e}", self.device.endpoint);
            // A phone that answers at once may have restarted within the
            // request's timeout.
            let answers = self.answers().await;
            if answers && answered {
                return Err(Error::Transport(e));
            }
            answered = answers;
            if !answers {
                let until = *until.get_or_insert_with(|| Instant::now() + REBOOT_TIMEOUT);
                self.back(until).await?;
            }
        }
    }

    /// Whether the phone answers with its stock firmware.
    async fn answers(&self) -> bool {
        let front = format!("{}{FRONT_PAGE}", self.phone.base);
        fetch(&self.net.probe, &front)
            .await
            .is_some_and(|answer| model(&answer).is_some())
    }

    /// [`Phone::get`] through [`Visit::reaching`].
    async fn get(&mut self, path: &str) -> Result<String, Error> {
        self.reaching(|phone| async move { phone.get(path).await })
            .await
    }

    /// [`Phone::submit`] through [`Visit::reaching`].
    async fn submit(&mut self, settings: &[(&str, &str)]) -> Result<bool, Error> {
        self.reaching(|phone| async move { phone.submit(settings).await })
            .await
    }

    /// Puts back what the visit changed, and once `after` answers that the
    /// phone runs on, makes the phone take the old settings and checks them.
    /// The admin password goes back last, since the phone serves neither its
    /// settings nor its reboot page under the default one.  When Linux
    /// restarts with obiapp, the installer waits for the phone to come back
    /// and checks then.
    async fn restore(&mut self, after: impl Future<Output = After>) -> anyhow::Result<()> {
        let changes = self.changes.clone();
        let settings = changes.settings();
        let posted = match settings.is_empty() {
            true => Ok(false),
            false => said(self.submit(&settings).await, "posting the old settings"),
        };
        let after = after.await;
        let settings = match (posted, &after) {
            (Ok(reboot), After::RunsOn) => self.take_settings(reboot).await,
            (Ok(_), After::Restarts) => Ok(()),
            (Err(e), _) => Err(e),
        }
        .err();
        // Even when the rest is not back, so that the user can log in and
        // put it back.
        let password = self.restore_password(&after).await.err().map(|e| {
            anyhow!(
                "restoring the default admin password: {e:#}; the installer's admin password is \
                 in {}",
                self.password_file.display()
            )
        });
        match (settings, password) {
            (None, None) => Ok(()),
            (Some(e), None) => Err(e.context("restoring the phone's settings")),
            (None, Some(e)) => Err(e),
            (Some(settings), Some(password)) => Err(anyhow!(
                "restoring the phone's settings: {settings:#}; {password:#}"
            )),
        }
    }

    /// Makes the phone take the settings posted back, which it needs a
    /// reboot for when `reboot`.
    async fn take_settings(&mut self, reboot: bool) -> anyhow::Result<()> {
        // The phone takes its settings for pushed pages only as obiapp
        // starts, even when it answers that they take effect shortly.
        if reboot || !self.push_restored().await? {
            self.restart().await?;
            anyhow::ensure!(
                self.push_restored().await?,
                "the phone still asks pushed XML app pages for the installer's password"
            );
        }
        Ok(())
    }

    /// Whether the phone answers a pushed page as before the visit: with
    /// its 404 page when it took none, and otherwise without asking for a
    /// password, since the visit sets up only a phone without one for them.
    async fn push_restored(&mut self) -> anyhow::Result<bool> {
        let Some((pushed, _)) = &self.changes.push else {
            return Ok(true);
        };
        let on = matches!(pushed, Setting::Set(on) if on != PUSHED_OFF);
        let status = said(
            self.reaching(|phone| async move { phone.push_status().await })
                .await,
            "pushing an empty page to the phone",
        )?;
        Ok(match on {
            true => status != StatusCode::UNAUTHORIZED,
            false => status == StatusCode::NOT_FOUND,
        })
    }

    async fn restore_password(&mut self, after: &After) -> anyhow::Result<()> {
        if !self.changes.password {
            return Ok(());
        }
        let posted = match self
            .submit(&[(parameter::ADMIN_PASSWORD, USE_DEFAULT)])
            .await
        {
            // A phone that took the default before going away refuses the
            // installer's password.
            Err(Error::Password) if self.has_default_password().await? => Ok(false),
            posted => posted,
        };
        said(posted, "posting the default admin password")?;
        if matches!(after, After::RunsOn) && !self.has_default_password().await? {
            self.restart().await?;
            anyhow::ensure!(
                self.has_default_password().await?,
                "the phone keeps the installer's password"
            );
        }
        if let Err(e) = tokio::fs::remove_file(&self.password_file).await {
            log::warn!("removing {}: {e}", self.password_file.display());
        }
        Ok(())
    }

    /// Whether the phone takes its default admin password, and so serves
    /// its form for a new one in place of its status page.
    async fn has_default_password(&mut self) -> anyhow::Result<bool> {
        let status = self
            .reaching(|phone| async move {
                let phone = Phone {
                    password: DEFAULT_PASSWORD.into(),
                    ..phone
                };
                phone.get(STATUS_PAGE).await
            })
            .await;
        match status {
            Ok(page) => Ok(asks_for_new_password(&page)),
            Err(Error::Password) => Ok(false),
            Err(e) => said(Err(e), "reading the phone's status page"),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::sync::{Arc, Mutex};

    use tokio_util::sync::CancellationToken;

    use super::*;
    use crate::family::Step;
    use crate::mock_phone;

    const STATUS_PAGE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<?xml-stylesheet type="text/xsl" href="default.xsl"?>
<model reboot_req="false">
 <object name="Product Information" provision="false" access="readOnly" minEntries="1" maxEntries="1">
  <parameter name="ModelName" access="readOnly">
   <syntax>
    <string>
     <size maxLength="64"/>
        </string>
       </syntax>
   <value hash="5104bca1" type="input" default="Poly Edge B10" current="Poly Edge B10"/>
   </parameter>
  <parameter name="MACAddress" access="readOnly">
   <syntax>
    <string/>
        </syntax>
   <value hash="2a810f26" type="input" default="020000112233" current="020000112233"/>
   </parameter>
  <parameter name="SoftwareVersion" access="readOnly">
   <syntax>
    <string>
     <size maxLength="64"/>
        </string>
       </syntax>
   <value hash="55e7b780" type="input" default="1.2.3.4" current="1.2.3.4"/>
   </parameter>
 </object>
</model>
"#;

    /// The line keys page of a phone whose first line key is a speed dial
    /// for 100, as the phone generates it.
    const KEYS_PAGE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<model reboot_req="false">
 <object name="Key 1" access="readWrite" minEntries="1" maxEntries="1" notify="true">
  <parameter name="Function" access="readWrite">
   <syntax>
    <string>
     <enumeration value=""/>
     <enumeration value="Action URL"/>
        </string>
       </syntax>
   <value hash="df16fa30" type="list" default="Call Appearance" current="Speed Dial"/>
   </parameter>
  <parameter name="Number" access="readWrite">
   <syntax>
    <string>
     <size maxLength="512"/>
        </string>
       </syntax>
   <value hash="d8182533" type="input" default="" current="&lt;100&gt;&amp;"/>
   </parameter>
 </object>
 <object name="Key 2" access="readWrite" minEntries="1" maxEntries="1" notify="true">
  <parameter name="Function" access="readWrite">
   <syntax>
    <string>
     <enumeration value=""/>
     <enumeration value="Action URL"/>
        </string>
       </syntax>
   <value hash="e3218b51" type="list" default="Call Appearance"/>
   </parameter>
  <parameter name="Number" access="readWrite">
   <syntax>
    <string>
     <size maxLength="512"/>
        </string>
       </syntax>
   <value hash="c459fa14" type="input" default=""/>
   </parameter>
 </object>
</model>
"#;

    const PASSWORD_FORM: &str = "<html><head>\n<title>WebServerPassword</title>\n</head>\n<body>\n<div align=\"right\"><font class=\"fontss\" size=\"5\">Change Password From Default Factory Setting Is Required!</font></div>\n</body>\n</html>";

    fn submit_page(heading: &str, message: &str) -> String {
        format!(
            "<html><head>\n<title>Submit</title>\n</head>\n<body>\n<div class=\"content\">\n<div \
             class=\"title\"><font class=\"font1\">{heading:<50}</font></div>\n<div \
             id=\"OptionDiv\">\n<table class=\"option\">\n<tbody>\n<tr>\n\n\t<td \
             class=\"Tbl1_td\" style=\"text-align:left;\">{message:<150}</td></tr>\n</tbody>\n\
             </table>\n</div>\n</form>\n</div>\n</body></html>"
        )
    }

    fn answer(server: Option<&str>, challenge: Option<&str>, body: &str) -> Answer {
        Answer {
            status: StatusCode::OK,
            server: server.map(str::to_owned),
            challenge: challenge.map(str::to_owned),
            body: body.into(),
        }
    }

    #[test]
    fn recognizes_a_poly_edge_b_by_its_model() {
        let challenge = "Digest realm=\"admin@Poly Edge B10\", domain=\"/\", qop=\"auth\", algorithm=\"MD5\", nonce=\"00112233445566778899aabbccddeeff\", opaque=\"0000000000000000\"";
        let refused = "<html><head>\n<title>Poly Edge B10</title>\n<body><p><font size=\"5\">401 Unauthorized!\n</p></body>\n</head></html>\r\n";
        let with_password = answer(Some("OBi110"), Some(challenge), refused);
        assert_eq!(model(&with_password), Some("B10"));
        // Stock 1.1.0 names the phone in its Server header.
        let named = answer(Some("Poly Edge B10"), Some(challenge), refused);
        assert_eq!(model(&named), Some("B10"));
        // A phone without an admin password serves its front page.
        let open = answer(
            Some("OBi110"),
            None,
            "<html><head><title>Poly Edge B30</title>",
        );
        assert_eq!(model(&open), Some("B30"));
        assert_eq!(
            model(&answer(
                Some("OBi110"),
                Some("Digest realm=\"admin@Poly Edge B20\""),
                ""
            )),
            Some("B20")
        );
        // Another device of the same maker, and anything else.
        assert_eq!(
            model(&answer(Some("OBi110"), None, "<title>OBi202</title>")),
            None
        );
        assert_eq!(
            model(&answer(None, None, "<title>Poly Edge B10</title>")),
            None
        );
        assert_eq!(model(&answer(Some("Open Desk Phone"), None, "")), None);
    }

    #[test]
    fn reads_the_status_page() {
        assert_eq!(
            facts(STATUS_PAGE),
            Some(Facts {
                version: "1.2.3.4".into(),
                mac: "020000112233".into(),
            })
        );
        assert_eq!(facts(KEYS_PAGE), None);
        assert_eq!(facts(PASSWORD_FORM), None);
        assert!(asks_for_new_password(PASSWORD_FORM));
        assert!(!asks_for_new_password(STATUS_PAGE));
    }

    #[test]
    fn reads_the_line_keys() {
        let [key1, key2] = [parameter::KEY[0], parameter::KEY[1]];
        assert_eq!(
            setting(KEYS_PAGE, key1[0]),
            Some(Setting::Set("Speed Dial".into()))
        );
        assert_eq!(
            setting(KEYS_PAGE, key1[1]),
            Some(Setting::Set("<100>&".into()))
        );
        assert_eq!(setting(KEYS_PAGE, key2[0]), Some(Setting::Default));
        assert_eq!(setting(KEYS_PAGE, key2[1]), Some(Setting::Default));
        assert_eq!(setting(KEYS_PAGE, parameter::MAC), None);
    }

    #[test]
    fn posts_settings_by_hash() {
        assert_eq!(settings_post(&[]), "ParameterList=");
        assert_eq!(
            settings_post(&[
                (parameter::KEY[0][0], "Action URL"),
                (
                    parameter::KEY[0][1],
                    "install:/usr/p.sh=http://192.0.2.1:8080/a/p.sh"
                ),
                (parameter::ADMIN_PASSWORD, USE_DEFAULT),
            ]),
            "ParameterList=df16fa30=Action%20URL&d8182533=install%3A%2Fusr%2Fp.sh%3Dhttp%3A%2F%2F192.\
             0.2.1%3A8080%2Fa%2Fp.sh&18e1f5b6=__default__"
        );
    }

    #[test]
    fn reads_how_the_phone_took_settings() {
        let soon = submit_page(
            "Configuration Update Successful",
            "New configuration will take effect shortly.",
        );
        assert_eq!(submitted(&soon), Ok(false));
        let reboot = submit_page(
            "Configuration Update Successful                   ",
            "Configuration has been modified. Please reboot system to let new settings take \
             effect.",
        );
        assert_eq!(submitted(&reboot), Ok(true));
        let failed = submit_page(
            "Submit Failed",
            "OBi device is currently busy, Your request is denied.",
        );
        assert_eq!(
            submitted(&failed),
            Err("Submit Failed: OBi device is currently busy, Your request is denied.".into())
        );
        assert_eq!(
            submitted(PASSWORD_FORM),
            Err("the phone did not take the settings".into())
        );
    }

    #[test]
    fn writes_the_pages_it_pushes() {
        let url = "http://192.0.2.1:8080/7f3a/p.sh";
        assert_eq!(
            fetching(url),
            format!(
                "<qZ.jIPPhoneImageMenu timeout=\"{PAGE_TIMEOUT}\"><Image>{url}</Image>\
                 </qZ.jIPPhoneImageMenu>"
            )
        );
        let action = format!("install:{RUN_SCRIPT}={url}");
        assert_eq!(
            running(&action),
            format!("<qZ.jIPPhoneExecute><ExecuteItem URI=\"{action}\"/></qZ.jIPPhoneExecute>")
        );
        assert_eq!(
            script(
                "/usr/bin/tftp -g -r /7f3a/started -l /dev/null 192.0.2.1 8080",
                "echo hello\n"
            ),
            "#!/bin/sh\n# Written by the Open Desk Phone installer.\nrm -f \
             /scratch/phone/usr/p.sh\n/usr/bin/tftp -g -r /7f3a/started -l /dev/null 192.0.2.1 \
             8080\necho hello\n"
        );
        let taken = "<ObihaiIPPhoneExecuteResponse>\r\n<ExecuteItem result=\"200 OK\"/>\r\n\
                     </ObihaiIPPhoneExecuteResponse>\r\n";
        assert_eq!(results(taken), ["200 OK"]);
        assert_eq!(
            results("<ExecuteItem id=\"1\" result=\"404 Not Found\"/>"),
            ["404 Not Found"]
        );
        assert_eq!(results("Successful\n"), Vec::<&str>::new());
    }

    /// A stand-in, the installer's network, and an Edge B family that waits
    /// two seconds for what it waits for and keeps backups in `scratch`.
    struct Bench {
        phone: Arc<mock_phone::Phone>,
        net: Net,
        edge_b: EdgeBStock,
        scratch: PathBuf,
    }

    impl Drop for Bench {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.scratch);
        }
    }

    type Stages = Arc<Mutex<Vec<Step>>>;

    async fn check(bench: &Bench, device: &Device, login: &Login) -> CredentialCheck {
        bench
            .edge_b
            .check_credentials(&bench.net, device, login)
            .await
    }

    const PAYLOAD: &str = "touch /tmp/ran";

    /// Waits until the installer reports a stage that starts with `start`.
    async fn reported(stages: &Stages, start: &str) {
        let by = Instant::now() + Duration::from_secs(10);
        while !stages
            .lock()
            .unwrap()
            .iter()
            .any(|step| step.stage.starts_with(start))
        {
            assert!(
                Instant::now() < by,
                "the installer never reported {start:?}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// The user at the phone, who presses each line key when the installer
    /// asks for it.
    async fn presses(stages: Stages, _: CancellationToken, phone: Arc<mock_phone::Phone>) {
        for key in [1, 2] {
            reported(&stages, &format!("Press line key {key}")).await;
            phone.press(key).await.unwrap();
        }
    }

    /// Nobody at the phone.
    async fn nobody(_: Stages, _: CancellationToken, _: Arc<mock_phone::Phone>) {}

    /// What came of a run that failed, the causes included.
    fn failure(run: anyhow::Result<()>) -> String {
        format!("{:#}", run.unwrap_err())
    }

    fn requests(phone: &mock_phone::Phone) -> Vec<String> {
        phone.requests()
    }

    /// Whether every left line key entry has its default again.
    fn keys_at_their_defaults(phone: &mock_phone::Phone) -> bool {
        parameter::KEY
            .iter()
            .enumerate()
            .all(|(entry, [function, number])| {
                phone.parameter(function)
                    == ["Call Appearance", "Speed Dial"][usize::from(entry > 1)]
                    && phone.parameter(number).is_empty()
            })
    }

    /// Where in `stages` the stage that starts with `start` came.
    fn at(stages: &[Step], start: &str) -> usize {
        stages
            .iter()
            .position(|step| step.stage.starts_with(start))
            .unwrap_or_else(|| panic!("no stage {start:?}"))
    }

    /// The stages the installer reported.
    fn names(stages: &[Step]) -> Vec<&str> {
        stages.iter().map(|step| step.stage.as_str()).collect()
    }

    /// What the installer does before it can push a page or set a line key.
    const OPENED: [&str; 3] = ["GET /DI_S_.xml", "POST /webpwdconfig.htm", "GET /DI_S_.xml"];

    /// What the installer does to turn on pushed pages.
    const TURNED_ON: [&str; 3] = [
        "GET /VS_1_X_FXS_1_.xml",
        "POST /result.html",
        "GET /VS_1_X_FXS_1_.xml",
    ];

    /// What the installer does to put back the settings and the default
    /// admin password of a phone that takes them at once.
    const RESTORED: [&str; 4] = [
        "POST /result.html",
        "POST /obihai-xml",
        "POST /result.html",
        "GET /DI_S_.xml",
    ];

    impl Bench {
        async fn new() -> anyhow::Result<Bench> {
            let name = Alphanumeric.sample_string(&mut rand::rng(), 12);
            let scratch = std::env::temp_dir().join(format!("odp-installer-test-{name}"));
            std::fs::create_dir_all(&scratch)?;
            Ok(Bench {
                phone: Arc::new(mock_phone::Phone::start().await?),
                net: Net::new(Duration::from_millis(500))?,
                edge_b: EdgeBStock {
                    start_timeout: Duration::from_secs(2),
                    press_timeout: Duration::from_secs(2),
                    settle: Duration::from_millis(100),
                    app_start: Duration::from_millis(100),
                    backups: scratch.join("backups"),
                },
                scratch,
            })
        }

        fn target(&self, port: u16) -> Target {
            Target {
                host: "127.0.0.1".parse().unwrap(),
                port: Some(port),
                scheme: None,
            }
        }

        /// Runs the script while `user` plays the one at the phone, who
        /// sees each stage the installer reports; answers what came of the
        /// run and those stages.
        async fn run<F, Fut>(
            &self,
            login: &Login,
            payload: &str,
            user: F,
        ) -> (anyhow::Result<()>, Vec<Step>)
        where
            F: FnOnce(Stages, CancellationToken, Arc<mock_phone::Phone>) -> Fut,
            Fut: Future<Output = ()>,
        {
            let stages = Stages::default();
            let progress = {
                let stages = Arc::clone(&stages);
                Progress::new(move |step| stages.lock().unwrap().push(step))
            };
            let cancel = CancellationToken::new();
            let device = self.phone.device();
            let after = std::future::ready(After::RunsOn);
            let (run, ()) = tokio::join!(
                self.edge_b.run_script(
                    &self.net,
                    &device,
                    login,
                    payload,
                    &self.scratch,
                    after,
                    progress,
                    cancel.clone(),
                ),
                user(Arc::clone(&stages), cancel.clone(), Arc::clone(&self.phone)),
            );
            let stages = stages.lock().unwrap().clone();
            (run, stages)
        }

        /// Runs the script with nobody at the phone.
        async fn run_alone(&self, login: &Login, payload: &str) -> anyhow::Result<()> {
            self.run(login, payload, nobody).await.0
        }
    }

    #[tokio::test]
    async fn finds_a_phone_and_its_default_password() {
        let bench = Bench::new().await.unwrap();
        let port = bench
            .phone
            .endpoint()
            .rsplit_once(':')
            .unwrap()
            .1
            .parse()
            .unwrap();
        let device = bench
            .edge_b
            .detect(&bench.net, &bench.target(port), &[port])
            .await
            .unwrap();
        assert_eq!(device.family, ID);
        assert_eq!(device.endpoint, bench.phone.endpoint());
        assert_eq!(device.model, "B10");
        assert_eq!(device.firmware, Firmware::Stock);
        assert!(device.version.is_none() && device.mac.is_none());

        // Out of the box, the phone answers to the default password, and
        // shows its status page to nobody.
        let CredentialCheck::Works(found) = check(&bench, &device, &Login::Default).await else {
            panic!("the phone refused its default password")
        };
        assert_eq!(found.version, None);
        assert!(matches!(
            check(&bench, &device, &Login::Password("wrong".into())).await,
            CredentialCheck::Refused
        ));

        // With a password of its own, the phone tells its version and
        // address to whoever logs in.
        bench.phone.set_admin_password(Some("s3cret"));
        let CredentialCheck::Works(found) =
            check(&bench, &device, &Login::Password("s3cret".into())).await
        else {
            panic!("the phone refused its password")
        };
        assert_eq!(found.version.as_deref(), Some("1.2.3.4"));
        assert_eq!(found.mac.as_deref(), Some("020000112233"));
        assert!(matches!(
            check(&bench, &device, &Login::Default).await,
            CredentialCheck::Refused
        ));
    }

    #[tokio::test]
    async fn reads_the_status_of_a_phone_without_an_admin_password() {
        let bench = Bench::new().await.unwrap();
        bench.phone.set_admin_password(Some(""));
        let port = bench
            .phone
            .endpoint()
            .rsplit_once(':')
            .unwrap()
            .1
            .parse()
            .unwrap();
        let device = bench
            .edge_b
            .detect(&bench.net, &bench.target(port), &[port])
            .await
            .unwrap();
        assert_eq!(device.version.as_deref(), Some("1.2.3.4"));
        assert_eq!(device.mac.as_deref(), Some("020000112233"));
    }

    #[tokio::test]
    async fn leaves_other_servers_alone() {
        let bench = Bench::new().await.unwrap();
        let other = bench
            .net
            .files
            .offer(
                "127.0.0.1".parse().unwrap(),
                0,
                "/",
                Bytes::from_static(b"<html><head><title>Poly Edge B10</title></head></html>"),
            )
            .await
            .unwrap();
        let port = other.url.rsplit_once(':').unwrap().1;
        let port = port.strip_suffix('/').unwrap().parse().unwrap();
        assert!(
            bench
                .edge_b
                .detect(&bench.net, &bench.target(port), &[port])
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn reports_a_locked_phone() {
        let bench = Bench::new().await.unwrap();
        let device = bench.phone.device();
        for _ in 0..5 {
            bench
                .edge_b
                .check_credentials(&bench.net, &device, &Login::Password("wrong".into()))
                .await;
        }
        assert_eq!(
            match bench
                .edge_b
                .check_credentials(&bench.net, &device, &Login::Default)
                .await
            {
                CredentialCheck::Unknown(why) => why,
                check => panic!("{check:?}"),
            },
            "the phone locked the admin account after failed logins; try again in a few minutes"
        );
    }

    #[tokio::test]
    async fn waits_for_a_phone_that_is_not_ready() {
        let bench = Bench::new().await.unwrap();
        bench.phone.not_ready_for(Duration::from_secs(2));
        let (run, stages) = bench.run(&Login::Default, PAYLOAD, nobody).await;
        run.unwrap();
        assert_eq!(bench.phone.ran(), [PAYLOAD]);
        assert!(
            stages.iter().all(|step| step.hint.is_none()),
            "nobody need press anything"
        );
    }

    #[tokio::test]
    async fn runs_a_script_from_pushed_pages_and_puts_the_phone_back() {
        let bench = Bench::new().await.unwrap();
        let (run, stages) = bench.run(&Login::Default, PAYLOAD, nobody).await;
        run.unwrap();
        assert_eq!(bench.phone.ran(), [PAYLOAD]);
        // The phone is as it was: its default password, its line keys, no
        // script in /scratch/phone/usr, and it takes no pushed page.
        assert_eq!(bench.phone.admin_password(), None);
        assert_eq!(bench.phone.xml(), (None, None));
        assert!(keys_at_their_defaults(&bench.phone));
        assert!(bench.phone.files().is_empty());
        let mut expected = OPENED.to_vec();
        expected.extend(TURNED_ON);
        expected.extend(["POST /obihai-xml", "POST /obihai-xml"]);
        expected.extend(RESTORED);
        assert_eq!(requests(&bench.phone), expected);
        assert_eq!(
            names(&stages),
            [
                "Changing the admin password from the default",
                "Turning on pushed XML app pages",
                "Pushing the page that fetches the script",
                "Starting the script",
                "The phone runs the script",
                "Restoring the phone's settings",
            ]
        );
        assert!(
            stages.iter().all(|step| step.hint.is_none()),
            "nobody need press anything"
        );
        // The first page shows the script as its image, and the second
        // runs the one Action URL that copies the script and runs it.
        let pushed = bench.phone.pushed();
        assert_eq!(pushed.len(), 2);
        for (page, start, end) in [
            (
                &pushed[0],
                "<qZ.jIPPhoneImageMenu timeout=\"30\"><Image>http://127.0.0.1:",
                "/p.sh</Image></qZ.jIPPhoneImageMenu>",
            ),
            (
                &pushed[1],
                "<qZ.jIPPhoneExecute><ExecuteItem URI=\"install:/usr/p.sh;sh \
                 /scratch/phone/usr/p.sh;=http://127.0.0.1:",
                "/p.sh\"/></qZ.jIPPhoneExecute>",
            ),
        ] {
            assert!(page.starts_with(start) && page.ends_with(end), "{page}");
        }
    }

    #[tokio::test]
    async fn pushes_the_page_again_once_a_phone_that_restarts_altogether_is_back() {
        let bench = Bench::new().await.unwrap();
        bench.phone.reboot_for_settings();
        bench.phone.restart_at_next("/obihai-xml");
        bench.run_alone(&Login::Default, PAYLOAD).await.unwrap();
        assert_eq!(bench.phone.ran(), [PAYLOAD]);
        assert_eq!(bench.phone.xml_in_effect(), (None, None));
        assert_eq!(bench.phone.admin_password_in_effect(), None);
    }

    #[tokio::test]
    async fn pushes_pages_only_once_the_phone_s_application_has_started() {
        let mut bench = Bench::new().await.unwrap();
        bench.edge_b.app_start = Duration::from_secs(2);
        bench.phone.reboot_for_settings();
        bench
            .phone
            .restarts_on_early_pushes(Duration::from_millis(1500));
        let run = tokio::time::timeout(
            Duration::from_secs(30),
            bench.run_alone(&Login::Default, PAYLOAD),
        )
        .await
        .expect("the phone kept restarting on pushed pages");
        run.unwrap();
        assert_eq!(bench.phone.ran(), [PAYLOAD]);
        assert_eq!(bench.phone.xml_in_effect(), (None, None));
    }

    #[tokio::test]
    async fn puts_back_the_push_settings_and_leaves_a_password_of_the_phone_s_own() {
        let bench = Bench::new().await.unwrap();
        bench.phone.set_admin_password(Some("s3cret"));
        bench
            .phone
            .set_xml(Some("yes without authentication"), Some(""));
        let (run, stages) = bench
            .run(&Login::Password("s3cret".into()), PAYLOAD, nobody)
            .await;
        run.unwrap();
        assert_eq!(bench.phone.ran(), [PAYLOAD]);
        assert_eq!(
            bench.phone.xml(),
            (
                Some("yes without authentication".into()),
                Some(String::new())
            )
        );
        assert_eq!(bench.phone.admin_password().as_deref(), Some("s3cret"));
        assert!(!requests(&bench.phone).contains(&"POST /webpwdconfig.htm".to_owned()));
        assert!(
            !stages
                .iter()
                .any(|step| step.stage.starts_with("Changing the admin password"))
        );
    }

    #[tokio::test]
    async fn changes_nothing_with_a_refused_password() {
        let bench = Bench::new().await.unwrap();
        let run = bench
            .run_alone(&Login::Password("wrong".into()), PAYLOAD)
            .await;
        let error = run.unwrap_err();
        assert_eq!(
            format!("{error:#}"),
            "reading the phone's status page: the device refused the password"
        );
        // Said as the installer's other families say it, so that the
        // installer asks for another password.
        assert!(error.is::<PasswordRefused>(), "{error:#}");
        assert!(
            requests(&bench.phone).is_empty(),
            "the phone served nothing"
        );
    }

    #[tokio::test]
    async fn presses_line_keys_when_the_phone_has_no_page_to_push_to() {
        let bench = Bench::new().await.unwrap();
        bench.phone.no_push_route();
        let (run, stages) = bench.run(&Login::Default, PAYLOAD, presses).await;
        run.unwrap();
        assert_eq!(bench.phone.ran(), [PAYLOAD]);
        // The push settings go back, although the phone takes no page.
        assert_eq!(bench.phone.admin_password(), None);
        assert_eq!(bench.phone.xml(), (None, None));
        assert!(keys_at_their_defaults(&bench.phone));
        let mut setup = OPENED.to_vec();
        setup.extend(TURNED_ON);
        let posted = requests(&bench.phone);
        let (before, rest) = posted.split_at(setup.len());
        assert_eq!(before, setup);
        // The phone has no page to push to: the installer asks for a
        // couple of seconds, then sets the line keys.
        let (pushes, keys) = rest.split_at(rest.len() - 3 - RESTORED.len());
        assert!(
            (4..=5).contains(&pushes.len())
                && pushes.iter().all(|request| request == "POST /obihai-xml"),
            "{posted:?}"
        );
        let mut expected = vec![
            "GET /LeftLineKeys_.xml",
            "POST /result.html",
            "GET /LeftLineKeys_.xml",
        ];
        expected.extend(RESTORED);
        assert_eq!(keys, expected);
        assert_eq!(
            names(&stages),
            [
                "Changing the admin password from the default",
                "Turning on pushed XML app pages",
                "Pushing the page that fetches the script",
                "Setting the line keys",
                "Press line key 1 on the phone",
                "Press line key 2 on the phone",
                "The phone runs the script",
                "Restoring the phone's settings",
            ]
        );
        let hints: Vec<&str> = stages
            .iter()
            .filter_map(|step| step.hint.as_deref())
            .collect();
        assert_eq!(
            hints,
            [
                "On the B10 at 127.0.0.1, press line key 1, the upper button to the left of the \
                 screen: the phone fetches the installer's script.",
                "Press line key 2, under line key 1: the phone runs the script.",
            ]
        );
    }

    #[tokio::test]
    async fn reads_the_line_keys_again_once_a_phone_that_restarts_altogether_is_back() {
        let bench = Bench::new().await.unwrap();
        bench.phone.reboot_for_settings();
        bench.phone.no_push_route();
        bench.phone.restart_at_next("/LeftLineKeys_.xml");
        let (run, _) = bench.run(&Login::Default, PAYLOAD, presses).await;
        run.unwrap();
        assert_eq!(bench.phone.ran(), [PAYLOAD]);
        assert!(keys_at_their_defaults(&bench.phone));
        assert_eq!(bench.phone.xml_in_effect(), (None, None));
        assert_eq!(bench.phone.admin_password_in_effect(), None);
    }

    #[tokio::test]
    async fn presses_line_keys_when_the_phone_leaves_its_push_settings_alone() {
        let bench = Bench::new().await.unwrap();
        bench.phone.leave_xml_settings();
        let (run, _) = bench.run(&Login::Default, PAYLOAD, presses).await;
        run.unwrap();
        assert_eq!(bench.phone.ran(), [PAYLOAD]);
        // The phone says it takes the settings and takes none: the
        // installer pushes no page, and sets the line keys.
        assert_eq!(bench.phone.xml(), (None, None));
        assert!(bench.phone.pushed().is_empty());
        assert!(keys_at_their_defaults(&bench.phone));
    }

    #[tokio::test]
    async fn presses_line_keys_when_the_phone_drops_each_pushed_page() {
        let bench = Bench::new().await.unwrap();
        bench.phone.drop_pages();
        let (run, _) = bench.run(&Login::Default, PAYLOAD, presses).await;
        run.unwrap();
        assert_eq!(bench.phone.ran(), [PAYLOAD]);
        assert_eq!(bench.phone.xml(), (None, None));
        assert!(keys_at_their_defaults(&bench.phone));
    }

    #[tokio::test]
    async fn presses_line_keys_when_the_phone_keeps_its_own_password_for_pushed_pages() {
        let bench = Bench::new().await.unwrap();
        bench
            .phone
            .set_xml(Some("yes with authentication"), Some("the phone's own"));
        let (run, _) = bench.run(&Login::Default, PAYLOAD, presses).await;
        run.unwrap();
        assert_eq!(bench.phone.ran(), [PAYLOAD]);
        // A password the page hides is one the installer cannot put back,
        // so it leaves the push settings alone.
        assert_eq!(
            bench.phone.xml(),
            (
                Some("yes with authentication".into()),
                Some("the phone's own".into())
            )
        );
        let posted = requests(&bench.phone);
        assert_eq!(
            posted
                .iter()
                .filter(|request| *request == "GET /VS_1_X_FXS_1_.xml")
                .count(),
            1
        );
        assert!(!posted.contains(&"POST /obihai-xml".to_owned()));
    }

    #[tokio::test]
    async fn presses_line_keys_from_whichever_page_of_line_keys_the_phone_shows() {
        let bench = Bench::new().await.unwrap();
        bench.phone.no_push_route();
        bench.phone.show_page(2);
        bench
            .phone
            .set_parameter(parameter::KEY[4][0], "Line Monitor");
        bench.phone.set_parameter(parameter::KEY[5][1], "0");
        let (run, _) = bench.run(&Login::Default, PAYLOAD, presses).await;
        run.unwrap();
        assert_eq!(bench.phone.ran(), [PAYLOAD]);
        assert_eq!(bench.phone.parameter(parameter::KEY[4][0]), "Line Monitor");
        assert_eq!(bench.phone.parameter(parameter::KEY[5][1]), "0");
        assert_eq!(bench.phone.parameter(parameter::KEY[6][0]), "Speed Dial");
        assert!(bench.phone.parameter(parameter::KEY[6][1]).is_empty());
        assert!(
            parameter::KEY[..2]
                .iter()
                .all(|[function, number]| phone_is_default(&bench.phone, function, number))
        );
    }

    fn phone_is_default(phone: &mock_phone::Phone, function: &str, number: &str) -> bool {
        phone.parameter(function) == "Call Appearance" && phone.parameter(number).is_empty()
    }

    #[tokio::test]
    async fn says_so_when_the_phone_leaves_its_line_keys_as_they_were() {
        let bench = Bench::new().await.unwrap();
        bench.phone.no_push_route();
        bench.phone.leave_line_keys();
        let run = bench.run_alone(&Login::Default, PAYLOAD).await;
        assert_eq!(
            failure(run),
            "the phone did not put the Action URLs on its line keys"
        );
        assert_eq!(bench.phone.admin_password(), None);
        assert_eq!(bench.phone.xml(), (None, None));
        assert!(keys_at_their_defaults(&bench.phone));
    }

    #[tokio::test]
    async fn puts_the_phone_back_when_nobody_presses_the_keys() {
        let bench = Bench::new().await.unwrap();
        bench.phone.no_push_route();
        let run = bench.run_alone(&Login::Default, PAYLOAD).await;
        assert_eq!(
            run.unwrap_err().to_string(),
            "the phone did not fetch the script after a press of line key 1 within 2 seconds"
        );
        assert_eq!(bench.phone.admin_password(), None);
        assert_eq!(bench.phone.xml(), (None, None));
        assert!(keys_at_their_defaults(&bench.phone));
        assert!(bench.phone.ran().is_empty());
    }

    #[tokio::test]
    async fn puts_the_phone_back_when_canceled_while_the_script_runs() {
        let bench = Bench::new().await.unwrap();
        bench.phone.hold_script(Duration::from_millis(1500));
        let (run, _) = bench
            .run(&Login::Default, PAYLOAD, |stages, cancel, _| async move {
                reported(&stages, "The phone runs the script").await;
                cancel.cancel();
            })
            .await;
        assert_eq!(run.unwrap_err().to_string(), "canceled");
        assert_eq!(bench.phone.ran(), [PAYLOAD]);
        assert_eq!(bench.phone.admin_password(), None);
        assert_eq!(bench.phone.xml(), (None, None));
    }

    #[tokio::test]
    async fn waits_for_the_script_to_end_before_putting_the_phone_back() {
        let bench = Bench::new().await.unwrap();
        bench.phone.hold_script(Duration::from_millis(700));
        bench.run_alone(&Login::Default, PAYLOAD).await.unwrap();
        // The phone's web server answers nothing while the script runs.
        let requests = bench.phone.requests_at();
        let (first, at) = &requests[requests.len() - RESTORED.len()];
        assert_eq!(first, RESTORED[0]);
        let [done] = bench.phone.script_done()[..] else {
            panic!("the stand-in ran no script")
        };
        assert!(
            *at >= done,
            "the settings were put back at {at:?}, before the script ended at {done:?}"
        );
    }

    #[tokio::test]
    async fn restarts_the_phone_s_application_when_its_settings_need_it() {
        let bench = Bench::new().await.unwrap();
        bench.phone.reboot_for_settings();
        let (run, stages) = bench.run(&Login::Default, PAYLOAD, nobody).await;
        run.unwrap();
        assert_eq!(bench.phone.ran(), [PAYLOAD]);
        // Once to take the push settings, and once to take them back.
        let restarts: Vec<usize> = stages
            .iter()
            .enumerate()
            .filter(|(_, step)| step.stage == "Restarting the phone's application")
            .map(|(at, _)| at)
            .collect();
        let [first, second] = restarts[..] else {
            panic!("{:?}", names(&stages))
        };
        assert!(at(&stages, "Turning on pushed XML app pages") < first);
        assert!(first < at(&stages, "Pushing the page that fetches the script"));
        assert!(at(&stages, "Restoring the phone's settings") < second);
        assert_eq!(bench.phone.xml_in_effect(), (None, None));
        assert_eq!(bench.phone.admin_password_in_effect(), None);
    }

    #[tokio::test]
    async fn restarts_the_phone_s_application_to_take_back_its_push_settings() {
        let bench = Bench::new().await.unwrap();
        bench.phone.hold_script(Duration::from_millis(500));
        // The phone answers that the old settings take effect shortly, and
        // keeps taking pushed pages with the installer's password until
        // obiapp restarts.
        let (run, stages) = bench
            .run(&Login::Default, PAYLOAD, |stages, _, phone| async move {
                reported(&stages, "The phone runs the script").await;
                phone.xml_at_restart();
            })
            .await;
        run.unwrap();
        assert_eq!(
            names(&stages)[stages.len() - 2..],
            [
                "Restoring the phone's settings",
                "Restarting the phone's application"
            ]
        );
        assert_eq!(bench.phone.xml_in_effect(), (None, None));
        // The first empty page pushed after the settings POST meets the
        // phone's challenge, which the stand-in does not note.
        let posted = requests(&bench.phone);
        assert_eq!(
            posted[posted.len() - 5..],
            [
                "POST /result.html",
                "POST /rebootgetconfig.htm",
                "POST /obihai-xml",
                "POST /result.html",
                "GET /DI_S_.xml",
            ]
        );
    }

    #[tokio::test]
    async fn restarts_the_phone_s_application_to_take_back_its_default_password() {
        let bench = Bench::new().await.unwrap();
        bench.phone.admin_password_at_restart();
        bench.run_alone(&Login::Default, PAYLOAD).await.unwrap();
        assert_eq!(bench.phone.admin_password_in_effect(), None);
        let posted = requests(&bench.phone);
        assert_eq!(
            posted[posted.len() - 3..],
            [
                "POST /result.html",
                "POST /rebootgetconfig.htm",
                "GET /DI_S_.xml"
            ]
        );
    }

    #[tokio::test]
    async fn restores_the_default_password_of_a_phone_that_keeps_taking_pushed_pages() {
        let bench = Bench::new().await.unwrap();
        bench.phone.hold_script(Duration::from_millis(500));
        let (run, _) = bench
            .run(&Login::Default, PAYLOAD, |stages, _, phone| async move {
                reported(&stages, "The phone runs the script").await;
                phone.leave_xml_settings();
            })
            .await;
        assert_eq!(
            failure(run),
            "restoring the phone's settings: the phone still asks pushed XML app pages for the \
             installer's password"
        );
        assert_eq!(bench.phone.admin_password_in_effect(), None);
    }

    #[tokio::test]
    async fn finishes_the_restore_once_a_phone_that_restarts_altogether_is_back() {
        let bench = Bench::new().await.unwrap();
        bench.phone.hold_script(Duration::from_millis(500));
        let (run, _) = bench
            .run(&Login::Default, PAYLOAD, |stages, _, phone| async move {
                reported(&stages, "The phone runs the script").await;
                phone.xml_at_restart();
                reported(&stages, "Restarting the phone's application").await;
                phone.restart_at_next("/result.html");
            })
            .await;
        run.unwrap();
        assert_eq!(bench.phone.xml_in_effect(), (None, None));
        assert_eq!(bench.phone.admin_password_in_effect(), None);
        assert!(!bench.scratch.join(PASSWORD_FILE).exists());
    }

    #[tokio::test]
    async fn keeps_the_admin_password_it_sets_in_a_file_until_the_phone_takes_the_default() {
        let bench = Bench::new().await.unwrap();
        bench.phone.hold_script(Duration::from_millis(500));
        let kept = bench.scratch.join(PASSWORD_FILE);
        let (run, _) = bench
            .run(&Login::Default, PAYLOAD, |stages, _, phone| {
                let kept = kept.clone();
                async move {
                    reported(&stages, "The phone runs the script").await;
                    let password = phone.admin_password().unwrap();
                    assert_eq!(
                        std::fs::read_to_string(&kept).unwrap(),
                        format!("{password}\n")
                    );
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let mode = std::fs::metadata(&kept).unwrap().permissions().mode();
                        assert_eq!(mode & 0o777, 0o600);
                    }
                }
            })
            .await;
        run.unwrap();
        assert!(!kept.exists());
    }

    #[tokio::test]
    async fn leaves_the_file_with_the_admin_password_on_a_phone_that_keeps_it() {
        let bench = Bench::new().await.unwrap();
        bench.phone.admin_password_at_restart();
        bench.phone.be_in_a_call();
        let run = bench.run_alone(&Login::Default, PAYLOAD).await;
        let kept = bench.scratch.join(PASSWORD_FILE);
        assert_eq!(
            failure(run),
            format!(
                "restoring the default admin password: the phone is in a call, and restarts its \
                 application when the call ends; the installer's admin password is in {}",
                kept.display()
            )
        );
        let password = bench.phone.admin_password_in_effect().unwrap();
        assert_eq!(
            std::fs::read_to_string(&kept).unwrap(),
            format!("{password}\n")
        );
    }

    #[tokio::test]
    async fn leaves_a_phone_in_a_call_alone_when_its_settings_need_a_reboot() {
        let bench = Bench::new().await.unwrap();
        bench.phone.reboot_for_settings();
        bench.phone.be_in_a_call();
        let run = bench.run_alone(&Login::Default, PAYLOAD).await;
        // The phone takes its old settings back once the call ends.
        assert_eq!(
            failure(run),
            "the phone is in a call, and restarts its application when the call ends; restoring \
             the phone's settings: the phone is in a call, and restarts its application when the \
             call ends"
        );
        assert_eq!(bench.phone.admin_password(), None);
        assert_eq!(bench.phone.xml(), (None, None));
        assert!(bench.phone.ran().is_empty());
    }

    #[tokio::test]
    async fn logs_in_again_when_the_phone_s_challenge_is_no_longer_current() {
        let bench = Bench::new().await.unwrap();
        bench.phone.stale_nonce();
        bench.run_alone(&Login::Default, PAYLOAD).await.unwrap();
        assert_eq!(bench.phone.ran(), [PAYLOAD]);
    }

    #[tokio::test]
    async fn refuses_a_script_too_large_for_the_phone() {
        let bench = Bench::new().await.unwrap();
        let payload = "#".repeat(MAX_SCRIPT);
        let run = bench.run_alone(&Login::Default, &payload).await;
        let error = failure(run);
        assert!(
            error.starts_with("the script is 104")
                && error.ends_with("the phone downloads at most 1048576 bytes"),
            "{error}"
        );
        // The admin password is put back.
        let mut expected = OPENED.to_vec();
        expected.extend(["POST /result.html", "GET /DI_S_.xml"]);
        assert_eq!(requests(&bench.phone), expected);
        assert_eq!(bench.phone.admin_password(), None);
    }

    #[tokio::test]
    async fn asks_again_while_the_phone_takes_its_time_over_a_setting() {
        let bench = Bench::new().await.unwrap();
        bench.phone.xml_settings_take(Duration::from_millis(700));
        bench.run_alone(&Login::Default, PAYLOAD).await.unwrap();
        assert_eq!(bench.phone.ran(), [PAYLOAD]);
        assert!(
            requests(&bench.phone)
                .iter()
                .filter(|request| *request == "POST /obihai-xml")
                .count()
                >= 3,
            "the installer asks again until the phone has the page"
        );
    }

    #[tokio::test]
    async fn runs_the_script_once_when_its_report_goes_missing() {
        let bench = Bench::new().await.unwrap();
        bench.phone.block_report();
        let run = bench.run_alone(&Login::Default, PAYLOAD).await;
        let error = failure(run);
        assert!(
            error.starts_with(
                "the phone took the command, but the script did not report that it started within \
                 2 seconds"
            ) && error.contains("over TFTP, on UDP port "),
            "{error}"
        );
        assert_eq!(bench.phone.ran(), [PAYLOAD]);
        // The installer does not push the command again: that would run the
        // script a second time.
        assert_eq!(bench.phone.pushed().len(), 2);
        assert_eq!(bench.phone.xml(), (None, None));
    }

    #[tokio::test]
    async fn stops_when_the_answer_to_the_command_goes_missing() {
        let bench = Bench::new().await.unwrap();
        bench.phone.lose_command_answer();
        let run = bench.run_alone(&Login::Default, PAYLOAD).await;
        let error = failure(run);
        assert!(
            error.starts_with("the phone's answer to the page that runs the script went missing: "),
            "{error}"
        );
        // The script may be running, so the installer does not start it
        // again from the line keys.
        assert!(!requests(&bench.phone).contains(&"GET /LeftLineKeys_.xml".to_owned()));
        assert!(bench.phone.ran().is_empty());
        assert_eq!(bench.phone.xml(), (None, None));
    }

    /// An OTA package for the B10 of version 3.4.0.
    fn package(entry: &str, target: opendeskphone_ota::proto::image::Target, data: &[u8]) -> Bytes {
        let version = opendeskphone_ota::proto::Version {
            major: 3,
            minor: 4,
            ..Default::default()
        };
        let images = [opendeskphone_ota::Input {
            entry,
            target,
            data,
        }];
        let mut out = std::io::Cursor::new(Vec::new());
        opendeskphone_ota::write(&mut out, &["B10"], version, None, &images).unwrap();
        out.into_inner().into()
    }

    #[tokio::test]
    async fn installs_through_the_migration_and_the_recovery_system() {
        use odp_edge_b_migrate::protocol::{LOADER, RECOVERY, Status, Step, TOOL};
        use opendeskphone_ota::proto::{Loader, Partition};

        use crate::edge_b_migrate::tests::{Phone as Program, running};
        use crate::fake;
        use crate::release::{Local, Source};

        let bench = Bench::new().await.unwrap();
        bench.phone.set_admin_password(Some("s3cret"));
        let recovery = Partition {
            name: "recovery".into(),
            ..Default::default()
        };
        let firmware = package("recovery.uimage", recovery.into(), b"recovery");
        let image = crate::image::Image {
            file_name: "3_4_0_B10_firmware.zip".into(),
            model: Model::find("B10").unwrap(),
            version: Some(opendeskphone_state::FirmwareVersion::new(3, 4, 0)),
            data: firmware,
        };
        // A local build: the program and the loader package beside the
        // firmware file.
        let files = bench.scratch.join("files");
        std::fs::create_dir_all(&files).unwrap();
        std::fs::write(files.join("3_4_0_EDGE_B_migrate"), [9; 1500]).unwrap();
        let loader = package("loader.bin", Loader::default().into(), b"loader");
        std::fs::write(files.join("3_4_0_EDGE_B_loader.zip"), &loader).unwrap();
        let local = Local {
            image: image.clone(),
            path: files.join(&image.file_name),
        };
        let images = Images::new(
            Source::Files([("B10", local)].into()),
            reqwest::Client::new(),
            bench.scratch.join("cache"),
        );

        let (payloads, mut started) = tokio::sync::mpsc::unbounded_channel();
        bench.phone.start_in_background(move |payload| {
            let _ = payloads.send(payload);
        });
        let recovered = Arc::new(fake::OpenDeskPhone::new("B10", "3.4.0", true));
        let migration = async {
            let program = Program::new(&started.recv().await.unwrap());
            // The phone restarts into the loader, and takes its settings back
            // only if it comes back with its stock firmware.
            bench.phone.xml_at_restart();
            assert_eq!(program.tftp(TOOL).await.unwrap(), [9; 1500]);
            let check = running(Step::Check, "Checking the phone");
            assert_eq!(program.report(&check).await, 200);
            assert_eq!(&program.get(LOADER).await[..], b"loader");
            assert_eq!(&program.get(RECOVERY).await[..], b"recovery");
            let backup = running(Step::Backup, "Backing up");
            assert_eq!(program.report(&backup).await, 200);
            assert_eq!(program.backup("mtd0-u-boot.bin", b"block 0").await.0, 200);
            assert_eq!(program.report(&Status::Armed.to_string()).await, 200);
            bench.phone.restart_into(recovered.clone());
        };
        let device = bench.phone.device();
        let login = Login::Password("s3cret".into());
        let install = bench.edge_b.install(Install {
            net: &bench.net,
            device: &device,
            login: &login,
            image: &image,
            images: &images,
            progress: Progress::new(|_| {}),
            cancel: CancellationToken::new(),
            force: false,
        });
        let (installed, ()) = tokio::join!(install, migration);
        assert_eq!(installed.unwrap(), "3.4.0");
        assert_eq!(recovered.uploads(), [image.data]);
        // The stock settings went back before the phone restarted.
        assert_eq!(bench.phone.xml(), (None, None));
        assert!(
            !requests(&bench.phone)
                .iter()
                .any(|r| r == "POST /rebootgetconfig.htm")
        );
        let migrations: Vec<_> = std::fs::read_dir(&bench.edge_b.backups)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        let [migration] = &migrations[..] else {
            panic!("{migrations:?}")
        };
        assert_eq!(
            std::fs::read(migration.join("mtd0-u-boot.bin")).unwrap(),
            b"block 0"
        );
    }
}
