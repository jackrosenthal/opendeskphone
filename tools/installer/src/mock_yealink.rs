//! A stock Yealink T5-series phone's web interface for the tests: the login,
//! the upgrade in chunks, and the restart into Open Desk Phone or stock.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::header::{CONTENT_LENGTH, CONTENT_TYPE, COOKIE, SET_COOKIE};
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use crate::fake::OpenDeskPhone;
use crate::family::Target;

pub const CHUNK_SIZE: usize = 1024;
pub const MAC: &str = "80:5E:C0:12:34:56";
const TOKEN: &str = "t0ken";
/// How long the phone takes to restart.
const AWAY: Duration = Duration::from_secs(1);
/// The wrong passwords after which the phone refuses logins.
const TRIES: u32 = 3;

pub struct Phone {
    pub model: &'static str,
    pub version: &'static str,
    pub password: &'static str,
    /// From version 85 on, the phone reads the image while it receives it.
    pub streams: bool,
    /// The code that the phone refuses the image with.
    pub refuses: Option<i32>,
    /// The boot loader starts Open Desk Phone.
    pub starts_odp: bool,
    /// The phone keeps the connection of the last request open when it
    /// restarts, rather than drop it.
    pub hangs: bool,
    /// Open Desk Phone has another address.
    pub moves: bool,
}

