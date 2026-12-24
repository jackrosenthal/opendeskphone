//! Devices that run Open Desk Phone: the Linux firmware of the D-series and
//! odp-smol on the Grandstream ATAs share the web interface's Connect RPC
//! services (`proto/opendeskphone/v1`), which the installer calls as the
//! browser does.

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow, bail};
use async_trait::async_trait;
use buffa::Message;
use opendeskphone_state::FirmwareVersion;
use opendeskphone_web_auth as web_auth;
use opendeskphone_web_services::{convert, pb};
use reqwest::StatusCode;
use reqwest::header::{CONTENT_TYPE, COOKIE, LOCATION, SET_COOKIE};
use tokio_util::sync::CancellationToken;

use crate::discovery::{self, ScanEvent};
use crate::family::{
    CredentialCheck, Device, Family, Firmware, Install, Login, Net, Scheme, Target, origin, origins,
};
use crate::neighbors::{self, Mac};

pub struct OpenDeskPhone;

const ID: &str = "odp";
const RPC: &str = "/opendeskphone.v1.";
const PROTO: &str = "application/proto";
const LOGIN_TIMEOUT: Duration = Duration::from_secs(30);
/// The longest pause before another login during a lockout: the pauses
/// double from 2 seconds.
const LOCKOUT_WAIT: Duration = Duration::from_secs(16);
/// The longest a device takes to receive and write an image, or to
/// install an upload and come back from the reboot.
const INSTALL_TIMEOUT: Duration = Duration::from_secs(20 * 60);
const POLL: Duration = Duration::from_secs(2);

#[derive(Debug)]
enum RpcError {
    /// A Connect error: its code, e.g., `unauthenticated`, and message.
    Status(String, String),
    Http(StatusCode),
    Transport(reqwest::Error),
    Decode(String),
}

impl fmt::Display for RpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RpcError::Status(code, message) if message.is_empty() => f.write_str(code),
            RpcError::Status(_, message) => f.write_str(message),
            RpcError::Http(s) => write!(f, "HTTP {s}"),
            RpcError::Transport(e) => write!(f, "{e}"),
            RpcError::Decode(e) => write!(f, "unreadable answer: {e}"),
        }
    }
}

impl std::error::Error for RpcError {}

#[derive(serde::Deserialize)]
struct ConnectError {
    code: String,
    #[serde(default)]
    message: String,
}

fn status_error(status: StatusCode, body: &[u8]) -> RpcError {
    match serde_json::from_slice::<ConnectError>(body) {
        Ok(e) => RpcError::Status(e.code, e.message),
        Err(_) => RpcError::Http(status),
    }
}

/// A logged-in session: the cookie and the CSRF token sent back on every
/// request.
struct Session {
    cookie: String,
    csrf: String,
}

/// The web services of one device at `base`, e.g., `https://192.0.2.5`.
struct Client<'a> {
    http: &'a reqwest::Client,
    base: &'a str,
    session: Option<Session>,
}

impl<'a> Client<'a> {
    fn new(http: &'a reqwest::Client, base: &'a str) -> Self {
        Client {
            http,
            base,
            session: None,
        }
    }

    fn post(&self, path: &str) -> reqwest::RequestBuilder {
        let mut b = self.http.post(format!("{}{path}", self.base));
        if let Some(s) = &self.session {
            b = b
                .header(COOKIE, &s.cookie)
                .header(web_auth::CSRF_HEADER, &s.csrf);
        }
        b
    }

    /// Calls the unary RPC `method`, e.g., `AuthService/Login`.
    async fn call<R: Message>(
        &self,
        method: &str,
        req: &impl Message,
        timeout: Duration,
    ) -> Result<(R, reqwest::header::HeaderMap), RpcError> {
        let r = self
            .post(&format!("{RPC}{method}"))
            .header(CONTENT_TYPE, PROTO)
            .header("connect-protocol-version", "1")
            .timeout(timeout)
            .body(req.encode_to_vec())
            .send()
            .await
            .map_err(RpcError::Transport)?;
        let status = r.status();
        let headers = r.headers().clone();
        let body = r.bytes().await.map_err(RpcError::Transport)?;
        if status != StatusCode::OK {
            return Err(status_error(status, &body));
        }
        let reply = R::decode_from_slice(&body).map_err(|e| RpcError::Decode(e.to_string()))?;
        Ok((reply, headers))
    }

