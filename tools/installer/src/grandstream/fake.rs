//! A stock Grandstream ATA: the login, the status and Advanced Settings
//! pages, the restart, the firmware fetch at boot that Upgrade Via names,
//! the upload, and then Open Desk Phone.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::io;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use buffa::Message;
use bytes::Bytes;
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::header::{CONTENT_TYPE, COOKIE, SET_COOKIE};
use hyper::http::request::Parts;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use opendeskphone_web_services::pb;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::neighbors::{self, Mac};

pub const PASSWORD: &str = "admin";
/// The device MAC; the WAN port's is the next.
pub const MAC: [u8; 6] = [0x00, 0x0b, 0x82, 0x00, 0x00, 0x01];
const FILE: &str = "ht502fw.bin";
const DOWN: Duration = Duration::from_millis(400);

#[derive(Default)]
pub struct Options {
    /// Stock fetches the firmware that Upgrade Via names when it starts.
    pub fetch_at_boot: bool,
    /// Uploads ignored before one installs.
    pub ignored_uploads: u32,
    /// The restart answers with the login page.
    pub refuse_restart: bool,
    /// The device MAC, by default [`MAC`].
    pub mac: Option<[u8; 6]>,
    /// The program version stock reports, by default 1.0.0.2.
    pub version: Option<&'static str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Stock,
    Down,
    Odp,
}

pub struct State {
    mode: Mode,
    session: Option<String>,
    logins: u32,
    pub settings: BTreeMap<String, String>,
    /// Stock reports an uptime past its startup provisioning.
    settled: bool,
    pub uploads: u32,
    /// The firmware the ATA fetched or took in an upload.
    pub firmware: Option<Bytes>,
    odp_version: String,
    options: Options,
}

pub fn original_settings() -> BTreeMap<String, String> {
    [
        ("P212", "0"),
        ("P192", "fm.grandstream.com/gs"),
        ("P232", "pre"),
        ("P233", ""),
        ("P238", "1"),
        ("P145", "1"),
    ]
    .into_iter()
    .map(|(k, v)| (k.into(), v.into()))
    .collect()
}

pub struct Fake {
    pub port: u16,
    pub state: Arc<Mutex<State>>,
    task: JoinHandle<()>,
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Fake {
    pub async fn start(options: Options, odp_version: &str) -> Fake {
        Fake::start_at(([127, 0, 0, 1], 0).into(), options, odp_version).await
    }

    pub async fn start_at(addr: SocketAddr, options: Options, odp_version: &str) -> Fake {
        let listener = TcpListener::bind(addr).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = Arc::new(Mutex::new(State {
            mode: Mode::Stock,
            session: None,
            logins: 0,
            settings: original_settings(),
            settled: true,
            uploads: 0,
            firmware: None,
            odp_version: odp_version.into(),
            options,
        }));
        let served = state.clone();
        let task = tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                if served.lock().unwrap().mode == Mode::Down {
                    continue;
                }
                let state = served.clone();
                tokio::spawn(async move {
                    let service = hyper::service::service_fn(move |req| {
                        let state = state.clone();
                        async move { handle(state, req).await }
                    });
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(TokioIo::new(stream), service)
                        .await;
                });
            }
        });
        Fake { port, state, task }
    }
}

type Body = BoxBody<Bytes, Infallible>;
type Reply = Result<Response<Body>, io::Error>;

fn full(data: impl Into<Bytes>) -> Body {
    BodyExt::boxed(Full::new(data.into()))
}

fn html(body: String) -> Response<Body> {
    let mut r = Response::new(full(body));
    r.headers_mut()
        .insert(CONTENT_TYPE, "text/html; charset=utf-8".parse().unwrap());
    r
}

fn page(content: &str) -> String {
    format!(
        "<html><head><title>Grandstream Device Configuration</title></head><body>{content}\
         <input name=\"gnkey\" type=hidden value=0b82></body></html>"
    )
}

fn login_page(name: &str) -> String {
    page(&format!(
        r#"<form action="dologin" method="post" name="{name}"><input name="P2" type=password></form>"#
    ))
}

async fn handle(state: Arc<Mutex<State>>, req: Request<Incoming>) -> Reply {
    let mode = state.lock().unwrap().mode;
    match mode {
        // A connection from before the restart.
        Mode::Down => Err(io::Error::other("restarting")),
        Mode::Odp => Ok(odp(&state, &req)),
        Mode::Stock => stock(state, req).await,
    }
}

