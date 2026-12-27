//! The interface of a device family: how the installer finds, logs in to,
//! and installs on the devices of one firmware family.

use std::fmt;
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::Context;
use async_trait::async_trait;
use bytes::Bytes;
use opendeskphone_state::FirmwareVersion;
use tokio_util::sync::CancellationToken;

use crate::image::Image;
use crate::neighbors::Mac;
use crate::serve::FileServer;

/// A host to probe, as scanned or as the user typed it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub host: IpAddr,
    /// A port the user named; a scanned host has none, and the family
    /// tries its usual ports.
    pub port: Option<u16>,
    pub scheme: Option<Scheme>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scheme {
    Http,
    Https,
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let host = match self.host {
            IpAddr::V6(v6) => format!("[{v6}]"),
            v4 => v4.to_string(),
        };
        match (self.scheme, self.port) {
            (Some(Scheme::Http), Some(p)) => write!(f, "http://{host}:{p}"),
            (Some(Scheme::Https), Some(p)) => write!(f, "https://{host}:{p}"),
            (Some(Scheme::Http), None) => write!(f, "http://{host}"),
            (Some(Scheme::Https), None) => write!(f, "https://{host}"),
            (None, Some(p)) => write!(f, "{host}:{p}"),
            (None, None) => write!(f, "{host}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Firmware {
    Stock,
    OpenDeskPhone,
}

/// A device a family recognized.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    /// [`Family::id`] of the family that found the device.
    pub family: &'static str,
    pub address: IpAddr,
    /// Where the family reaches the device, e.g., the base URL of its web
    /// server.
    pub endpoint: String,
    /// As the device names its model, e.g., `D60`; empty when it does not
    /// say.
    pub model: String,
    pub firmware: Firmware,
    /// As the device reports it.
    pub version: Option<String>,
    pub mac: Option<String>,
    pub hostname: Option<String>,
    /// Why the device cannot be installed on, e.g., its web interface is
    /// switched off; lines after the first say what to do about it.
    pub blocked: Option<String>,
    /// What the user should know before installing, e.g., that a PBX may
    /// install other firmware again.
    pub warning: Option<String>,
}

impl Device {
    pub fn firmware_version(&self) -> Option<FirmwareVersion> {
        self.version.as_deref().and_then(|v| v.parse().ok())
    }

    /// This device as a scan found it again, with what only a login shows
    /// kept from `before`: a stock device tells its version and address only
    /// to a login.
    pub fn found_again(&self, before: &Device) -> Device {
        let mut again = self.clone();
        if self.family == before.family
            && self.firmware == before.firmware
            && self.model == before.model
        {
            again.version = again.version.or_else(|| before.version.clone());
            again.mac = again.mac.or_else(|| before.mac.clone());
            again.hostname = again.hostname.or_else(|| before.hostname.clone());
        }
        again
    }

    /// The device's web server as a target: its address, and the scheme
    /// and port of its endpoint.
    pub fn target(&self) -> anyhow::Result<Target> {
        let url = reqwest::Url::parse(&self.endpoint).with_context(|| self.endpoint.clone())?;
        Ok(Target {
            host: self.address,
            port: url.port(),
            scheme: Some(match url.scheme() {
                "https" => Scheme::Https,
                _ => Scheme::Http,
            }),
        })
    }
}

/// The login an operation uses.
#[derive(Clone)]
pub enum Login {
    /// The family's factory default.
    Default,
    Password(String),
}

impl fmt::Debug for Login {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Login::Default => f.write_str("Default"),
            Login::Password(_) => f.write_str("Password(..)"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CredentialCheck {
    /// The device accepts the login.  The device is as the scan found it,
    /// with what only a login sees added, e.g., the version of a stock
    /// device.
    Works(Device),
    /// The device refuses the login: a password is needed.
    Refused,
    /// The check did not settle; the message says why.
    Unknown(String),
    /// Checking would change the device, e.g., end a browser session;
    /// the installation logs in instead.  The message says why.
    Unchecked(String),
}

/// The error of an installation that the device refused the login of.
#[derive(Debug)]
pub struct PasswordRefused;

impl fmt::Display for PasswordRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the device refused the password")
    }
}

impl std::error::Error for PasswordRefused {}

/// The error of an installation whose device has the image but was not found
/// again; the message says so.
#[derive(Debug)]
pub struct Unconfirmed(pub String);

impl fmt::Display for Unconfirmed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Unconfirmed {}

/// One step of an installation, for the progress display.
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub stage: String,
    /// From 0 to 1, when the stage's share done is known.
    pub fraction: Option<f64>,
    /// What the user does on the device for the stage to end, e.g., a key
    /// to press.
    pub hint: Option<String>,
}

