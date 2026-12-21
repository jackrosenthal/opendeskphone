//! A stand-in for a Poly VVX on its stock firmware, for the tests of the
//! VVX family: the web server's login, the pages the installer reads, what
//! the phone does with the settings the installer posts and with its
//! request for a software upgrade, and the phone's updater, which runs the
//! command the installer stored where the stock updater's signature parser
//! overflows.  The page formats, request names, and addresses here are the
//! phone's, not the installer's, so that the tests check the installer
//! against what the phone takes.

use std::collections::HashMap;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, bail, ensure};
use base64::prelude::{BASE64_STANDARD, Engine as _};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::header::{CONTENT_TYPE, SET_COOKIE};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use odp_vvx_migrate::protocol::TOOL;
use percent_encoding::percent_decode_str;
use sha1::{Digest as _, Sha1};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

use crate::fake;
use crate::family::{Device, Firmware};
use crate::mock_phone;

/// The factory admin password.
pub const FACTORY_PASSWORD: &str = "456";
/// The Admin account.
const USER: &str = "Polycom";
const LOCK_AFTER_FAILURES: usize = 5;
const LOCK_FOR: Duration = Duration::from_secs(60);
/// How long the phone's web server is away while the phone restarts.
const RESTART: Duration = Duration::from_millis(300);
/// How long the phone is away when its power is cycled.
const POWER_CYCLE: Duration = Duration::from_millis(200);
/// How long the stock TFTP client waits for an answer.
const TFTP_WAIT: Duration = Duration::from_secs(2);

/// In the stock updaters: where the copy of the signatures starts before
/// the saved `r4` and the return address, the same in each.
const SIG_TO_R4: usize = 0x2934 - 0x875;
const SIG_TO_LR: usize = 0x2954 - 0x875;

/// An updater's addresses: where its copy of the device configuration keeps
/// the CPE Username (the command), the code an overflow can return into,
/// which hands `r4` to `system`, and `system`.
#[derive(Clone, Copy)]
struct Updater {
    command: u32,
    to_argument: u32,
    system: u32,
}

/// The updaters of the stock software images of UC Software 5.9.8, by the
/// first two fields of the part numbers of the phones that share them.
const UPDATERS: [(&str, Updater); 11] = [
    // The VVX 300, 310, 400, and 410.
    (
        "3111-461",
        Updater {
            command: 0x11_a038 + 0x15_f3,
            to_argument: 0x0001_3ec4,
            system: 0x0000_fdf0,
        },
    ),
    // The VVX 301, 311, 401, and 411.
    (
        "3111-483",
        Updater {
            command: 0x12_6920 + 0x19_fb,
            to_argument: 0x0001_40a0,
            system: 0x0000_ff04,
        },
    ),
    (
        "3111-484",
        Updater {
            command: 0x12_6920 + 0x19_fb,
            to_argument: 0x0001_40a0,
            system: 0x0000_ff04,
        },
    ),
    // The VVX 500 and 600.
    (
        "3111-445",
        Updater {
            command: 0x16_b5c8 + 0x19_fb,
            to_argument: 0x0001_3cb0,
            system: 0x0000_ff2c,
        },
    ),
    (
        "3111-446",
        Updater {
            command: 0x16_b5c8 + 0x19_fb,
            to_argument: 0x0001_3cb0,
            system: 0x0000_ff2c,
        },
    ),
    // The VVX 250, 350, and 450.
    (
        "3111-4882",
        Updater {
            command: 0x12_69d0 + 0x19_fb,
            to_argument: 0x0001_3ea8,
            system: 0x0001_0030,
        },
    ),
    (
        "3111-4883",
        Updater {
            command: 0x12_69d0 + 0x19_fb,
            to_argument: 0x0001_3ea8,
            system: 0x0001_0030,
        },
    ),
    (
        "3111-4884",
        Updater {
            command: 0x12_69d0 + 0x19_fb,
            to_argument: 0x0001_3ea8,
            system: 0x0001_0030,
        },
    ),
    // The VVX 150 and 201.
    (
        "3111-4881",
        Updater {
            command: 0x11_1aa8 + 0x15_f3,
            to_argument: 0x0001_34a8,
            system: 0x0000_fdac,
        },
    ),
    (
        "3111-4045",
        Updater {
            command: 0x11_1aa8 + 0x15_f3,
            to_argument: 0x0001_34a8,
            system: 0x0000_fdac,
        },
    ),
    // The VVX 101.
    (
        "3111-4025",
        Updater {
            command: 0x10_fde0 + 0x14_8b,
            to_argument: 0x0001_3428,
            system: 0x0000_fd30,
        },
    ),
];

