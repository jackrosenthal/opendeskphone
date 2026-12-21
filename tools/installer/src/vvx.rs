//! Poly VVX phones on their stock firmware, UC Software.  The firmware's
//! web server logs in as `Polycom` with the admin password.  To
//! start the migration, the installer stores a command in the phone's
//! **CPE Username**, a setting stock uses for TR-069 only, and starts a
//! software upgrade from its own server: the phone restarts into its
//! updater, which runs the command instead of installing the upgrade
//! ([`crate::vvx_migrate`]).  The command starts `odp-vvx-migrate`, which
//! moves the phone to Open Desk Phone's recovery system, where the
//! [`OpenDeskPhone`] family installs the firmware package.  Unless the
//! phone leaves its stock firmware, the installer puts the settings back.

use std::fmt;
use std::future::Future;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow, bail};
use async_trait::async_trait;
use base64::prelude::{BASE64_STANDARD, Engine as _};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use reqwest::StatusCode;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, COOKIE, SET_COOKIE};
use scraper::{Html, Selector};
use tokio::net::UdpSocket;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use crate::family::{
    CredentialCheck, Device, Family, Firmware, Install, Login, Net, Progress, Target, origin,
    origins,
};
use crate::image::carried;
use crate::migrate::{Inputs, backup_dir};
use crate::neighbors;
use crate::odp::{self, OpenDeskPhone};
use crate::vvx_install::{Stock, VVX_101, VVX_150, VVX_250, VVX_300, VVX_301, VVX_500};
use crate::vvx_migrate::Session;

pub struct VvxStock {
    /// How long the phone may take from its software upgrade to the
    /// migration program's first report.
    start_timeout: Duration,
    /// How long the phone's software may take to come back before the
    /// installer asks for the phone's power to be cycled.
    settle: Duration,
    /// How long the installer waits for a phone that went away to answer
    /// with its web interface again, and to take its settings back.
    back_timeout: Duration,
    /// Where the backups of each migration go.
    backups: PathBuf,
    /// The UDP port of the recovery system's beacon.
    beacon_port: u16,
}

impl Default for VvxStock {
    fn default() -> Self {
        VvxStock {
            start_timeout: Duration::from_secs(5 * 60),
            settle: SETTLE,
            back_timeout: Duration::from_secs(5 * 60),
            backups: crate::migrate::backups(),
            beacon_port: 50005,
        }
    }
}

const ID: &str = "vvx-stock";
/// The Admin account of the web interface, and its factory password.
const USER: &str = "Polycom";
const DEFAULT_PASSWORD: &str = "456";

const LOGIN_PAGE: &str = "/login.htm";
const INDEX_PAGE: &str = "/index.htm";
const HOME_PAGE: &str = "/home.htm";
const PROVISIONING_PAGE: &str = "/provConf.htm";
/// Where newer firmware takes the login, and where it ends a session.
const LOGIN: &str = "/form-submit/auth.htm";
const LOGOUT: &str = "/form-submit/Logout";
/// Where older firmware takes the login, with every page.
const OLD_LOGIN: &str = "/auth.htm";
/// Where the settings forms go.
const SETTINGS: &str = "/form-submit";
const UPGRADE: &str = "/form-submit/Utilities/softwareUpgrade";

/// The CPE Username, `devCfg.tr069.cpeUsername`, by its number among the
/// settings.
const CPE_USERNAME: &str = "558";

/// The VVX models: by the name the phone's home page gives and by the
/// first two fields of its part number, with the name the installer gives
/// the model and the stock software image the phone shares.
const MODELS: [(&str, &str, &str, &Stock); 16] = [
    ("VVX 101", "3111-40250", "VVX101", &VVX_101),
    ("VVX 150", "3111-48810", "VVX150", &VVX_150),
    ("VVX 201", "3111-40450", "VVX201", &VVX_150),
    ("VVX 250", "3111-48820", "VVX250", &VVX_250),
    ("VVX 300", "3111-46135", "VVX300", &VVX_300),
    ("VVX 301", "3111-48300", "VVX301", &VVX_301),
    ("VVX 310", "3111-46161", "VVX310", &VVX_300),
    ("VVX 311", "3111-48350", "VVX311", &VVX_301),
    ("VVX 350", "3111-48830", "VVX350", &VVX_250),
    ("VVX 400", "3111-46157", "VVX400", &VVX_300),
    ("VVX 401", "3111-48400", "VVX401", &VVX_301),
    ("VVX 410", "3111-46162", "VVX410", &VVX_300),
    ("VVX 411", "3111-48450", "VVX411", &VVX_301),
    ("VVX 450", "3111-48840", "VVX450", &VVX_250),
    ("VVX 500", "3111-44500", "VVX500", &VVX_500),
    ("VVX 600", "3111-44600", "VVX600", &VVX_500),
];
/// The UC Software the installer starts the migration from.
const NEEDED: &str = "5.9.8";

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// How long the phone's software may take to come back before the
/// installer asks for the phone's power to be unplugged: the updater,
/// which runs the installer's command, does not start the phone's
/// application again.
const SETTLE: Duration = Duration::from_secs(30);
const POWER_CYCLE: &str = "Unplug the phone's power and plug the power back in";
const LEFT: &str = "its CPE Username and upgrade server still hold the installer's settings, \
                    which the next installation replaces";
const POLL: Duration = Duration::from_millis(500);
/// How long the installer listens for the recovery system's beacon.  The
/// recovery system sends one every five seconds.
const BEACON_WAIT: Duration = Duration::from_secs(15);

/// Every byte but the ones a form's value needs no escape for.
const FORM: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'!')
    .remove(b'~')
    .remove(b'*')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')');

fn selector(s: &str) -> Selector {
    Selector::parse(s).expect("a valid selector")
}

