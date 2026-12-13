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
    AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE, SERVER, TRANSFER_ENCODING, WWW_AUTHENTICATE,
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
        let tcp = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = tcp.local_addr().unwrap();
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
                tokio::spawn(async move {
                    let service = hyper::service::service_fn(move |req| {
                        let state = state.clone();
                        async move { Ok::<_, Infallible>(respond(&state, req).await) }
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

async fn respond(state: &Mutex<State>, req: Request<Incoming>) -> Response<Full<Bytes>> {
    let path = req.uri().path().to_owned();
    let mode = state.lock().unwrap().mode();
    if mode == Mode::OpenDeskPhone {
        return open_desk_phone(state, &path);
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
                Ok(id) if !id.model.name.eq_ignore_ascii_case(s.phone.model) => 105,
                Ok(id) if id.version.dotted() == INSTALLED => {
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

/// The phone after the installation: Open Desk Phone's web server, as far
/// as the installer asks it.
fn open_desk_phone(state: &Mutex<State>, path: &str) -> Response<Full<Bytes>> {
    if path != "/opendeskphone.v1.AuthService/GetSession" {
        return reply(StatusCode::NOT_FOUND, "text/plain", "");
    }
    let name = state.lock().unwrap().phone.model;
    let model = opendeskphone_state::Model::ALL
        .into_iter()
        .find(|m| m.name() == name)
        .unwrap();
    let body = pb::GetSessionResponse {
        session: Some(pb::Session {
            model: convert::model(model).into(),
            version: INSTALLED.into(),
            ..Default::default()
        })
        .into(),
        ..Default::default()
    }
    .encode_to_vec();
    let mut r = reply(StatusCode::OK, "application/proto", body);
    r.headers_mut()
        .insert(SERVER, "Open Desk Phone".parse().unwrap());
    r
}