/// Whether the stock updater of the phone of part number `part_number` runs
/// the installer's `command` on `image`.
pub(crate) fn updater_runs(image: &[u8], command: &str, part_number: &str) -> bool {
    updater(part_number).is_some_and(|updater| runs_command(image, command, updater))
}

/// The updater of the stock software image that a phone of part number
/// `part_number` runs; `None` for a phone that is no VVX.
fn updater(part_number: &str) -> Option<Updater> {
    let mut found = UPDATERS
        .iter()
        .filter(|(prefix, _)| part_number.starts_with(prefix));
    let updater = found.next().map(|(_, updater)| *updater);
    assert!(
        found.next().is_none(),
        "{part_number} names two stock images"
    );
    updater
}
/// The signatures the updater verifies before its parser sees any value.
const VERIFIED: [usize; 3] = [3, 4, 7];

/// The settings the installer changes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    /// The CPE Username.
    pub cpe_username: String,
    /// The custom software upgrade server.
    pub custom_server: String,
    /// The upgrade the phone was asked for, which `clearUpgradeServer`
    /// empties.
    pub upgrade_url: String,
}

struct Product {
    model: &'static str,
    part_number: &'static str,
    version: &'static str,
    mac: &'static str,
    /// The older firmware, which takes the login on every page.
    older: bool,
    /// The updater of the phone's stock software image.
    updater: Option<Updater>,
}

/// What runs in place of the migration program, with its arguments; answers
/// its exit status.
pub type Program =
    Arc<dyn Fn(Vec<String>) -> Pin<Box<dyn Future<Output = i32> + Send>> + Send + Sync>;

/// A stand-in for one phone.  Dropping it stops it.
pub struct Phone {
    inner: Arc<Inner>,
    endpoint: String,
    cancel: CancellationToken,
}

struct Inner {
    product: Mutex<Product>,
    password: Mutex<String>,
    /// The newer firmware's web sessions, by the cookie's value, each
    /// with its CSRF token.
    sessions: Mutex<HashMap<String, String>>,
    settings: Mutex<Settings>,
    failures: Mutex<Vec<Instant>>,
    locked_until: Mutex<Option<Instant>>,
    /// Each request answered, and each step of the phone's software
    /// upgrade, most recent last.
    requests: Mutex<Vec<String>>,
    /// The phone's `/tmp`, by name.
    files: Mutex<HashMap<String, Vec<u8>>>,
    program: Mutex<Option<Program>>,
    /// What answers once the phone left its stock firmware.
    restarted: Mutex<Option<Arc<fake::OpenDeskPhone>>>,
    down: AtomicBool,
    /// The phone is in its updater, which starts no application while it
    /// runs the installer's command: the phone has no web server until its
    /// power is cycled.
    in_updater: AtomicBool,
    sessions_seen: AtomicU64,
    refuse_upgrade: AtomicBool,
    /// The updater finds no command in the upgrade image, as on software
    /// the image does not reach.
    no_command: AtomicBool,
}