static TITLE: LazyLock<Selector> = LazyLock::new(|| selector("title"));
static SHOWN: LazyLock<Selector> = LazyLock::new(|| selector("span[phone-specific]"));
static CSRF: LazyLock<Selector> = LazyLock::new(|| selector(r#"meta[name="csrf-token"]"#));
static CPE: LazyLock<Selector> =
    LazyLock::new(|| selector(&format!("input[name=\"{CPE_USERNAME}\"]")));

fn password(login: &Login) -> &str {
    match login {
        Login::Default => DEFAULT_PASSWORD,
        Login::Password(password) => password,
    }
}

fn form(value: &str) -> String {
    utf8_percent_encode(value, FORM).to_string()
}

/// The title of the stock web interface's login page, when `page` is one.
fn utility(page: &str) -> Option<String> {
    let page = Html::parse_document(page);
    let title = page.select(&TITLE).next()?.text().collect::<String>();
    // Other Poly phones serve pages of the same design, so the title
    // alone does not say which.
    let poly = [
        "Poly Web Configuration Utility",
        "Polycom Web Configuration Utility",
    ]
    .iter()
    .any(|text| page.root_element().text().any(|t| t.contains(text)));
    (poly && title.trim_end().ends_with("Configuration Utility")).then_some(title)
}

/// What the phone's home page says of it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Facts {
    /// As the phone names it, e.g., `VVX 400`.
    model: String,
    part_number: String,
    mac: String,
    /// The UC Software's version, e.g., `5.9.8.5760`.
    version: String,
}

fn facts(page: &str) -> Option<Facts> {
    let page = Html::parse_document(page);
    let shown = |name: &str| {
        page.select(&SHOWN)
            .find(|s| s.value().attr("phone-specific") == Some(name))
            .map(|s| s.text().collect::<String>().trim().to_owned())
    };
    Some(Facts {
        model: shown("PhoneModel")?,
        part_number: shown("PhonePartNumber").unwrap_or_default(),
        mac: shown("PhoneMacAddress").unwrap_or_default(),
        version: shown("ApplicationVersion")?,
    })
}

/// The VVX that `facts` names, when it is one the installer installs on:
/// the installer's name of its model, and the stock software image it
/// shares.  The part number comes first: it names the stock image too.
fn model_named(facts: &Facts) -> Option<(&'static str, &'static Stock)> {
    let by_part = MODELS
        .iter()
        .find(|(_, part, _, _)| facts.part_number.starts_with(part));
    let model = facts.model.replace(' ', "");
    by_part
        .or_else(|| {
            MODELS
                .iter()
                .find(|(shown, _, _, _)| shown.replace(' ', "").eq_ignore_ascii_case(&model))
        })
        .map(|&(_, _, name, stock)| (name, stock))
}

/// Whether the phone runs the UC Software the installer starts the
/// migration from.
fn on_needed(facts: &Facts) -> bool {
    let mut version = facts.version.split('.');
    NEEDED
        .split('.')
        .all(|needed| version.next() == Some(needed))
}

/// The MAC address as the phone shows it, with colons; `None` when the
/// phone shows another form.
fn shown_mac(shown: &str) -> Option<String> {
    let digits: String = shown
        .to_ascii_lowercase()
        .chars()
        .filter(char::is_ascii_hexdigit)
        .collect();
    (digits.len() == 12).then(|| {
        digits
            .as_bytes()
            .chunks(2)
            .map(|pair| std::str::from_utf8(pair).unwrap())
            .collect::<Vec<_>>()
            .join(":")
    })
}

/// The device as its home page shows it, with why the installer cannot
/// install on it, if so.
fn known(device: &Device, facts: &Facts) -> Device {
    let named = facts.model.trim();
    let named = || {
        if named.is_empty() {
            "Poly phone that does not say its model"
        } else {
            named
        }
    };
    let (model, blocked) = match model_named(facts) {
        None if named().is_empty() => (
            named().to_owned(),
            Some(
                "The installer installs on the VVX phones only, and this phone does not say \
                 its model."
                    .into(),
            ),
        ),
        None => {
            let article = match named().chars().next() {
                Some(c) if "aeiou".contains(c.to_ascii_lowercase()) => "an",
                _ => "a",
            };
            (
                named().to_owned(),
                Some(format!(
                    "The installer installs on the VVX phones only, and this phone is {article} {}.",
                    named()
                )),
            )
        }
        Some((model, _)) if !on_needed(facts) => (
            model.into(),
            Some(format!(
                "The phone runs UC Software {}, and the installer starts the migration from \
                 {NEEDED} only.\nPut UC Software {NEEDED} on the phone first, then run the \
                 installer again.",
                facts.version
            )),
        ),
        Some((model, _)) => (model.into(), None),
    };
    Device {
        model,
        version: Some(facts.version.clone()),
        mac: shown_mac(&facts.mac),
        blocked,
        ..device.clone()
    }
}

/// The stock software image of the VVX that `facts` names, when the
/// installer installs on it.
fn stock_of(facts: &Facts) -> Option<&'static Stock> {
    model_named(facts).map(|(_, stock)| stock)
}

