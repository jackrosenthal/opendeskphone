//! Digium phones that run the stock firmware.  Their web server (lighttpd)
//! says what the phone is at `prefetch.cgi`, behind HTTP Digest on the
//! D60, D62, and D65, and takes a firmware image at `update_firmware.cgi`
//! without a login.  The D80 ([`crate::d80`]) has the same web server, and
//! installs another way.

use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use async_trait::async_trait;
use dpma_proto::xml;
use opendeskphone_recovery::migrate;
use opendeskphone_state::FirmwareVersion;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, SERVER, WWW_AUTHENTICATE};
use reqwest::{Method, StatusCode};

use crate::family::{
    CredentialCheck, Device, Family, Firmware, Install, Login, Net, PasswordRefused, Scheme, Target,
};
use crate::image::Image;
use crate::model::Model;
use crate::neighbors;

pub struct DigiumStock;

const ID: &str = "digium";
const SERVER_TAG: &str = "Lighttpd | TextDriven";
const TITLE: &str = "<title>Digium Phone Settings</title>";
/// The web login, HTTP Digest: the one user and the factory password.
const USER: &str = "admin";
const DEFAULT_PASSWORD: &str = "789";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// The longest the phone takes to receive and check an image.
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const PREFETCH: &str = "/cgi-bin/prefetch.cgi";
const FETCH: &str = "/cgi-bin/fetch.cgi";
const UPDATE_FIRMWARE: &str = "/cgi-bin/update_firmware.cgi";
const PROVISIONED: &str = "its PBX may install stock firmware again";

/// What a stock phone's web server says about the phone.
#[derive(Debug, PartialEq)]
pub(crate) struct Stock {
    pub address: IpAddr,
    /// The web server, e.g., `http://192.0.2.5`.
    pub base: String,
    /// As the phone names its model, e.g., `D60`.
    pub model: Option<String>,
    /// As the phone gives the version, e.g., `2_9_28`.
    pub version: Option<String>,
}

impl Stock {
    pub fn is(&self, model: &str) -> bool {
        self.model
            .as_deref()
            .is_some_and(|m| m.eq_ignore_ascii_case(model))
    }

    pub fn device(self, family: &'static str, provisioned: bool) -> Device {
        Device {
            family,
            address: self.address,
            endpoint: self.base,
            model: self
                .model
                .map(|m| Model::find(&m).map_or(m, |known| known.name.into()))
                .unwrap_or_default(),
            firmware: Firmware::Stock,
            version: self.version.map(|v| v.replace('_', ".")),
            // The stock CGIs leave out the MAC address, even behind the login.
            mac: neighbors::mac_of(self.address).map(|m| m.to_string()),
            hostname: None,
            blocked: None,
            warning: provisioned.then(|| PROVISIONED.into()),
        }
    }
}

/// Recognizes a stock phone's web server at `target` and asks the server
/// what the phone is, with `login` when the phone asks for one.
pub(crate) async fn probe(
    net: &Net,
    target: &Target,
    open: &[u16],
    login: Option<&Login>,
) -> Option<Stock> {
    let base = base(target, open)?;
    if !answers(net, &base).await {
        return None;
    }
    let (model, version) = match prefetch(net, &base, login).await {
        Ok(r) if r.status == StatusCode::OK => read_prefetch(&r.body),
        Ok(r) => {
            log::debug!("{base}: prefetch: HTTP {}", r.status);
            (None, None)
        }
        Err(e) => {
            log::debug!("{base}: prefetch: {e:#}");
            (None, None)
        }
    };
    Some(Stock {
        address: target.host,
        base,
        model,
        version,
    })
}

async fn prefetch(net: &Net, base: &str, login: Option<&Login>) -> anyhow::Result<Reply> {
    let web = Web {
        http: &net.http,
        base,
        password: login.map(password),
    };
    web.post(PREFETCH, String::new()).await
}

fn password(login: &Login) -> &str {
    match login {
        Login::Default => DEFAULT_PASSWORD,
        Login::Password(p) => p,
    }
}