impl Drop for Phone {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// What a login attempt came to.
#[derive(Debug)]
enum Attempt {
    Yes,
    Invalid,
    OneLeft,
    Locked(Option<u64>),
}

impl Phone {
    /// Starts the stand-in for a VVX 400 on UC Software 5.9.8, with the
    /// factory admin password.
    pub async fn start() -> anyhow::Result<Phone> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}", listener.local_addr()?);
        let inner = Arc::new(Inner {
            product: Mutex::new(Product {
                model: "VVX 400",
                part_number: "3111-46157-002",
                version: "5.9.8.5760",
                mac: "64:16:66:1A:B2:C3",
                older: false,
                updater: updater("3111-46157-002"),
            }),
            password: Mutex::new(FACTORY_PASSWORD.into()),
            sessions: Mutex::new(HashMap::new()),
            settings: Mutex::new(Settings::default()),
            failures: Mutex::new(Vec::new()),
            locked_until: Mutex::new(None),
            requests: Mutex::new(Vec::new()),
            files: Mutex::new(HashMap::new()),
            program: Mutex::new(None),
            restarted: Mutex::new(None),
            down: AtomicBool::new(false),
            in_updater: AtomicBool::new(false),
            sessions_seen: AtomicU64::new(0),
            refuse_upgrade: AtomicBool::new(false),
            no_command: AtomicBool::new(false),
        });
        let cancel = CancellationToken::new();
        let serving = {
            let inner = inner.clone();
            let cancel = cancel.clone();
            async move {
                loop {
                    let accepted = tokio::select! {
                        accepted = listener.accept() => accepted,
                        () = cancel.cancelled() => break,
                    };
                    let Ok((stream, _)) = accepted else {
                        continue;
                    };
                    // A phone that restarts, or whose updater waits,
                    // closes connections without answering.
                    if inner.away() {
                        continue;
                    }
                    let inner = inner.clone();
                    tokio::spawn(async move {
                        let service = service_fn(move |request| {
                            let inner = inner.clone();
                            async move {
                                // `None` is a phone that closes the
                                // connection without answering.
                                answer(&inner, request)
                                    .await
                                    .ok_or_else(|| std::io::Error::other("closed"))
                            }
                        });
                        let _ = http1::Builder::new()
                            .serve_connection(TokioIo::new(stream), service)
                            .await;
                    });
                }
            }
        };
        tokio::spawn(serving);
        Ok(Phone {
            inner,
            endpoint,
            cancel,
        })
    }

    /// Where the stand-in listens, as the installer writes it.
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    /// The device the installer lists for the stand-in, as a scan finds it.
    pub fn device(&self) -> Device {
        Device {
            family: "vvx-stock",
            address: "127.0.0.1".parse().unwrap(),
            endpoint: self.endpoint.clone(),
            model: String::new(),
            firmware: Firmware::Stock,
            version: None,
            mac: None,
            hostname: None,
            blocked: None,
            warning: None,
        }
    }

    /// Makes the stand-in another phone: its model and part number as its
    /// home page names them, its software, and with `older`, the older
    /// firmware's login.  The part number names the phone's stock software
    /// image, whose updater runs the installer's command.
    pub fn set_product(
        &self,
        model: &'static str,
        part_number: &'static str,
        version: &'static str,
        older: bool,
    ) {
        let mut product = self.inner.product.lock().unwrap();
        product.model = model;
        product.part_number = part_number;
        product.version = version;
        product.older = older;
        product.updater = updater(part_number);
    }

    pub fn set_admin_password(&self, password: &str) {
        *self.inner.password.lock().unwrap() = password.into();
    }

    /// The settings as the user left them.
    pub fn set_settings(&self, settings: Settings) {
        *self.inner.settings.lock().unwrap() = settings;
    }

    pub fn settings(&self) -> Settings {
        self.inner.settings.lock().unwrap().clone()
    }

    /// The requests the stand-in answered, and the steps of its software
    /// upgrade, most recent last.
    pub fn requests(&self) -> Vec<String> {
        self.inner.requests.lock().unwrap().clone()
    }

    /// The phone's `/tmp`, by name.
    pub fn files(&self) -> HashMap<String, Vec<u8>> {
        self.inner.files.lock().unwrap().clone()
    }

    /// Makes the installer's command start `program` in place of the
    /// migration program.
    pub fn set_program(&self, program: Program) {
        *self.inner.program.lock().unwrap() = Some(program);
    }

    /// Makes the phone answer its request for a software upgrade with
    /// `INVALID_ARGUMENTS`.
    pub fn refuse_upgrade(&self) {
        self.inner.refuse_upgrade.store(true, Ordering::Relaxed);
    }

    /// Makes the updater find no command in the upgrade image.
    pub fn no_command(&self) {
        self.inner.no_command.store(true, Ordering::Relaxed);
    }

    /// The user at the phone, who unplugs the phone's power and plugs the
    /// power back in.
    pub fn power_cycle(&self) {
        let inner = self.inner.clone();
        tokio::spawn(async move {
            inner.in_updater.store(false, Ordering::Relaxed);
            restart(&inner, POWER_CYCLE).await;
            note(&inner, "power cycle");
            // The updater's provisioning asks for an upgrade it still
            // holds.
            let url = inner.settings.lock().unwrap().upgrade_url.clone();
            if url.is_empty() {
                return;
            }
            upgrade(&inner, &url).await;
        });
    }

    /// Makes `odp` answer in place of the stand-in from now on, as for a
    /// phone whose migration program started Open Desk Phone's loader.
    pub fn restart_into(&self, odp: Arc<fake::OpenDeskPhone>) {
        self.inner.down.store(false, Ordering::Relaxed);
        self.inner.in_updater.store(false, Ordering::Relaxed);
        *self.inner.restarted.lock().unwrap() = Some(odp);
    }
}

impl Inner {
    /// Whether the phone's web server is away.
    fn away(&self) -> bool {
        self.down.load(Ordering::Relaxed) || self.in_updater.load(Ordering::Relaxed)
    }
}

fn note(phone: &Inner, request: impl Into<String>) {
    phone.requests.lock().unwrap().push(request.into());
}