/// What the installer asked of the phone's web interface, and what came of
/// it.
#[derive(Debug)]
enum Error {
    /// The phone refuses every login: the account is locked, for as many
    /// seconds as `Some` says, if it says.
    Locked(Option<u64>),
    /// The phone refused the password.
    Password,
    /// The phone answered otherwise: its status, and the body.
    Phone(StatusCode, String),
    /// The answer does not say what the installer reads from it.
    Page(&'static str),
    Transport(reqwest::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Locked(Some(secs)) => write!(
                f,
                "the phone's web interface has the admin account locked for {secs} more seconds"
            ),
            Error::Locked(None) => {
                write!(f, "the phone's web interface has the admin account locked")
            }
            Error::Password => f.write_str("the phone refused the password"),
            Error::Phone(status, body) => write!(f, "the phone answered {status}: {body}"),
            Error::Page(what) => write!(f, "the phone's answer says no {what}"),
            Error::Transport(e) => write!(f, "the phone's web interface: {e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<reqwest::Error> for Error {
    fn from(e: reqwest::Error) -> Self {
        Error::Transport(e)
    }
}

/// A session with the phone's web interface.
struct Phone<'a> {
    http: &'a reqwest::Client,
    base: &'a str,
    /// What proves the login: the session's cookie, or for older firmware,
    /// the login itself in a cookie.
    cookie: String,
    /// The token newer firmware wants in a header.
    token: Option<String>,
}

impl Phone<'_> {
    /// Logs in as Admin with `password`.
    async fn login<'a>(
        http: &'a reqwest::Client,
        base: &'a str,
        password: &str,
    ) -> Result<Phone<'a>, Error> {
        let basic = format!(
            "Basic {}",
            BASE64_STANDARD.encode(format!("{USER}:{password}"))
        );
        let answer = http
            .post(format!("{base}{LOGIN}"))
            .header(AUTHORIZATION, basic.as_str())
            .timeout(REQUEST_TIMEOUT)
            .send()
            .await?;
        let status = answer.status();
        let cookie = answer
            .headers()
            .get(SET_COOKIE)
            .and_then(|c| c.to_str().ok())
            .and_then(|c| c.split(';').next())
            .map(str::to_owned);
        let body = answer.text().await?;
        // The answer is `lockparameters|STATE`, and `|SECONDS` for a lock.
        let state = body
            .strip_prefix("lockparameters|")
            .and_then(|rest| rest.split('|').next());
        let session = match (status, state) {
            (StatusCode::OK, Some("SUCCESS")) => cookie.ok_or(Error::Page("session cookie"))?,
            (StatusCode::OK, Some("LOCKEDFOR")) => {
                return Err(Error::Locked(
                    body.split('|').nth(2).and_then(|s| s.parse().ok()),
                ));
            }
            (StatusCode::OK, Some("LOCKED")) => return Err(Error::Locked(None)),
            (StatusCode::OK, Some("INVALID_LOGIN" | "ONE_ATTEMPT_LEFT")) => {
                return Err(Error::Password);
            }
            // The web interface refuses the login, e.g., while its settings
            // lock it.
            (StatusCode::PRECONDITION_FAILED, _) => return Err(Error::Phone(status, body)),
            // Older firmware knows neither the page nor the answer's shape.
            _ => return Self::login_old(http, base, &basic).await,
        };
        let mut phone = Phone {
            http,
            base,
            cookie: session,
            token: None,
        };
        let page = phone.get(INDEX_PAGE).await?;
        phone.token = Some(
            Html::parse_document(&page)
                .select(&CSRF)
                .next()
                .and_then(|m| m.value().attr("content").map(str::to_owned))
                .filter(|t| !t.is_empty())
                .ok_or(Error::Page("CSRF token"))?,
        );
        Ok(phone)
    }

    /// Logs in as older firmware takes it: the login goes with every page.
    async fn login_old<'a>(
        http: &'a reqwest::Client,
        base: &'a str,
        basic: &str,
    ) -> Result<Phone<'a>, Error> {
        let answer = http
            .get(format!("{base}{OLD_LOGIN}"))
            .header(AUTHORIZATION, basic)
            .timeout(REQUEST_TIMEOUT)
            .send()
            .await?;
        match answer.status() {
            StatusCode::OK => {}
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => return Err(Error::Password),
            status => return Err(Error::Phone(status, answer.text().await?)),
        }
        Ok(Phone {
            http,
            base,
            cookie: format!("Authorization={basic}"),
            token: None,
        })
    }

    /// A request with the session; newer firmware wants the token in a
    /// header with every request but the login.
    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        let mut request = self
            .http
            .request(method, format!("{}{path}", self.base))
            .header(COOKIE, self.cookie.as_str())
            .timeout(REQUEST_TIMEOUT);
        if let Some(token) = &self.token {
            request = request.header("anti-csrf-token", token.as_str());
        }
        request
    }

    async fn get(&self, path: &str) -> Result<String, Error> {
        Self::ok(self.request(reqwest::Method::GET, path).send().await?).await
    }

    async fn post(&self, path: &str, body: String) -> Result<(), Error> {
        let request = self
            .request(reqwest::Method::POST, path)
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(body);
        Self::ok(request.send().await?).await.map(drop)
    }

    async fn ok(answer: reqwest::Response) -> Result<String, Error> {
        let status = answer.status();
        let body = answer.text().await?;
        match status {
            StatusCode::OK => Ok(body),
            _ => Err(Error::Phone(status, body)),
        }
    }

    /// The settings the migration changes, as they are: the CPE Username,
    /// and the custom software upgrade server.
    async fn settings(&self) -> Result<(String, String), Error> {
        let page = self.get(PROVISIONING_PAGE).await?;
        let cpe = Html::parse_document(&page)
            .select(&CPE)
            .next()
            .and_then(|i| i.value().attr("value").map(str::to_owned))
            .unwrap_or_default();
        let servers = self
            .get(&format!("{UPGRADE}/getProvisioningServer"))
            .await?;
        let custom = servers
            .split(';')
            .find_map(|field| field.strip_prefix("CUSTOM_SERVER="))
            .ok_or(Error::Page("custom upgrade server"))?
            .to_owned();
        Ok((cpe, custom))
    }

    async fn set_cpe_username(&self, value: &str) -> Result<(), Error> {
        self.post(SETTINGS, format!("{CPE_USERNAME}={}", form(value)))
            .await
    }

    async fn set_custom_server(&self, url: &str) -> Result<(), Error> {
        self.post(
            &format!("{UPGRADE}/updateCustomServer"),
            format!("CUSTOM_SERVER={}", form(url)),
        )
        .await
    }

    /// Starts a software upgrade from `url`; the phone restarts.
    async fn upgrade(&self, url: &str) -> Result<(), Error> {
        self.post(
            &format!("{UPGRADE}/upgrade"),
            format!("URLPath={}&serverType=customserver", form(url)),
        )
        .await
    }

    async fn clear_upgrade(&self) -> Result<(), Error> {
        self.post(&format!("{UPGRADE}/clearUpgradeServer"), String::new())
            .await
    }

    /// The settings the migration changes, back to `old`, with no upgrade
    /// in wait.
    async fn put_back(&self, old: &(String, String)) -> Result<(), Error> {
        self.set_cpe_username(&old.0).await?;
        self.set_custom_server(&old.1).await?;
        self.clear_upgrade().await
    }

    async fn logout(&self) {
        let _ = self.post(LOGOUT, String::new()).await;
    }
}

#[async_trait]
impl Family for VvxStock {
    fn id(&self) -> &'static str {
        ID
    }

    fn ports(&self) -> &'static [u16] {
        &[80, 443]
    }

    async fn detect(&self, net: &Net, target: &Target, open: &[u16]) -> Option<Device> {
        for base in origins(target, open) {
            let Ok(answer) = net.probe.get(format!("{base}{LOGIN_PAGE}")).send().await else {
                continue;
            };
            let Ok(page) = answer.text().await else {
                continue;
            };
            if utility(&page).is_none() {
                continue;
            }
            return Some(Device {
                family: ID,
                address: target.host,
                endpoint: base,
                // Only a login shows the model.
                model: String::new(),
                firmware: Firmware::Stock,
                version: None,
                mac: neighbors::mac_of(target.host).map(|mac| mac.to_string()),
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
        match self.home(net, device, password(login)).await {
            Ok(facts) => CredentialCheck::Works(known(device, &facts)),
            Err(Error::Password) => CredentialCheck::Refused,
            Err(e) => CredentialCheck::Unknown(e.to_string()),
        }
    }

    async fn identify(&self, net: &Net, device: &Device, login: &Login) -> anyhow::Result<Device> {
        let facts = self.home(net, device, password(login)).await?;
        Ok(known(device, &facts))
    }

    fn unknown_model(&self) -> &'static str {
        "Poly"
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
        let model = image.model.name;
        let phone = Phone::login(&net.http, &device.endpoint, password(login)).await?;
        let page = phone.get(HOME_PAGE).await?;
        let shown = facts(&page).ok_or(Error::Page("home page"))?;
        let device_known = known(device, &shown);
        if let Some(why) = device_known.blocked {
            phone.logout().await;
            bail!("{why}");
        }
        // The image goes by the phone's stock software, not by the package.
        let stock = *stock_of(&shown).expect("a phone that is not blocked names a VVX");
        if !force && device_known.model != model {
            phone.logout().await;
            bail!(
                "the image is for the {model}, and the phone is a {}",
                shown.model
            );
        }
        let old = phone.settings().await?;

        let carried = carried(&image.data).with_context(|| image.file_name.clone())?;
        let missing = |what| format!("{} carries no {what}", image.file_name);
        let inputs = Inputs {
            program: carried
                .program
                .with_context(|| missing("migration program"))?,
            loader: carried.loader.with_context(|| missing("loader"))?,
            recovery: carried
                .recovery
                .with_context(|| missing("recovery image"))?,
        };
        let backups = backup_dir(&self.backups, device);
        let mut session = Session::start(
            device.address,
            stock,
            model,
            force,
            inputs,
            Some(backups.clone()),
            self.start_timeout,
        )
        .await?;
        let settled = session.settled();
        let (asked, upgraded) = oneshot::channel();
        let visit = Visit {
            phone,
            command: session.command().to_owned(),
            url: session.url().to_owned(),
            old,
            password: password(login).to_owned(),
            asked,
            progress: progress.clone(),
            cancel: &cancel,
        };
        let visit = visit.run(self, settled);
        let run = session.run(visit, upgraded, &progress, &cancel).await;
        if run.is_err() {
            // Fails, keeping the directory, once a backup is in it.
            let _ = tokio::fs::remove_dir(&backups).await;
        }
        run?;

        progress.report("Restarting into the recovery system", None);
        // The recovery system may get another address than the phone had:
        // its beacon says which.
        let beacons = UdpSocket::bind(("0.0.0.0", self.beacon_port))
            .await
            .inspect_err(|e| log::warn!("listening for the recovery system's beacon: {e}"))
            .ok();
        let recovered_at = match &beacons {
            Some(socket) => beacon(socket, device, model).await,
            None => None,
        };
        let mut again = device.clone();
        if let Some(address) = recovered_at
            && address != device.address
        {
            log::info!("{}: the recovery system is at {address}", device.address);
            let mut target = device.target()?;
            target.host = address;
            again.address = address;
            again.endpoint = origin(&target, target.scheme.unwrap(), target.port);
        }
        let recovered = odp::recovered(net, &again, &cancel).await?;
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
                progress,
                cancel,
                force,
            })
            .await
    }
}