    async fn login(&mut self, password: &str) -> Result<(), RpcError> {
        let req = pb::LoginRequest {
            user: web_auth::USER.into(),
            password: password.into(),
            ..Default::default()
        };
        // After a few failed logins from one address, the device refuses
        // every login for a while, a right password's too.
        let mut wait = Duration::from_secs(2);
        let (reply, headers): (pb::LoginResponse, _) = loop {
            match self.call("AuthService/Login", &req, LOGIN_TIMEOUT).await {
                Err(RpcError::Status(code, _))
                    if code == "resource_exhausted" && wait <= LOCKOUT_WAIT =>
                {
                    log::info!("{}: login locked out; trying again in {wait:?}", self.base);
                    tokio::time::sleep(wait).await;
                    wait *= 2;
                }
                r => break r?,
            }
        };
        let cookie = headers
            .get_all(SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .filter_map(|v| v.split(';').next())
            .find(|c| c.starts_with(&format!("{}=", web_auth::COOKIE)))
            .ok_or_else(|| RpcError::Decode("the login set no session cookie".into()))?;
        let csrf = reply
            .session
            .as_option()
            .map(|s| s.csrf_token.clone())
            .unwrap_or_default();
        self.session = Some(Session {
            cookie: cookie.into(),
            csrf,
        });
        Ok(())
    }

    async fn logout(&mut self) {
        let r: Result<(pb::LogoutResponse, _), _> = self
            .call(
                "AuthService/Logout",
                &pb::LogoutRequest::default(),
                LOGIN_TIMEOUT,
            )
            .await;
        if let Err(e) = r {
            log::debug!("{}: logout: {e}", self.base);
        }
        self.session = None;
    }

    async fn firmware(&self) -> Result<pb::FirmwareStatus, RpcError> {
        let (r, _): (pb::GetFirmwareResponse, _) = self
            .call(
                "FirmwareService/GetFirmware",
                &pb::GetFirmwareRequest::default(),
                Duration::from_secs(10),
            )
            .await?;
        Ok(r.status.into_option().unwrap_or_default())
    }

    async fn discard(&self, upload_id: &str) {
        let req = pb::DiscardUploadRequest {
            upload_id: upload_id.into(),
            ..Default::default()
        };
        let r: Result<(pb::DiscardUploadResponse, _), _> = self
            .call(
                "FirmwareService/DiscardUpload",
                &req,
                Duration::from_secs(10),
            )
            .await;
        if let Err(e) = r {
            log::warn!("{}: discarding the upload: {e}", self.base);
        }
    }
}

/// What a `GetSession` probe found.
#[derive(Debug, PartialEq)]
enum Answer {
    Session(pb::Session),
    /// Port 80 of odp-smol sends everything to HTTPS: the origin to ask.
    Redirect(String),
    Other,
}

/// Recognizes the answer of Open Desk Phone's web server to `GetSession`.
fn fingerprint(
    status: StatusCode,
    content_type: Option<&str>,
    location: Option<&str>,
    body: &[u8],
) -> Answer {
    if status.is_redirection() {
        let origin = location
            .and_then(|l| l.strip_prefix("https://"))
            .and_then(|rest| rest.split('/').next())
            .filter(|host| !host.is_empty());
        return match origin {
            Some(host) => Answer::Redirect(format!("https://{host}")),
            None => Answer::Other,
        };
    }
    let proto = content_type
        .and_then(|c| c.split(';').next())
        .is_some_and(|c| c.trim().eq_ignore_ascii_case(PROTO));
    if status != StatusCode::OK || !proto {
        return Answer::Other;
    }
    let Ok(reply) = pb::GetSessionResponse::decode_from_slice(body) else {
        return Answer::Other;
    };
    match reply.session.into_option() {
        Some(s) if s.web_disabled || model_name(&s.model).is_some() => Answer::Session(s),
        _ => Answer::Other,
    }
}

fn model_name(model: &buffa::EnumValue<pb::Model>) -> Option<&'static str> {
    let model = model.as_known()?;
    opendeskphone_state::Model::ALL
        .into_iter()
        .find(|m| convert::model(*m) == model)
        .map(|m| m.name())
}