/// While the phone restarts, its web server is away for `down`.
async fn restart(phone: &Arc<Inner>, down: Duration) {
    phone.down.store(true, Ordering::Relaxed);
    tokio::time::sleep(down).await;
    phone.down.store(false, Ordering::Relaxed);
}

/// What the phone does for a software upgrade from `url`: the application
/// looks at the image, the phone restarts into its updater, which
/// downloads the image again and checks it.
async fn upgrade(phone: &Arc<Inner>, url: &str) {
    let image = format!(
        "{url}{}.updater.ld",
        phone.product.lock().unwrap().part_number
    );
    if fetch(&image).await.is_none() {
        note(phone, format!("upgrade: no image at {image}"));
        return;
    }
    note(phone, format!("upgrade: the image is at {image}"));
    // The updater starts no application while it runs.
    phone.in_updater.store(true, Ordering::Relaxed);
    restart(phone, RESTART).await;
    let Some(image) = fetch(&image).await else {
        note(phone, "updater: no image; stock starts");
        phone.in_updater.store(false, Ordering::Relaxed);
        return;
    };
    let command = phone.settings.lock().unwrap().cpe_username.clone();
    let updater = phone.product.lock().unwrap().updater;
    if phone.no_command.load(Ordering::Relaxed)
        || !updater.is_some_and(|u| runs_command(&image, &command, u))
    {
        note(phone, "updater: no command in the image; stock starts");
        phone.in_updater.store(false, Ordering::Relaxed);
        return;
    }
    note(phone, "updater: ran the command");
    let mut shell = Shell {
        phone: phone.clone(),
        last: 0,
        asleep: false,
    };
    if let Err(e) = shell.run(&command).await {
        note(phone, format!("updater: the command: {e:#}"));
    }
    // The command ends in a sleep the updater waits out.
}

/// Whether the stock updater's signature parser, on `image`, returns into
/// the code that hands the CPE Username to `system`.
fn runs_command(image: &[u8], command: &str, updater: Updater) -> bool {
    for key in VERIFIED {
        let name = format!("Sig_{key}=").into_bytes();
        if image.windows(name.len()).any(|w| w == name) {
            // The updater verifies these before its parser runs.
            return false;
        }
    }
    let mut stack = vec![0xff; SIG_TO_LR + 12];
    for key in 0..32 {
        let name = format!("Sig_{key}=").into_bytes();
        let Some(at) = image.windows(name.len()).position(|w| w == name) else {
            continue;
        };
        let value = &image[at + name.len()..];
        let end = value.iter().position(|&b| b == b';').unwrap_or(0);
        if end >= stack.len() {
            return false;
        }
        stack[..end].copy_from_slice(&value[..end]);
        stack[end] = 0;
    }
    stack[SIG_TO_R4..SIG_TO_R4 + 4] == updater.command.to_le_bytes()
        && stack[SIG_TO_LR..SIG_TO_LR + 4] == updater.to_argument.to_le_bytes()
        && stack[SIG_TO_LR + 8..SIG_TO_LR + 12] == updater.system.to_le_bytes()
        && !command.is_empty()
}

async fn fetch(url: &str) -> Option<Bytes> {
    let response = reqwest::Client::new()
        .get(url)
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    response.bytes().await.ok()
}

/// What a login attempt with `tried` comes to.
fn login(phone: &Inner, tried: &str) -> Attempt {
    let locked = phone
        .locked_until
        .lock()
        .unwrap()
        .is_some_and(|until| until > Instant::now());
    if locked {
        return Attempt::Locked(None);
    }
    if *phone.password.lock().unwrap() == tried {
        phone.failures.lock().unwrap().clear();
        return Attempt::Yes;
    }
    let mut failures = phone.failures.lock().unwrap();
    failures.retain(|failure| failure.elapsed() < Duration::from_secs(60));
    failures.push(Instant::now());
    if failures.len() >= LOCK_AFTER_FAILURES {
        *phone.locked_until.lock().unwrap() = Some(Instant::now() + LOCK_FOR);
        Attempt::Locked(Some(LOCK_FOR.as_secs()))
    } else if failures.len() == LOCK_AFTER_FAILURES - 1 {
        Attempt::OneLeft
    } else {
        Attempt::Invalid
    }
}

/// The login the request carries, if any: the newer firmware's session,
/// with its CSRF token, or the older firmware's cookie.
fn session(phone: &Inner, cookie: Option<&str>) -> Option<String> {
    if phone.product.lock().unwrap().older {
        let expected = format!(
            "Authorization=Basic {}",
            BASE64_STANDARD.encode(format!("{}:{}", USER, *phone.password.lock().unwrap()))
        );
        return (cookie == Some(expected.as_str())).then(String::new);
    }
    let value = cookie?.strip_prefix("session=")?;
    phone.sessions.lock().unwrap().get(value).cloned()
}

