//! Grandstream HT502, HT503, GXW4004, and GXW4008 ATAs on stock firmware.
//! The web interface takes a password only and keeps one session for the
//! whole device.  At boot, stock checks the server that **Upgrade Via**
//! names for `<model>fw.bin`, which the installer serves; the stock web
//! upload of the file is the fallback.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use async_trait::async_trait;
use bytes::Bytes;
use dpma_proto::firmware::grandstream as gs;
use reqwest::StatusCode;
use reqwest::header::{COOKIE, SET_COOKIE};
use scraper::{ElementRef, Html, Selector};
use tokio::sync::watch;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::discovery::{self, ScanEvent};
use crate::family::{
    CredentialCheck, Device, Family, Firmware, Install, Login, Net, PasswordRefused, Progress,
    Scheme, Target,
};
use crate::image::Image;
use crate::neighbors::{self, Mac};
use crate::odp::OpenDeskPhone;
use crate::serve::{Fetch, Offer, ServeError};

const ID: &str = "grandstream";
const OUI: [u8; 3] = [0x00, 0x0b, 0x82];
const TITLE: &str = "Grandstream Device Configuration";
/// The hidden field of every stock form.
const GNKEY: &str = "0b82";
const DEFAULT_PASSWORD: &str = "admin";
/// The largest file the stock web upload takes.
const UPLOAD_LIMIT: usize = 7248 * 1024;
const FILE_PORT: u16 = 8088;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(5 * 60);

const UNREACHABLE: &str = "\
Web access from the WAN port is off
The ATA answers only by MAC address: stock firmware turns off web access \
from the WAN port.  Turn the access on, then scan again:
1. Connect a computer to the ATA's LAN port, and open http://192.168.2.1 \
(the default password is admin).
2. On Basic Settings, set WAN side HTTP/Telnet access to Yes, and select \
Apply.
3. Select Reboot.
On a GXW4004 or GXW4008, the voice menu also turns the access on: on a \
phone on port 1, dial ***, choose 12, press 9, and restart the ATA.";

const NO_WAN: &str = "the ATA's WAN port has no address, and stock installs firmware only \
     once the WAN port has one: connect the WAN port to a network with a DHCP server";

/// How long the installation waits for each step.
#[derive(Clone, Debug)]
pub struct Timing {
    /// Between checks of the device.
    pub poll: Duration,
    /// For the ATA to restart once asked; it first waits for its calls
    /// to end.
    pub restart: Duration,
    /// For the ATA to fetch the firmware once it is back from the restart.
    pub fetch: Duration,
    /// The uptime after which stock's startup provisioning is done: until
    /// then, stock accepts uploads and ignores them.
    pub settle: Duration,
    /// For an upload to make the ATA restart.
    pub upload_effect: Duration,
    /// For Open Desk Phone to answer once the ATA has the image.
    pub odp: Duration,
    /// Between scans of the subnet for the ATA's new address.
    pub sweep: Duration,
    pub uploads: u32,
}

impl Default for Timing {
    fn default() -> Self {
        Timing {
            poll: Duration::from_secs(3),
            restart: Duration::from_secs(20 * 60),
            fetch: Duration::from_secs(8 * 60),
            settle: Duration::from_secs(5 * 60),
            upload_effect: Duration::from_secs(4 * 60),
            odp: Duration::from_secs(10 * 60),
            sweep: Duration::from_secs(30),
            uploads: 3,
        }
    }
}

pub struct GrandstreamStock {
    pub timing: Timing,
    /// The file server's port; another when this one is in use.
    pub file_port: u16,
}

impl Default for GrandstreamStock {
    fn default() -> Self {
        GrandstreamStock {
            timing: Timing::default(),
            file_port: FILE_PORT,
        }
    }
}

fn selector(s: &str) -> Selector {
    Selector::parse(s).expect("a valid selector")
}