async fn get_session(http: &reqwest::Client, base: &str) -> Answer {
    let r = http
        .post(format!("{base}{RPC}AuthService/GetSession"))
        .header(CONTENT_TYPE, PROTO)
        .header("connect-protocol-version", "1")
        .body(pb::GetSessionRequest::default().encode_to_vec())
        .send()
        .await;
    let r = match r {
        Ok(r) => r,
        Err(e) => {
            log::trace!("{base}: {e}");
            return Answer::Other;
        }
    };
    let status = r.status();
    let header = |h| {
        r.headers()
            .get(h)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
    };
    let (content_type, location) = (header(CONTENT_TYPE), header(LOCATION));
    let body = r.bytes().await.unwrap_or_default();
    fingerprint(status, content_type.as_deref(), location.as_deref(), &body)
}

/// The version that Open Desk Phone at `base` reports; `None` when it does
/// not answer there.
pub(crate) async fn version_at(net: &Net, base: &str) -> Option<String> {
    session_at(&net.probe, base.to_string())
        .await
        .map(|(_, s)| reported_version(&s))
}

/// The version `s` reports, marked when a recovery image runs, so that it
/// is not taken for the installed firmware's.
fn reported_version(s: &pb::Session) -> String {
    if s.recovery_image {
        format!("{} (recovery)", s.version)
    } else {
        s.version.clone()
    }
}

/// Asks `base`, following a redirect to HTTPS once.
async fn session_at(http: &reqwest::Client, base: String) -> Option<(String, pb::Session)> {
    match get_session(http, &base).await {
        Answer::Session(s) => Some((base, s)),
        Answer::Redirect(origin) => match get_session(http, &origin).await {
            Answer::Session(s) => Some((origin, s)),
            _ => None,
        },
        Answer::Other => None,
    }
}

fn phase_name(phase: pb::UpdatePhase) -> &'static str {
    use pb::UpdatePhase as P;
    match phase {
        P::UPDATE_PHASE_UNSPECIFIED | P::UPDATE_PHASE_IDLE => "Waiting",
        P::UPDATE_PHASE_RECEIVING => "Receiving",
        P::UPDATE_PHASE_CHECKING => "Checking",
        P::UPDATE_PHASE_ERASING => "Erasing",
        P::UPDATE_PHASE_WRITING_KERNEL => "Writing the kernel",
        P::UPDATE_PHASE_WRITING_ROOTFS => "Writing the file system",
        P::UPDATE_PHASE_VERIFYING => "Verifying",
        P::UPDATE_PHASE_COMMITTING => "Committing",
        P::UPDATE_PHASE_COMPLETE => "Installed",
        P::UPDATE_PHASE_FAILED => "Failed",
    }
}

fn busy(phase: pb::UpdatePhase) -> bool {
    use pb::UpdatePhase as P;
    !matches!(
        phase,
        P::UPDATE_PHASE_UNSPECIFIED
            | P::UPDATE_PHASE_IDLE
            | P::UPDATE_PHASE_COMPLETE
            | P::UPDATE_PHASE_FAILED
    )
}

fn password(login: &Login) -> &str {
    match login {
        Login::Default => web_auth::DEFAULT_PASSWORD,
        Login::Password(p) => p,
    }
}