impl Phone {
    pub fn new(version: &'static str) -> Self {
        Phone {
            model: "T54W",
            version,
            password: "admin",
            streams: !version.starts_with("96.84."),
            refuses: None,
            starts_odp: true,
            hangs: false,
            moves: false,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Stock,
    Away(Instant),
    OpenDeskPhone,
}

#[derive(Clone, Copy, PartialEq)]
enum Upgrade {
    Idle,
    Ready,
    Uploading,
    Failed(i32),
}

struct State {
    phone: Phone,
    mode: Mode,
    /// The number of the session that is logged in.
    session: Option<u32>,
    sessions: u32,
    wrong: u32,
    upgrade: Upgrade,
    chunks: BTreeMap<usize, Bytes>,
    size: usize,
    restarts: u32,
}

impl State {
    fn mode(&mut self) -> Mode {
        if let Mode::Away(until) = self.mode
            && Instant::now() >= until
            && !(self.phone.moves && self.upgrade == Upgrade::Uploading)
        {
            let odp = self.upgrade == Upgrade::Uploading && self.phone.starts_odp;
            self.mode = if odp {
                Mode::OpenDeskPhone
            } else {
                Mode::Stock
            };
            self.upgrade = Upgrade::Idle;
            self.session = None;
        }
        self.mode
    }

    fn restart(&mut self) {
        self.mode = Mode::Away(Instant::now() + AWAY);
    }

    fn image(&self) -> Vec<u8> {
        self.chunks.values().flatten().copied().collect()
    }
}

pub struct Server {
    port: u16,
    state: Arc<Mutex<State>>,
    task: JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Server {
    /// Serves `phone`, which runs Open Desk Phone `installed` after the
    /// installation.
    pub async fn start(phone: Phone, installed: &str) -> Server {
        let tcp = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = tcp.local_addr().unwrap().port();
        let odp = Arc::new(OpenDeskPhone::new(phone.model, installed, false));
        let state = Arc::new(Mutex::new(State {
            phone,
            mode: Mode::Stock,
            session: None,
            sessions: 0,
            wrong: 0,
            upgrade: Upgrade::Idle,
            chunks: BTreeMap::new(),
            size: 0,
            restarts: 0,
        }));
        let served = state.clone();
        let task = tokio::spawn(async move {
            loop {
                let (stream, _) = tcp.accept().await.unwrap();
                if matches!(served.lock().unwrap().mode(), Mode::Away(_)) {
                    continue;
                }
                let (state, odp) = (served.clone(), odp.clone());
                tokio::spawn(async move {
                    let service = hyper::service::service_fn(move |req| {
                        let (state, odp) = (state.clone(), odp.clone());
                        async move {
                            let mode = state.lock().unwrap().mode();
                            match mode {
                                Mode::OpenDeskPhone => Ok(odp.respond(req).await),
                                Mode::Away(_) => Err(Dropped),
                                Mode::Stock => respond(&state, req).await,
                            }
                        }
                    });
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(TokioIo::new(stream), service)
                        .await;
                });
            }
        });
        Server { port, state, task }
    }

    pub fn target(&self) -> Target {
        Target {
            host: [127, 0, 0, 1].into(),
            port: Some(self.port),
            scheme: None,
        }
    }

    pub fn image(&self) -> Vec<u8> {
        self.state.lock().unwrap().image()
    }

    /// How often the phone was asked to restart.
    pub fn restarts(&self) -> u32 {
        self.state.lock().unwrap().restarts
    }
}

/// The phone drops the connection without an answer.
#[derive(Debug)]
struct Dropped;

impl std::fmt::Display for Dropped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("dropped")
    }
}

impl std::error::Error for Dropped {}

impl From<Infallible> for Dropped {
    fn from(e: Infallible) -> Self {
        match e {}
    }
}

fn reply(status: StatusCode, body: Value) -> Response<Full<Bytes>> {
    let mut r = Response::new(Full::new(body.to_string().into()));
    *r.status_mut() = status;
    r.headers_mut()
        .insert(CONTENT_TYPE, "text/html".parse().unwrap());
    r
}

fn ok(data: Value) -> Response<Full<Bytes>> {
    reply(StatusCode::OK, json!({"ret": "ok", "data": data}))
}

fn failed(status: StatusCode, error: Value) -> Response<Full<Bytes>> {
    reply(
        status,
        json!({"ret": "failed", "data": false, "error": error}),
    )
}

async fn respond(
    state: &Mutex<State>,
    req: Request<Incoming>,
) -> Result<Response<Full<Bytes>>, Dropped> {
    let path = req.uri().path().to_owned();
    let query: BTreeMap<String, String> =
        serde_urlencoded::from_str(req.uri().query().unwrap_or_default()).unwrap();
    let header = |name| {
        req.headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned()
    };
    if req.method() == Method::POST && header(CONTENT_LENGTH).is_empty() {
        return Ok(reply(StatusCode::LENGTH_REQUIRED, Value::Null));
    }
    let (cookie, content_type) = (header(COOKIE), header(CONTENT_TYPE));
    let body = req.into_body().collect().await.map_err(|_| Dropped)?;
    let body = body.to_bytes();

    if path == "/api/auth/login" {
        return Ok(login(&mut state.lock().unwrap(), &body));
    }
    {
        let s = state.lock().unwrap();
        let session = s.session.map(|n| format!("JSESSIONID={n}"));
        if session.as_ref() != Some(&cookie) {
            let error = json!({
                "webStatus": "noauth", "phoneName": s.phone.model, "firmware": s.phone.version,
                "phoneTimeYear": "2020", "langList": null, "transToHTTPS": s.phone.streams,
            });
            return Ok(failed(StatusCode::OK, error));
        }
    }
    if path != "/api/common/info"
        && path != "/api/upgrade/askupgrade"
        && query.get("token").map(String::as_str) != Some(TOKEN)
    {
        return Ok(failed(StatusCode::OK, json!({"webStatus": "503"})));
    }
    match path.as_str() {
        "/api/common/info" => {
            let s = state.lock().unwrap();
            Ok(ok(json!({
                "wui.device.phoneName": s.phone.model,
                "wui.device.firmware": s.phone.version,
                "wui.device.mac": MAC,
                "wui.common.token": TOKEN,
            })))
        }
        "/api/auth/logout" => {
            state.lock().unwrap().session = None;
            Ok(ok(json!(true)))
        }
        "/api/system/reboot" => {
            let mut s = state.lock().unwrap();
            s.restarts += 1;
            s.upgrade = Upgrade::Idle;
            s.restart();
            Ok(ok(json!(true)))
        }
        "/api/upgrade/beforeupgrade" => {
            let mut s = state.lock().unwrap();
            if s.upgrade != Upgrade::Idle {
                let error = json!({"msg": "error_being_upgrading"});
                return Ok(failed(StatusCode::OK, error));
            }
            s.upgrade = Upgrade::Ready;
            Ok(ok(json!("ok")))
        }
        "/api/upgrade/askupgrade" => Ok(match state.lock().unwrap().upgrade {
            Upgrade::Idle => reply(StatusCode::OK, json!({"ret": "failed", "data": false})),
            Upgrade::Ready => ok(json!("ready")),
            Upgrade::Uploading => ok(json!("upload")),
            Upgrade::Failed(code) => failed(
                StatusCode::OK,
                json!({"msg": "error", "code": code.to_string()}),
            ),
        }),
        "/api/upgrade/upgrade" => upgrade(state, &query, &content_type, body).await,
        _ => Ok(reply(StatusCode::NOT_FOUND, json!({}))),
    }
}

fn login(s: &mut State, body: &[u8]) -> Response<Full<Bytes>> {
    let form: BTreeMap<String, String> = serde_urlencoded::from_bytes(body).unwrap();
    let right = form["username"] == "admin" && form["pwd"] == s.phone.password;
    if s.wrong < TRIES && !right {
        s.wrong += 1;
    }
    if s.wrong >= TRIES {
        let error = json!({"webStatus": "lock", "lockTime": "3"});
        return failed(StatusCode::FORBIDDEN, error);
    }
    if !right {
        let error = json!({"webStatus": "error", "msg": "error_username_or_password_is_wrong"});
        return failed(StatusCode::OK, error);
    }
    s.wrong = 0;
    s.sessions += 1;
    s.session = Some(s.sessions);
    let mut r = ok(json!(true));
    let cookie = format!("JSESSIONID={}; Path=/; HttpOnly", s.sessions);
    r.headers_mut().insert(SET_COOKIE, cookie.parse().unwrap());
    r
}

async fn upgrade(
    state: &Mutex<State>,
    query: &BTreeMap<String, String>,
    content_type: &str,
    body: Bytes,
) -> Result<Response<Full<Bytes>>, Dropped> {
    assert_eq!(query["uType"], "chunk");
    let refused = || failed(StatusCode::NOT_FOUND, json!({"msg": "error_refuse_chunk"}));
    match query["phase"].as_str() {
        "start" => {
            let mut s = state.lock().unwrap();
            if s.upgrade != Upgrade::Ready {
                return Ok(refused());
            }
            s.size = query["size"].parse().unwrap();
            Ok(ok(json!({"uid": "0_15_18", "chunk_size": CHUNK_SIZE})))
        }
        "upload" => {
            assert_eq!(query["uid"], "0_15_18");
            let offset = query["start_offset"].parse().unwrap();
            let boundary = multer::parse_boundary(content_type).unwrap();
            let body = futures::stream::iter([Ok::<_, Infallible>(body)]);
            let mut form = multer::Multipart::new(body, boundary);
            let field = form.next_field().await.unwrap().unwrap();
            assert_eq!(
                (field.name(), field.file_name()),
                (Some("chunk"), Some("blob"))
            );
            let data = field.bytes().await.unwrap();
            let stuck = {
                let mut s = state.lock().unwrap();
                s.chunks.insert(offset, data);
                // The reader has stopped, and so the chunk after the refusal
                // waits for room.
                let stuck = matches!(s.upgrade, Upgrade::Failed(_));
                if let (true, Some(code)) = (s.phone.streams, s.phone.refuses) {
                    s.upgrade = Upgrade::Failed(code);
                }
                stuck
            };
            if stuck {
                std::future::pending::<()>().await;
            }
            Ok(ok(json!("ok")))
        }
        "finish" => {
            let hangs = {
                let mut s = state.lock().unwrap();
                assert_eq!(s.image().len(), s.size);
                if let Some(code) = s.phone.refuses {
                    s.upgrade = Upgrade::Failed(code);
                    let error = json!({"msg": "error_upgrade_failed"});
                    return Ok(failed(StatusCode::OK, error));
                }
                s.upgrade = Upgrade::Uploading;
                s.restart();
                if s.phone.streams {
                    return Ok(ok(json!("ok")));
                }
                s.phone.hangs
            };
            if hangs {
                std::future::pending::<()>().await;
            }
            Err(Dropped)
        }
        phase => panic!("{phase}"),
    }
}