/// The fields of a form the phone takes.
fn fields(body: &str) -> HashMap<&str, String> {
    body.split('&')
        .filter_map(|pair| {
            let (name, value) = pair.split_once('=')?;
            Some((
                name,
                percent_decode_str(value).decode_utf8_lossy().into_owned(),
            ))
        })
        .collect()
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// The password in the request's Basic login, when it is the Admin
/// account's.
fn basic_password(authorization: &str) -> Option<String> {
    let decoded = BASE64_STANDARD
        .decode(authorization.strip_prefix("Basic ")?)
        .ok()?;
    String::from_utf8(decoded)
        .ok()?
        .strip_prefix(&format!("{USER}:"))
        .map(str::to_owned)
}

fn reply(status: StatusCode, content_type: &str, body: &str) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::new(Bytes::copy_from_slice(body.as_bytes())));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert("X-Frame-Options", "SAMEORIGIN".parse().unwrap());
    headers.insert("Cache-Control", "no-store".parse().unwrap());
    headers.insert(CONTENT_TYPE, content_type.parse().unwrap());
    response
}

/// Answers a request; `None` closes the connection without an answer.
async fn answer(phone: &Arc<Inner>, request: Request<Incoming>) -> Option<Response<Full<Bytes>>> {
    let restarted = phone.restarted.lock().unwrap().clone();
    if let Some(odp) = restarted {
        return Some(odp.respond(request).await);
    }
    // A connection the phone's web server kept open goes too.
    if phone.away() {
        return None;
    }
    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    let header = |name: &str| {
        request
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
    };
    let (authorization, cookie, sent_token) = (
        header("authorization"),
        header("cookie"),
        header("anti-csrf-token"),
    );
    let body = request
        .into_body()
        .collect()
        .await
        .unwrap_or_default()
        .to_bytes();
    let body = String::from_utf8_lossy(&body).into_owned();
    let older = phone.product.lock().unwrap().older;
    let title = match older {
        true => "Polycom - Configuration Utility",
        false => "Poly - Configuration Utility",
    };
    let page = |head: &str, content: &str| {
        reply(
            StatusCode::OK,
            "text/html",
            &format!(
                "<html><head><title>{title}</title>{head}</head><body>{content}</body></html>"
            ),
        )
    };
    let taken = || reply(StatusCode::OK, "text/html", "");

    // What anyone gets: the login page, and, on older firmware, the
    // login itself.
    if method == Method::GET && matches!(path.as_str(), "/" | "/login.htm") {
        note(
            phone,
            format!("GET {path} {}", if older { "older" } else { "newer" }),
        );
        let label = match older {
            true => "Polycom Web Configuration Utility",
            false => "Poly Web Configuration Utility",
        };
        return Some(page(
            "",
            &format!("<span id=\"headerLabel\">{label}</span>"),
        ));
    }
    if older && method == Method::GET && path == "/auth.htm" {
        let tried = authorization.as_deref().and_then(basic_password);
        return Some(
            match tried.as_deref().map(|tried| (login(phone, tried), tried)) {
                Some((Attempt::Yes, tried)) => {
                    note(phone, format!("GET /auth.htm {tried} SUCCESS"));
                    page("", "")
                }
                Some((attempt, tried)) => {
                    note(phone, format!("GET /auth.htm {tried} {attempt:?}"));
                    reply(StatusCode::UNAUTHORIZED, "text/html", "")
                }
                None => reply(StatusCode::UNAUTHORIZED, "text/html", ""),
            },
        );
    }
    if !older && method == Method::POST && path == "/form-submit/auth.htm" {
        let Some(tried) = authorization.as_deref().and_then(basic_password) else {
            return Some(reply(StatusCode::UNAUTHORIZED, "text/plain", ""));
        };
        let mut session = None;
        let state = match login(phone, &tried) {
            Attempt::Yes => {
                let id = phone.sessions_seen.fetch_add(1, Ordering::Relaxed) + 1;
                phone
                    .sessions
                    .lock()
                    .unwrap()
                    .insert(id.to_string(), format!("csrf{id}"));
                session = Some(id.to_string());
                "SUCCESS".to_owned()
            }
            Attempt::Invalid => "INVALID_LOGIN".into(),
            Attempt::OneLeft => "ONE_ATTEMPT_LEFT".into(),
            Attempt::Locked(Some(secs)) => format!("LOCKEDFOR|{secs}"),
            Attempt::Locked(None) => "LOCKED".into(),
        };
        note(phone, format!("POST /form-submit/auth.htm {tried} {state}"));
        let mut answer = reply(
            StatusCode::OK,
            "text/html",
            &format!("lockparameters|{state}"),
        );
        if let Some(id) = session {
            answer
                .headers_mut()
                .insert(SET_COOKIE, format!("session={id}; Path=/").parse().unwrap());
        }
        return Some(answer);
    }

    // Every other page and form takes a login.
    let Some(token) = session(phone, cookie.as_deref()) else {
        return Some(reply(StatusCode::UNAUTHORIZED, "text/html", ""));
    };
    if path.starts_with("/form-submit/") && !older && sent_token.as_deref() != Some(token.as_str())
    {
        note(phone, format!("{method} {path} without the token"));
        return Some(reply(StatusCode::FORBIDDEN, "text/html", ""));
    }
    let forms = "/form-submit/Utilities/softwareUpgrade";
    match (&method, path.as_str()) {
        (&Method::GET, "/index.htm") => {
            note(phone, "GET /index.htm");
            let meta = match older {
                true => String::new(),
                false => format!("<meta name=\"csrf-token\" content=\"{token}\"/>"),
            };
            Some(page(&meta, ""))
        }
        (&Method::GET, "/home.htm") => {
            note(phone, "GET /home.htm");
            let product = phone.product.lock().unwrap();
            Some(page(
                "",
                &format!(
                    "<span phone-specific=\"PhoneModel\">{}</span>\
                     <span phone-specific=\"PhonePartNumber\">{}</span>\
                     <span phone-specific=\"PhoneMacAddress\">{}</span>\
                     <span phone-specific=\"ApplicationVersion\">{}</span>",
                    product.model, product.part_number, product.mac, product.version
                ),
            ))
        }
        (&Method::GET, "/provConf.htm") => {
            note(phone, "GET /provConf.htm");
            let cpe = phone.settings.lock().unwrap().cpe_username.clone();
            let value = match cpe.is_empty() {
                true => String::new(),
                false => format!(" value=\"{}\"", escape(&cpe)),
            };
            Some(page(
                "",
                &format!(
                    "<form id=\"CoreProv\"><input type=\"text\" name=\"558\"{value} \
                          accessType=\"Admin\"/></form>"
                ),
            ))
        }
        (&Method::GET, p) if p == format!("{forms}/getProvisioningServer") => {
            note(phone, "GET getProvisioningServer");
            let custom = phone.settings.lock().unwrap().custom_server.clone();
            let part = phone.product.lock().unwrap().part_number;
            Some(reply(
                StatusCode::OK,
                "text/plain",
                &format!(
                    "PLCM_SERVER=;CUSTOM_SERVER={custom};HARDWARE_ID={part};HARDWARE_REV=;\
                     IS_UPGRDAE_SERVER_CONFIGURED=0;"
                ),
            ))
        }
        (&Method::POST, "/form-submit") => {
            let value = fields(&body).get("558").cloned().unwrap_or_default();
            note(phone, format!("POST /form-submit 558={value}"));
            // A string of the device configuration: printable, and of its
            // length.
            let takes =
                value.len() <= 257 && value.chars().all(|c| c.is_ascii_graphic() || c == ' ');
            if !takes {
                return Some(reply(
                    StatusCode::BAD_REQUEST,
                    "text/plain",
                    "CONF_CHANGE_REJECTED",
                ));
            }
            phone.settings.lock().unwrap().cpe_username = value;
            Some(taken())
        }
        (&Method::POST, p) if p == format!("{forms}/updateCustomServer") => {
            let Some(url) = fields(&body).get("CUSTOM_SERVER").cloned() else {
                return Some(reply(
                    StatusCode::BAD_REQUEST,
                    "text/plain",
                    "INVALID_ARGUMENTS",
                ));
            };
            note(
                phone,
                format!("POST updateCustomServer CUSTOM_SERVER={url}"),
            );
            phone.settings.lock().unwrap().custom_server = url;
            Some(taken())
        }
        (&Method::POST, p) if p == format!("{forms}/upgrade") => {
            let fields = fields(&body);
            let (url, server) = (fields.get("URLPath"), fields.get("serverType"));
            let refused = match (url, server) {
                (Some(url), Some(server)) if server == "customserver" => {
                    if phone.refuse_upgrade.load(Ordering::Relaxed) {
                        Some(url.clone())
                    } else {
                        note(phone, format!("POST upgrade URLPath={url}"));
                        let mut settings = phone.settings.lock().unwrap();
                        settings.upgrade_url = url.clone();
                        drop(settings);
                        let (phone, url) = (phone.clone(), url.clone());
                        tokio::spawn(async move { upgrade(&phone, &url).await });
                        None
                    }
                }
                _ => fields.get("URLPath").cloned(),
            };
            match refused {
                Some(url) => {
                    note(phone, format!("POST upgrade URLPath={url} refused"));
                    Some(reply(
                        StatusCode::BAD_REQUEST,
                        "text/plain",
                        "INVALID_ARGUMENTS",
                    ))
                }
                None => Some(taken()),
            }
        }
        (&Method::POST, p) if p == format!("{forms}/clearUpgradeServer") => {
            note(phone, "POST clearUpgradeServer");
            phone.settings.lock().unwrap().upgrade_url.clear();
            Some(taken())
        }
        (&Method::POST, "/form-submit/Logout") => {
            note(phone, "POST /form-submit/Logout");
            if let Some(id) = cookie.as_deref().and_then(|c| c.strip_prefix("session=")) {
                phone.sessions.lock().unwrap().remove(id);
            }
            Some(taken())
        }
        _ => {
            note(phone, format!("{method} {path}"));
            Some(reply(StatusCode::NOT_FOUND, "text/html", ""))
        }
    }
}