fn odp(state: &Mutex<State>, req: &Request<Incoming>) -> Response<Body> {
    if req.uri().path() != "/opendeskphone.v1.AuthService/GetSession" {
        let mut r = Response::new(full(Bytes::new()));
        *r.status_mut() = StatusCode::NOT_FOUND;
        return r;
    }
    let s = state.lock().unwrap();
    let session = pb::Session {
        model: pb::Model::MODEL_HT502.into(),
        version: s.odp_version.clone(),
        hostname: opendeskphone_state::hostname(
            "HT502",
            neighbors::offset(Mac::from(s.options.mac.unwrap_or(MAC)), 1).into_array(),
        ),
        ..Default::default()
    };
    let reply = pb::GetSessionResponse {
        session: Some(session).into(),
        ..Default::default()
    };
    let mut r = Response::new(full(reply.encode_to_vec()));
    r.headers_mut()
        .insert(CONTENT_TYPE, "application/proto".parse().unwrap());
    r
}

async fn stock(state: Arc<Mutex<State>>, req: Request<Incoming>) -> Reply {
    let (parts, body) = req.into_parts();
    if parts.uri.path() == "/cgi-bin/upload_firmware" {
        return upload(state, parts, body).await;
    }
    let body = body.collect().await.map_err(io::Error::other)?.to_bytes();
    let form: Vec<(String, String)> = serde_urlencoded::from_bytes(&body).unwrap_or_default();
    let field = |k: &str| form.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let mut s = state.lock().unwrap();
    let authed = authed(&s, &parts);
    let path = parts.uri.path();
    let reply = match (&parts.method, path) {
        (&Method::GET, "/") => html(login_page("loginForm")),
        (&Method::POST, "/cgi-bin/dologin") if field("P2").as_deref() == Some(PASSWORD) => {
            s.logins += 1;
            let id = format!("s{}", s.logins);
            s.session = Some(id.clone());
            let mut r = html(status_page(&s));
            r.headers_mut()
                .insert(SET_COOKIE, format!("session_id={id};").parse().unwrap());
            r
        }
        (&Method::POST, "/cgi-bin/dologin") => html(login_page("loginErrForm")),
        _ if path.starts_with("/cgi-bin/") && !authed => {
            s.session = None;
            html(login_page("loginForm"))
        }
        (&Method::GET, "/cgi-bin/index") => html(status_page(&s)),
        (&Method::GET, "/cgi-bin/config") => html(config_page(&s.settings)),
        (&Method::POST, "/cgi-bin/update") if field("apply").is_some() => {
            for (k, v) in form.iter().filter(|(k, _)| k.starts_with('P')) {
                s.settings.insert(k.clone(), v.clone());
            }
            html(page(
                "Your configuration changes have been applied and saved.",
            ))
        }
        (&Method::GET, "/cgi-bin/rs") => {
            s.session = None;
            if s.options.refuse_restart {
                html(login_page("loginForm"))
            } else {
                tokio::spawn(restart(state.clone()));
                html(page("The device is rebooting now..."))
            }
        }
        _ => {
            let mut r = Response::new(full(Bytes::new()));
            *r.status_mut() = StatusCode::NOT_FOUND;
            r
        }
    };
    Ok(reply)
}

fn status_page(s: &State) -> String {
    let uptime = if s.settled { "6 min" } else { "0 min" };
    let lan = Mac::from(s.options.mac.unwrap_or(MAC));
    let wan = neighbors::offset(lan, 1);
    let version = s.options.version.unwrap_or("1.0.0.2");
    page(&format!(
        r#"<table><tr><td><b>MAC Address: </b></td><td>&nbsp; WAN-- {wan}
LAN-- {lan}&nbsp(<B>Device MAC</B>)</td></tr>
<tr><td><b>WAN IP Address: </b></td><td>&nbsp; 127.0.0.1 </td></tr>
<tr><td><b>Product Model: </b></td><td>&nbsp; HT502 </td></tr>
<tr><td><b>Software Version: </b></td><td>&nbsp; Program -- {version} Bootloader -- 1.0.0.1</td></tr>
<tr><td><b>System Up Time: </b></td><td>&nbsp; 10:14:39 up {uptime} </td></tr></table>"#
    ))
}