#[async_trait]
impl Family for OpenDeskPhone {
    fn id(&self) -> &'static str {
        ID
    }

    fn ports(&self) -> &'static [u16] {
        &[80, 443]
    }

    async fn detect(&self, net: &Net, target: &Target, open: &[u16]) -> Option<Device> {
        let bases = origins(target, open);
        let mut found = None;
        for base in bases {
            found = session_at(&net.probe, base).await;
            if found.is_some() {
                break;
            }
        }
        let (mut base, mut session) = found?;
        // The Linux firmware answers on port 80 too: prefer its HTTPS.
        if target.port.is_none() && base.starts_with("http:") && open.contains(&443) {
            let https = origin(target, Scheme::Https, None);
            if let Answer::Session(s) = get_session(&net.probe, &https).await {
                base = https;
                session = s;
            }
        }
        let some = |s: String| (!s.is_empty()).then_some(s);
        Some(Device {
            family: ID,
            address: target.host,
            endpoint: base,
            model: model_name(&session.model).unwrap_or_default().into(),
            firmware: Firmware::OpenDeskPhone,
            version: (!session.version.is_empty()).then(|| reported_version(&session)),
            mac: None,
            hostname: some(session.hostname),
            blocked: session
                .web_disabled
                .then(|| "web configuration is switched off".into()),
            warning: None,
        })
    }

    async fn check_credentials(
        &self,
        net: &Net,
        device: &Device,
        login: &Login,
    ) -> CredentialCheck {
        let mut client = Client::new(&net.http, &device.endpoint);
        match client.login(password(login)).await {
            Ok(()) => {
                client.logout().await;
                CredentialCheck::Works(device.clone())
            }
            Err(RpcError::Status(code, _)) if code == "unauthenticated" => CredentialCheck::Refused,
            Err(e) => CredentialCheck::Unknown(e.to_string()),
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
            ..
        } = job;
        if !force && !image.model.name.eq_ignore_ascii_case(&device.model) {
            bail!(
                "the image is for the {}, and the device is a {}",
                image.model.name,
                device.model
            );
        }
        let mut client = Client::new(&net.http, &device.endpoint);
        progress.report("Logging in", None);
        match client.login(password(login)).await {
            Err(RpcError::Status(code, _)) if code == "unauthenticated" => {
                bail!("the device refused the password")
            }
            r => r.context("logging in")?,
        }
        let status = client
            .firmware()
            .await
            .context("reading the firmware status")?;
        let phase = status.phase.as_known().unwrap_or_default();
        if busy(phase) {
            bail!("an update is in progress ({})", phase_name(phase));
        }

        let uploaded = tokio::select! {
            r = upload(&client, image, &progress, force) => r?,
            () = cancel.cancelled() => bail!("canceled"),
        };
        let model = model_name(&uploaded.model);
        let version = uploaded
            .version
            .parse::<FirmwareVersion>()
            .ok()
            .filter(|v| image.version.is_none_or(|want| want == *v));
        let refusal = if uploaded.is_stock {
            Some("the device reads the image as stock firmware".to_string())
        } else if !force && model != Some(image.model.name) {
            Some(format!(
                "the device reads the image as one for the {}",
                model.unwrap_or("unknown model")
            ))
        } else if cancel.is_cancelled() {
            Some("canceled".into())
        } else {
            None
        };
        let target = match (refusal, version) {
            (None, Some(v)) => v,
            (why, _) => {
                client.discard(&uploaded.upload_id).await;
                bail!(why.unwrap_or_else(|| format!(
                    "the device reads the image's version as {:?}",
                    uploaded.version
                )));
            }
        };

        progress.report("Installing", None);
        let req = pb::InstallFirmwareRequest {
            upload_id: uploaded.upload_id.clone(),
            ..Default::default()
        };
        let install = client.call::<pb::InstallFirmwareResponse>(
            "FirmwareService/InstallFirmware",
            &req,
            INSTALL_TIMEOUT,
        );
        let watch = watch_phases(&client, &progress, None);
        let result = tokio::select! {
            r = install => r.map(drop),
            e = watch => Err(e),
            () = cancel.cancelled() => bail!("canceled while the device installs; it finishes by itself"),
        };
        match result {
            Ok(()) => {}
            // The device can restart before its answer arrives.
            Err(RpcError::Transport(e)) => log::warn!("{}: install: {e}", device.endpoint),
            Err(e) => return Err(e).context("installing"),
        }

        progress.report(format!("Restarting into {}", target.dotted()), None);
        tokio::select! {
            r = wait_for(net, &device.endpoint, target, &progress) => r,
            () = cancel.cancelled() => bail!("canceled while the device restarts"),
        }
    }
}

/// Streams the image to `/upload/firmware`, the device's checks of it
/// included, its model check only without `force`; returns the device's
/// reading of the image.
async fn upload(
    client: &Client<'_>,
    image: &crate::image::Image,
    progress: &crate::family::Progress,
    force: bool,
) -> anyhow::Result<pb::UploadedFirmware> {
    let path = match force {
        true => format!(
            "/upload/firmware?{}",
            opendeskphone_web_services::ALLOW_OTHER_MODEL
        ),
        false => "/upload/firmware".into(),
    };
    let sent = Arc::new(AtomicBool::new(false));
    let send = client
        .post(&path)
        .header(CONTENT_TYPE, "application/octet-stream")
        .header(reqwest::header::CONTENT_LENGTH, image.data.len())
        .timeout(INSTALL_TIMEOUT)
        .body(progress.upload("Uploading", image.data.clone(), sent.clone()))
        .send();
    // Once the image is sent, the device writes and checks it before it
    // answers.
    let watch = watch_phases(client, progress, Some(&sent));
    let r = tokio::select! {
        r = send => r.context("uploading")?,
        e = watch => return Err(e).context("uploading"),
    };
    let status = r.status();
    let body = r.bytes().await.context("uploading")?;
    if status != StatusCode::OK {
        return Err(status_error(status, &body)).context("the device refused the image");
    }
    serde_json::from_slice(&body).context("reading the device's answer to the upload")
}