/// How running a script ended.
#[derive(Debug, PartialEq, Eq)]
enum End {
    /// Its last command's status.
    Status(i32),
    /// A `sleep`, which on the phone never ends.
    Asleep,
}

/// The stock shell, as far as the installer's command and script go: the
/// applets they use, and the migration program, for which the stand-in's
/// program runs.
struct Shell {
    phone: Arc<Inner>,
    /// The status of the last command that ran, which `$?` expands to.
    last: i32,
    asleep: bool,
}

/// The words and operators of a script, a line at a time: `;` and `|`
/// stand alone, and a newline ends a line.  A comment goes with its line.
fn words(script: &str) -> Vec<String> {
    let mut words = Vec::new();
    for line in script.lines() {
        let mut word = String::new();
        for c in line.chars() {
            match c {
                '#' if word.is_empty() => break,
                ';' | '|' => {
                    if !word.is_empty() {
                        words.push(std::mem::take(&mut word));
                    }
                    words.push(c.to_string());
                }
                c if c.is_whitespace() => {
                    if !word.is_empty() {
                        words.push(std::mem::take(&mut word));
                    }
                }
                _ => word.push(c),
            }
        }
        if !word.is_empty() {
            words.push(word);
        }
        words.push("\n".into());
    }
    words
}

fn is_operator(word: &str) -> bool {
    matches!(word, ";" | "|" | "\n")
}

