//! A stock Yealink T5-series phone for the tests: the web interface, with
//! the login and the upgrade in chunks, and the auto provisioning that runs
//! the installer's command on stock 96.86.0.20 and later, down to the
//! shell, the script, and the migration program, for which the test's
//! program runs.  Then the restart into Open Desk Phone or back to stock.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, bail, ensure};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::header::{CONTENT_LENGTH, CONTENT_TYPE, COOKIE, SET_COOKIE};
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::task::JoinHandle;

use crate::fake::OpenDeskPhone;
use crate::family::Target;
use crate::t5x_migrate::commands;

pub const CHUNK_SIZE: usize = 1024;
pub const MAC: &str = "80:5E:C0:12:34:56";
const TOKEN: &str = "t0ken";
/// How long the phone takes to restart.
const AWAY: Duration = Duration::from_secs(1);
/// How long the phone takes to restart after the migration: both systems
/// start from flash.
const MIGRATED_AWAY: Duration = Duration::from_secs(5);
/// The wrong passwords after which the phone refuses logins.
const TRIES: u32 = 3;

/// What runs in place of the migration program, with what it has on the
/// phone.
pub type Program = Arc<dyn Fn(Run) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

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
    /// The auto provisioning takes the NOTIFY of a provisioning server, as
    /// it does by default.
    pub pnp: bool,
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
            pnp: true,
        }
    }
}

/// What the migration program has on the phone: its arguments, and the
/// installer, over HTTP and TFTP.
#[derive(Clone)]
pub struct Run {
    phone: Arc<Mutex<State>>,
    arguments: Vec<String>,
    /// The TFTP server, and the program's name there.
    tftp: (std::net::SocketAddr, String),
}

impl Run {
    /// The program's command line, after `odp-t5x-migrate`.
    pub fn arguments(&self) -> &[String] {
        &self.arguments
    }

    /// What follows `--installer` on the command line.
    pub fn installer(&self) -> &str {
        &self.arguments[1]
    }

    /// The program, as the phone fetches it by TFTP.
    pub async fn fetched(&self) -> anyhow::Result<Vec<u8>> {
        crate::mock_phone::tftp(self.tftp.0, &self.tftp.1).await
    }

    /// What the installer serves under the visit's directory, over HTTP.
    pub async fn get(&self, name: &str) -> anyhow::Result<Bytes> {
        let r = reqwest::Client::new()
            .get(format!("{}{name}", self.installer()))
            .send()
            .await?;
        anyhow::ensure!(
            r.status() == reqwest::StatusCode::OK,
            "GET {name}: {}",
            r.status()
        );
        Ok(r.bytes().await?)
    }

    /// Sends backup `name`, and answers the installer's status and answer.
    pub async fn backup(&self, name: &str, data: &'static [u8]) -> (u16, String) {
        let r = reqwest::Client::new()
            .put(format!("{}{name}", self.installer()))
            .body(data)
            .send()
            .await
            .unwrap();
        let status = r.status().as_u16();
        (status, r.text().await.unwrap())
    }

    /// Reports `status`, and answers with the installer's status code.
    pub async fn report(&self, status: &str) -> u16 {
        let r = reqwest::Client::new()
            .post(format!(
                "{}{}",
                self.installer(),
                odp_t5x_migrate::protocol::STATUS
            ))
            .body(status.to_owned())
            .send()
            .await;
        r.unwrap().status().as_u16()
    }

    /// Asks the installer's TFTP server for `name` in the visit's
    /// directory: what the script does when the program did not arrive.
    pub async fn asks(&self, name: &str) -> anyhow::Result<Vec<u8>> {
        let dir = self.tftp.1.rsplit_once('/').unwrap().0;
        crate::mock_phone::tftp(self.tftp.0, &format!("{dir}/{name}")).await
    }