static TITLE_SEL: LazyLock<Selector> = LazyLock::new(|| selector("title"));
static GNKEY_SEL: LazyLock<Selector> = LazyLock::new(|| selector(r#"input[name="gnkey"]"#));
static FORM_SEL: LazyLock<Selector> = LazyLock::new(|| selector("form"));
static ROW_SEL: LazyLock<Selector> = LazyLock::new(|| selector("tr"));

/// Recognizes a page of the stock web interface, e.g., the login page
/// at `/`.
fn fingerprint(html: &str) -> bool {
    let doc = Html::parse_document(html);
    let titled = doc
        .select(&TITLE_SEL)
        .next()
        .is_some_and(|t| text(t) == TITLE);
    titled
        && doc
            .select(&GNKEY_SEL)
            .any(|e| e.value().attr("value") == Some(GNKEY))
}

fn text(e: ElementRef) -> String {
    e.text()
        .collect::<String>()
        .split(|c: char| c.is_whitespace() || c == '\u{a0}')
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// What a reply page is.
#[derive(Debug, PartialEq, Eq)]
enum Page {
    Login,
    LoginError,
    /// The page for the admin password, after a login with the user
    /// password.
    AdminLogin,
    /// The firmware page again: stock refused the upload.
    Firmware,
    Busy,
    Other,
}

fn page(html: &str) -> Page {
    let doc = Html::parse_document(html);
    for form in doc.select(&FORM_SEL) {
        let attr = |a| form.value().attr(a).unwrap_or_default();
        match (attr("action"), attr("name")) {
            (_, "loginErrForm") => return Page::LoginError,
            ("doadminlogin", _) => return Page::AdminLogin,
            (a, _) if a.ends_with("dologin") => return Page::Login,
            ("upload_firmware", _) => return Page::Firmware,
            _ => {}
        }
    }
    if html.contains("The device is busy") {
        Page::Busy
    } else {
        Page::Other
    }
}

/// The status page, which a login shows.
#[derive(Debug, Default, PartialEq)]
struct Status {
    model: String,
    version: String,
    /// The MAC the page labels the device's: the LAN port's, in router
    /// mode.
    device_mac: Option<Mac>,
    /// Every MAC on the page.
    macs: Vec<Mac>,
    wan_address: String,
    uptime: Option<Duration>,
}

fn parse_status(html: &str) -> Status {
    let doc = Html::parse_document(html);
    let mut rows = HashMap::new();
    for tr in doc.select(&ROW_SEL) {
        let cells: Vec<String> = tr
            .children()
            .filter_map(ElementRef::wrap)
            .filter(|e| e.value().name() == "td")
            .map(text)
            .collect();
        if let [label, value, ..] = cells.as_slice() {
            let label = label.trim_end_matches(':').trim().to_string();
            rows.entry(label).or_insert_with(|| value.clone());
        }
    }
    let row = |l: &str| rows.get(l).cloned().unwrap_or_default();
    let mut status = Status {
        model: row("Product Model"),
        wan_address: row("WAN IP Address"),
        uptime: parse_uptime(&row("System Up Time")),
        ..Default::default()
    };
    let version = row("Software Version");
    let mut words = version.split_whitespace();
    if words.any(|w| w == "Program") {
        status.version = words.find(|w| *w != "--").unwrap_or_default().into();
    }
    // Router mode: `WAN-- <mac> LAN-- <mac> (Device MAC)`.
    let mut label = "";
    for word in row("MAC Address").split_whitespace() {
        match word.parse::<Mac>() {
            Ok(mac) => {
                status.macs.push(mac);
                if label == "LAN--" {
                    status.device_mac = Some(mac);
                }
            }
            Err(_) => label = word,
        }
    }
    status
}

/// Reads the System Up Time row: ` 10:14:39 up 3 min`,
/// `up  1:05`, or `up 2 days`.
fn parse_uptime(s: &str) -> Option<Duration> {
    let rest = s.split_once("up ")?.1.trim();
    let n = |s: &str| s.trim().parse::<u64>().ok();
    let secs = if let Some(d) = rest.strip_suffix("days").or(rest.strip_suffix("day")) {
        n(d)? * 86400
    } else if let Some(m) = rest.strip_suffix("min") {
        n(m)? * 60
    } else {
        let (h, m) = rest.split_once(':')?;
        n(h)? * 3600 + n(m)? * 60
    };
    Some(Duration::from_secs(secs))
}

/// The Advanced Settings fields an installation sets: Upgrade Via,
/// Firmware Server Path, the firmware file prefix and postfix, the check
/// at boot, and DHCP option 66's override of the server.
const FIELDS: [&str; 6] = ["P212", "P192", "P232", "P233", "P238", "P145"];

type Fields = Vec<(&'static str, String)>;

/// The values of [`FIELDS`] on the Advanced Settings page; a radio button
/// with none checked is left out.
fn read_fields(html: &str) -> anyhow::Result<Fields> {
    let doc = Html::parse_document(html);
    let mut out = Vec::new();
    for name in FIELDS {
        let inputs: Vec<_> = doc
            .select(&selector(&format!(r#"input[name="{name}"]"#)))
            .collect();
        let Some(first) = inputs.first() else {
            bail!("the settings page has no field {name}");
        };
        let value = if first.value().attr("type") == Some("radio") {
            inputs
                .iter()
                .find(|e| e.value().attr("checked").is_some())
                .and_then(|e| e.value().attr("value"))
        } else {
            Some(first.value().attr("value").unwrap_or_default())
        };
        match value {
            Some(v) => out.push((name, v.trim().to_string())),
            None => log::warn!("the settings page checks no {name}"),
        }
    }
    Ok(out)
}

/// Upgrade Via HTTP from `server` (`host:port/directory`), with no prefix
/// or postfix, checked at every boot, and no server from DHCP instead.
fn install_fields(server: &str) -> Fields {
    vec![
        ("P212", "1".into()),
        ("P192", server.into()),
        ("P232", String::new()),
        ("P233", String::new()),
        ("P238", "0".into()),
        ("P145", "0".into()),
    ]
}

/// `host:port/directory` of a URL of the file server.
fn server_path(url: &str) -> &str {
    let rest = url.strip_prefix("http://").unwrap_or(url);
    rest.rsplit_once('/').map_or(rest, |(dir, _)| dir)
}

fn gs_model(name: &str) -> Option<&'static gs::Model> {
    let name: String = name
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .collect();
    gs::Model::from_name(&name)
}

/// The MACs Open Desk Phone's hostname may name: the device MAC that the
/// status page labels, or else each MAC known and the one before, since
/// the WAN port uses the device MAC plus one.
fn odp_macs(status: &Status, arp: Option<Mac>) -> Vec<Mac> {
    if let Some(m) = status.device_mac {
        return vec![m];
    }
    let mut out = Vec::new();
    for m in status.macs.iter().copied().chain(arp) {
        for c in [neighbors::offset(m, -1), m] {
            if !out.contains(&c) {
                out.push(c);
            }
        }
    }
    out
}

fn password(login: &Login) -> &str {
    match login {
        Login::Default => DEFAULT_PASSWORD,
        Login::Password(p) => p,
    }
}

fn base(target: &Target) -> String {
    Target {
        scheme: Some(target.scheme.unwrap_or(Scheme::Http)),
        ..target.clone()
    }
    .to_string()
}

fn login_request(http: &reqwest::Client, base: &str, password: &str) -> reqwest::RequestBuilder {
    http.post(format!("{base}/cgi-bin/dologin"))
        .timeout(REQUEST_TIMEOUT)
        .form(&[("P2", password), ("gnkey", GNKEY)])
}

fn update_request(
    http: &reqwest::Client,
    base: &str,
    cookie: &str,
    fields: &Fields,
) -> reqwest::RequestBuilder {
    let mut form: Vec<(&str, &str)> = fields.iter().map(|(k, v)| (*k, v.as_str())).collect();
    form.extend([("gnkey", GNKEY), ("apply", "Apply")]);
    http.post(format!("{base}/cgi-bin/update"))
        .header(COOKIE, cookie)
        .timeout(REQUEST_TIMEOUT)
        .form(&form)
}

/// A logged-in session of the stock web interface at `base`.
struct Stock<'a> {
    http: &'a reqwest::Client,
    base: &'a str,
    cookie: String,
}

impl<'a> Stock<'a> {
    /// Logs in, which ends any other session, a browser's too.
    async fn login(
        http: &'a reqwest::Client,
        base: &'a str,
        password: &str,
    ) -> anyhow::Result<Self> {
        let r = login_request(http, base, password)
            .send()
            .await
            .context("logging in")?;
        let cookie = r
            .headers()
            .get_all(SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .filter_map(|v| v.split(';').next())
            .find(|c| c.starts_with("session_id="))
            .map(str::to_owned);
        let body = r.text().await.context("logging in")?;
        match cookie {
            Some(cookie) => Ok(Stock { http, base, cookie }),
            None if page(&body) == Page::LoginError => Err(PasswordRefused.into()),
            None => bail!("the ATA answered the login with an unexpected page"),
        }
    }

    async fn get(&self, path: &str) -> anyhow::Result<String> {
        let r = self
            .http
            .get(format!("{}{path}", self.base))
            .header(COOKIE, &self.cookie)
            .timeout(REQUEST_TIMEOUT)
            .send()
            .await?;
        if r.status() != StatusCode::OK {
            bail!("HTTP {}", r.status());
        }
        let body = r.text().await?;
        match page(&body) {
            Page::Login | Page::LoginError => bail!("the ATA ended the session"),
            Page::AdminLogin => Err(anyhow::Error::new(PasswordRefused)
                .context("the password is the user password; installing needs the admin password")),
            _ => Ok(body),
        }
    }

    async fn status(&self) -> anyhow::Result<Status> {
        let status = parse_status(
            &self
                .get("/cgi-bin/index")
                .await
                .context("reading the status")?,
        );
        if status.model.is_empty() {
            bail!("the ATA's status page names no model");
        }
        Ok(status)
    }

    async fn fields(&self) -> anyhow::Result<Fields> {
        let html = self
            .get("/cgi-bin/config")
            .await
            .context("reading the Advanced Settings")?;
        read_fields(&html)
    }

    /// Saves `fields` and checks that the ATA took them.
    async fn apply(&self, fields: &Fields) -> anyhow::Result<()> {
        let r = update_request(self.http, self.base, &self.cookie, fields)
            .send()
            .await
            .context("saving the settings")?;
        let body = r.text().await.context("saving the settings")?;
        match page(&body) {
            Page::Busy => bail!("the ATA is busy with its provisioning server; try again later"),
            Page::Login | Page::LoginError => bail!("the ATA ended the session"),
            _ => {}
        }
        let now = self.fields().await?;
        for (name, want) in fields {
            let have = now.iter().find(|(n, _)| n == name).map(|(_, v)| v);
            if have != Some(want) {
                bail!("the ATA did not save {name}={want:?}; it has {have:?}");
            }
        }
        Ok(())
    }

    /// Asks the ATA to restart, which it does once its calls end.  Stock
    /// ends the session first.
    async fn restart(&self) -> anyhow::Result<()> {
        let r = self
            .http
            .get(format!("{}/cgi-bin/rs", self.base))
            .header(COOKIE, &self.cookie)
            .timeout(REQUEST_TIMEOUT)
            .send()
            .await;
        match r {
            Ok(r) => {
                let body = read_page(r, Duration::from_secs(5)).await;
                if matches!(page(&body), Page::Login | Page::LoginError) {
                    bail!("the ATA refused the restart: the session had ended");
                }
            }
            // The ATA can restart before it answers.
            Err(e) => log::warn!("{}: restart: {e}", self.base),
        }
        Ok(())
    }

    /// Uploads `data` as `name` to the firmware page.  Stock answers before
    /// it reads the file, ends the session, and then installs the file, or
    /// ignores it while it provisions.
    async fn upload(&self, name: &str, data: Bytes, progress: &Progress) -> anyhow::Result<()> {
        const CHUNK: usize = 64 * 1024;
        let total = data.len();
        let (sent, mut all_sent) = watch::channel(false);
        let chunks = {
            let progress = progress.clone();
            futures::stream::iter((0..total).step_by(CHUNK).map(move |start| {
                let end = (start + CHUNK).min(total);
                progress.report("Uploading", Some(end as f64 / total as f64));
                if end == total {
                    let _ = sent.send(true);
                }
                Ok::<Bytes, std::io::Error>(data.slice(start..end))
            }))
        };
        let part = reqwest::multipart::Part::stream_with_length(
            reqwest::Body::wrap_stream(chunks),
            total as u64,
        )
        .file_name(name.to_string())
        .mime_str("application/octet-stream")?;
        let form = reqwest::multipart::Form::new().part("firmware_file", part);
        progress.report("Uploading", Some(0.0));
        let send = self
            .http
            .post(format!("{}/cgi-bin/upload_firmware", self.base))
            .header(COOKIE, &self.cookie)
            .multipart(form)
            .send();
        let r = tokio::time::timeout(UPLOAD_TIMEOUT, send)
            .await
            .context("uploading")?
            .context("uploading")?;
        let body = read_page(r, REQUEST_TIMEOUT).await;
        match page(&body) {
            Page::Firmware => bail!(
                "the ATA refused the upload: a call is in progress, or the file is not \
                 named {name}"
            ),
            Page::Login | Page::LoginError => bail!("the ATA ended the session before the upload"),
            _ => {}
        }
        // The reply can come before the file is all sent.
        match tokio::time::timeout(UPLOAD_TIMEOUT, all_sent.wait_for(|s| *s)).await {
            Ok(Ok(_)) => Ok(()),
            _ => bail!("the upload stopped"),
        }
    }
}

/// Reads a page whose script may go on after the page, e.g., to restart
/// the ATA: the page, and the rest of the reply drained in the background
/// so that the connection, and an upload on it, carries on.
async fn read_page(mut r: reqwest::Response, wait: Duration) -> String {
    let mut body = Vec::new();
    let deadline = Instant::now() + wait;
    while !body.windows(7).any(|w| w.eq_ignore_ascii_case(b"</html>")) {
        match tokio::time::timeout_at(deadline, r.chunk()).await {
            Ok(Ok(Some(chunk))) => body.extend_from_slice(&chunk),
            Ok(Ok(None)) | Ok(Err(_)) | Err(_) => break,
        }
    }
    tokio::spawn(async move {
        let drain = async { while let Ok(Some(_)) = r.chunk().await {} };
        let _ = tokio::time::timeout(Duration::from_secs(30 * 60), drain).await;
    });
    String::from_utf8_lossy(&body).into_owned()
}

/// How a wait ended, short of an error.
enum Done {
    /// The ATA runs Open Desk Phone of this version.
    Running(String),
    /// The ATA carried on with stock as though it had not been asked.
    Ignored,
}

/// One installation.
struct Job<'a> {
    net: &'a Net,
    device: &'a Device,
    /// Where the ATA answered before the installation.
    target: Target,
    password: &'a str,
    image: &'a Image,
    progress: Progress,
    cancel: CancellationToken,
    timing: &'a Timing,
    file_port: u16,
    /// `<model>fw.bin`: the name stock asks for.
    file_name: String,
    /// See [`odp_macs`].
    macs: Vec<Mac>,
}

impl Job<'_> {
    async fn login(&self) -> anyhow::Result<Stock<'_>> {
        Stock::login(&self.net.http, &self.device.endpoint, self.password).await
    }

    async fn stock_answers(&self) -> bool {
        let r = self
            .net
            .probe
            .get(format!("{}/", self.device.endpoint))
            .send()
            .await;
        match r {
            Ok(r) => r.text().await.is_ok_and(|b| fingerprint(&b)),
            Err(_) => false,
        }
    }

    async fn run(&self, stock: Stock<'_>) -> anyhow::Result<String> {
        let saved = stock.fields().await?;
        match self.offer().await {
            Ok(offer) => match self.via_server(&stock, offer, &saved).await? {
                Done::Running(v) => return Ok(v),
                Done::Ignored => {}
            },
            Err(e) => {
                log::warn!("{}: serving the firmware: {e}", self.device.endpoint);
                self.progress.report(
                    format!("Cannot serve the firmware ({e}); uploading it"),
                    None,
                );
            }
        }
        self.via_upload().await
    }

    async fn offer(&self) -> Result<Offer, ServeError> {
        let dir = self.device.address.to_string().replace(['.', ':'], "-");
        let path = format!("/odp/{dir}/{}", self.file_name);
        let files = &self.net.files;
        let (host, data) = (self.device.address, self.image.data.clone());
        match files.offer(host, self.file_port, &path, data.clone()).await {
            Err(ServeError::InUse(_)) => files.offer(host, 0, &path, data).await,
            r => r,
        }
    }

    /// Points Upgrade Via at the installer's file server and restarts the
    /// ATA, which fetches the firmware as it starts.
    async fn via_server(
        &self,
        stock: &Stock<'_>,
        offer: Offer,
        saved: &Fields,
    ) -> anyhow::Result<Done> {
        let server = server_path(&offer.url).to_string();
        self.progress
            .report(format!("Setting Upgrade Via to {server}"), None);
        if let Err(e) = stock.apply(&install_fields(&server)).await {
            return Err(self.restored(e, saved).await);
        }
        if self.cancel.is_cancelled() {
            return Err(self.restored(anyhow!("canceled"), saved).await);
        }
        if let Err(e) = stock.restart().await {
            return Err(self.restored(e, saved).await);
        }
        match self.await_fetch(offer).await {
            Ok(Done::Ignored) => {
                if let Err(e) = self.restore(saved).await {
                    log::warn!("{}: restoring the settings: {e:#}", self.device.endpoint);
                }
                Ok(Done::Ignored)
            }
            Ok(done) => Ok(done),
            Err(e) => Err(self.restored(e, saved).await),
        }
    }

    async fn restore(&self, saved: &Fields) -> anyhow::Result<()> {
        self.progress
            .report("Restoring the firmware upgrade settings", None);
        self.login().await?.apply(saved).await
    }

    /// `e`, once the settings are restored, or with what to restore by hand.
    async fn restored(&self, e: anyhow::Error, saved: &Fields) -> anyhow::Error {
        match self.restore(saved).await {
            Ok(()) => e,
            Err(r) => {
                let value = |n| {
                    saved
                        .iter()
                        .find(|(k, _)| *k == n)
                        .map_or("?", |(_, v)| v.as_str())
                };
                let via = match value("P212") {
                    "0" => "TFTP",
                    "1" => "HTTP",
                    "2" => "HTTPS",
                    v => v,
                };
                anyhow!(
                    "{e:#}; restoring the settings failed ({r:#}): set Upgrade Via back to {via} \
                     and Firmware Server Path to {:?}",
                    value("P192")
                )
            }
        }
    }

    /// Waits for the ATA to restart and fetch the firmware, and then for
    /// Open Desk Phone.
    async fn await_fetch(&self, mut offer: Offer) -> anyhow::Result<Done> {
        enum Stage {
            Restarting,
            Booting(Instant),
            Back(Instant),
            Fetching(Instant),
            Took(Instant),
        }
        let t = self.timing;
        let start = Instant::now();
        let port = offer.url.rsplit_once(':').map_or("", |(_, p)| p);
        let port = port.split('/').next().unwrap_or_default().to_string();
        let mut stage = Stage::Restarting;
        let mut misses = 0;
        let mut finder = Finder::default();
        let mut tick = tokio::time::interval(t.poll);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        self.progress
            .report("Restarting; the ATA waits for its calls to end", None);
        loop {
            tokio::select! {
                () = self.cancel.cancelled() => match stage {
                    Stage::Took(_) => bail!("canceled while the ATA installs; it finishes by itself"),
                    _ => bail!("canceled"),
                },
                f = offer.fetch() => match f {
                    Fetch::Sending { sent, total, .. } => {
                        if !matches!(stage, Stage::Fetching(_) | Stage::Took(_)) {
                            stage = Stage::Fetching(Instant::now());
                        }
                        if matches!(stage, Stage::Fetching(_)) {
                            self.progress.report(
                                "The ATA fetches the firmware",
                                Some(sent as f64 / total.max(1) as f64),
                            );
                        }
                    }
                    Fetch::Sent { .. } => {
                        stage = Stage::Took(Instant::now());
                        self.progress.report(
                            "The ATA writes the firmware; Open Desk Phone starts in about two minutes",
                            None,
                        );
                    }
                    Fetch::Missing { path, .. } if matches!(stage, Stage::Took(_)) => bail!(
                        "stock refused the firmware: after fetching {}, the ATA asked for {path}",
                        self.file_name
                    ),
                    Fetch::Missing { peer, path } => {
                        log::info!("{}: {peer} asked for {path}", self.device.endpoint);
                    }
                },
                _ = tick.tick() => match stage {
                    Stage::Restarting => {
                        if self.stock_answers().await {
                            misses = 0;
                            if start.elapsed() > t.restart {
                                bail!(
                                    "the ATA did not restart within {} minutes; it restarts once its calls end",
                                    t.restart.as_secs() / 60
                                );
                            }
                        } else {
                            misses += 1;
                            if misses >= 2 {
                                stage = Stage::Booting(Instant::now());
                                self.progress.report("The ATA restarts and checks for new firmware", None);
                            }
                        }
                    }
                    Stage::Booting(since) => {
                        if self.stock_answers().await {
                            stage = Stage::Back(Instant::now());
                            self.progress.report(
                                format!("Waiting for the ATA to fetch the firmware from port {port}"),
                                None,
                            );
                        } else if since.elapsed() > 2 * t.fetch {
                            bail!("the ATA did not come back after restarting");
                        }
                    }
                    Stage::Back(since) => {
                        if since.elapsed() > t.fetch {
                            self.progress.report(
                                format!(
                                    "The ATA did not fetch the firmware; a firewall may block port {port}.  Uploading it instead"
                                ),
                                None,
                            );
                            return Ok(Done::Ignored);
                        }
                    }
                    Stage::Fetching(since) => {
                        if since.elapsed() > t.odp {
                            bail!("the ATA stopped fetching the firmware");
                        }
                    }
                    Stage::Took(at) => {
                        if let Some(v) = finder.look(self).await {
                            return Ok(Done::Running(v));
                        }
                        if at.elapsed() > t.odp {
                            bail!(finder.timeout(t.odp));
                        }
                    }
                },
            }
        }
    }

    /// Uploads the firmware once stock's startup provisioning is done, and
    /// again while stock ignores the upload.
    async fn via_upload(&self) -> anyhow::Result<String> {
        if self.image.data.len() > UPLOAD_LIMIT {
            bail!(
                "the firmware is larger than the {} KiB that the stock upload takes",
                UPLOAD_LIMIT / 1024
            );
        }
        for attempt in 1..=self.timing.uploads {
            let stock = self.settled().await?;
            tokio::select! {
                r = stock.upload(&self.file_name, self.image.data.clone(), &self.progress) => r?,
                () = self.cancel.cancelled() => bail!("canceled"),
            }
            match self.await_upload().await? {
                Done::Running(v) => return Ok(v),
                Done::Ignored if attempt < self.timing.uploads => self.progress.report(
                    "The ATA ignored the upload, as stock does while it provisions; uploading again",
                    None,
                ),
                Done::Ignored => {}
            }
        }
        bail!(
            "the ATA did not install the firmware after {} uploads; stock installs only once its \
             WAN port has an address and no provisioning runs",
            self.timing.uploads
        )
    }

    /// Logs in once the ATA has been up for [`Timing::settle`].
    async fn settled(&self) -> anyhow::Result<Stock<'_>> {
        let deadline = Instant::now() + self.timing.settle + self.timing.restart;
        loop {
            let stock = match self.login().await {
                Ok(s) => s,
                Err(e) if e.is::<PasswordRefused>() => return Err(e),
                Err(e) if Instant::now() < deadline => {
                    log::debug!("{}: {e:#}", self.device.endpoint);
                    self.wait(self.timing.poll).await?;
                    continue;
                }
                Err(e) => return Err(e),
            };
            let status = stock.status().await?;
            if status.wan_address.is_empty() {
                bail!(NO_WAN);
            }
            let up = status.uptime.unwrap_or(self.timing.settle);
            if up >= self.timing.settle {
                return Ok(stock);
            }
            let left = (self.timing.settle - up).as_secs();
            self.progress.report(
                format!(
                    "Waiting {}:{:02} for stock to finish provisioning; until then, it ignores uploads",
                    left / 60,
                    left % 60
                ),
                None,
            );
            self.wait(self.timing.poll).await?;
        }
    }

    async fn wait(&self, d: Duration) -> anyhow::Result<()> {
        tokio::select! {
            () = tokio::time::sleep(d) => Ok(()),
            () = self.cancel.cancelled() => bail!("canceled"),
        }
    }

    /// After an upload: waits for Open Desk Phone, or for
    /// [`Timing::upload_effect`] of stock carrying on.
    async fn await_upload(&self) -> anyhow::Result<Done> {
        let start = Instant::now();
        let mut gone = false;
        let mut finder = Finder::default();
        self.progress.report(
            "The ATA writes the firmware; Open Desk Phone starts in about two minutes",
            None,
        );
        loop {
            tokio::select! {
                () = tokio::time::sleep(self.timing.poll) => {}
                () = self.cancel.cancelled() => bail!("canceled; the ATA may still install the upload"),
            }
            if !gone {
                if self.stock_answers().await {
                    if start.elapsed() > self.timing.upload_effect {
                        return Ok(Done::Ignored);
                    }
                    continue;
                }
                gone = true;
            }
            if let Some(v) = finder.look(self).await {
                return Ok(Done::Running(v));
            }
            if start.elapsed() > self.timing.odp {
                bail!(finder.timeout(self.timing.odp));
            }
        }
    }

    /// Open Desk Phone on this ATA: its hostname names one of the ATA's
    /// MACs, or the neighbor table gives its address one.
    fn ours(&self, d: &Device) -> bool {
        let named = d.hostname.as_ref().is_some_and(|h| {
            self.macs
                .iter()
                .any(|m| *h == opendeskphone_state::hostname(self.image.model.name, m.into_array()))
        });
        named || neighbors::mac_of(d.address).is_some_and(|m| self.macs.contains(&m))
    }
}

/// Looks for Open Desk Phone at the ATA's address, at each address the
/// neighbor table gives one of the ATA's MACs, and, now and then, across
/// the ATA's subnet.
#[derive(Default)]
struct Finder {
    swept: Option<Instant>,
    /// The version Open Desk Phone last answered with, when not the
    /// image's.
    seen: Option<String>,
}

impl Finder {
    async fn look(&mut self, job: &Job<'_>) -> Option<String> {
        let odp = OpenDeskPhone;
        let mut found = Vec::new();
        let open = job.target.port.map_or(vec![80, 443], |p| vec![p]);
        found.extend(odp.detect(job.net, &job.target, &open).await);
        for (host, mac) in neighbors::table() {
            if host != job.device.address && job.macs.contains(&mac) {
                let t = Target {
                    host,
                    port: None,
                    scheme: None,
                };
                found.extend(odp.detect(job.net, &t, &[80, 443]).await);
            }
        }
        if self.swept.is_none_or(|s| s.elapsed() > job.timing.sweep)
            && let Some(subnet) = local_subnet(job.device.address)
        {
            self.swept = Some(Instant::now());
            job.progress
                .report("Looking for the ATA's address under Open Desk Phone", None);
            found.extend(sweep(job, &subnet).await);
        }
        for d in found.into_iter().filter(|d| job.ours(d)) {
            let version = d.version.clone().unwrap_or_default();
            if job
                .image
                .version
                .is_none_or(|v| d.firmware_version() == Some(v))
            {
                log::info!(
                    "{}: Open Desk Phone {version} at {}",
                    job.device.endpoint,
                    d.endpoint
                );
                return Some(version);
            }
            if self.seen.as_ref() != Some(&version) {
                job.progress.report(
                    format!("Open Desk Phone {version} answers at {}", d.endpoint),
                    None,
                );
                self.seen = Some(version);
            }
        }
        None
    }

    fn timeout(&self, after: Duration) -> String {
        let minutes = after.as_secs() / 60;
        match &self.seen {
            Some(v) => format!("the ATA still runs Open Desk Phone {v} after {minutes} minutes"),
            None => format!("Open Desk Phone did not answer within {minutes} minutes"),
        }
    }
}

/// The scanned subnet of the interface that reaches `host`.
fn local_subnet(host: std::net::IpAddr) -> Option<discovery::Subnet> {
    let std::net::IpAddr::V4(v4) = host else {
        return None;
    };
    discovery::local_subnets()
        .ok()?
        .into_iter()
        .find(|s| s.net.contains(&v4))
}

async fn sweep(job: &Job<'_>, subnet: &discovery::Subnet) -> Vec<Device> {
    let families: Vec<Arc<dyn Family>> = vec![Arc::new(OpenDeskPhone)];
    let targets = discovery::hosts(subnet, &discovery::own_addresses());
    let found = std::sync::Mutex::new(Vec::new());
    discovery::scan(job.net, &families, targets, 128, &job.cancel, &|e| {
        if let ScanEvent::Found(d) = e {
            found.lock().unwrap().push(d);
        }
    })
    .await;
    found.into_inner().unwrap()
}

#[async_trait]
impl Family for GrandstreamStock {
    fn id(&self) -> &'static str {
        ID
    }

    fn ports(&self) -> &'static [u16] {
        &[80]
    }

    async fn detect(&self, net: &Net, target: &Target, _open: &[u16]) -> Option<Device> {
        let base = base(target);
        let r = net.probe.get(format!("{base}/")).send().await.ok()?;
        if r.status() != StatusCode::OK {
            return None;
        }
        let body = r.text().await.ok()?;
        fingerprint(&body).then(|| Device {
            family: ID,
            address: target.host,
            endpoint: base,
            model: String::new(),
            firmware: Firmware::Stock,
            version: None,
            mac: neighbors::mac_of(target.host).map(|m| m.to_string()),
            hostname: None,
            blocked: None,
            warning: None,
        })
    }

    fn detect_mac(&self, target: &Target, mac: Mac) -> Option<Device> {
        (mac.as_bytes()[..3] == OUI).then(|| Device {
            family: ID,
            address: target.host,
            endpoint: base(target),
            model: String::new(),
            firmware: Firmware::Stock,
            version: None,
            mac: Some(mac.to_string()),
            hostname: None,
            blocked: Some(UNREACHABLE.into()),
            warning: None,
        })
    }

    async fn check_credentials(&self, _: &Net, _: &Device, _: &Login) -> CredentialCheck {
        CredentialCheck::Unchecked("a login ends any browser session on the ATA".into())
    }

    async fn identify(&self, net: &Net, device: &Device, login: &Login) -> anyhow::Result<Device> {
        let stock = Stock::login(&net.http, &device.endpoint, password(login)).await?;
        let status = stock.status().await?;
        let model = gs_model(&status.model).map_or(status.model.clone(), |m| m.name.into());
        let mac = status.device_mac.or(status.macs.first().copied());
        Ok(Device {
            model,
            version: Some(status.version),
            mac: mac.map(|m| m.to_string()).or(device.mac.clone()),
            ..device.clone()
        })
    }

    /// Stock names the model only on the status page, behind the login;
    /// the login page and the other pages are the same on each model.
    fn unknown_model(&self) -> &'static str {
        "Grandstream"
    }

    fn install_notice(&self) -> Option<&'static str> {
        Some("Logging in to a stock Grandstream ATA ends any browser session open on the ATA.")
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
            ..
        } = job;
        let model = gs_model(image.model.name)
            .ok_or_else(|| anyhow!("the {} is not a Grandstream ATA", image.model.name))?;
        let target = discovery::parse_target(&device.endpoint).await?;
        progress.report("Logging in", None);
        let stock = Stock::login(&net.http, &device.endpoint, password(login)).await?;
        let status = stock.status().await?;
        if !force && gs_model(&status.model) != Some(model) {
            bail!(
                "the image is for the {}, and the ATA is a {}",
                model.name,
                status.model
            );
        }
        if status.wan_address.is_empty() {
            bail!(NO_WAN);
        }
        let arp = device.mac.as_deref().and_then(|m| m.parse().ok());
        let job = Job {
            net,
            device,
            target,
            password: password(login),
            image,
            progress,
            cancel,
            timing: &self.timing,
            file_port: self.file_port,
            file_name: model.file_name(),
            macs: odp_macs(&status, arp),
        };
        job.run(stock).await
    }
}