impl VvxStock {
    /// What the phone's home page says of it; the session ends.
    async fn home(&self, net: &Net, device: &Device, password: &str) -> Result<Facts, Error> {
        let phone = Phone::login(&net.http, &device.endpoint, password).await?;
        let page = phone.get(HOME_PAGE).await;
        phone.logout().await;
        facts(&page?).ok_or(Error::Page("home page"))
    }

    /// Puts the settings back once the phone's web interface answers, as
    /// after a power cycle.  Once canceled, the installer waits only for
    /// the phone's software to come back, not for a power cycle.
    async fn put_back(
        &self,
        phone: &Phone<'_>,
        old: &(String, String),
        password: &str,
        progress: &Progress,
        cancel: &CancellationToken,
    ) -> anyhow::Result<()> {
        let start = Instant::now();
        let mut asked = false;
        loop {
            let back = async {
                let phone = Phone::login(phone.http, phone.base, password).await?;
                phone.put_back(old).await?;
                phone.logout().await;
                anyhow::Ok(())
            }
            .await;
            match back {
                Ok(()) => return Ok(()),
                Err(e) => log::debug!("the phone's settings are not back yet: {e:#}"),
            }
            let canceled = cancel.is_cancelled();
            let wait = match canceled {
                true => self.settle,
                false => self.back_timeout,
            };
            if start.elapsed() >= wait {
                let why = match canceled {
                    true => "canceled before the phone's settings were back".into(),
                    false => format!(
                        "the phone's web interface did not answer within {} minutes",
                        self.back_timeout.as_secs() / 60
                    ),
                };
                bail!("{why}; {LEFT}");
            }
            if !asked && start.elapsed() >= self.settle {
                progress.wait_for_user("Putting the phone's settings back", POWER_CYCLE);
                asked = true;
            }
            tokio::time::sleep(POLL).await;
        }
    }
}

/// The web interface's side of a migration.
struct Visit<'a> {
    phone: Phone<'a>,
    /// The command for the phone's updater.
    command: String,
    /// The upgrade server's URL.
    url: String,
    /// The settings as they were: the CPE Username, and the custom upgrade
    /// server.
    old: (String, String),
    password: String,
    /// Ends once the upgrade request is on its way.
    asked: oneshot::Sender<()>,
    progress: Progress,
    cancel: &'a CancellationToken,
}

impl Visit<'_> {
    /// Stores the command and starts the software upgrade; unless
    /// `settled` says the phone left its stock firmware, puts the settings
    /// back once the phone's web interface answers again.
    async fn run(self, vvx: &VvxStock, settled: impl Future<Output = bool>) -> anyhow::Result<()> {
        let Visit {
            phone,
            command,
            url,
            old,
            password,
            asked,
            progress,
            cancel,
        } = self;
        // Whether the upgrade request may have reached the phone.
        let sent = AtomicBool::new(false);
        let changed = async {
            phone.set_cpe_username(&command).await?;
            phone.set_custom_server(&url).await?;
            sent.store(true, Ordering::Relaxed);
            let _ = asked.send(());
            phone.upgrade(&url).await?;
            Ok(())
        }
        .await;
        let refused = match &changed {
            // The phone took no upgrade, and still runs.
            Err(e) if !sent.load(Ordering::Relaxed) => Some(e),
            Err(e @ Error::Phone(..)) => Some(e),
            _ => None,
        };
        if let Some(e) = refused {
            let _ = phone.put_back(&old).await;
            phone.logout().await;
            return Err(anyhow!("{e:#}; the phone's settings are back"));
        }
        if !settled.await {
            vvx.put_back(&phone, &old, &password, &progress, cancel)
                .await?;
        }
        changed.map_err(anyhow::Error::from)
    }
}