/// Reports the device's update phases until the update fails, which it
/// returns; with `after`, only once `after` is set.  A failure counts only
/// once a phase of this update has been seen, so that an earlier update's
/// failure is not taken for this one's.
async fn watch_phases(
    client: &Client<'_>,
    progress: &crate::family::Progress,
    after: Option<&AtomicBool>,
) -> RpcError {
    let mut last = None;
    loop {
        tokio::time::sleep(POLL).await;
        if after.is_some_and(|a| !a.load(Ordering::Relaxed)) {
            continue;
        }
        let status = match client.firmware().await {
            Ok(s) => s,
            Err(e) => {
                log::debug!("{}: firmware status: {e}", client.base);
                continue;
            }
        };
        let phase = status.phase.as_known().unwrap_or_default();
        if phase == pb::UpdatePhase::UPDATE_PHASE_FAILED && last.is_some() {
            return RpcError::Status("failed".into(), status.error);
        }
        if busy(phase) || last.is_some() {
            let now = (phase, status.percent);
            if last != Some(now) {
                progress.report(
                    phase_name(phase),
                    Some(f64::from(status.percent.min(100)) / 100.0),
                );
                last = Some(now);
            }
        }
    }
}

/// How long a phone that left its stock firmware may take to come back
/// with the recovery system, and how often the installer asks.
const RECOVERY_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const RECOVERY_POLL: Duration = Duration::from_secs(1);