/// Where a family reports the steps of an installation.
#[derive(Clone)]
pub struct Progress(Arc<dyn Fn(Step) + Send + Sync>);

impl Progress {
    pub fn new(f: impl Fn(Step) + Send + Sync + 'static) -> Self {
        Progress(Arc::new(f))
    }

    pub fn report(&self, stage: impl Into<String>, fraction: Option<f64>) {
        let stage = stage.into();
        log::debug!("{stage} {fraction:?}");
        (self.0)(Step {
            stage,
            fraction,
            hint: None,
        })
    }

    /// Reports a stage that ends when the user does on the device what
    /// `hint` says.
    pub fn wait_for_user(&self, stage: impl Into<String>, hint: impl Into<String>) {
        let stage = stage.into();
        let hint = hint.into();
        log::debug!("{stage}: {hint}");
        (self.0)(Step {
            stage,
            fraction: None,
            hint: Some(hint),
        })
    }

    /// `data` as a request body that reports, as `stage`, how much of it
    /// has been sent; `sent` is set once all of it has.
    pub fn upload(&self, stage: &'static str, data: Bytes, sent: Arc<AtomicBool>) -> reqwest::Body {
        const CHUNK: usize = 64 * 1024;
        let total = data.len();
        let progress = self.clone();
        progress.report(stage, Some(0.0));
        let chunks = (0..total).step_by(CHUNK).map(move |start| {
            let end = (start + CHUNK).min(total);
            progress.report(stage, Some(end as f64 / total as f64));
            if end == total {
                sent.store(true, Ordering::Relaxed);
            }
            Ok::<Bytes, std::io::Error>(data.slice(start..end))
        });
        reqwest::Body::wrap_stream(futures::stream::iter(chunks))
    }
}

/// What families share: HTTP clients that accept the self-signed
/// certificates devices serve and follow no redirects, and the file
/// server for devices that fetch their firmware.
pub struct Net {
    /// For probes: short timeouts.
    pub probe: reqwest::Client,
    /// For logins and installations.
    pub http: reqwest::Client,
    pub probe_timeout: Duration,
    pub files: FileServer,
}

impl Net {
    pub fn new(probe_timeout: Duration) -> anyhow::Result<Self> {
        let builder = || {
            let b = reqwest::Client::builder()
                .tls_danger_accept_invalid_certs(true)
                .redirect(reqwest::redirect::Policy::none())
                .user_agent(concat!("odp-installer/", env!("CARGO_PKG_VERSION")));
            // A phone writing flash can stop reading an upload for longer
            // than reqwest's default TCP user timeout of 30 s.
            #[cfg(any(target_os = "android", target_os = "fuchsia", target_os = "linux"))]
            let b = b.tcp_user_timeout(None);
            b
        };
        Ok(Net {
            probe: builder()
                .connect_timeout(probe_timeout)
                .timeout(probe_timeout)
                .build()?,
            http: builder().connect_timeout(Duration::from_secs(10)).build()?,
            probe_timeout,
            files: FileServer::default(),
        })
    }
}