/// Whether the stock web server answers at `base`.
pub(crate) async fn answers(net: &Net, base: &str) -> bool {
    let Ok(r) = net.probe.get(format!("{base}/")).send().await else {
        return false;
    };
    let server = r
        .headers()
        .get(SERVER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let body = r.text().await.unwrap_or_default();
    is_stock(server.as_deref(), &body)
}

fn is_stock(server: Option<&str>, body: &str) -> bool {
    server == Some(SERVER_TAG) && body.contains(TITLE)
}

/// The stock web server: HTTP, on port 80 or the port the user named.
fn base(target: &Target, open: &[u16]) -> Option<String> {
    if target.scheme == Some(Scheme::Https) || (target.port.is_none() && !open.contains(&80)) {
        return None;
    }
    let t = Target {
        scheme: Some(Scheme::Http),
        ..target.clone()
    };
    Some(t.to_string())
}

/// The model and the version that `prefetch.cgi` gives.
fn read_prefetch(doc: &str) -> (Option<String>, Option<String>) {
    let model = setting(doc, "phone_model").filter(|m| !m.is_empty() && m != "unknown");
    // The running firmware's element has no model; a configuration's
    // firmware entries have one.
    let version = xml::tags(doc, "firmware")
        .into_iter()
        .find(|t| xml::attr(t, "model").is_none())
        .and_then(|t| xml::attr(t, "version"));
    (model, version)
}

fn setting(doc: &str, id: &str) -> Option<String> {
    xml::tags(doc, "setting")
        .into_iter()
        .find(|t| xml::attr(t, "id").as_deref() == Some(id))
        .and_then(|t| xml::attr(t, "value"))
}

/// Whether the phone's configuration, from `fetch.cgi`, looks provisioned
/// by a PBX through DPMA: the configuration names firmware for the model,
/// or a DPMA server's environment.
fn provisioned(doc: &str, model: &str) -> bool {
    let firmware = ["firmware", "public_firmware"]
        .into_iter()
        .flat_map(|name| xml::tags(doc, name))
        .any(|t| xml::attr(t, "model").is_some_and(|m| m.eq_ignore_ascii_case(model)));
    let environment = setting(doc, "server_environment")
        .is_some_and(|e| matches!(e.as_str(), "DPMA" | "Switchvox"));
    firmware || environment
}

/// Whether the phone looks provisioned by a PBX.  A phone that refuses
/// `login` does not look provisioned.
pub(crate) async fn check_provisioned(net: &Net, base: &str, model: &str, login: &Login) -> bool {
    match Web::new(&net.http, base, login)
        .post(FETCH, String::new())
        .await
    {
        Ok(r) if r.status == StatusCode::OK => provisioned(&r.body, model),
        Ok(r) => {
            log::debug!("{base}: fetch: HTTP {}", r.status);
            false
        }
        Err(e) => {
            log::debug!("{base}: fetch: {e:#}");
            false
        }
    }
}

/// A stock phone's web server at `base`, with the password to log in with
/// when the phone asks.
pub(crate) struct Web<'a> {
    pub http: &'a reqwest::Client,
    pub base: &'a str,
    pub password: Option<&'a str>,
}

pub(crate) struct Reply {
    pub status: StatusCode,
    pub body: String,
}

impl<'a> Web<'a> {
    pub fn new(http: &'a reqwest::Client, base: &'a str, login: &'a Login) -> Self {
        Web {
            http,
            base,
            password: Some(password(login)),
        }
    }

    /// POSTs `body` as the stock pages do, as `application/xml`.
    pub async fn post(&self, path: &str, body: String) -> anyhow::Result<Reply> {
        self.send(Method::POST, path, body).await
    }

    pub async fn get(&self, path: &str) -> anyhow::Result<Reply> {
        self.send(Method::GET, path, String::new()).await
    }

    async fn send(&self, method: Method, path: &str, body: String) -> anyhow::Result<Reply> {
        let request = |auth: Option<String>| {
            let mut b = self
                .http
                .request(method.clone(), format!("{}{path}", self.base))
                .timeout(REQUEST_TIMEOUT);
            if method == Method::POST {
                b = b.header(CONTENT_TYPE, "application/xml").body(body.clone());
            }
            if let Some(a) = auth {
                b = b.header(AUTHORIZATION, a);
            }
            b
        };
        let mut r = request(None).send().await?;
        let prompt = r
            .headers()
            .get(WWW_AUTHENTICATE)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| digest_auth::parse(v).ok());
        if let (StatusCode::UNAUTHORIZED, Some(mut prompt), Some(password)) =
            (r.status(), prompt, self.password)
        {
            let context = digest_auth::AuthContext::new_with_method(
                USER,
                password,
                path,
                None::<&[u8]>,
                digest_auth::HttpMethod::from(method.as_str()),
            );
            let auth = prompt.respond(&context)?;
            r = request(Some(auth.to_header_string())).send().await?;
        }
        Ok(Reply {
            status: r.status(),
            body: r.text().await?,
        })
    }
}

