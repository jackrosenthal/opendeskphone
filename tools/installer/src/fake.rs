//! A stock Digium phone's web server for the tests: the CGIs the installer
//! calls, HTTP Digest as lighttpd asks for the login, and the restart into
//! Open Desk Phone once the phone has an image to install.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use buffa::Message;
use bytes::Bytes;
use dpma_proto::xml;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::header::{
    AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE, SERVER, SET_COOKIE, TRANSFER_ENCODING,
    WWW_AUTHENTICATE,
};
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use opendeskphone_recovery::migrate;
use opendeskphone_web_services::{convert, pb};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use crate::family::{Progress, Step, Target};

pub const INDEX: &str = r#"<!DOCTYPE html>
<html xmlns="http://www.w3.org/1999/xhtml" lang="en" xml:lang="en">
<head>
	<title>Digium Phone Settings</title>
</head>
<body></body>
</html>"#;
const REALM: &str = "Digium Phone Admin Login";
/// How long the phone takes to restart.
const AWAY: Duration = Duration::from_secs(1);
/// What the phone runs once it has installed an image.
const INSTALLED: &str = "3.3.0";

pub struct Phone {
    pub model: &'static str,
    /// As `prefetch.cgi` gives it, e.g., `2_9_28`.
    pub version: &'static str,
    pub password: &'static str,
    /// `prefetch.cgi` takes the login, as on the D60, D62, and D65.
    pub prefetch_login: bool,
    /// The configuration names firmware for the model, as a PBX's does.
    pub provisioned: bool,
    /// A D80 runs the kit as soon as `lan_port_mode` is saved, rather than
    /// when it starts.
    pub runs_on_save: bool,
    /// The version that the phone installs and then runs.
    pub installed: &'static str,
}

impl Phone {
    pub fn new(model: &'static str, version: &'static str) -> Self {
        Phone {
            model,
            version,
            password: "789",
            prefetch_login: false,
            provisioned: false,
            runs_on_save: false,
            installed: INSTALLED,
        }
    }
}

/// A multipart upload's file.
#[derive(Clone, Debug)]
pub struct Upload {
    pub path: String,
    pub name: String,
    pub file_name: String,
    pub content_type: String,
    pub data: Bytes,
    /// The request's `Content-Length`, when it was not chunked.
    pub length: Option<u64>,
}

/// What the phone was sent.
#[derive(Clone, Debug, Default)]
pub struct Seen {
    pub uploads: Vec<Upload>,
    /// The bodies `update.cgi` saved.
    pub settings: Vec<String>,
    pub restarts: usize,
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Stock,
    Away { until: Instant, next: Next },
    OpenDeskPhone,
}

#[derive(Clone, Copy, PartialEq)]
enum Next {
    Stock,
    OpenDeskPhone,
}

struct State {
    phone: Phone,
    mode: Mode,
    seen: Seen,
    kit: bool,
    lan_port_mode: bool,
    nonces: u32,
}

impl State {
    /// The phone's mode now, after a restart that has ended.
    fn mode(&mut self) -> Mode {
        if let Mode::Away { until, next } = self.mode
            && Instant::now() >= until
        {
            self.mode = match next {
                Next::Stock => Mode::Stock,
                Next::OpenDeskPhone => Mode::OpenDeskPhone,
            };
        }
        self.mode
    }

    fn restart(&mut self, into: Next) {
        self.mode = Mode::Away {
            until: Instant::now() + AWAY,
            next: into,
        };
    }

    /// The D80 runs the kit.
    fn migrate(&mut self) {
        if self.kit && self.lan_port_mode {
            self.restart(Next::OpenDeskPhone);
        }
    }
}