/// Whether `words` hold `what` at `at`, after the operators.
fn at_keyword(words: &[String], at: &mut usize, what: &str) -> bool {
    while words.get(*at).is_some_and(|w| w == ";" || w == "\n") {
        *at += 1;
    }
    words.get(*at).is_some_and(|w| w == what)
}

/// Moves `at` over a list, with its nested `if`s, to the `else` or `fi`
/// that ends it.
fn skip(words: &[String], at: &mut usize) -> anyhow::Result<()> {
    let mut depth = 0;
    loop {
        match words.get(*at).map(String::as_str) {
            None => bail!("a list that does not end"),
            Some("if") => depth += 1,
            Some("fi") if depth == 0 => return Ok(()),
            Some("fi") => depth -= 1,
            Some("else") if depth == 0 => return Ok(()),
            _ => {}
        }
        *at += 1;
    }
}

impl Shell {
    /// Runs `script` as `sh` would.
    async fn run(&mut self, script: &str) -> anyhow::Result<End> {
        let words = words(script);
        let mut at = 0;
        self.list(&words, &mut at).await
    }

    /// A list of pipelines, each ending with `;` or a newline, up to the
    /// keyword that ends it.
    async fn list(&mut self, words: &[String], at: &mut usize) -> anyhow::Result<End> {
        let mut end = End::Status(self.last);
        loop {
            match words.get(*at).map(String::as_str) {
                None | Some("then" | "else" | "fi") => return Ok(end),
                Some(";" | "\n") => *at += 1,
                Some("if") => end = Box::pin(self.if_(words, at)).await?,
                _ => end = self.pipeline(words, at).await?,
            }
            if self.asleep {
                return Ok(End::Asleep);
            }
        }
    }

    async fn if_(&mut self, words: &[String], at: &mut usize) -> anyhow::Result<End> {
        *at += 1;
        self.list(words, at).await?;
        ensure!(at_keyword(words, at, "then"), "an if without a then");
        *at += 1;
        let mut end = End::Status(self.last);
        if self.last == 0 {
            end = self.list(words, at).await?;
            if !self.asleep && at_keyword(words, at, "else") {
                *at += 1;
                skip(words, at)?;
            }
        } else {
            skip(words, at)?;
            if at_keyword(words, at, "else") {
                *at += 1;
                end = self.list(words, at).await?;
            }
        }
        ensure!(at_keyword(words, at, "fi"), "an if without a fi");
        *at += 1;
        Ok(end)
    }