async fn with_provisioned(net: &Net, stock: Stock, login: &Login) -> Device {
    let provisioned = match &stock.model {
        Some(m) => check_provisioned(net, &stock.base, m, login).await,
        None => false,
    };
    stock.device(ID, provisioned)
}

/// The `<status>` of a CGI's answer: 1 for success, an error's number
/// otherwise.
pub(crate) fn status(body: &str) -> Option<i32> {
    let start = body.find("<status>")? + "<status>".len();
    let len = body[start..].find("</status>")?;
    body[start..start + len].trim().parse().ok()
}

/// What `update_firmware.cgi`'s error numbers mean.
fn upload_error(status: i32) -> String {
    let why = match status.abs() {
        101 => "the phone received no file",
        102 => "the phone does not take the file as firmware",
        103 => "the phone cannot tell its own model",
        104 => "the phone could not process the image",
        105 => "the image is for another model",
        106 => "the phone could not write the image",
        _ => "the phone refused the image",
    };
    format!("{why} (status {status})")
}

/// The version of `image`, which must be for the device's model unless
/// `force`.  The stock firmware is sent only images that the installer has
/// read.
pub(crate) fn image_version(
    device: &Device,
    image: &Image,
    force: bool,
) -> anyhow::Result<FirmwareVersion> {
    if !force && !image.model.name.eq_ignore_ascii_case(&device.model) {
        bail!(
            "the image is for the {}, and the phone is a {}",
            image.model.name,
            device.model
        );
    }
    image
        .version
        .ok_or_else(|| anyhow!("the installer cannot read the image's version"))
}