#[cfg(test)]
pub(crate) mod fake;

#[cfg(test)]
mod tests {
    use super::*;

    const LOGIN: &str = r#"<html><head><title>Grandstream Device Configuration</title></head>
<body><form action="/cgi-bin/dologin" method="post" name="loginForm">
<input name="P2" type=password size=30 maxlength=30>
<input type="submit" name="Login" value="Login"><input name="gnkey" type=hidden value=0b82>
</form></body></html>"#;

    #[test]
    fn fingerprints_the_login_page() {
        assert!(fingerprint(LOGIN));
        assert_eq!(page(LOGIN), Page::Login);
        assert!(!fingerprint(
            "<html><head><title>Digium Phone Settings</title></head></html>"
        ));
        assert!(!fingerprint(&LOGIN.replace("value=0b82", "value=0000")));
        assert!(!fingerprint(&LOGIN.replace("Grandstream", "Other")));
    }

    #[test]
    fn reads_reply_pages() {
        let err = LOGIN.replace(r#"name="loginForm""#, r#"name="loginErrForm""#);
        assert_eq!(page(&err), Page::LoginError);
        let admin = LOGIN.replace("/cgi-bin/dologin", "doadminlogin");
        assert_eq!(page(&admin), Page::AdminLogin);
        assert_eq!(
            page(r#"<form name="form1" action="upload_firmware" method="post"></form>"#),
            Page::Firmware
        );
        assert_eq!(
            page("<td>The device is busy now. Please access it later.</td>"),
            Page::Busy
        );
        assert_eq!(page("<td>The device is rebooting now...</td>"), Page::Other);
    }

    fn status_page(mac: &str, uptime: &str) -> String {
        format!(
            r#"<table><tr><td align=right><b>MAC Address: </b></td><td>&nbsp; {mac} </td></tr>
<tr><td align=right><b>WAN IP Address: </b></td><td>&nbsp; 192.0.2.5 </td></tr>
<tr><td align=right><b>Product Model: </b></td><td>&nbsp; HT502 </td></tr>
<tr><td align=right><b>Software Version: </b></td><td>&nbsp; Program -- 1.0.0.2
&nbsp;&nbsp;&nbsp;Bootloader -- 1.0.0.1 &nbsp;&nbsp;&nbsp;Core -- 1.0.0.2</td></tr>
<tr><td align=right><b>System Up Time: </b></td><td>&nbsp; {uptime} </td></tr></table>"#
        )
    }

    #[test]
    fn reads_the_status_page() {
        let router = status_page(
            "WAN-- 00:0B:82:00:00:02 &nbsp;&nbsp; LAN-- 00:0B:82:00:00:01&nbsp(<B>Device MAC</B>)",
            "10:14:39 up 3 min",
        );
        let s = parse_status(&router);
        let lan: Mac = "00:0B:82:00:00:01".parse().unwrap();
        let wan: Mac = "00:0B:82:00:00:02".parse().unwrap();
        assert_eq!(
            s,
            Status {
                model: "HT502".into(),
                version: "1.0.0.2".into(),
                device_mac: Some(lan),
                macs: vec![wan, lan],
                wan_address: "192.0.2.5".into(),
                uptime: Some(Duration::from_secs(180)),
            }
        );
        assert_eq!(odp_macs(&s, Some(wan)), vec![lan]);

        let bridge = parse_status(&status_page("00:0B:82:00:00:02", "10:14:39 up  1:05"));
        assert_eq!(bridge.device_mac, None);
        assert_eq!(bridge.uptime, Some(Duration::from_secs(3900)));
        assert_eq!(odp_macs(&bridge, Some(wan)), vec![lan, wan]);
    }

    #[test]
    fn reads_uptimes() {
        let up = |s| parse_uptime(s).map(|d| d.as_secs());
        assert_eq!(up(" 10:14:39 up 0 min"), Some(0));
        assert_eq!(up(" 10:14:39 up 1 day"), Some(86400));
        assert_eq!(up(" 10:14:39 up 3 days"), Some(3 * 86400));
        assert_eq!(up(""), None);
    }

    #[test]
    fn reads_the_upgrade_fields() {
        let html = r#"<form action="update" method="post">
<input type=radio name="P212" value=0 > TFTP <input type=radio name="P212" value=1 checked> HTTP
<input type=text name="P192" value="fm.grandstream.com/gs          " maxlength=128>
<input type=text name="P232" value="" maxlength=32><input type=text name="P233" value="">
<input type=radio name="P238" value=0 checked><input type=radio name="P238" value=1>
<input type=radio name="P145" value=0><input type=radio name="P145" value=1>
</form>"#;
        let fields = read_fields(html).unwrap();
        let get = |n| {
            fields
                .iter()
                .find(|(k, _)| *k == n)
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(get("P212"), Some("1"));
        assert_eq!(get("P192"), Some("fm.grandstream.com/gs"));
        assert_eq!(get("P232"), Some(""));
        assert_eq!(get("P238"), Some("0"));
        assert_eq!(get("P145"), None);
        assert!(read_fields("<form></form>").is_err());
    }

    #[test]
    fn builds_requests() {
        let http = reqwest::Client::new();
        let base = "http://192.0.2.5";
        let login = login_request(&http, base, "a&b").build().unwrap();
        assert_eq!(login.url().as_str(), "http://192.0.2.5/cgi-bin/dologin");
        assert_eq!(
            login.body().and_then(|b| b.as_bytes()),
            Some(&b"P2=a%26b&gnkey=0b82"[..])
        );

        let url = "http://192.0.2.10:8088/odp/192-0-2-5/ht502fw.bin";
        assert_eq!(server_path(url), "192.0.2.10:8088/odp/192-0-2-5");
        let fields = install_fields(server_path(url));
        let update = update_request(&http, base, "session_id=abc", &fields)
            .build()
            .unwrap();
        assert_eq!(update.method(), reqwest::Method::POST);
        assert_eq!(update.url().as_str(), "http://192.0.2.5/cgi-bin/update");
        assert_eq!(update.headers()[COOKIE], "session_id=abc");
        assert_eq!(
            update.body().and_then(|b| b.as_bytes()),
            Some(
                &b"P212=1&P192=192.0.2.10%3A8088%2Fodp%2F192-0-2-5&P232=&P233=&P238=0&P145=0\
                   &gnkey=0b82&apply=Apply"[..]
            )
        );
    }

    #[test]
    fn recognizes_models_and_macs() {
        assert_eq!(gs_model("HT-502"), Some(gs::HT502));
        assert_eq!(gs_model(" GXW4008 "), Some(gs::GXW4008));
        assert_eq!(gs_model("HT802"), None);

        let t = Target {
            host: [192, 0, 2, 5].into(),
            port: None,
            scheme: None,
        };
        let family = GrandstreamStock::default();
        let ata = family
            .detect_mac(&t, "00:0B:82:12:34:57".parse().unwrap())
            .unwrap();
        assert_eq!(ata.endpoint, "http://192.0.2.5");
        assert!(
            ata.blocked
                .unwrap()
                .starts_with("Web access from the WAN port is off\n")
        );
        assert!(
            family
                .detect_mac(&t, "00:0F:D3:12:34:57".parse().unwrap())
                .is_none()
        );
    }
}

#[cfg(test)]
mod e2e {
    use std::sync::Mutex;

    use opendeskphone_state::FirmwareVersion;

    use super::fake::{self, Fake, Options};
    use super::*;
    use crate::model::Model;

    fn family() -> GrandstreamStock {
        GrandstreamStock {
            timing: Timing {
                poll: Duration::from_millis(50),
                restart: Duration::from_secs(5),
                fetch: Duration::from_secs(1),
                upload_effect: Duration::from_millis(700),
                odp: Duration::from_secs(5),
                sweep: Duration::from_secs(3600),
                ..Timing::default()
            },
            file_port: 0,
        }
    }

    fn image() -> Image {
        Image {
            file_name: "odp.bin".into(),
            model: Model::find("HT502").unwrap(),
            version: Some(FirmwareVersion::new(3, 3, 0)),
            data: (0..300_000u32)
                .map(|i| (i * 7) as u8)
                .collect::<Vec<_>>()
                .into(),
        }
    }

    async fn found(fake: &Fake, net: &Net, login: &Login) -> anyhow::Result<Device> {
        let target = Target {
            host: [127, 0, 0, 1].into(),
            port: Some(fake.port),
            scheme: None,
        };
        let family = family();
        let device = family.detect(net, &target, &[fake.port]).await.unwrap();
        assert_eq!(device.model, "");
        assert_eq!(device.firmware, Firmware::Stock);
        family.identify(net, &device, login).await
    }

    async fn install(
        net: &Net,
        device: &Device,
        image: &Image,
    ) -> (anyhow::Result<String>, Vec<String>) {
        let steps = Arc::new(Mutex::new(Vec::new()));
        let progress = {
            let steps = steps.clone();
            Progress::new(move |s| steps.lock().unwrap().push(s.stage))
        };
        let r = family()
            .install(Install {
                net,
                device,
                login: &Login::Default,
                image,
                images: &crate::fake::images(),
                progress,
                cancel: CancellationToken::new(),
                force: false,
            })
            .await;
        let steps = steps.lock().unwrap().clone();
        (r, steps)
    }

    #[tokio::test]
    async fn installs_through_upgrade_via() {
        let options = Options {
            fetch_at_boot: true,
            ..Default::default()
        };
        let fake = Fake::start(options, "3.3.0").await;
        let net = Net::new(Duration::from_millis(500)).unwrap();
        let device = found(&fake, &net, &Login::Default).await.unwrap();
        assert_eq!(device.model, "HT502");
        assert_eq!(device.version.as_deref(), Some("1.0.0.2"));

        let image = image();
        let (r, steps) = install(&net, &device, &image).await;
        assert_eq!(r.unwrap(), "3.3.0", "{steps:?}");
        assert!(
            steps.iter().any(|s| s == "The ATA fetches the firmware"),
            "{steps:?}"
        );
        let s = fake.state.lock().unwrap();
        assert_eq!(s.firmware.as_ref(), Some(&image.data));
        assert_eq!(s.uploads, 0);
        let p192 = &s.settings["P192"];
        assert!(
            p192.starts_with("127.0.0.1:") && p192.ends_with("/odp/127-0-0-1"),
            "{p192}"
        );
        for (k, v) in [
            ("P212", "1"),
            ("P232", ""),
            ("P233", ""),
            ("P238", "0"),
            ("P145", "0"),
        ] {
            assert_eq!(s.settings[k], v, "{k}");
        }
    }

    #[tokio::test]
    async fn uploads_when_the_ata_does_not_fetch() {
        let options = Options {
            ignored_uploads: 1,
            ..Default::default()
        };
        let fake = Fake::start(options, "3.3.0").await;
        let net = Net::new(Duration::from_millis(500)).unwrap();
        let device = found(&fake, &net, &Login::Default).await.unwrap();

        let image = image();
        let (r, steps) = install(&net, &device, &image).await;
        assert_eq!(r.unwrap(), "3.3.0", "{steps:?}");
        assert!(
            steps.iter().any(|s| s.contains("ignored the upload")),
            "{steps:?}"
        );
        let s = fake.state.lock().unwrap();
        assert_eq!(s.uploads, 2);
        assert_eq!(s.settings, fake::original_settings());
        let body = s.firmware.as_ref().unwrap();
        assert!(body.windows(image.data.len()).any(|w| w == &image.data[..]));
    }

    #[tokio::test]
    async fn restores_the_settings_when_the_restart_fails() {
        let options = Options {
            refuse_restart: true,
            ..Default::default()
        };
        let fake = Fake::start(options, "3.3.0").await;
        let net = Net::new(Duration::from_millis(500)).unwrap();
        let device = found(&fake, &net, &Login::Default).await.unwrap();

        let (r, steps) = install(&net, &device, &image()).await;
        let e = r.unwrap_err();
        assert!(format!("{e:#}").contains("refused the restart"), "{e:#}");
        assert!(
            steps.iter().any(|s| s.starts_with("Restoring")),
            "{steps:?}"
        );
        assert_eq!(
            fake.state.lock().unwrap().settings,
            fake::original_settings()
        );
    }

    #[tokio::test]
    async fn reports_a_refused_password() {
        let fake = Fake::start(Options::default(), "3.3.0").await;
        let net = Net::new(Duration::from_millis(500)).unwrap();
        let e = found(&fake, &net, &Login::Password("wrong".into()))
            .await
            .unwrap_err();
        assert!(e.is::<PasswordRefused>(), "{e:#}");
    }
}