pub struct Server {
    addr: SocketAddr,
    state: Arc<Mutex<State>>,
    task: JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Server {
    pub async fn start(phone: Phone) -> Server {
        Server::start_at(phone, ([127, 0, 0, 1], 0).into()).await
    }

    pub async fn start_at(phone: Phone, addr: SocketAddr) -> Server {
        let tcp = TcpListener::bind(addr).await.unwrap();
        let addr = tcp.local_addr().unwrap();
        let odp = Arc::new(OpenDeskPhone::new(phone.model, phone.installed, false));
        let state = Arc::new(Mutex::new(State {
            phone,
            mode: Mode::Stock,
            seen: Seen::default(),
            kit: false,
            lan_port_mode: false,
            nonces: 0,
        }));
        let served = state.clone();
        let task = tokio::spawn(async move {
            loop {
                let (stream, _) = tcp.accept().await.unwrap();
                // A restarting phone has no web server.
                if matches!(served.lock().unwrap().mode(), Mode::Away { .. }) {
                    continue;
                }
                let state = served.clone();
                let odp = odp.clone();
                tokio::spawn(async move {
                    let service = hyper::service::service_fn(move |req| {
                        let (state, odp) = (state.clone(), odp.clone());
                        async move { Ok::<_, Infallible>(respond(&state, &odp, req).await) }
                    });
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(TokioIo::new(stream), service)
                        .await;
                });
            }
        });
        Server { addr, state, task }
    }

    pub fn target(&self) -> Target {
        Target {
            host: self.addr.ip(),
            port: Some(self.addr.port()),
            scheme: None,
        }
    }

    pub fn seen(&self) -> Seen {
        self.state.lock().unwrap().seen.clone()
    }
}

/// A [`Progress`] that keeps every step.
pub fn progress() -> (Progress, Arc<Mutex<Vec<Step>>>) {
    let steps = Arc::new(Mutex::new(Vec::new()));
    let kept = steps.clone();
    (Progress::new(move |s| kept.lock().unwrap().push(s)), steps)
}

fn reply(status: StatusCode, content_type: &str, body: impl Into<Bytes>) -> Response<Full<Bytes>> {
    let mut r = Response::new(Full::new(body.into()));
    *r.status_mut() = status;
    r.headers_mut()
        .insert(SERVER, "Lighttpd | TextDriven".parse().unwrap());
    r.headers_mut()
        .insert(CONTENT_TYPE, content_type.parse().unwrap());
    r
}

fn status(n: i32) -> Response<Full<Bytes>> {
    let body =
        format!("<?xml version=\"1.0\" ?>\n<response>\n    <status>{n}</status>\n</response>\n");
    reply(StatusCode::OK, "text/xml", body)
}

async fn respond(
    state: &Mutex<State>,
    odp: &OpenDeskPhone,
    req: Request<Incoming>,
) -> Response<Full<Bytes>> {
    let path = req.uri().path().to_owned();
    let mode = state.lock().unwrap().mode();
    if mode == Mode::OpenDeskPhone {
        return odp.respond(req).await;
    }
    let login = {
        let s = state.lock().unwrap();
        match path.as_str() {
            "/cgi-bin/prefetch.cgi" => s.phone.prefetch_login,
            "/cgi-bin/fetch.cgi"
            | "/cgi-bin/update.cgi"
            | "/cgi-bin/phone_restart.cgi"
            | "/firmware/" => true,
            _ => false,
        }
    };
    if login && !logged_in(state, &req) {
        let nonce = {
            let mut s = state.lock().unwrap();
            s.nonces += 1;
            format!("{:032x}", s.nonces)
        };
        let mut r = reply(StatusCode::UNAUTHORIZED, "text/html", "401 Unauthorized");
        let prompt =
            format!(r#"Digest realm="{REALM}", charset="UTF-8", nonce="{nonce}", qop="auth""#);
        r.headers_mut()
            .insert(WWW_AUTHENTICATE, prompt.parse().unwrap());
        return r;
    }
    match (req.method(), path.as_str()) {
        (&Method::GET, "/") => reply(StatusCode::OK, "text/html", INDEX),
        (&Method::GET, "/firmware/") => reply(StatusCode::OK, "text/html", INDEX),
        (&Method::POST, "/cgi-bin/prefetch.cgi") => config(state, false),
        (&Method::POST, "/cgi-bin/fetch.cgi") => config(state, true),
        (&Method::POST, "/cgi-bin/update_firmware.cgi") => {
            let Some(upload) = upload(req, &path).await else {
                return status(101);
            };
            let mut s = state.lock().unwrap();
            let answer = match crate::image::verify(&upload.data) {
                Ok(id) if id.model_names() != s.phone.model => 105,
                Ok(id) if id.version.dotted() == s.phone.installed => {
                    s.restart(Next::OpenDeskPhone);
                    1
                }
                _ => 102,
            };
            s.seen.uploads.push(upload);
            status(answer)
        }
        (&Method::POST, "/cgi-bin/upload_file.cgi") => {
            let Some(upload) = upload(req, &path).await else {
                return status(101);
            };
            let mut s = state.lock().unwrap();
            s.kit = upload.data.starts_with(b"#!/system/bin/sh\n");
            s.seen.uploads.push(upload);
            status(1)
        }
        (&Method::POST, "/cgi-bin/update.cgi") => {
            let body = req.into_body().collect().await.unwrap().to_bytes();
            let body = String::from_utf8_lossy(&body).into_owned();
            let mut s = state.lock().unwrap();
            s.lan_port_mode = xml::tags(&body, "setting").into_iter().any(|t| {
                xml::attr(t, "id").as_deref() == Some("lan_port_mode")
                    && xml::attr(t, "value").as_deref() == Some(migrate::LAN_PORT_MODE)
            });
            s.seen.settings.push(body);
            if s.phone.runs_on_save {
                s.migrate();
            }
            status(1)
        }
        (&Method::POST, "/cgi-bin/phone_restart.cgi") => {
            let mut s = state.lock().unwrap();
            s.seen.restarts += 1;
            s.restart(Next::Stock);
            s.migrate();
            status(1)
        }
        _ => reply(StatusCode::NOT_FOUND, "text/html", "404 Not Found"),
    }
}

/// Whether the request carries a Digest response for `admin` and the
/// phone's password to a nonce the phone gave.
fn logged_in(state: &Mutex<State>, req: &Request<Incoming>) -> bool {
    let Some(header) = req
        .headers()
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| digest_auth::AuthorizationHeader::parse(v).ok())
    else {
        return false;
    };
    let s = state.lock().unwrap();
    let issued = u32::from_str_radix(&header.nonce, 16).is_ok_and(|n| n >= 1 && n <= s.nonces);
    let context = digest_auth::AuthContext::new_with_method(
        "admin",
        s.phone.password,
        header.uri.as_str(),
        None::<&[u8]>,
        digest_auth::HttpMethod::from(req.method().as_str()),
    );
    let mut expected = header.clone();
    expected.digest(&context);
    issued
        && header.username == "admin"
        && header.realm == REALM
        && header.uri == req.uri().path()
        && expected.response == header.response
}

/// `prefetch.cgi`, or with `full`, `fetch.cgi`, in the form the stock CGIs
/// write.
fn config(state: &Mutex<State>, full: bool) -> Response<Full<Bytes>> {
    let s = state.lock().unwrap();
    let Phone { model, version, .. } = s.phone;
    let firmwares = if full && s.phone.provisioned {
        format!(
            "        <firmwares>\n            <firmware model=\"{model}\" version=\"{version}\" \
             url=\"http://pbx.example/{version}_{model}_firmware.eff\" />\n        </firmwares>\n"
        )
    } else {
        String::new()
    };
    let body = format!(
        "<?xml version=\"1.0\" ?>\n<response>\n    <firmware version=\"{version}\" />\n    \
         <config>\n        <setting id=\"phone_model\" value=\"{model}\" conflict=\"freeze\" />\n        \
         <setting id=\"web_ui_enabled\" value=\"1\" />\n{firmwares}    </config>\n</response>\n"
    );
    reply(StatusCode::OK, "text/xml", body)
}

/// The file of a multipart upload.
async fn upload(req: Request<Incoming>, path: &str) -> Option<Upload> {
    let length = match req.headers().get(TRANSFER_ENCODING) {
        Some(_) => None,
        None => req
            .headers()
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok()?.parse().ok()),
    };
    let boundary = req
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| multer::parse_boundary(v).ok())?;
    let mut form = multer::Multipart::new(req.into_body().into_data_stream(), boundary);
    let field = form.next_field().await.ok()??;
    let name = field.name()?.to_owned();
    let file_name = field.file_name()?.to_owned();
    let content_type = field.content_type()?.to_string();
    let data = field.bytes().await.ok()?;
    Some(Upload {
        path: path.into(),
        name,
        file_name,
        content_type,
        data,
        length,
    })
}