    /// The commands of a pipeline, each taking the last one's output;
    /// a pipeline's status is its last command's.
    async fn pipeline(&mut self, words: &[String], at: &mut usize) -> anyhow::Result<End> {
        let mut output = Vec::new();
        while !self.asleep {
            let (status, out) = self.command(words, at, &output).await?;
            self.last = status;
            output = out;
            if words.get(*at).is_some_and(|w| w == "|") {
                *at += 1;
            } else {
                break;
            }
        }
        Ok(End::Status(self.last))
    }

    /// A command: its words with `$?` expanded, run by the applet or the
    /// program of its name; answers its status and its output.
    async fn command(
        &mut self,
        words: &[String],
        at: &mut usize,
        input: &[u8],
    ) -> anyhow::Result<(i32, Vec<u8>)> {
        let mut args = Vec::new();
        while let Some(word) = words.get(*at).filter(|w| !is_operator(w)) {
            args.push(word.replace("$?", &self.last.to_string()));
            *at += 1;
        }
        let Some((name, args)) = args.split_first() else {
            bail!("no command between operators")
        };
        let file = |name: &str| self.phone.files.lock().unwrap().get(name).cloned();
        match name.as_str() {
            "tftp" => self.tftp(args).await,
            "sha1sum" => {
                let mut out = Vec::new();
                let mut status = 0;
                for arg in args {
                    match file(arg) {
                        Some(data) => {
                            out.extend_from_slice(
                                format!("{}  {arg}\n", hex::encode(Sha1::digest(data))).as_bytes(),
                            );
                        }
                        None => status = 1,
                    }
                }
                Ok((status, out))
            }
            "grep" => {
                let pattern = args
                    .iter()
                    .rev()
                    .find(|a| !a.starts_with('-'))
                    .map_or("", String::as_str);
                let pattern = pattern.strip_prefix('^').unwrap_or(pattern);
                let found = String::from_utf8_lossy(input)
                    .lines()
                    .any(|line| line.starts_with(pattern));
                Ok((i32::from(!found), Vec::new()))
            }
            "sh" => {
                let script = file(&args[0]).with_context(|| format!("sh: no {}", args[0]))?;
                match Box::pin(self.run(&String::from_utf8_lossy(&script))).await? {
                    End::Status(status) => Ok((status, Vec::new())),
                    End::Asleep => {
                        self.asleep = true;
                        Ok((self.last, Vec::new()))
                    }
                }
            }
            "chmod" => Ok((0, Vec::new())),
            "sleep" => {
                self.asleep = true;
                Ok((0, Vec::new()))
            }
            name if name.rsplit('/').next() == Some(TOOL) => {
                let program = self
                    .phone
                    .program
                    .lock()
                    .unwrap()
                    .clone()
                    .context("no stand-in for the migration program")?;
                let status = program(args.to_vec()).await;
                Ok((status, Vec::new()))
            }
            other => bail!("the stand-in's shell cannot run {other}"),
        }
    }

    /// BusyBox's `tftp -g`: what `HOST PORT` serves as the `-r` name goes
    /// to the `-l` name.
    async fn tftp(&mut self, args: &[String]) -> anyhow::Result<(i32, Vec<u8>)> {
        let (mut remote, mut local) = (None, None);
        let mut server = Vec::new();
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "-r" => remote = args.next(),
                "-l" => local = args.next(),
                "-g" => {}
                _ => server.push(arg),
            }
        }
        let (Some(remote), Some(local)) = (remote, local) else {
            bail!("tftp without a file to read or to write: {args:?}")
        };
        let [host, port] = server[..] else {
            bail!("tftp without a server: {args:?}")
        };
        let server = SocketAddr::new(host.parse()?, port.parse()?);
        let fetched = tokio::time::timeout(TFTP_WAIT, mock_phone::tftp(server, remote)).await;
        let fetched = fetched.unwrap_or_else(|_| Err(anyhow::anyhow!("no answer")));
        let mut files = self.phone.files.lock().unwrap();
        match fetched {
            Ok(data) => {
                files.insert(local.clone(), data);
                Ok((0, Vec::new()))
            }
            Err(e) => {
                files.remove(local);
                eprintln!("tftp: {remote}: {e}");
                Ok((1, Vec::new()))
            }
        }
    }
}