/// Waits until Open Desk Phone's recovery system answers where `device`'s
/// web server did.
pub(crate) async fn recovered(
    net: &Net,
    device: &Device,
    cancel: &CancellationToken,
) -> anyhow::Result<Device> {
    let target = device.target()?;
    let start = Instant::now();
    while start.elapsed() < RECOVERY_TIMEOUT {
        tokio::select! {
            () = tokio::time::sleep(RECOVERY_POLL) => {}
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
        RECOVERY_TIMEOUT.as_secs() / 60
    )
}

/// The devices at `targets` that run Open Desk Phone.
pub(crate) async fn find(
    net: &Net,
    targets: Vec<Target>,
    cancel: &CancellationToken,
) -> Vec<Device> {
    let families: Vec<Arc<dyn Family>> = vec![Arc::new(OpenDeskPhone)];
    let found = Mutex::new(Vec::new());
    discovery::scan(net, &families, targets, 128, cancel, &|e| {
        if let ScanEvent::Found(d) = e {
            found.lock().unwrap().push(d);
        }
    })
    .await;
    found.into_inner().unwrap()
}

/// Whether `device`, which runs Open Desk Phone, has one of `macs`: by the
/// hostname, or by the neighbor table.
pub(crate) fn has_mac(device: &Device, macs: &[Mac]) -> bool {
    let named = device.hostname.as_ref().is_some_and(|h| {
        macs.iter()
            .any(|m| *h == opendeskphone_state::hostname(&device.model, m.into_array()))
    });
    named || neighbors::mac_of(device.address).is_some_and(|m| macs.contains(&m))
}

/// Waits until the device at `base` reports `version`.
pub(crate) async fn wait_for(
    net: &Net,
    base: &str,
    version: FirmwareVersion,
    progress: &crate::family::Progress,
) -> anyhow::Result<String> {
    let start = Instant::now();
    let mut gone = false;
    let mut last_seen = None;
    while start.elapsed() < INSTALL_TIMEOUT {
        tokio::time::sleep(POLL).await;
        match session_at(&net.probe, base.to_string()).await {
            Some((_, s)) => {
                // A slot that fails its trial leaves the device in its
                // recovery system, which may report the same version.
                let running: Option<FirmwareVersion> = s.version.parse().ok();
                if !s.recovery_image && running == Some(version) {
                    return Ok(s.version);
                }
                let seen = reported_version(&s);
                if gone && last_seen.as_ref() != Some(&seen) {
                    progress.report(format!("Back, running {seen}"), None);
                }
                last_seen = Some(seen);
            }
            None if !gone => {
                gone = true;
                progress.report(format!("Restarting into {}", version.dotted()), None);
            }
            None => {}
        }
    }
    Err(anyhow!(
        "the device did not come back with {} within {} minutes{}",
        version.dotted(),
        INSTALL_TIMEOUT.as_secs() / 60,
        last_seen
            .map(|v| format!("; it runs {v}"))
            .unwrap_or_default()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(model: pb::Model) -> Vec<u8> {
        pb::GetSessionResponse {
            session: Some(pb::Session {
                model: model.into(),
                version: "3.3.0".into(),
                ..Default::default()
            })
            .into(),
            ..Default::default()
        }
        .encode_to_vec()
    }

    #[test]
    fn recognizes_the_session_answer() {
        let body = session(pb::Model::MODEL_D60);
        match fingerprint(StatusCode::OK, Some("application/proto"), None, &body) {
            Answer::Session(s) => {
                assert_eq!(model_name(&s.model), Some("D60"));
                assert_eq!(s.version, "3.3.0");
            }
            other => panic!("{other:?}"),
        }
        let ht = session(pb::Model::MODEL_HT502);
        assert!(matches!(
            fingerprint(StatusCode::OK, Some("application/proto; charset=x"), None, &ht),
            Answer::Session(s) if model_name(&s.model) == Some("HT502")
        ));
    }

    #[test]
    fn refuses_other_servers() {
        let body = session(pb::Model::MODEL_D60);
        let other = |status, ct, body: &[u8]| fingerprint(status, ct, None, body) == Answer::Other;
        assert!(other(StatusCode::OK, Some("text/html"), &body));
        assert!(other(
            StatusCode::NOT_FOUND,
            Some("application/proto"),
            &body
        ));
        assert!(other(StatusCode::OK, Some("application/proto"), b"<html>"));
        assert!(other(StatusCode::OK, Some("application/proto"), &[]));
        let unknown = session(pb::Model::MODEL_UNSPECIFIED);
        assert!(other(StatusCode::OK, Some("application/proto"), &unknown));
    }

    #[test]
    fn follows_the_redirect_to_https() {
        let r = |loc| fingerprint(StatusCode::MOVED_PERMANENTLY, None, loc, &[]);
        assert_eq!(
            r(Some(
                "https://192.0.2.7/opendeskphone.v1.AuthService/GetSession"
            )),
            Answer::Redirect("https://192.0.2.7".into())
        );
        assert_eq!(r(Some("http://192.0.2.7/")), Answer::Other);
        assert_eq!(r(None), Answer::Other);
    }

    #[test]
    fn reads_connect_errors() {
        let e = status_error(
            StatusCode::UNAUTHORIZED,
            br#"{"code":"unauthenticated","message":"Incorrect password."}"#,
        );
        assert!(
            matches!(e, RpcError::Status(c, m) if c == "unauthenticated" && m == "Incorrect password.")
        );
        assert!(matches!(
            status_error(StatusCode::BAD_GATEWAY, b"<html>"),
            RpcError::Http(StatusCode::BAD_GATEWAY)
        ));
    }

    #[tokio::test]
    async fn force_installs_another_models_image() {
        let odp = Arc::new(crate::fake::OpenDeskPhone::new("B10", "3.3.0", true));
        let (target, server) = crate::fake::serve(odp.clone()).await;
        let net = Net::new(Duration::from_millis(800)).unwrap();
        let device = OpenDeskPhone.detect(&net, &target, &[]).await.unwrap();
        let version = opendeskphone_ota::proto::Version {
            major: 3,
            minor: 4,
            ..Default::default()
        };
        let mut data = std::io::Cursor::new(Vec::new());
        opendeskphone_ota::write(&mut data, &["B20"], version, None, &[]).unwrap();
        let image = crate::image::Image {
            file_name: "3_4_0_B20_firmware.zip".into(),
            model: crate::model::Model::find("B20").unwrap(),
            version: Some(FirmwareVersion::new(3, 4, 0)),
            data: data.into_inner().into(),
        };
        let installed = OpenDeskPhone
            .install(Install {
                net: &net,
                device: &device,
                login: &Login::Default,
                image: &image,
                progress: crate::fake::progress().0,
                cancel: tokio_util::sync::CancellationToken::new(),
                force: true,
            })
            .await;
        server.abort();
        assert_eq!(installed.unwrap(), "3.4.0");
        assert_eq!(odp.uploads(), [image.data]);
    }
}