/// An installation's inputs.
pub struct Install<'a> {
    pub net: &'a Net,
    pub device: &'a Device,
    pub login: &'a Login,
    pub image: &'a Image,
    pub progress: Progress,
    /// Stops the installation where it is safe to: before the device
    /// commits to the new image, or while the installer waits for it.
    pub cancel: CancellationToken,
    /// Install even when the image is for another model than the device
    /// (`--force`).
    pub force: bool,
}

#[async_trait]
pub trait Family: Send + Sync {
    /// A short, stable name, e.g., `odp`.
    fn id(&self) -> &'static str;
    /// TCP ports that a device of the family listens on; the scan asks
    /// [`detect`](Family::detect) about a host only when one is open.
    fn ports(&self) -> &'static [u16];
    /// Recognizes a device from cheap requests, without logging in.
    /// `open` holds the ports of [`ports`](Family::ports) found open; for a
    /// target with a port, that port.
    async fn detect(&self, net: &Net, target: &Target, open: &[u16]) -> Option<Device>;
    /// Recognizes a device that answers on none of
    /// [`ports`](Family::ports) from its MAC address in the neighbor table:
    /// a device to list as blocked, with what the user must do.
    fn detect_mac(&self, target: &Target, mac: Mac) -> Option<Device> {
        let _ = (target, mac);
        None
    }
    /// Tries a login and leaves the device's settings as they were.
    async fn check_credentials(&self, net: &Net, device: &Device, login: &Login)
    -> CredentialCheck;
    /// Logs in to learn what [`detect`](Family::detect) could not, e.g., the
    /// model; the installer calls it before installing on a device whose
    /// model is unknown.
    async fn identify(&self, net: &Net, device: &Device, login: &Login) -> anyhow::Result<Device> {
        let _ = (net, login);
        anyhow::bail!("the {} does not name its model", device.endpoint)
    }
    /// What the installer calls a device of the family whose model it does
    /// not know, e.g., before [`identify`](Family::identify).
    fn unknown_model(&self) -> &'static str {
        "?"
    }
    /// What the user should know before installing on `device`, e.g., that
    /// the login ends a browser session.
    fn install_notice(&self, device: &Device) -> Option<&'static str> {
        let _ = device;
        None
    }
    /// Installs the image and waits until the device runs it; returns the
    /// version the device then reports.
    async fn install(&self, job: Install<'_>) -> anyhow::Result<String>;
}

/// Where `target`'s web server is when it is at `scheme` and `port`: the
/// port only when it is not the scheme's own.
pub fn origin(target: &Target, scheme: Scheme, port: Option<u16>) -> String {
    Target {
        scheme: Some(scheme),
        port,
        ..target.clone()
    }
    .to_string()
}

/// The web servers to look for on `target`, each with its scheme: the one
/// the user named, or the usual ones on the ports that answered.
pub fn origins(target: &Target, open: &[u16]) -> Vec<String> {
    let mut origins = Vec::new();
    match (target.scheme, target.port) {
        (Some(s), port) => origins.push(origin(target, s, port)),
        (None, Some(port)) => {
            origins.push(origin(target, Scheme::Http, Some(port)));
            origins.push(origin(target, Scheme::Https, Some(port)));
        }
        (None, None) => {
            if open.contains(&80) {
                origins.push(origin(target, Scheme::Http, None));
            }
            if open.contains(&443) {
                origins.push(origin(target, Scheme::Https, None));
            }
        }
    }
    origins
}

/// Every family the installer knows.
pub fn families() -> Vec<Arc<dyn Family>> {
    vec![
        Arc::new(crate::grandstream::GrandstreamStock::default()),
        Arc::new(crate::digium::DigiumStock),
        Arc::new(crate::d80::D80Stock::default()),
        Arc::new(crate::edge_b::EdgeBStock::default()),
        Arc::new(crate::vvx::VvxStock::default()),
        Arc::new(crate::yealink::YealinkStock::default()),
    ]
}