/// Open Desk Phone's web server, as far as the installer asks it: the
/// session, the login with the default password, and a firmware upload and
/// its install.
pub struct OpenDeskPhone {
    hostname: String,
    model: opendeskphone_state::Model,
    state: Mutex<Running>,
}

struct Running {
    version: String,
    recovery: bool,
    /// The version of the image uploaded last.
    staged: Option<String>,
    uploads: Vec<Bytes>,
}

impl OpenDeskPhone {
    /// A device of `model` that runs `version`; with `recovery`, its
    /// recovery system.
    pub fn new(model: &str, version: &str, recovery: bool) -> Self {
        let model = opendeskphone_state::Model::ALL
            .into_iter()
            .find(|m| m.name() == model)
            .unwrap();
        OpenDeskPhone {
            hostname: String::new(),
            model,
            state: Mutex::new(Running {
                version: version.into(),
                recovery,
                staged: None,
                uploads: Vec::new(),
            }),
        }
    }

    /// Names the device after `mac`, as Open Desk Phone does by default.
    pub fn with_mac(mut self, mac: &str) -> Self {
        let mac: crate::neighbors::Mac = mac.parse().unwrap();
        self.hostname = opendeskphone_state::hostname(self.model.name(), mac.into_array());
        self
    }

    /// The images uploaded, most recent last.
    pub fn uploads(&self) -> Vec<Bytes> {
        self.state.lock().unwrap().uploads.clone()
    }