#[async_trait]
impl Family for DigiumStock {
    fn id(&self) -> &'static str {
        ID
    }

    fn ports(&self) -> &'static [u16] {
        &[80]
    }

    async fn detect(&self, net: &Net, target: &Target, open: &[u16]) -> Option<Device> {
        let stock = probe(net, target, open, Some(&Login::Default)).await?;
        if stock.is(migrate::MODEL) {
            return None;
        }
        Some(with_provisioned(net, stock, &Login::Default).await)
    }

    /// Installing needs no login, and naming the model needs one on the
    /// D60, D62, and D65.
    async fn check_credentials(
        &self,
        net: &Net,
        device: &Device,
        login: &Login,
    ) -> CredentialCheck {
        if !device.model.is_empty() {
            return CredentialCheck::Works(device.clone());
        }
        match prefetch(net, &device.endpoint, Some(login)).await {
            Ok(r) if r.status == StatusCode::OK => CredentialCheck::Works(device.clone()),
            Ok(r) if r.status == StatusCode::UNAUTHORIZED => CredentialCheck::Refused,
            Ok(r) => CredentialCheck::Unknown(format!("HTTP {}", r.status)),
            Err(e) => CredentialCheck::Unknown(format!("{e:#}")),
        }
    }

    async fn identify(&self, net: &Net, device: &Device, login: &Login) -> anyhow::Result<Device> {
        let r = prefetch(net, &device.endpoint, Some(login)).await?;
        match r.status {
            StatusCode::OK => {}
            StatusCode::UNAUTHORIZED => return Err(PasswordRefused.into()),
            s => bail!("reading the phone's model: HTTP {s}"),
        }
        let (model, version) = read_prefetch(&r.body);
        if model.is_none() {
            bail!("the phone does not name its model");
        }
        let stock = Stock {
            address: device.address,
            base: device.endpoint.clone(),
            model,
            version,
        };
        Ok(with_provisioned(net, stock, login).await)
    }

    async fn install(&self, job: Install<'_>) -> anyhow::Result<String> {
        let Install {
            net,
            device,
            image,
            progress,
            cancel,
            force,
            ..
        } = job;
        let version = image_version(device, image, force)?;
        let sent = Arc::new(AtomicBool::new(false));
        let body = progress.upload("Uploading", image.data.clone(), sent.clone());
        let part = reqwest::multipart::Part::stream_with_length(body, image.data.len() as u64)
            .file_name(image.model.asset_name(version))
            .mime_str("application/octet-stream")?;
        let send = net
            .http
            .post(format!("{}{UPDATE_FIRMWARE}", device.endpoint))
            .multipart(reqwest::multipart::Form::new().part("file", part))
            .timeout(UPLOAD_TIMEOUT)
            .send();
        let reply = tokio::select! {
            r = send => r,
            () = cancel.cancelled() => {
                if sent.load(Ordering::Relaxed) {
                    bail!("canceled while the phone installs; it finishes by itself");
                }
                bail!("canceled");
            }
        };
        match reply {
            Ok(r) => {
                let code = r.status();
                let body = r.text().await.context("reading the phone's answer")?;
                match (code, status(&body)) {
                    (StatusCode::OK, Some(1)) => {}
                    (StatusCode::OK, Some(s)) => bail!(upload_error(s)),
                    (StatusCode::OK, None) => bail!("unreadable answer to the upload: {body:?}"),
                    (code, _) => bail!("the phone refused the upload: HTTP {code}"),
                }
            }
            // The phone can restart before its answer arrives.
            Err(e) if sent.load(Ordering::Relaxed) => {
                log::warn!("{}: upload: {e}", device.endpoint);
            }
            Err(e) => return Err(e).context("uploading"),
        }

        progress.report(format!("Installing {}", version.dotted()), None);
        tokio::select! {
            r = crate::odp::wait_for(net, &device.endpoint, version, &progress) => r,
            () = cancel.cancelled() => bail!("canceled while the phone installs; it finishes by itself"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake;

    const PREFETCH_D60: &str = r#"<?xml version="1.0" ?>
<response>
    <firmware version="2_9_28" />
    <config>
        <setting id="phone_model" value="D60" conflict="freeze" />
        <setting id="web_ui_enabled" value="1" />
    </config>
</response>"#;

    #[test]
    fn recognizes_the_stock_web_server() {
        let page = fake::INDEX;
        assert!(is_stock(Some(SERVER_TAG), page));
        assert!(!is_stock(Some("Open Desk Phone"), page));
        assert!(!is_stock(None, page));
        assert!(!is_stock(Some(SERVER_TAG), "<title>lighttpd</title>"));
    }

    #[test]
    fn reads_prefetch() {
        assert_eq!(
            read_prefetch(PREFETCH_D60),
            (Some("D60".into()), Some("2_9_28".into()))
        );
        let unknown = r#"<response><firmware version="1_0" /><config>
            <setting id="phone_model" value="unknown" /></config></response>"#;
        assert_eq!(read_prefetch(unknown), (None, Some("1_0".into())));
        assert_eq!(
            read_prefetch("<response><config /></response>"),
            (None, None)
        );
    }

    #[test]
    fn recognizes_provisioned_phones() {
        let firmware = r#"<response><firmware version="2_9_28" /><config>
            <setting id="phone_model" value="D60" />
            <firmwares>
                <firmware model="D60" version="2_9_28" url="http://pbx.example/d60.eff" />
            </firmwares></config></response>"#;
        assert!(provisioned(firmware, "D60"));
        assert!(!provisioned(firmware, "D62"));
        let public = r#"<config><public_firmwares>
            <public_firmware model="D62" url="http://pbx.example/d62.eff" />
            </public_firmwares></config>"#;
        assert!(provisioned(public, "D62"));
        let dpma = r#"<config><setting id="server_environment" value="DPMA" /></config>"#;
        assert!(provisioned(dpma, "D40"));
        let ootb = r#"<config><setting id="server_environment" value="OOTB" /></config>"#;
        assert!(!provisioned(ootb, "D40"));
        assert!(!provisioned(PREFETCH_D60, "D60"));
    }

    #[test]
    fn reads_cgi_status() {
        assert_eq!(
            status("<response>\n    <status>1</status>\n</response>"),
            Some(1)
        );
        assert_eq!(
            status("<response><status>-105</status></response>"),
            Some(-105)
        );
        assert_eq!(status("<response />"), None);
        assert!(upload_error(-105).starts_with("the image is for another model"));
    }

    #[test]
    fn talks_http_to_port_80() {
        let target = |port, scheme| Target {
            host: [192, 0, 2, 5].into(),
            port,
            scheme,
        };
        assert_eq!(
            base(&target(None, None), &[80]).as_deref(),
            Some("http://192.0.2.5")
        );
        assert_eq!(base(&target(None, None), &[443]), None);
        assert_eq!(
            base(&target(Some(8080), None), &[8080]).as_deref(),
            Some("http://192.0.2.5:8080")
        );
        assert_eq!(base(&target(None, Some(Scheme::Https)), &[443]), None);
    }

    fn image(model: &str, version: &str) -> Image {
        let ota = eff::ota::pack(b"kernel", b"rootfs", "date", "name").unwrap();
        let header = eff::EffHeader::new(model, version).unwrap();
        let data = eff::envelope::pack(&header, &ota, [7; 8]).unwrap();
        let id = crate::image::verify(&data).unwrap();
        Image {
            file_name: "local.eff".into(),
            model: id.model,
            version: Some(id.version),
            data: data.into(),
        }
    }

    #[tokio::test]
    async fn installs_on_a_stock_phone() {
        let phone = fake::Server::start(fake::Phone {
            provisioned: true,
            ..fake::Phone::new("D40", "2_9_26")
        })
        .await;
        let net = Net::new(Duration::from_millis(800)).unwrap();
        let target = phone.target();
        let device = DigiumStock
            .detect(&net, &target, &[target.port.unwrap()])
            .await
            .unwrap();
        assert_eq!(
            (device.model.as_str(), device.version.as_deref()),
            ("D40", Some("2.9.26"))
        );
        assert_eq!(device.firmware, Firmware::Stock);
        assert_eq!(device.warning.as_deref(), Some(PROVISIONED));
        assert!(device.blocked.is_none());
        assert!(
            crate::d80::D80Stock::default()
                .detect(&net, &target, &[target.port.unwrap()])
                .await
                .is_none()
        );

        let image = image("D40", "3_3_0");
        let (progress, steps) = fake::progress();
        let installed = DigiumStock
            .install(Install {
                net: &net,
                device: &device,
                login: &Login::Default,
                image: &image,
                images: &fake::images(),
                progress,
                cancel: Default::default(),
                force: false,
            })
            .await
            .unwrap();
        assert_eq!(installed, "3.3.0");
        assert!(
            steps
                .lock()
                .unwrap()
                .iter()
                .any(|s| s.stage == "Uploading" && s.fraction == Some(1.0))
        );

        let seen = phone.seen();
        let [upload] = &seen.uploads[..] else {
            panic!("{:?}", seen.uploads);
        };
        assert_eq!(upload.path, UPDATE_FIRMWARE);
        assert_eq!(upload.name, "file");
        assert_eq!(upload.file_name, "3_3_0_D40_firmware.eff");
        assert_eq!(upload.content_type, "application/octet-stream");
        assert_eq!(upload.data, image.data);
        assert!(upload.length.is_some());
    }

    #[tokio::test]
    async fn logs_in_to_read_the_model() {
        let net = Net::new(Duration::from_millis(800)).unwrap();
        let phone = fake::Server::start(fake::Phone {
            prefetch_login: true,
            ..fake::Phone::new("D62", "2_9_28")
        })
        .await;
        let target = phone.target();
        let device = DigiumStock
            .detect(&net, &target, &[target.port.unwrap()])
            .await
            .unwrap();
        assert_eq!(device.model, "D62");
        assert!(device.blocked.is_none() && device.warning.is_none());

        let locked = fake::Server::start(fake::Phone {
            prefetch_login: true,
            password: "4321",
            ..fake::Phone::new("D65", "2_9_28")
        })
        .await;
        let target = locked.target();
        let device = DigiumStock
            .detect(&net, &target, &[target.port.unwrap()])
            .await
            .unwrap();
        assert_eq!(device.model, "");
        assert!(device.blocked.is_none());
        assert_eq!(
            DigiumStock
                .check_credentials(&net, &device, &Login::Default)
                .await,
            CredentialCheck::Refused
        );
        let refused = DigiumStock
            .identify(&net, &device, &Login::Default)
            .await
            .unwrap_err();
        assert!(refused.is::<PasswordRefused>(), "{refused:#}");
        let login = Login::Password("4321".into());
        assert_eq!(
            DigiumStock.check_credentials(&net, &device, &login).await,
            CredentialCheck::Works(device.clone())
        );
        let device = DigiumStock.identify(&net, &device, &login).await.unwrap();
        assert_eq!(
            (device.model.as_str(), device.version.as_deref()),
            ("D65", Some("2.9.28"))
        );

        let image = image("D65", "3_3_0");
        let installed = DigiumStock
            .install(Install {
                net: &net,
                device: &device,
                login: &login,
                image: &image,
                images: &fake::images(),
                progress: fake::progress().0,
                cancel: Default::default(),
                force: false,
            })
            .await
            .unwrap();
        assert_eq!(installed, "3.3.0");
    }
}