    /// Ends as the program does when the phone restarts: into Open Desk
    /// Phone, or back to stock when the loader hands the phone to U-Boot.
    pub fn restart_into(&self, odp: Option<Arc<OpenDeskPhone>>) {
        self.phone.lock().unwrap().restart_into(odp);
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
    /// What runs in place of the migration program.
    program: Option<Program>,
    /// The migration program runs: the script's lock is taken.
    running: bool,
    /// What the phone did, as the installer would want to know.
    requests: Vec<String>,
    /// Open Desk Phone, once the phone restarts into it.
    next: Option<Arc<OpenDeskPhone>>,
}

impl State {
    fn mode(&mut self) -> Mode {
        if let Mode::Away(until) = self.mode
            && Instant::now() >= until
            && !(self.phone.moves && self.upgrade == Upgrade::Uploading)
        {
            let odp = (self.upgrade == Upgrade::Uploading && self.phone.starts_odp)
                || self.next.is_some();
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

    /// [`Run::restart_into`].
    fn restart_into(&mut self, odp: Option<Arc<OpenDeskPhone>>) {
        self.next = odp;
        self.mode = Mode::Away(Instant::now() + MIGRATED_AWAY);
    }

    fn image(&self) -> Vec<u8> {
        self.chunks.values().flatten().copied().collect()
    }
}

pub struct Server {
    port: u16,
    /// Where the phone takes a NOTIFY for its auto provisioning.
    pnp_port: u16,
    state: Arc<Mutex<State>>,
    tasks: Vec<JoinHandle<()>>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.tasks.iter().for_each(JoinHandle::abort);
    }
}

impl Server {
    /// Serves `phone`, which runs Open Desk Phone `installed` after the
    /// installation.
    pub async fn start(phone: Phone, installed: &str) -> Server {
        let tcp = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = tcp.local_addr().unwrap().port();
        let udp = UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
        let pnp_port = udp.local_addr().unwrap().port();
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
            program: None,
            running: false,
            requests: Vec::new(),
            next: None,
        }));
        let served = state.clone();
        let web = tokio::spawn(async move {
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
        let provisioned = state.clone();
        let udp = Arc::new(udp);
        let pnp = tokio::spawn(async move {
            loop {
                let mut packet = vec![0u8; 2048];
                let Ok((len, from)) = udp.recv_from(&mut packet).await else {
                    continue;
                };
                packet.truncate(len);
                let (phone, udp) = (provisioned.clone(), udp.clone());
                tokio::spawn(async move {
                    if let Err(e) = notified(&phone, &udp, from, &packet).await {
                        phone.lock().unwrap().requests.push(format!("error: {e:#}"));
                    }
                });
            }
        });
        Server {
            port,
            pnp_port,
            state,
            tasks: vec![web, pnp],
        }
    }

    /// Where the phone takes the NOTIFY of its auto provisioning: on a
    /// phone, UDP port 5059.
    pub fn pnp_port(&self) -> u16 {
        self.pnp_port
    }

    /// Makes the installer's command start `program` in place of the
    /// migration program.
    pub fn set_program(&self, program: Program) {
        self.state.lock().unwrap().program = Some(program);
    }

    /// What the phone did, as the installer would want to know.
    pub fn did(&self) -> Vec<String> {
        self.state.lock().unwrap().requests.clone()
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

fn note(phone: &Mutex<State>, what: impl Into<String>) {
    phone.lock().unwrap().requests.push(what.into());
}

/// The auto provisioning of `phone` on a NOTIFY from `from`: it answers,
/// fetches the config, and runs the command in the config's `openvpn.url`
/// twice, around the download of the file, as stock does.
async fn notified(
    phone: &Arc<Mutex<State>>,
    udp: &UdpSocket,
    from: std::net::SocketAddr,
    packet: &[u8],
) -> anyhow::Result<()> {
    let text = String::from_utf8_lossy(packet);
    let Some((head, url)) = text.split_once("\r\n\r\n") else {
        bail!("no body in {text:?}");
    };
    ensure!(
        head.starts_with("NOTIFY sip:") && head.contains("\r\nEvent: ua-profile\r\n"),
        "{head:?}"
    );
    let url = url.trim();
    note(phone, format!("NOTIFY {url}"));
    if !phone.lock().unwrap().phone.pnp {
        return Ok(());
    }
    udp.send_to(b"SIP/2.0 200 OK\r\nContent-Length: 0\r\n\r\n", from)
        .await?;
    let config = reqwest::Client::new().get(url).send().await?.text().await?;
    note(phone, format!("GET {url}: {config:?}"));
    let file = config
        .lines()
        .find_map(|l| l.strip_prefix("openvpn.url = "))
        .context("no openvpn.url")?
        .trim_end();
    let name = file.rsplit('/').next().unwrap();
    let Some(command) = name
        .strip_prefix("odp$(")
        .and_then(|n| n.strip_suffix(").tar"))
    else {
        bail!("the name {name:?} holds no command");
    };
    // Stock puts the name into two shell commands.
    note(
        phone,
        format!("ran: cp -af \"/config/openvpn\"/* \"/tmp/{name}.bak\""),
    );
    shell(phone, command).await?;
    let r = reqwest::Client::new().get(file).send().await?;
    note(phone, format!("GET {file}: {}", r.status()));
    note(
        phone,
        format!("ran: /bin/tar -C \"/tmp/autop_tar_dir\" -xf \"/tmp/{name}\""),
    );
    shell(phone, command).await
}

/// The phone's shell on `command`, which reads the script from the
/// installer and runs it.
async fn shell(phone: &Arc<Mutex<State>>, command: &str) -> anyhow::Result<()> {
    let [busybox, "nc", host, rest, ..] = command.split_whitespace().collect::<Vec<_>>()[..] else {
        bail!("{command:?} is not a command for nc");
    };
    ensure!(busybox == "busybox", "{command:?}");
    let (port, pipe) = rest.split_once('|').context("no pipe to a shell")?;
    ensure!(pipe == "sh", "{command:?}");
    let host = host.parse::<std::net::IpAddr>()?;
    let port = port.parse::<u16>()?;
    let mut stream = TcpStream::connect((host, port)).await?;
    let mut script = String::new();
    stream.read_to_string(&mut script).await?;
    note(phone, "read the script");
    go(phone, &script).await
}

/// The script's `go`: the lock, the program by TFTP, and the program in
/// the background.
async fn go(phone: &Arc<Mutex<State>>, script: &str) -> anyhow::Result<()> {
    ensure!(script.starts_with("#!/bin/sh\n"), "{script:?}");
    if phone.lock().unwrap().running {
        note(phone, "the lock held: the command did nothing");
        return Ok(());
    }
    // The lock is the script's until the program starts.
    phone.lock().unwrap().running = true;
    let commands = commands(script).context("the script's commands")?;
    let program = crate::mock_phone::tftp(commands.program.0, &commands.program.1).await?;
    note(
        phone,
        format!(
            "tftp -g -r {} -l odp-t5x-migrate: {} bytes",
            commands.program.1,
            program.len()
        ),
    );
    note(
        phone,
        format!("ran: ./odp-t5x-migrate {}", commands.arguments.join(" ")),
    );
    let run = Run {
        phone: phone.clone(),
        arguments: commands.arguments,
        tftp: commands.program,
    };
    let program = phone
        .lock()
        .unwrap()
        .program
        .clone()
        .context("no stand-in for the migration program")?;
    let state = phone.clone();
    tokio::spawn(async move {
        program(run).await;
        // The program's lock goes when the program ends.
        state.lock().unwrap().running = false;
    });
    Ok(())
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