/// The recovery system's beacon from the phone within [`BEACON_WAIT`]:
/// the address it answers at.  The beacon comes from the phone's address,
/// or names the model and a hostname of the model and the last three bytes
/// of the phone's MAC address.
async fn beacon(socket: &UdpSocket, device: &Device, model: &str) -> Option<IpAddr> {
    let suffix = device.mac.as_deref().map(|mac| {
        let mut bytes: Vec<&str> = mac.rsplit(':').take(3).collect();
        bytes.reverse();
        bytes.concat()
    });
    let wanted = suffix.map(|suffix| format!("{}-{suffix}", model.to_lowercase()));
    tokio::time::timeout(BEACON_WAIT, async {
        let mut packet = [0; 512];
        loop {
            let (n, from) = socket.recv_from(&mut packet).await.ok()?;
            let line = String::from_utf8_lossy(&packet[..n]).into_owned();
            let words: Vec<&str> = line.split_whitespace().collect();
            let [_, beacon_model, _, hostname, address, ..] = words[..] else {
                continue;
            };
            let the_phone = from.ip() == device.address || wanted.as_deref() == Some(hostname);
            if beacon_model != model || !the_phone {
                continue;
            }
            return address.parse().ok();
        }
    })
    .await
    .ok()
    .flatten()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use bytes::Bytes;
    use odp_vvx_migrate::protocol::{LOADER, RECOVERY, Step};
    use rand::distr::{Alphanumeric, SampleString};
    use tokio::net::UdpSocket;
    use tokio_util::sync::CancellationToken;

    use super::*;
    use crate::fake;
    use crate::family::Step as Shown;
    use crate::image::Image;
    use crate::mock_vvx::{self, Settings};
    use crate::model::Model;
    use crate::vvx_migrate::tests::{Program, running};

    #[test]
    fn reads_the_login_page_of_the_stock_web_interface() {
        let page = |title: &str, label: &str| {
            format!(
                "<html><head><title>{title}</title></head><body>\
                 <span id=\"headerLabel\">{label}</span></body></html>"
            )
        };
        assert_eq!(
            utility(&page(
                "Poly - Configuration Utility",
                "Poly Web Configuration Utility"
            ))
            .as_deref(),
            Some("Poly - Configuration Utility")
        );
        assert_eq!(
            utility(&page(
                "Polycom - Configuration Utility",
                "Polycom Web Configuration Utility"
            ))
            .as_deref(),
            Some("Polycom - Configuration Utility")
        );
        // Another maker's utility, and Open Desk Phone's web interface.
        assert_eq!(
            utility(&page("Poly - Configuration Utility", "Other")),
            None
        );
        assert_eq!(
            utility(&page("Open Desk Phone", "Poly Web Configuration Utility")),
            None
        );
    }

    #[test]
    fn reads_the_home_page() {
        const HOME: &str = "<html><body>\
            <span phone-specific=\"PhoneModel\">VVX 400</span>\
            <span phone-specific=\"PhonePartNumber\">3111-46157-002</span>\
            <span phone-specific=\"PhoneMacAddress\">64:16:66:1A:B2:C3</span>\
            <span phone-specific=\"ApplicationVersion\">5.9.8.5760</span>\
            </body></html>";
        let read = facts(HOME).unwrap();
        assert_eq!(read.model, "VVX 400");
        assert_eq!(read.version, "5.9.8.5760");
        assert_eq!(model_named(&read), Some(("VVX400", &VVX_300)));
        assert!(on_needed(&read));
        assert_eq!(shown_mac(&read.mac).as_deref(), Some("64:16:66:1a:b2:c3"));
        assert_eq!(shown_mac("64:16:66:1A:B2"), None);
        // Another model of the same maker, on newer software.
        let other = Facts {
            model: "Edge E320".into(),
            part_number: "3111-12345-001".into(),
            mac: String::new(),
            version: "6.4.5.1234".into(),
        };
        assert_eq!(model_named(&other), None);
        assert!(!on_needed(&other));
        let by_part = Facts {
            part_number: "3111-46162-001".into(),
            ..other.clone()
        };
        assert_eq!(model_named(&by_part), Some(("VVX410", &VVX_300)));
        assert!(!on_needed(&Facts {
            version: "5.9.7.1234".into(),
            ..by_part
        }));
    }

    #[test]
    fn names_every_vvx_by_its_part_number_and_its_home_page() {
        let mut seen = std::collections::BTreeSet::new();
        for (shown, part, model, stock) in MODELS {
            // A stock image is told by the part number, also when the home
            // page names the phone badly.
            let by_part = Facts {
                model: String::new(),
                part_number: format!("{part}-001"),
                mac: String::new(),
                version: "5.9.8.5760".into(),
            };
            assert_eq!(model_named(&by_part), Some((model, stock)), "{part}");
            let by_name = Facts {
                model: shown.to_lowercase(),
                part_number: String::new(),
                ..by_part.clone()
            };
            assert_eq!(model_named(&by_name), Some((model, stock)), "{shown}");
            assert!(seen.insert(model));
        }
        assert_eq!(seen.len(), MODELS.len());
        // The models the installer has packages for, and no other.
        let packages: std::collections::BTreeSet<&str> = crate::model::MODELS
            .iter()
            .filter(|m| m.name.starts_with("VVX"))
            .map(|m| m.name)
            .collect();
        assert_eq!(seen, packages);
    }

    type Stages = Arc<Mutex<Vec<Shown>>>;

    /// A stand-in, the installer's network, and a VVX family that waits
    /// two seconds for what it waits for and keeps backups in `scratch`.
    struct Bench {
        phone: Arc<mock_vvx::Phone>,
        net: Net,
        vvx: VvxStock,
        scratch: PathBuf,
    }

    impl Drop for Bench {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.scratch);
        }
    }

    impl Bench {
        async fn new() -> anyhow::Result<Bench> {
            let name = Alphanumeric.sample_string(&mut rand::rng(), 12);
            let scratch = std::env::temp_dir().join(format!("odp-installer-test-{name}"));
            std::fs::create_dir_all(&scratch)?;
            let wait = Duration::from_secs(2);
            Ok(Bench {
                phone: Arc::new(mock_vvx::Phone::start().await?),
                net: Net::new(Duration::from_millis(500))?,
                vvx: VvxStock {
                    start_timeout: wait,
                    settle: Duration::from_secs(1),
                    back_timeout: Duration::from_secs(10),
                    backups: scratch.join("backups"),
                    beacon_port: UdpSocket::bind("127.0.0.1:0").await?.local_addr()?.port(),
                },
                scratch,
            })
        }

        fn target(&self) -> Target {
            Target {
                host: "127.0.0.1".parse().unwrap(),
                port: Some(
                    self.phone
                        .endpoint()
                        .rsplit_once(':')
                        .unwrap()
                        .1
                        .parse()
                        .unwrap(),
                ),
                scheme: None,
            }
        }

        /// Installs `image` with `login`.
        async fn install(
            &self,
            login: &Login,
            image: &Image,
            force: bool,
            cancel: CancellationToken,
            progress: Progress,
        ) -> anyhow::Result<String> {
            self.vvx
                .install(Install {
                    net: &self.net,
                    device: &self.phone.device(),
                    login,
                    image,
                    progress,
                    cancel,
                    force,
                })
                .await
        }
    }

    fn progress(stages: &Stages) -> Progress {
        let stages = Arc::clone(stages);
        Progress::new(move |step| stages.lock().unwrap().push(step))
    }

    async fn check(bench: &Bench, device: &Device, login: &Login) -> CredentialCheck {
        bench.vvx.check_credentials(&bench.net, device, login).await
    }

    /// What came of a run that failed, the causes included.
    fn failure(run: anyhow::Result<String>) -> String {
        format!("{:#}", run.unwrap_err())
    }

    fn names(stages: &[Shown]) -> Vec<&str> {
        stages.iter().map(|step| step.stage.as_str()).collect()
    }

    /// The stages the installer reported up to now.
    fn so_far(stages: &Stages) -> Vec<Shown> {
        stages.lock().unwrap().clone()
    }

    /// Waits until the installer reports a stage that starts with `start`.
    async fn reported(stages: &Stages, start: &str) -> Vec<Shown> {
        let by = Instant::now() + Duration::from_secs(10);
        while !so_far(stages)
            .iter()
            .any(|step| step.stage.starts_with(start))
        {
            assert!(
                Instant::now() < by,
                "the installer never reported {start:?}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        so_far(stages)
    }

    /// Whether each of `part` comes after the one before it.
    fn in_order(requests: &[String], part: &[&str]) -> bool {
        let mut after = 0;
        for want in part {
            let Some(at) = requests[after..]
                .iter()
                .position(|request| request.starts_with(want))
            else {
                return false;
            };
            after += at + 1;
        }
        true
    }

    /// A firmware package of version 3.4.0 for `model`, with what the
    /// migration takes from it.
    fn firmware(model: &'static str) -> Bytes {
        use opendeskphone_ota::Input;
        use opendeskphone_ota::proto::{Loader, MigrationProgram, Partition, Version};
        let version = Version {
            major: 3,
            minor: 4,
            ..Default::default()
        };
        let partition = |name: &str| Partition {
            name: name.into(),
            ..Default::default()
        };
        let images = [
            Input {
                entry: "recovery.uimage",
                target: partition("recovery").into(),
                data: b"recovery",
            },
            Input {
                entry: "vvx-boot0.img",
                target: Loader::default().into(),
                data: b"loader",
            },
            Input {
                entry: "odp-vvx-migrate",
                target: MigrationProgram::default().into(),
                data: &[9; 1500],
            },
        ];
        let mut out = std::io::Cursor::new(Vec::new());
        opendeskphone_ota::write(&mut out, &[model], version, None, &images).unwrap();
        out.into_inner().into()
    }

    /// A firmware package of version 3.4.0 for `model`.
    fn image(model: &'static str) -> Image {
        Image {
            file_name: format!("3_4_0_{model}_firmware.zip"),
            model: Model::find(model).unwrap(),
            version: Some(opendeskphone_state::FirmwareVersion::new(3, 4, 0)),
            data: firmware(model),
        }
    }

    /// Whether the phone's CPE Username holds the installer's command for
    /// its TFTP server `tftp`.
    fn holds_command(settings: &Settings) -> bool {
        settings.cpe_username.starts_with("tftp -g -r ")
            && settings.cpe_username.contains("/go -l /tmp/go ")
            && settings
                .cpe_username
                .ends_with(";then sh /tmp/go;fi;sleep 2147483647")
    }

    #[tokio::test]
    async fn finds_a_phone_and_learns_it_from_a_login() {
        let bench = Bench::new().await.unwrap();
        let target = bench.target();
        let found = bench
            .vvx
            .detect(&bench.net, &target, &[target.port.unwrap()])
            .await
            .unwrap();
        // Only a login shows the model and the software.
        assert_eq!(found.model, "");
        assert_eq!(found.version, None);
        assert_eq!(
            check(&bench, &found, &Login::Default).await,
            CredentialCheck::Works(Device {
                model: "VVX400".into(),
                version: Some("5.9.8.5760".into()),
                mac: Some("64:16:66:1a:b2:c3".into()),
                ..found.clone()
            })
        );
        // The session ends with the check.
        assert!(
            bench
                .phone
                .requests()
                .iter()
                .any(|r| r == "POST /form-submit/Logout")
        );

        bench.phone.set_admin_password("1234");
        assert_eq!(
            check(&bench, &found, &Login::Default).await,
            CredentialCheck::Refused
        );
        let learned = check(&bench, &found, &Login::Password("1234".into())).await;
        assert!(matches!(learned, CredentialCheck::Works(_)), "{learned:?}");
        // After five refused logins in a minute, the phone locks the
        // account; a good login starts the count again.
        for _ in 0..4 {
            assert_eq!(
                check(&bench, &found, &Login::Default).await,
                CredentialCheck::Refused
            );
        }
        assert_eq!(
            check(&bench, &found, &Login::Default).await,
            CredentialCheck::Unknown(
                "the phone's web interface has the admin account locked for 60 more seconds".into()
            )
        );
        assert_eq!(
            check(&bench, &found, &Login::Password("1234".into())).await,
            CredentialCheck::Unknown(
                "the phone's web interface has the admin account locked".into()
            )
        );
        assert_eq!(bench.vvx.unknown_model(), "Poly");
    }

    #[tokio::test]
    async fn reports_a_phone_the_installer_cannot_install_on() {
        let bench = Bench::new().await.unwrap();
        bench
            .phone
            .set_product("VVX 400", "3111-46157-002", "4.1.4.1131", true);
        let device = bench.phone.device();
        // The older firmware's login works too, so that the installer can
        // say what the phone needs.
        let target = bench.target();
        assert!(bench.vvx.detect(&bench.net, &target, &[]).await.is_some());
        let check = bench
            .vvx
            .check_credentials(&bench.net, &device, &Login::Default)
            .await;
        let CredentialCheck::Works(found) = check else {
            panic!("{check:?}")
        };
        assert_eq!(found.model, "VVX400");
        assert_eq!(found.version.as_deref(), Some("4.1.4.1131"));
        let needs = "The phone runs UC Software 4.1.4.1131, and the installer starts the migration \
                     from 5.9.8 only.\nPut UC Software 5.9.8 on the phone first, then run the \
                     installer again.";
        assert_eq!(found.blocked.as_deref(), Some(needs));
        let run = bench
            .install(
                &Login::Default,
                &image("VVX400"),
                false,
                CancellationToken::new(),
                progress(&Stages::default()),
            )
            .await;
        assert_eq!(failure(run), needs);

        // Another model of the same maker, on the right software.
        bench
            .phone
            .set_product("Edge E320", "3111-12345-001", "5.9.8.5760", false);
        let check = bench
            .vvx
            .check_credentials(&bench.net, &device, &Login::Default)
            .await;
        let CredentialCheck::Works(found) = check else {
            panic!("{check:?}")
        };
        assert_eq!(found.model, "Edge E320");
        let other =
            "The installer installs on the VVX phones only, and this phone is an Edge E320.";
        assert_eq!(found.blocked.as_deref(), Some(other));
        let run = bench
            .install(
                &Login::Default,
                &image("VVX400"),
                false,
                CancellationToken::new(),
                progress(&Stages::default()),
            )
            .await;
        assert_eq!(failure(run), other);
        // The installer changes no setting of either phone.
        assert!(
            bench
                .phone
                .requests()
                .iter()
                .all(|r| !r.starts_with("POST /form-submit ") && !r.starts_with("POST upgrade"))
        );
    }

    #[tokio::test(start_paused = true)]
    async fn hears_the_recovery_system_s_beacon() {
        let installer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let recovery = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let to = installer.local_addr().unwrap();
        let device = Device {
            address: "127.0.0.1".parse().unwrap(),
            mac: Some("64:16:66:1a:b2:c3".into()),
            ..crate::mock_vvx::Phone::start().await.unwrap().device()
        };
        // Another phone's model, and a line that is no beacon.
        for line in [
            "opendeskphone-recovery VVX410 3.4.0 vvx410-1ab2c3 127.0.0.1\n",
            "hello\n",
        ] {
            recovery.send_to(line.as_bytes(), to).await.unwrap();
        }
        // A beacon from the phone's address.
        recovery
            .send_to(
                b"opendeskphone-recovery VVX400 3.4.0 vvx400-1ab2c3 192.0.2.9 bootblock=other\n",
                to,
            )
            .await
            .unwrap();
        assert_eq!(
            beacon(&installer, &device, "VVX400").await,
            Some("192.0.2.9".parse().unwrap())
        );
    }

    /// The beacon of a `model` phone's recovery system, every 50
    /// milliseconds until the test ends.
    async fn beaconing(port: u16, model: &'static str) {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let line = format!(
            "opendeskphone-recovery {model} 3.4.0 vvx400-1ab2c3 127.0.0.1 bootblock=other\n"
        );
        loop {
            socket
                .send_to(line.as_bytes(), ("127.0.0.1", port))
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Installs 3.4.0 on a stand-in for the VVX `phone` (its name on its
    /// home page, and its part number) while its updater runs the
    /// installer's command, whose program checks the phone, backs it up,
    /// and starts the loader: the phone then answers as the recovery
    /// system, which takes the package for `package`.  With `force`, the
    /// package may be for another model than the phone.
    async fn install_through(
        bench: &Bench,
        login: &Login,
        phone: (&'static str, &'static str),
        package: &'static str,
        force: bool,
    ) -> (
        anyhow::Result<String>,
        Vec<Shown>,
        Image,
        Arc<fake::OpenDeskPhone>,
    ) {
        bench
            .phone
            .set_product(phone.0, phone.1, "5.9.8.5760", false);
        let image = image(package);
        let recovered = Arc::new(fake::OpenDeskPhone::new(package, "3.4.0", true));
        let (tell, start) = (bench.phone.clone(), recovered.clone());
        bench.phone.set_program(Arc::new(move |args| {
            let (tell, start) = (tell.clone(), start.clone());
            Box::pin(async move {
                let program = Program::new(&args).unwrap();
                assert_eq!(args.contains(&"--force".to_owned()), force, "{args:?}");
                assert!(
                    args.windows(2).any(|w| w == ["--model", package]),
                    "{args:?}"
                );
                assert_eq!(&program.get(LOADER).await[..], b"loader");
                assert_eq!(&program.get(RECOVERY).await[..], b"recovery");
                let check = running(Step::Check, "Checking the phone");
                assert_eq!(program.report(&check).await, 200);
                let backup = running(Step::Backup, "Backing up");
                assert_eq!(program.report(&backup).await, 200);
                assert_eq!(program.backup("ffs0.tar", b"files").await.0, 200);
                assert_eq!(program.report("ramboot done").await, 200);
                // The program loads the RAM-boot module, and does not
                // return.
                tell.restart_into(start);
                std::future::pending().await
            })
        }));
        let stages = Stages::default();
        let install = bench.install(
            login,
            &image,
            force,
            CancellationToken::new(),
            progress(&stages),
        );
        let installed = tokio::select! {
            installed = install => installed,
            () = beaconing(bench.vvx.beacon_port, package) => unreachable!("the beacon goes on"),
        };
        let shown = so_far(&stages);
        (installed, shown, image, recovered)
    }

    /// The migrations the installer kept backups of, each in a directory.
    fn migrations(bench: &Bench) -> Vec<PathBuf> {
        let Ok(entries) = std::fs::read_dir(&bench.vvx.backups) else {
            return Vec::new();
        };
        entries.map(|entry| entry.unwrap().path()).collect()
    }

    #[tokio::test]
    async fn installs_through_the_migration_and_the_recovery_system() {
        let bench = Bench::new().await.unwrap();
        bench.phone.set_admin_password("s3cret");
        let (installed, stages, image, recovered) = install_through(
            &bench,
            &Login::Password("s3cret".into()),
            ("VVX 400", "3111-46157-002"),
            "VVX400",
            false,
        )
        .await;
        assert_eq!(installed.unwrap(), "3.4.0");
        assert_eq!(recovered.uploads(), [image.data]);
        let requests = bench.phone.requests();
        assert!(
            in_order(
                &requests,
                &[
                    "POST /form-submit/auth.htm s3cret SUCCESS",
                    "GET /home.htm",
                    "GET /provConf.htm",
                    "GET getProvisioningServer",
                    "POST /form-submit 558=",
                    "POST updateCustomServer CUSTOM_SERVER=",
                    "POST upgrade URLPath=",
                    "upgrade: the image is at",
                    "updater: ran the command",
                ]
            ),
            "{requests:#?}"
        );
        // The updater ran its command from the CPE Username, which holds
        // no character the web interface stores as an entity.
        let settings = bench.phone.settings();
        assert!(holds_command(&settings), "{}", settings.cpe_username);
        assert!(!settings.cpe_username.contains(['"', '&', '\'', '<', '>']));
        assert_eq!(settings.custom_server, settings.upgrade_url);
        // The command fetched the script, which fetched the program.
        let files = bench.phone.files();
        assert!(files["/tmp/go"].starts_with(b"#!/bin/sh\n"));
        assert_eq!(files["/tmp/odp-vvx-migrate"], [9; 1500]);
        // The phone leaves its stock firmware, so the installer puts no
        // setting back.
        assert!(
            requests
                .iter()
                .all(|r| !r.starts_with("POST clearUpgradeServer"))
        );
        let migrations = migrations(&bench);
        let [migration] = &migrations[..] else {
            panic!("{migrations:?}")
        };
        assert_eq!(std::fs::read(migration.join("ffs0.tar")).unwrap(), b"files");
        let stages = names(&stages);
        let at = stages
            .iter()
            .position(|stage| *stage == "Restarting into the recovery system")
            .unwrap();
        assert_eq!(
            stages[..at],
            [
                "Waiting for the phone to start the migration program",
                "Sending the migration program",
                "Checking the phone",
                "Backing up",
            ]
        );
        assert!(stages[at..].contains(&"Uploading"), "{stages:?}");
        assert!(stages[at..].contains(&"Installing"), "{stages:?}");
    }

    #[tokio::test]
    async fn serves_every_vvx_the_image_of_its_stock_software() {
        let bench = Bench::new().await.unwrap();
        let device = bench.phone.device();
        for (shown, part, model, stock) in MODELS {
            // The login names the VVX.
            bench.phone.set_product(shown, part, "5.9.8.5760", false);
            let CredentialCheck::Works(found) = check(&bench, &device, &Login::Default).await
            else {
                panic!("{shown}")
            };
            assert_eq!(
                (found.model.as_str(), found.blocked),
                (model, None),
                "{shown}"
            );

            // The stock updater of that image runs the command on it, and
            // the updater of another image does not.
            let image = crate::vvx_install::build(stock);
            assert!(mock_vvx::updater_runs(&image, "id", part), "{shown}");
            for other in crate::vvx_install::STOCK
                .iter()
                .filter(|other| *other != stock)
            {
                let other = crate::vvx_install::build(other);
                assert!(!mock_vvx::updater_runs(&other, "id", part), "{shown}");
            }
        }
    }

    #[tokio::test]
    async fn serves_the_image_of_the_phone_s_stock_software() {
        // The image goes by the phone's part number, also when the package
        // is for a phone of another stock software image.
        let stock = stock_of(&Facts {
            model: "VVX 401".into(),
            part_number: "3111-48400-001".into(),
            mac: String::new(),
            version: "5.9.8.5760".into(),
        })
        .unwrap();
        assert_eq!(*stock, crate::vvx_install::VVX_301);
        let session = crate::vvx_migrate::Session::start(
            "127.0.0.1".parse().unwrap(),
            *stock,
            "VVX401",
            true,
            crate::migrate::Inputs {
                program: vec![9; 1500].into(),
                loader: "loader".into(),
                recovery: "recovery".into(),
            },
            None,
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        // The stock software asks for the upgrade under the phone's part
        // number.
        let url = format!("{}3111-48400-001.updater.ld", session.url());
        let served = reqwest::Client::new().get(&url).send().await.unwrap();
        assert_eq!(
            served.bytes().await.unwrap(),
            crate::vvx_install::build(stock)
        );
    }

    #[tokio::test]
    async fn hands_force_to_the_program_with_a_package_for_another_model() {
        // Another model of the same stock software image.
        let bench = Bench::new().await.unwrap();
        let (installed, ..) = install_through(
            &bench,
            &Login::Default,
            ("VVX 400", "3111-46157-002"),
            "VVX410",
            true,
        )
        .await;
        assert_eq!(installed.unwrap(), "3.4.0");
        assert_eq!(migrations(&bench).len(), 1);

        // Another stock software image: the phone still gets the image of
        // its stock software.
        let bench = Bench::new().await.unwrap();
        let (installed, ..) = install_through(
            &bench,
            &Login::Default,
            ("VVX 400", "3111-46157-002"),
            "VVX401",
            true,
        )
        .await;
        assert_eq!(installed.unwrap(), "3.4.0");
        assert_eq!(migrations(&bench).len(), 1);

        // Without --force, the installer changes nothing.
        let bench = Bench::new().await.unwrap();
        let run = bench
            .install(
                &Login::Default,
                &Image {
                    model: Model::find("VVX410").unwrap(),
                    ..image("VVX400")
                },
                false,
                CancellationToken::new(),
                progress(&Stages::default()),
            )
            .await;
        assert_eq!(
            failure(run),
            "the image is for the VVX410, and the phone is a VVX 400"
        );
        assert!(migrations(&bench).is_empty());
        assert!(
            bench
                .phone
                .requests()
                .iter()
                .all(|r| !r.starts_with("POST /form-submit ") && !r.starts_with("POST upgrade"))
        );
    }

    /// Makes the stand-in's program stop at its check, with the flash
    /// unchanged.
    fn fails_at_check(bench: &Bench) {
        bench.phone.set_program(Arc::new(|args| {
            Box::pin(async move {
                let program = Program::new(&args).unwrap();
                let check = running(Step::Check, "Checking the phone");
                assert_eq!(program.report(&check).await, 200);
                // The installer stops its servers with its answer.
                let _ = program
                    .report("check fail the flash is not the phone's; flash unchanged")
                    .await;
                1
            })
        }));
    }

    #[tokio::test]
    async fn puts_the_settings_back_once_the_phone_is_power_cycled_after_a_failed_migration() {
        let bench = Bench::new().await.unwrap();
        // The phone's CPE Username and upgrade server as its user left
        // them.
        let old = Settings {
            cpe_username: "acs-user".into(),
            custom_server: "http://fw.example/".into(),
            upgrade_url: String::new(),
        };
        bench.phone.set_settings(old.clone());
        fails_at_check(&bench);
        let stages = Stages::default();
        // The user at the phone, who power-cycles it when the installer
        // asks.
        let user = async {
            let shown = reported(&stages, "Putting the phone's settings back").await;
            let hint = shown.iter().rev().find_map(|step| step.hint.clone());
            assert_eq!(hint.as_deref(), Some(POWER_CYCLE));
            bench.phone.power_cycle();
        };
        let image = image("VVX400");
        let (run, ()) = tokio::join!(
            bench.install(
                &Login::Default,
                &image,
                false,
                CancellationToken::new(),
                progress(&stages)
            ),
            user
        );
        assert_eq!(
            failure(run),
            "the migration stopped at its check step: the flash is not the phone's; flash \
             unchanged"
        );
        assert_eq!(bench.phone.settings(), old);
        let requests = bench.phone.requests();
        assert!(
            in_order(
                &requests,
                &[
                    "updater: ran the command",
                    "power cycle",
                    // The updater asks for the upgrade image again, and
                    // the installer's servers are gone.
                    "upgrade: no image at",
                    "POST /form-submit/auth.htm 456 SUCCESS",
                    "POST /form-submit 558=acs-user",
                    "POST updateCustomServer CUSTOM_SERVER=http://fw.example/",
                    "POST clearUpgradeServer",
                    "POST /form-submit/Logout",
                ]
            ),
            "{requests:#?}"
        );
        // A migration that stopped before its backup leaves no directory.
        assert!(migrations(&bench).is_empty(), "{:?}", migrations(&bench));
    }

    #[tokio::test]
    async fn puts_the_settings_back_when_the_phone_refuses_the_upgrade() {
        let bench = Bench::new().await.unwrap();
        bench.phone.refuse_upgrade();
        let old = Settings {
            cpe_username: "acs-user".into(),
            ..Settings::default()
        };
        bench.phone.set_settings(old.clone());
        let start = Instant::now();
        let run = bench
            .install(
                &Login::Default,
                &image("VVX400"),
                false,
                CancellationToken::new(),
                progress(&Stages::default()),
            )
            .await;
        assert_eq!(
            failure(run),
            "the phone answered 400 Bad Request: INVALID_ARGUMENTS; the phone's settings are back"
        );
        // The phone said so at once: the installer did not wait for a
        // program that cannot start.
        assert!(start.elapsed() < bench.vvx.start_timeout);
        assert_eq!(bench.phone.settings(), old);
        let requests = bench.phone.requests();
        assert!(
            in_order(
                &requests,
                &[
                    "POST upgrade URLPath=",
                    "POST /form-submit 558=acs-user",
                    "POST updateCustomServer CUSTOM_SERVER=",
                    "POST clearUpgradeServer",
                    "POST /form-submit/Logout",
                ]
            ),
            "{requests:#?}"
        );
        assert!(requests.iter().all(|r| !r.starts_with("updater:")));
    }

    #[tokio::test]
    async fn gives_up_on_a_phone_that_does_not_start_the_program() {
        let bench = Bench::new().await.unwrap();
        // The updater comes to no command, and the phone starts its
        // software again.
        bench.phone.no_command();
        let old = Settings {
            cpe_username: "acs-user".into(),
            ..Settings::default()
        };
        bench.phone.set_settings(old.clone());
        let stages = Stages::default();
        let run = bench
            .install(
                &Login::Default,
                &image("VVX400"),
                false,
                CancellationToken::new(),
                progress(&stages),
            )
            .await;
        assert_eq!(
            failure(run),
            "the phone did not start the migration program within 0 minutes of its software \
             upgrade"
        );
        assert_eq!(bench.phone.settings(), old);
        // The phone's web interface came back by itself: the installer
        // asked for no power cycle.
        assert!(
            names(&so_far(&stages))
                .iter()
                .all(|stage| !stage.starts_with("Putting"))
        );
        assert!(
            bench
                .phone
                .requests()
                .iter()
                .any(|r| r.starts_with("updater: "))
        );
    }

    #[tokio::test]
    async fn puts_the_settings_back_when_canceled_before_the_program_starts() {
        let bench = Bench::new().await.unwrap();
        bench.phone.no_command();
        let old = Settings {
            cpe_username: "acs-user".into(),
            ..Settings::default()
        };
        bench.phone.set_settings(old.clone());
        let cancel = CancellationToken::new();
        let stages = Stages::default();
        let user = async {
            reported(
                &stages,
                "Waiting for the phone to start the migration program",
            )
            .await;
            cancel.cancel();
        };
        let image = image("VVX400");
        let (run, ()) = tokio::join!(
            bench.install(
                &Login::Default,
                &image,
                false,
                cancel.clone(),
                progress(&stages)
            ),
            user
        );
        assert_eq!(
            failure(run),
            "canceled while the phone starts the migration program"
        );
        assert_eq!(bench.phone.settings(), old);
    }
}