    pub async fn respond(&self, req: Request<Incoming>) -> Response<Full<Bytes>> {
        let path = req.uri().path().to_owned();
        let allow_other_model = req
            .uri()
            .query()
            .is_some_and(opendeskphone_web_services::allows_other_model);
        let body = req.into_body().collect().await.unwrap().to_bytes();
        let mut running = self.state.lock().unwrap();
        let model = convert::model(self.model);
        let session = pb::Session {
            model: model.into(),
            version: running.version.clone(),
            recovery_image: running.recovery,
            hostname: self.hostname.clone(),
            ..Default::default()
        };
        match path.as_str() {
            "/opendeskphone.v1.AuthService/GetSession" => proto(&pb::GetSessionResponse {
                session: Some(session).into(),
                ..Default::default()
            }),
            "/opendeskphone.v1.AuthService/Login" => {
                let login = pb::LoginRequest::decode_from_slice(&body).unwrap();
                if login.password != opendeskphone_web_auth::DEFAULT_PASSWORD {
                    let refused = r#"{"code":"unauthenticated","message":"Incorrect password."}"#;
                    return odp_reply(StatusCode::UNAUTHORIZED, "application/json", refused);
                }
                let mut r = proto(&pb::LoginResponse {
                    session: Some(pb::Session {
                        authenticated: true,
                        csrf_token: "csrf".into(),
                        ..session
                    })
                    .into(),
                    ..Default::default()
                });
                let cookie = format!("{}=1; Path=/", opendeskphone_web_auth::COOKIE);
                r.headers_mut().insert(SET_COOKIE, cookie.parse().unwrap());
                r
            }
            "/opendeskphone.v1.FirmwareService/GetFirmware" => {
                proto(&pb::GetFirmwareResponse::default())
            }
            "/upload/firmware" => {
                let id = crate::image::verify(&body).unwrap();
                if !allow_other_model && id.model_names() != self.model.name() {
                    let message = format!(
                        "This firmware is for the {}, and this phone is a {}.",
                        id.model_names(),
                        self.model.name()
                    );
                    let refused =
                        serde_json::json!({"code": "failed_precondition", "message": message});
                    return odp_reply(
                        StatusCode::BAD_REQUEST,
                        "application/json",
                        refused.to_string(),
                    );
                }
                let version = id.version.dotted();
                let uploaded = pb::UploadedFirmware {
                    upload_id: "1".into(),
                    model: model.into(),
                    version: version.clone(),
                    ..Default::default()
                };
                running.staged = Some(version);
                running.uploads.push(body);
                let json = serde_json::to_vec(&uploaded).unwrap();
                odp_reply(StatusCode::OK, "application/json", json)
            }
            "/opendeskphone.v1.FirmwareService/InstallFirmware" => {
                if let Some(version) = running.staged.take() {
                    running.version = version;
                    running.recovery = false;
                }
                proto(&pb::InstallFirmwareResponse::default())
            }
            _ => odp_reply(StatusCode::NOT_FOUND, "text/plain", ""),
        }
    }
}

/// Serves `odp` on 127.0.0.1 until the task is aborted.
pub async fn serve(odp: Arc<OpenDeskPhone>) -> (Target, JoinHandle<()>) {
    let tcp = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = tcp.local_addr().unwrap();
    let task = tokio::spawn(async move {
        loop {
            let (stream, _) = tcp.accept().await.unwrap();
            let odp = odp.clone();
            tokio::spawn(async move {
                let service = hyper::service::service_fn(move |req| {
                    let odp = odp.clone();
                    async move { Ok::<_, Infallible>(odp.respond(req).await) }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    });
    let target = Target {
        host: addr.ip(),
        port: Some(addr.port()),
        scheme: None,
    };
    (target, task)
}

fn odp_reply(
    status: StatusCode,
    content_type: &str,
    body: impl Into<Bytes>,
) -> Response<Full<Bytes>> {
    let mut r = reply(status, content_type, body);
    r.headers_mut()
        .insert(SERVER, "Open Desk Phone".parse().unwrap());
    r
}

fn proto(message: &impl Message) -> Response<Full<Bytes>> {
    odp_reply(StatusCode::OK, "application/proto", message.encode_to_vec())
}