fn config_page(settings: &BTreeMap<String, String>) -> String {
    let value = |k: &str| settings.get(k).cloned().unwrap_or_default();
    let radios = |k: &str, values: &[&str]| -> String {
        values
            .iter()
            .map(|v| {
                let checked = if value(k) == *v { " checked" } else { "" };
                format!(r#"<input type=radio name="{k}" value={v}{checked}>"#)
            })
            .collect()
    };
    page(&format!(
        r#"<form action="update" method="post">{}
<input type=text name="P192" value="{}"><input type=text name="P232" value="{}">
<input type=text name="P233" value="{}">{}{}</form>"#,
        radios("P212", &["0", "1", "2"]),
        value("P192"),
        value("P232"),
        value("P233"),
        radios("P238", &["0", "1", "2"]),
        radios("P145", &["0", "1"]),
    ))
}

fn set_mode(state: &Mutex<State>, mode: Mode) {
    state.lock().unwrap().mode = mode;
}

/// Restarts into stock, which fetches the firmware at boot when told to.
async fn restart(state: Arc<Mutex<State>>) {
    set_mode(&state, Mode::Down);
    tokio::time::sleep(DOWN).await;
    let url = {
        let mut s = state.lock().unwrap();
        s.mode = Mode::Stock;
        s.settled = false;
        let value = |k: &str| s.settings.get(k).cloned().unwrap_or_default();
        (s.options.fetch_at_boot && value("P212") == "1").then(|| {
            format!(
                "http://{}/{}{FILE}{}",
                value("P192"),
                value("P232"),
                value("P233")
            )
        })
    };
    let settle = {
        let state = state.clone();
        async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            state.lock().unwrap().settled = true;
        }
    };
    tokio::spawn(settle);
    let Some(url) = url else {
        return;
    };
    let fetched = async { reqwest::get(&url).await?.error_for_status()?.bytes().await };
    if let Ok(data) = fetched.await {
        state.lock().unwrap().firmware = Some(data);
        install(state).await;
    }
}

/// Writes the firmware, and restarts into Open Desk Phone.
async fn install(state: Arc<Mutex<State>>) {
    tokio::time::sleep(Duration::from_millis(100)).await;
    set_mode(&state, Mode::Down);
    tokio::time::sleep(DOWN).await;
    set_mode(&state, Mode::Odp);
}

fn authed(s: &State, parts: &Parts) -> bool {
    s.session.as_ref().is_some_and(|id| {
        parts
            .headers
            .get(COOKIE)
            .and_then(|c| c.to_str().ok())
            .is_some_and(|c| c.contains(&format!("session_id={id}")))
    })
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// Answers once the part's header is in, as stock's upload script does,
/// and ends the reply once the script has read the file.
async fn upload(state: Arc<Mutex<State>>, parts: Parts, mut body: Incoming) -> Reply {
    let head = format!(r#"name="firmware_file"; filename="{FILE}""#);
    let mut data = Vec::new();
    while !contains(&data, head.as_bytes()) && data.len() < 64 * 1024 {
        match body.frame().await {
            Some(Ok(frame)) => {
                if let Ok(chunk) = frame.into_data() {
                    data.extend_from_slice(&chunk);
                }
            }
            _ => break,
        }
    }
    let install_it = {
        let mut s = state.lock().unwrap();
        let ok = authed(&s, &parts) && contains(&data, head.as_bytes());
        s.session = None;
        if ok {
            s.uploads += 1;
        }
        ok.then_some(s.uploads > s.options.ignored_uploads)
    };
    let Some(install_it) = install_it else {
        let _ = body.collect().await;
        return Ok(html(page(
            r#"<form name="form1" action="upload_firmware"></form>"#,
        )));
    };
    let reply = page("You may relogin by clicking on the link below in 120 seconds.");
    let (tx, rx) = mpsc::channel(1);
    tx.send(Frame::data(Bytes::from(reply))).await.unwrap();
    tokio::spawn(async move {
        let Ok(rest) = body.collect().await else {
            return;
        };
        drop(tx);
        if install_it {
            data.extend_from_slice(&rest.to_bytes());
            state.lock().unwrap().firmware = Some(data.into());
            install(state).await;
        }
    });
    let frames = futures::stream::unfold(rx, |mut rx| async move {
        let frame = rx.recv().await?;
        Some((Ok::<_, Infallible>(frame), rx))
    });
    Ok(Response::new(BodyExt::boxed(StreamBody::new(frames))))
}
