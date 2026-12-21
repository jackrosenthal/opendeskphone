//! A stand-in for the web server of a Poly Edge B on its stock firmware,
//! for the tests of the Edge B family: its Digest login, the pages the
//! installer reads, what it does with what the installer posts and with the
//! XML app pages it pushes, and what it does for an Action URL.  The
//! parameter hashes, page names, and page formats here are the phone's, not
//! the installer's, so that the tests check the installer against what the
//! phone takes.

use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, bail, ensure};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::header::{CONTENT_TYPE, SERVER, WWW_AUTHENTICATE};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use md5::{Digest, Md5};
use percent_encoding::percent_decode_str;
use tokio::net::{TcpListener, UdpSocket};
use tokio_util::sync::CancellationToken;

use crate::fake;
use crate::family::{Device, Firmware};

/// The Function and the Number of each left line key entry, and the
/// Function's default.
const KEYS: [[&str; 2]; 8] = [
    ["df16fa30", "d8182533"],
    ["e3218b51", "c459fa14"],
    ["e72c1c72", "b09bcef5"],
    ["eb36ad93", "9cdda3d6"],
    ["ef413eb4", "891f78b7"],
    ["f34bcfd5", "75614d98"],
    ["f75660f6", "61a32279"],
    ["fb60f217", "4de4f75a"],
];
const KEY_FUNCTION_DEFAULTS: [&str; 8] = [
    "Call Appearance",
    "Call Appearance",
    "Speed Dial",
    "Speed Dial",
    "Speed Dial",
    "Speed Dial",
    "Speed Dial",
    "Speed Dial",
];
const ADMIN_PASSWORD: &str = "18e1f5b6";
const FACTORY_PASSWORD: &str = "admin";
/// What the phone names the factory default by, in a settings POST.
const DEFAULT: &str = "__default__";
/// Whether the phone takes XML app pages pushed to its web server, and the
/// password they answer for.
const XML_ACCEPT: &str = "ebbccc6c";
const XML_PASSWORD: &str = "13ce3361";
const XML_WITH_PASSWORD: &str = "yes with authentication";
/// What the phone's page shows for a password it keeps.
const HIDDEN: &str = "********";

/// The parameters the stand-in takes in a settings POST.
const PARAMETERS: [&str; 19] = [
    KEYS[0][0],
    KEYS[0][1],
    KEYS[1][0],
    KEYS[1][1],
    KEYS[2][0],
    KEYS[2][1],
    KEYS[3][0],
    KEYS[3][1],
    KEYS[4][0],
    KEYS[4][1],
    KEYS[5][0],
    KEYS[5][1],
    KEYS[6][0],
    KEYS[6][1],
    KEYS[7][0],
    KEYS[7][1],
    ADMIN_PASSWORD,
    XML_ACCEPT,
    XML_PASSWORD,
];

/// The pages the stand-in serves its form for a new admin password in
/// place of, while the admin password is the factory default.
const SETTINGS_PAGES: &[&str] = &[
    "/result.html",
    "/DI_S_.xml",
    "/LeftLineKeys_.xml",
    "/rebootgetconfig.htm",
    "/VS_1_X_FXS_1_.xml",
];

const LOCK_AFTER_FAILURES: usize = 5;
const LOCK_FOR: Duration = Duration::from_secs(60);
/// The blocks the stock TFTP client takes, when the server names no option.
const BLOCK: usize = 512;

/// The XML app settings, as the phone keeps them: `None` at the default.
#[derive(Clone, Default, PartialEq)]
struct Xml {
    accept: Option<String>,
    password: Option<String>,
}

/// Settings a POST saved that the phone takes when its application
/// restarts; `None` for one that no POST changed.
#[derive(Default)]
struct Saved {
    admin_password: Option<Option<String>>,
    xml: Option<Xml>,
}

/// A stand-in for one phone.  Dropping it stops it.
pub struct Phone {
    inner: Arc<Inner>,
    endpoint: String,
    cancel: CancellationToken,
}

struct Inner {
    /// The admin password in effect: `None` while the phone keeps its
    /// factory default, which makes it refuse every settings change.
    admin_password: Mutex<Option<String>>,
    /// The line key parameters set away from their defaults.
    settings: Mutex<HashMap<&'static str, String>>,
    /// The XML app settings in effect.
    xml: Mutex<Xml>,
    saved: Mutex<Saved>,
    nonce: Mutex<String>,
    failures: Mutex<Vec<Instant>>,
    locked_until: Mutex<Option<Instant>>,
    /// What the phone kept of what its pages fetched, by URL.
    kept: Mutex<HashMap<String, String>>,
    /// What `install:` wrote, by name.
    files: Mutex<HashMap<String, String>>,
    /// The lines of the payload that the stand-in ran.
    ran: Mutex<Vec<String>>,
    /// The XML app pages pushed to the stand-in.
    pushed: Mutex<Vec<String>>,
    /// Each request answered, with when it came in.
    requests: Mutex<Vec<(String, Instant)>>,
    /// When each script the stand-in ran ended.
    script_done: Mutex<Vec<Instant>>,
    /// The phone's web server takes one request at a time, so a request
    /// that waits on the phone holds the others.
    serving: tokio::sync::Mutex<()>,
    /// Until when the stand-in answers a pushed page with its 404 page, as
    /// the phone does while a setting takes effect.
    refuses_pushes_until: Mutex<Option<Instant>>,
    not_ready_until: Mutex<Option<Instant>>,
    /// When the stand-in last came back from a restart.
    started: Mutex<Option<Instant>>,
    restarts: AtomicUsize,
    restarts_on_early_pushes: Mutex<Option<Duration>>,
    /// For how long after it reports that a script holds the phone, as one
    /// that writes flash does.
    hold_script: Mutex<Duration>,
    /// How long a test makes the phone take to take a change to its XML app
    /// settings, once it takes the change.
    xml_takes: Mutex<Option<Duration>>,
    /// What a test makes the stand-in do differently from a phone out of
    /// the box.
    leave_line_keys: AtomicBool,
    leave_xml_settings: AtomicBool,
    no_push_route: AtomicBool,
    lose_command_answer: AtomicBool,
    block_report: AtomicBool,
    reboot_for_settings: AtomicBool,
    xml_at_restart: AtomicBool,
    admin_password_at_restart: AtomicBool,
    drop_pages: AtomicBool,
    in_call: AtomicBool,
    stale_nonce: AtomicBool,
    /// The path of the request that the stand-in next restarts on.
    restart_at: Mutex<Option<&'static str>>,
    /// The path of the request that the stand-in's web server next stops
    /// answering on.
    hang_at: Mutex<Option<&'static str>>,
    hang_at_push: AtomicBool,
    hang_at_command: AtomicBool,
    /// What the stand-in answers the next pushed page past its login with.
    push_answer: Mutex<Option<StatusCode>>,
    deny_default_password: AtomicBool,
    /// Which page of line keys the phone shows, from 0.
    page: AtomicUsize,
    down: AtomicBool,
    /// What a script's payload starts in the background.
    program: Mutex<Option<Program>>,
    /// What answers once the phone restarted into Open Desk Phone.
    restarted: Mutex<Option<Arc<fake::OpenDeskPhone>>>,
    /// What answers once the phone next restarts.
    odp_at_restart: Mutex<Option<Arc<fake::OpenDeskPhone>>>,
    /// The MAC address and software version that the status page shows.
    product: Mutex<(String, String)>,
}

type Program = Arc<dyn Fn(String) + Send + Sync>;

impl Drop for Phone {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// The answer to a login: the request is served, or the phone answers its
/// challenge, or it refuses the password.
enum Login {
    Yes,
    Challenge,
    Refuse,
}

impl Phone {
    /// Starts the stand-in for a phone out of the box, with the factory
    /// default admin password.
    pub async fn start() -> anyhow::Result<Phone> {
        Phone::start_at(([127, 0, 0, 1], 0).into()).await
    }

    pub async fn start_at(addr: SocketAddr) -> anyhow::Result<Phone> {
        let listener = TcpListener::bind(addr).await?;
        let endpoint = format!("http://{}", listener.local_addr()?);
        let inner = Arc::new(Inner {
            admin_password: Mutex::new(None),
            settings: Mutex::new(HashMap::new()),
            xml: Mutex::new(Xml::default()),
            saved: Mutex::new(Saved::default()),
            nonce: Mutex::new(String::new()),
            failures: Mutex::new(Vec::new()),
            locked_until: Mutex::new(None),
            kept: Mutex::new(HashMap::new()),
            files: Mutex::new(HashMap::new()),
            ran: Mutex::new(Vec::new()),
            pushed: Mutex::new(Vec::new()),
            requests: Mutex::new(Vec::new()),
            script_done: Mutex::new(Vec::new()),
            serving: tokio::sync::Mutex::new(()),
            refuses_pushes_until: Mutex::new(None),
            not_ready_until: Mutex::new(None),
            started: Mutex::new(None),
            restarts: AtomicUsize::new(0),
            restarts_on_early_pushes: Mutex::new(None),
            hold_script: Mutex::new(Duration::ZERO),
            xml_takes: Mutex::new(None),
            leave_line_keys: AtomicBool::new(false),
            leave_xml_settings: AtomicBool::new(false),
            no_push_route: AtomicBool::new(false),
            lose_command_answer: AtomicBool::new(false),
            block_report: AtomicBool::new(false),
            reboot_for_settings: AtomicBool::new(false),
            xml_at_restart: AtomicBool::new(false),
            admin_password_at_restart: AtomicBool::new(false),
            drop_pages: AtomicBool::new(false),
            in_call: AtomicBool::new(false),
            stale_nonce: AtomicBool::new(false),
            restart_at: Mutex::new(None),
            hang_at: Mutex::new(None),
            hang_at_push: AtomicBool::new(false),
            hang_at_command: AtomicBool::new(false),
            push_answer: Mutex::new(None),
            deny_default_password: AtomicBool::new(false),
            page: AtomicUsize::new(0),
            down: AtomicBool::new(false),
            program: Mutex::new(None),
            restarted: Mutex::new(None),
            odp_at_restart: Mutex::new(None),
            product: Mutex::new(("020000112233".into(), "1.2.3.4".into())),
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
                    // A phone that reboots closes connections without
                    // answering.
                    if inner.down.load(Ordering::Relaxed) {
                        continue;
                    }
                    let inner = inner.clone();
                    tokio::spawn(async move {
                        let service = service_fn(move |request| {
                            let inner = inner.clone();
                            async move {
                                // `None` is a phone that closes the connection without answering.
                                answer(&inner, request)
                                    .await
                                    .ok_or_else(|| io::Error::other("closed"))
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
            family: "edge-b-stock",
            address: "127.0.0.1".parse().unwrap(),
            endpoint: self.endpoint.clone(),
            model: "B10".into(),
            firmware: Firmware::Stock,
            version: None,
            mac: None,
            hostname: None,
            blocked: None,
            warning: None,
        }
    }

    /// The admin password the phone keeps, or `None` while it keeps its
    /// default.
    pub fn admin_password(&self) -> Option<String> {
        saved_admin_password(&self.inner)
    }

    /// The admin password in effect.
    pub fn admin_password_in_effect(&self) -> Option<String> {
        self.inner.admin_password.lock().unwrap().clone()
    }

    pub fn set_product(&self, mac: &str, version: &str) {
        *self.inner.product.lock().unwrap() = (mac.into(), version.into());
    }

    pub fn set_admin_password(&self, password: Option<&str>) {
        *self.inner.admin_password.lock().unwrap() = password.map(str::to_owned);
        self.inner.saved.lock().unwrap().admin_password = None;
    }

    /// The XML app settings the phone keeps, each `None` while the phone
    /// keeps its default.
    pub fn xml(&self) -> (Option<String>, Option<String>) {
        let xml = saved_xml(&self.inner);
        (xml.accept, xml.password)
    }

    /// The XML app settings in effect.
    pub fn xml_in_effect(&self) -> (Option<String>, Option<String>) {
        let xml = self.inner.xml.lock().unwrap();
        (xml.accept.clone(), xml.password.clone())
    }

    pub fn set_xml(&self, accept: Option<&str>, password: Option<&str>) {
        *self.inner.xml.lock().unwrap() = Xml {
            accept: accept.map(str::to_owned),
            password: password.map(str::to_owned),
        };
        self.inner.saved.lock().unwrap().xml = None;
    }

    /// What `install:` left in `/scratch/phone/usr`, by name.
    pub fn files(&self) -> HashMap<String, String> {
        self.inner.files.lock().unwrap().clone()
    }

    /// A line key parameter's value: the default when it is not set.
    pub fn parameter(&self, hash: &str) -> String {
        let default = KEYS
            .iter()
            .position(|[function, _]| *function == hash)
            .map_or("", |entry| KEY_FUNCTION_DEFAULTS[entry]);
        self.inner
            .settings
            .lock()
            .unwrap()
            .get(hash)
            .cloned()
            .unwrap_or_else(|| default.into())
    }

    pub fn set_parameter(&self, hash: &'static str, value: &str) {
        self.inner
            .settings
            .lock()
            .unwrap()
            .insert(hash, value.into());
    }

    /// The lines of the payload that the stand-in ran.
    pub fn ran(&self) -> Vec<String> {
        self.inner.ran.lock().unwrap().clone()
    }

    /// The XML app pages pushed to the stand-in, most recent last.
    pub fn pushed(&self) -> Vec<String> {
        self.inner.pushed.lock().unwrap().clone()
    }

    /// The requests the stand-in answered, most recent last; the ones that
    /// only asked for its login challenge are not among them.
    pub fn requests(&self) -> Vec<String> {
        self.inner
            .requests
            .lock()
            .unwrap()
            .iter()
            .map(|(request, _)| request.clone())
            .collect()
    }

    /// How many times the stand-in restarted.
    pub fn restarts(&self) -> usize {
        self.inner.restarts.load(Ordering::Relaxed)
    }

    /// The requests the stand-in answered, each with when it came in.
    pub fn requests_at(&self) -> Vec<(String, Instant)> {
        self.inner.requests.lock().unwrap().clone()
    }

    /// When each script the stand-in ran ended.
    pub fn script_done(&self) -> Vec<Instant> {
        self.inner.script_done.lock().unwrap().clone()
    }

    /// Makes the stand-in answer a settings POST about its line keys with
    /// success, and leave the line keys as they are.
    pub fn leave_line_keys(&self) {
        self.inner.leave_line_keys.store(true, Ordering::Relaxed);
    }

    /// The same for the XML app settings.
    pub fn leave_xml_settings(&self) {
        self.inner.leave_xml_settings.store(true, Ordering::Relaxed);
    }

    /// Makes the stand-in's web server lack the page that takes pushed XML
    /// app pages.
    pub fn no_push_route(&self) {
        self.inner.no_push_route.store(true, Ordering::Relaxed);
    }

    /// Makes the stand-in close the connection on the page that runs the
    /// script, without running it or answering.
    pub fn lose_command_answer(&self) {
        self.inner
            .lose_command_answer
            .store(true, Ordering::Relaxed);
    }

    /// Makes a change to the XML app settings answer a pushed page with the
    /// 404 page for `delay`, as the phone does until the change takes
    /// effect.
    pub fn xml_settings_take(&self, delay: Duration) {
        *self.inner.xml_takes.lock().unwrap() = Some(delay);
    }

    /// Makes the phone answer a pushed page with "not ready" for `delay`, as
    /// the phone does after a reboot until its subsystems are up.
    pub fn not_ready_for(&self, delay: Duration) {
        *self.inner.not_ready_until.lock().unwrap() = Some(Instant::now() + delay);
    }

    /// Makes the stand-in restart, without answering, on each page pushed
    /// within `window` of its coming back from a restart, as a phone does
    /// whose application is still starting.
    pub fn restarts_on_early_pushes(&self, window: Duration) {
        *self.inner.restarts_on_early_pushes.lock().unwrap() = Some(window);
    }

    /// Makes a script hold the phone for `hold` after it reports, as one
    /// that writes flash does.
    pub fn hold_script(&self, hold: Duration) {
        *self.inner.hold_script.lock().unwrap() = hold;
    }

    /// Makes the script's report to the installer go missing.
    pub fn block_report(&self) {
        self.inner.block_report.store(true, Ordering::Relaxed);
    }

    /// Makes the phone answer that new settings take effect after a
    /// reboot, and take its XML app settings then.
    pub fn reboot_for_settings(&self) {
        self.inner
            .reboot_for_settings
            .store(true, Ordering::Relaxed);
        self.xml_at_restart();
    }

    /// Makes the phone take the XML app settings a POST changes only when
    /// its application restarts, whatever it answers, as the phone does.
    pub fn xml_at_restart(&self) {
        self.inner.xml_at_restart.store(true, Ordering::Relaxed);
    }

    /// The same for the admin password.
    pub fn admin_password_at_restart(&self) {
        self.inner
            .admin_password_at_restart
            .store(true, Ordering::Relaxed);
    }

    /// Makes the stand-in restart on taking the next request for `path`,
    /// without answering, as a phone does whose Linux restarts a while after
    /// obiapp did.
    pub fn restart_at_next(&self, path: &'static str) {
        *self.inner.restart_at.lock().unwrap() = Some(path);
    }

    /// Makes the stand-in's web server stop answering on the next XML app
    /// page pushed to it: it answers neither the page nor any other request
    /// until the stand-in restarts.
    pub fn hang_at_next_push(&self) {
        self.inner.hang_at_push.store(true, Ordering::Relaxed);
    }

    /// The same on the next page pushed to the stand-in that runs commands:
    /// the stand-in runs no command, and holds the page's connection without
    /// an answer until the stand-in restarts.
    pub fn hang_at_next_command(&self) {
        self.inner.hang_at_command.store(true, Ordering::Relaxed);
    }

    /// The same on the next request for `path`.
    pub fn hang_at_next(&self, path: &'static str) {
        *self.inner.hang_at.lock().unwrap() = Some(path);
    }

    /// Makes the stand-in answer the next pushed page past its login with
    /// `status`, and do nothing more with the page.
    pub fn answer_next_push_with(&self, status: StatusCode) {
        *self.inner.push_answer.lock().unwrap() = Some(status);
    }

    /// Makes the stand-in deny the next settings POST that puts back its
    /// default admin password, as a busy phone does.
    pub fn deny_default_password(&self) {
        self.inner
            .deny_default_password
            .store(true, Ordering::Relaxed);
    }

    /// Makes the stand-in close the connection on each XML app page pushed
    /// to it, without taking the page or answering.
    pub fn drop_pages(&self) {
        self.inner.drop_pages.store(true, Ordering::Relaxed);
    }

    /// Makes the stand-in put off a reboot until its call ends.
    pub fn be_in_a_call(&self) {
        self.inner.in_call.store(true, Ordering::Relaxed);
    }

    /// Makes the stand-in answer the next login once more with a new
    /// challenge, as a phone does when its challenge went stale.
    pub fn stale_nonce(&self) {
        self.inner.stale_nonce.store(true, Ordering::Relaxed);
    }

    /// Makes the phone show page `page` of its line keys, from 0.
    pub fn show_page(&self, page: usize) {
        self.inner.page.store(page, Ordering::Relaxed);
    }

    /// Makes a script's payload start `program` in the background, as the
    /// migration's payload does: the stand-in runs the script's report,
    /// gives `program` the rest of the script, and ends the script.
    pub fn start_in_background(&self, program: impl Fn(String) + Send + Sync + 'static) {
        *self.inner.program.lock().unwrap() = Some(Arc::new(program));
    }

    /// Restarts the phone, as the migration program does, for `down`.
    pub fn restart(&self, down: Duration) {
        restart(&self.inner, down);
    }

    /// Makes `odp` answer in place of the stand-in, as for a phone that
    /// restarted into Open Desk Phone.
    pub fn restart_into(&self, odp: Arc<fake::OpenDeskPhone>) {
        *self.inner.restarted.lock().unwrap() = Some(odp);
    }

    /// The same once the stand-in next restarts, as for a phone whose
    /// restart runs the flip's phase 2.
    pub fn odp_at_restart(&self, odp: Arc<fake::OpenDeskPhone>) {
        *self.inner.odp_at_restart.lock().unwrap() = Some(odp);
    }

    /// Presses line key `key`, 1 for the upper one and 2 for the lower.
    /// With an Action URL, the stand-in does what the phone does: a page's
    /// URL makes it fetch and show the page, and `install:` makes it fetch
    /// the file once and copy and run it from the copy it kept ever after.
    pub async fn press(&self, key: usize) -> anyhow::Result<()> {
        let page = self.inner.page.load(Ordering::Relaxed);
        let [function, number] = KEYS[2 * page + key - 1];
        let function = self.parameter(function);
        if function != "Action URL" {
            bail!("line key {key} is a {function}")
        }
        action(&self.inner, &self.parameter(number)).await
    }
}

fn saved_admin_password(phone: &Inner) -> Option<String> {
    match &phone.saved.lock().unwrap().admin_password {
        Some(saved) => saved.clone(),
        None => phone.admin_password.lock().unwrap().clone(),
    }
}

fn saved_xml(phone: &Inner) -> Xml {
    match &phone.saved.lock().unwrap().xml {
        Some(saved) => saved.clone(),
        None => phone.xml.lock().unwrap().clone(),
    }
}

fn text_between<'a>(text: &'a str, before: &str, after: &str) -> Option<&'a str> {
    text.split_once(before)?
        .1
        .split_once(after)
        .map(|(text, _)| text)
}

fn note(phone: &Inner, request: impl Into<String>) {
    phone
        .requests
        .lock()
        .unwrap()
        .push((request.into(), Instant::now()));
}

/// Answers a request; `None` closes the connection without an answer.
async fn answer(phone: &Arc<Inner>, request: Request<Incoming>) -> Option<Response<Full<Bytes>>> {
    let restarted = phone.restarted.lock().unwrap().clone();
    if let Some(odp) = restarted {
        return Some(odp.respond(request).await);
    }
    // The phone's web server takes one request at a time, so a request
    // that waits on the phone holds the others.
    let one_at_a_time = phone.serving.lock().await;
    // A phone that restarts drops its open connections.
    if phone.down.load(Ordering::Relaxed) {
        return None;
    }
    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    let header = |name| {
        request
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
    };
    let (authorization, content_type) = (header("authorization"), header("content-type"));
    let body = request
        .into_body()
        .collect()
        .await
        .unwrap_or_default()
        .to_bytes();

    let hangs = phone
        .hang_at
        .lock()
        .unwrap()
        .take_if(|at| *at == path)
        .is_some();
    if hangs {
        phone.down.store(true, Ordering::Relaxed);
        return None;
    }
    if method == Method::POST && path == "/obihai-xml" {
        if String::from_utf8_lossy(&body).contains("qZ.jIPPhoneExecute")
            && phone.hang_at_command.swap(false, Ordering::Relaxed)
        {
            phone.down.store(true, Ordering::Relaxed);
            drop(one_at_a_time);
            let restarts = phone.restarts.load(Ordering::Relaxed);
            while phone.restarts.load(Ordering::Relaxed) == restarts {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            return None;
        }
        return pushed(phone, &body, authorization.as_deref()).await;
    }
    let page = match (method.clone(), path.as_str()) {
        (Method::GET, "/") => "front",
        (Method::GET, "/DI_S_.xml") => "status",
        (Method::GET, "/LeftLineKeys_.xml") => "keys",
        (Method::GET, "/VS_1_X_FXS_1_.xml") => "xml",
        (Method::POST, "/result.html") => "settings",
        (Method::POST, "/webpwdconfig.htm") => "password",
        (Method::POST, "/rebootgetconfig.htm") => "reboot",
        _ => {
            note(phone, format!("{method} {path}"));
            return Some(not_found());
        }
    };
    let password = phone
        .admin_password
        .lock()
        .unwrap()
        .clone()
        .unwrap_or_else(|| FACTORY_PASSWORD.into());
    if !password.is_empty() {
        if phone
            .locked_until
            .lock()
            .unwrap()
            .is_some_and(|until| Instant::now() < until)
        {
            return Some(forbidden(true));
        }
        match login(phone, &method, &path, authorization.as_deref(), &password) {
            Login::Yes => {}
            Login::Challenge => return Some(challenge(phone)),
            Login::Refuse => {
                let mut failures = phone.failures.lock().unwrap();
                failures.retain(|failure| failure.elapsed() < Duration::from_secs(60));
                failures.push(Instant::now());
                if failures.len() >= LOCK_AFTER_FAILURES {
                    *phone.locked_until.lock().unwrap() = Some(Instant::now() + LOCK_FOR);
                }
                return Some(forbidden(false));
            }
        }
    }
    // What the phone served once it knew who asked.
    note(phone, format!("{method} {path}"));
    // Out of the box, the phone takes no settings change: it serves its
    // form for a new admin password in place.
    let gated =
        phone.admin_password.lock().unwrap().is_none() && SETTINGS_PAGES.contains(&path.as_str());
    let body = match (page, gated) {
        (_, true) => "Change Password From Default Factory Setting Is Required!".to_owned(),
        ("front", _) => "<html><head>\n<title>Poly Edge B10</title>\n<frameset \
                         rows=\"105,*\"><FRAME src=\"./left.htm\"></frameset>\n</head></html>\n"
            .into(),
        ("status", _) => status_page(phone),
        ("keys", _) => keys_page(phone),
        ("xml", _) => xml_page(phone),
        ("settings", _) => take_settings(phone, &body),
        ("password", _) => change_password(phone, content_type.as_deref(), &body),
        ("reboot", _) => reboot(phone),
        _ => unreachable!("a page the stand-in serves"),
    };
    if restarts_on(phone, &path) {
        reboot(phone);
        return None;
    }
    Some(reply(StatusCode::OK, "text/html", &body))
}

/// What the phone does with an XML app page pushed to its web server.
async fn pushed(
    phone: &Arc<Inner>,
    body: &[u8],
    authorization: Option<&str>,
) -> Option<Response<Full<Bytes>>> {
    let starting = phone
        .restarts_on_early_pushes
        .lock()
        .unwrap()
        .zip(*phone.started.lock().unwrap())
        .is_some_and(|(window, started)| started.elapsed() < window);
    if restarts_on(phone, "/obihai-xml") || starting {
        reboot(phone);
        return None;
    }
    if !body.is_empty() && phone.hang_at_push.swap(false, Ordering::Relaxed) {
        phone.down.store(true, Ordering::Relaxed);
        return None;
    }
    if !body.is_empty() && phone.drop_pages.load(Ordering::Relaxed) {
        return None;
    }
    let document = String::from_utf8_lossy(body).into_owned();
    let xml = phone.xml.lock().unwrap().clone();
    // The phone takes no pushed page until the setting takes effect, and
    // answers as for any page it does not have.
    let takes = xml.accept.as_deref().is_some_and(|accept| accept != "no")
        && phone
            .refuses_pushes_until
            .lock()
            .unwrap()
            .is_none_or(|until| Instant::now() >= until);
    if phone.no_push_route.load(Ordering::Relaxed) || !takes {
        note(phone, "POST /obihai-xml");
        return Some(not_found());
    }
    // Only a password of its own makes the phone ask who pushes a page.
    if xml.accept.as_deref() == Some(XML_WITH_PASSWORD)
        && let Some(password) = xml.password.as_deref().filter(|p| !p.is_empty())
    {
        match login(phone, &Method::POST, "/obihai-xml", authorization, password) {
            Login::Yes => {}
            // The phone asks again for a wrong password.
            Login::Challenge | Login::Refuse => return Some(challenge(phone)),
        }
    }
    if let Some(status) = phone.push_answer.lock().unwrap().take() {
        note(phone, "POST /obihai-xml");
        return Some(reply(status, "text/html", ""));
    }
    let not_ready = *phone.not_ready_until.lock().unwrap();
    if not_ready.is_some_and(|until| Instant::now() < until) {
        note(phone, "POST /obihai-xml");
        // The phone sends bytes past the end of its answer.
        return Some(reply(StatusCode::OK, "text/html", "not ready\n\0\0/obi"));
    }
    // What the phone did once it knew who asked.
    note(phone, "POST /obihai-xml");
    phone.pushed.lock().unwrap().push(document.clone());
    if document.contains("qZ.jIPPhoneExecute")
        && phone.lose_command_answer.swap(false, Ordering::Relaxed)
    {
        return None;
    }
    Some(match take_page(phone, &document).await {
        Ok(Taken::Page) => reply(StatusCode::OK, "text/html", "Successful\n"),
        Ok(Taken::Run(results)) => {
            let items: String = results
                .iter()
                .map(|result| format!("<ExecuteItem result=\"{result}\"/>\r\n"))
                .collect();
            reply(
                StatusCode::OK,
                "application/xml",
                &format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\" ?>\r\n\
                     <ObihaiIPPhoneExecuteResponse>\r\n{items}</ObihaiIPPhoneExecuteResponse>\r\n"
                ),
            )
        }
        Err(e) => reply(
            StatusCode::INTERNAL_SERVER_ERROR,
            "text/plain",
            &format!("{e:#}\n"),
        ),
    })
}

/// Whether the stand-in restarts on this request for `path`.
fn restarts_on(phone: &Inner, path: &str) -> bool {
    phone
        .restart_at
        .lock()
        .unwrap()
        .take_if(|at| *at == path)
        .is_some()
}

/// What a page makes the phone do.
enum Taken {
    /// Show the page.
    Page,
    /// Run the page's commands; the phone answers how each one went.
    Run(Vec<&'static str>),
}

async fn take_page(phone: &Arc<Inner>, document: &str) -> anyhow::Result<Taken> {
    if document.contains("qZ.jIPPhoneExecute") {
        let mut results = Vec::new();
        for (at, _) in document.match_indices("<ExecuteItem URI=\"") {
            let uri = text_between(&document[at..], "<ExecuteItem URI=\"", "\"")
                .with_context(|| format!("an item of {document:?} names no URI"))?;
            results.push(match Box::pin(action(phone, uri)).await {
                Ok(()) => "200 OK",
                Err(e) => {
                    log::warn!("the stand-in could not run {uri:?}: {e:#}");
                    "404 Not Found"
                }
            });
        }
        return Ok(Taken::Run(results));
    }
    // Any other page is one the phone shows, and it keeps a copy of what
    // the page shows as an image.
    if let Some(image) = text_between(document, "<Image>", "</Image>") {
        keep(phone, image).await?;
    }
    Ok(Taken::Page)
}

/// Fetches `url` unless the phone kept a copy of it already.
async fn keep(phone: &Arc<Inner>, url: &str) -> anyhow::Result<()> {
    if phone.kept.lock().unwrap().contains_key(url) {
        return Ok(());
    }
    let body = reqwest::Client::new()
        .get(url)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    phone.kept.lock().unwrap().insert(url.into(), body);
    Ok(())
}

/// What the phone does for an Action URL, whether a line key or a pushed
/// page names it.
async fn action(phone: &Arc<Inner>, number: &str) -> anyhow::Result<()> {
    let Some(command) = number.strip_prefix("install:") else {
        // A page's URL makes the phone fetch the page and show it.
        let page = reqwest::Client::new()
            .get(number)
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        return match take_page(phone, &page).await? {
            Taken::Page => Ok(()),
            Taken::Run(_) => bail!("a page run from a line key"),
        };
    };
    let (name, url) = command
        .split_once('=')
        .context("the Action URL has no URL")?;
    let name = name
        .strip_prefix("/usr/")
        .context("the Action URL does not write under /usr/")?
        .to_owned();
    let Some(script) = phone.kept.lock().unwrap().get(url).cloned() else {
        // The first fetch of a file only writes it; the phone keeps no
        // copy of it.
        let script = reqwest::Client::new()
            .get(url)
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        phone.files.lock().unwrap().insert(name, script);
        return Ok(());
    };
    // The phone copies what it kept to the name, then runs what the name
    // says.
    ensure!(
        name == "p.sh;sh /scratch/phone/usr/p.sh;",
        "the name {name:?} runs no script"
    );
    phone
        .files
        .lock()
        .unwrap()
        .insert("p.sh".into(), script.clone());
    run_script(phone, &script).await
}

/// Runs `script` as the stock shell would once it reported, line by line;
/// the phone is held until it ends.
async fn run_script(phone: &Arc<Inner>, script: &str) -> anyhow::Result<()> {
    let program = phone.program.lock().unwrap().clone();
    let lines: Vec<&str> = script.lines().collect();
    for (at, line) in lines.iter().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(name) = line.strip_prefix("rm -f /scratch/phone/usr/") {
            phone.files.lock().unwrap().remove(name);
        } else if let Some((_, arguments)) = line.split_once("tftp ") {
            if phone.block_report.load(Ordering::Relaxed) {
                continue;
            }
            let arguments: Vec<&str> = arguments.split(' ').collect();
            let name = arguments
                .iter()
                .position(|argument| *argument == "-r")
                .and_then(|at| arguments.get(at + 1))
                .context("tftp without a file to read")?;
            let [.., host, port] = arguments[..] else {
                bail!("tftp without a server");
            };
            tftp(SocketAddr::new(host.parse()?, port.parse::<u16>()?), name).await?;
        } else if let Some(program) = &program {
            program(lines[at..].join("\n"));
            break;
        } else {
            phone.ran.lock().unwrap().push(line.into());
        }
    }
    let hold = *phone.hold_script.lock().unwrap();
    if !hold.is_zero() {
        tokio::time::sleep(hold).await;
    }
    phone.script_done.lock().unwrap().push(Instant::now());
    Ok(())
}

/// Reads `name` from the TFTP server at `server` as the stock client
/// does.
pub(crate) async fn tftp(server: SocketAddr, name: &str) -> anyhow::Result<Vec<u8>> {
    let udp = UdpSocket::bind("0.0.0.0:0").await?;
    let mut request = 1u16.to_be_bytes().to_vec();
    request.extend_from_slice(format!("{name}\0octet\0").as_bytes());
    udp.send_to(&request, server).await?;
    let mut block = 0u16;
    let mut packet = [0; 4 + BLOCK];
    let mut data = Vec::new();
    loop {
        let (len, from) = udp.recv_from(&mut packet).await?;
        let (kind, number) = (
            u16::from_be_bytes([packet[0], packet[1]]),
            u16::from_be_bytes([packet[2], packet[3]]),
        );
        ensure!(
            kind == 3,
            "the server answered kind {kind}, number {number}"
        );
        ensure!(
            number == block.wrapping_add(1),
            "block {number} after {block}"
        );
        block = number;
        data.extend_from_slice(&packet[4..len]);
        let mut ack = 4u16.to_be_bytes().to_vec();
        ack.extend_from_slice(&number.to_be_bytes());
        udp.send_to(&ack, from).await?;
        if len < packet.len() {
            return Ok(data);
        }
    }
}

fn reply(status: StatusCode, content_type: &str, body: &str) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::new(Bytes::copy_from_slice(body.as_bytes())));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(SERVER, "OBi110".parse().unwrap());
    headers.insert(
        "Cache-Control",
        "must-revalidate, no-store, no-cache".parse().unwrap(),
    );
    headers.insert(CONTENT_TYPE, content_type.parse().unwrap());
    response
}

/// The 404 page, which names the model.
fn not_found() -> Response<Full<Bytes>> {
    reply(
        StatusCode::NOT_FOUND,
        "text/html",
        "<html><head>\n<title>Poly Edge B10</title>\n<body><p><font \
         size=\"5\">The requested URL was not found!</p></body>\n</head></html>\r\n",
    )
}

fn md5_hex(text: &str) -> String {
    Md5::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The fields of an Authorization header with a Digest.
fn fields(authorization: &str) -> HashMap<String, String> {
    let mut fields = HashMap::new();
    let mut rest = authorization
        .strip_prefix("Digest ")
        .unwrap_or(authorization)
        .trim();
    while let Some((name, value)) = rest.split_once('=') {
        let (value, tail) = match value.strip_prefix('"') {
            Some(quoted) => quoted.split_once('"').unwrap_or((quoted, "")),
            None => value.split_once(',').unwrap_or((value, "")),
        };
        fields.insert(name.trim().into(), value.into());
        rest = tail.trim_start_matches([',', ' ']);
    }
    fields
}

fn login(
    phone: &Inner,
    method: &Method,
    path: &str,
    authorization: Option<&str>,
    password: &str,
) -> Login {
    let Some(authorization) = authorization else {
        return Login::Challenge;
    };
    let fields = fields(authorization);
    let nonce = phone.nonce.lock().unwrap().clone();
    if fields.get("username").map(String::as_str) != Some("admin")
        || fields.get("nonce") != Some(&nonce)
        || fields.get("uri").map(String::as_str) != Some(path)
    {
        return Login::Challenge;
    }
    // A phone issues a new challenge when the one it gave is no longer
    // current.
    if phone.stale_nonce.swap(false, Ordering::Relaxed) {
        return Login::Challenge;
    }
    let (Some(nc), Some(cnonce), Some(qop)) =
        (fields.get("nc"), fields.get("cnonce"), fields.get("qop"))
    else {
        return Login::Refuse;
    };
    let ha1 = md5_hex(&format!("admin:admin@Poly Edge B10:{password}"));
    let ha2 = md5_hex(&format!("{method}:{}", fields["uri"]));
    let expected = md5_hex(&format!("{ha1}:{nonce}:{nc}:{cnonce}:{qop}:{ha2}"));
    if qop == "auth"
        && fields
            .get("response")
            .is_some_and(|response| response.eq_ignore_ascii_case(&expected))
    {
        Login::Yes
    } else {
        Login::Refuse
    }
}

fn fresh_nonce() -> String {
    static NONCES: AtomicU64 = AtomicU64::new(1);
    format!("{:032x}", NONCES.fetch_add(1, Ordering::Relaxed))
}

fn challenge(phone: &Inner) -> Response<Full<Bytes>> {
    let nonce = fresh_nonce();
    *phone.nonce.lock().unwrap() = nonce.clone();
    let mut response = reply(
        StatusCode::UNAUTHORIZED,
        "text/html",
        "<html><head>\n<title>Poly Edge B10</title>\n<body><p><font \
         size=\"5\">401 Unauthorized!\n</p></body>\n</head></html>\r\n",
    );
    response.headers_mut().insert(
        WWW_AUTHENTICATE,
        format!(
            "Digest realm=\"admin@Poly Edge B10\", domain=\"/\", qop=\"auth\", \
             algorithm=\"MD5\", nonce=\"{nonce}\", opaque=\"0000000000000000\""
        )
        .parse()
        .unwrap(),
    );
    response
}

fn forbidden(locked: bool) -> Response<Full<Bytes>> {
    let body = if locked {
        "<html><head>\n<title>Poly Edge B10</title>\n<body><h1>Account has been \
         locked</h1><p>You cannot access your account now because you have exceeded the limit \
         of login attempts<br/></p>\n<p>But you may try again                  <br \
         /></p><hr></body></html>\r\n"
    } else {
        "<html><head>\n<title>Poly Edge B10</title>\n<body><h1>Forbidden</h1><p>You don't have \
         permission to access this site, please verify your logon credentials and try \
         again.<br /></p><hr></body></html>\r\n"
    };
    reply(StatusCode::FORBIDDEN, "text/html", body)
}

/// The status page, as the phone generates it: a parameter it computes
/// shows as `default` and as `current`.
fn status_page(phone: &Inner) -> String {
    let mut status = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<?xml-stylesheet type=\"text/xsl\" \
         href=\"default.xsl\"?>\n<model reboot_req=\"false\">\n <object name=\"Product \
         Information\" access=\"readOnly\">\n",
    );
    let (mac, version) = phone.product.lock().unwrap().clone();
    for (name, hash, value) in [
        ("ModelName", "5104bca1", "Poly Edge B10"),
        ("MACAddress", "2a810f26", mac.as_str()),
        ("SoftwareVersion", "55e7b780", version.as_str()),
    ] {
        status.push_str(&format!(
            "  <parameter name=\"{name}\" access=\"readOnly\">\n   \
              <value hash=\"{hash}\" type=\"input\" default=\"{value}\" current=\"{value}\"/>\n  \
              </parameter>\n"
        ));
    }
    status.push_str(" </object>\n</model>\n");
    status
}

/// The line keys page, as the phone generates it: a parameter set away from
/// its default shows a `current`.
fn keys_page(phone: &Inner) -> String {
    let settings = phone.settings.lock().unwrap();
    let mut keys =
        String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<model reboot_req=\"false\">\n");
    for (key, [function, number]) in KEYS.iter().enumerate() {
        keys.push_str(&format!(
            " <object name=\"Key {}\" access=\"readWrite\">\n",
            key + 1
        ));
        for (name, hash) in [("Function", *function), ("Number", *number)] {
            let current = settings.get(hash).map_or(String::new(), |value| {
                let value = value.replace('&', "&amp;").replace('<', "&lt;");
                format!(" current=\"{value}\"")
            });
            let default = if name == "Function" {
                KEY_FUNCTION_DEFAULTS[key]
            } else {
                ""
            };
            keys.push_str(&format!(
                "  <parameter name=\"{name}\" access=\"readWrite\">\n   \
                  <value hash=\"{hash}\" type=\"input\" default=\"{default}\"{current}/>\n  \
                  </parameter>\n"
            ));
        }
        keys.push_str(" </object>\n");
    }
    keys.push_str("</model>\n");
    keys
}

/// The page for the XML app settings, as the phone generates it: a
/// parameter at its default has no `current`, and a password shows only
/// that it is set.
fn xml_page(phone: &Inner) -> String {
    let xml = saved_xml(phone);
    let current = |value: &Option<String>| {
        value
            .as_ref()
            .map_or(String::new(), |v| format!(" current=\"{v}\""))
    };
    let password = xml.password.as_ref().map_or(String::new(), |password| {
        format!(
            " current=\"{}\"",
            if password.is_empty() { "" } else { HIDDEN }
        )
    });
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<model>\n <object name=\"Phone XML App\" \
         access=\"readWrite\">\n  <parameter name=\"AcceptPhoneXmlAppViaHTTP\" \
         access=\"readWrite\">\n   <value hash=\"{XML_ACCEPT}\" type=\"list\" \
         default=\"no\"{}/>\n  </parameter>\n  <parameter name=\"PhoneXmlAppAuthPassword\" \
         access=\"readWrite\">\n   <value hash=\"{XML_PASSWORD}\" type=\"password\"{password}/>\n  \
         </parameter>\n </object>\n</model>\n",
        current(&xml.accept)
    )
}

fn password_form(heading: &str) -> String {
    format!(
        "<html><head>\n<title>WebServerPassword</title>\n</head>\n<body>\n<div \
         align=\"right\"><font class=\"fontss\" size=\"5\">{heading}</font></div>\n</body>\n\
         </html>"
    )
}

fn change_password(phone: &Inner, content_type: Option<&str>, body: &[u8]) -> String {
    let Some(boundary) = content_type
        .and_then(|content_type| content_type.split_once("boundary="))
        .map(|(_, boundary)| boundary)
    else {
        return password_form("Change Password Is Required!");
    };
    let body = String::from_utf8_lossy(body);
    let mut parts = HashMap::new();
    for part in body.split(&format!("--{boundary}")) {
        let Some((_, part)) = part.split_once("Content-Disposition: form-data; name=\"") else {
            continue;
        };
        let Some((name, part)) = part.split_once('"') else {
            continue;
        };
        let Some((_, value)) = part.split_once("\r\n\r\n") else {
            continue;
        };
        parts.insert(name, value.trim_end_matches("\r\n"));
    }
    let current = phone
        .admin_password
        .lock()
        .unwrap()
        .clone()
        .unwrap_or_else(|| FACTORY_PASSWORD.into());
    let new = parts.get("newadminpwd").copied().unwrap_or_default();
    let heading = match (
        parts.get("oldadminpwd").copied() == Some(current.as_str()),
        parts.get("confirmadminpwd").copied() == Some(new),
    ) {
        (false, _) => "Invalid Old Password Submitted! Please Re-enter.",
        (true, false) => "New Password Does Not Matched! Please Re-enter.",
        (true, true) => {
            *phone.admin_password.lock().unwrap() = Some(new.into());
            phone.saved.lock().unwrap().admin_password = None;
            // The phone forgets its challenge, so that the next request
            // proves the new password.
            *phone.nonce.lock().unwrap() = fresh_nonce();
            "Admin Password Has Been Updated"
        }
    };
    password_form(heading)
}

fn submit_page(heading: &str, message: &str) -> String {
    format!(
        "<html><head>\n<title>Submit</title>\n</head>\n<body>\n<div class=\"content\">\n<div \
         class=\"title\"><font class=\"font1\">{heading:<50}</font></div>\n<div \
         id=\"OptionDiv\">\n<table class=\"option\">\n<tbody>\n<tr>\n<td class=\"Tbl1_td\" \
         style=\"text-align:left;\">{message:<150}</td></tr>\n</tbody>\n</table>\n</div>\n\
         </form>\n</div>\n</body></html>"
    )
}

fn take_settings(phone: &Inner, body: &[u8]) -> String {
    let busy = || {
        submit_page(
            "Submit Failed",
            "OBi device is currently busy, Your request is denied.",
        )
    };
    let body = String::from_utf8_lossy(body);
    let Some(list) = body.strip_prefix("ParameterList=") else {
        return busy();
    };
    // The phone decodes the body twice.
    let once = percent_decode_str(list).decode_utf8_lossy().into_owned();
    let twice = percent_decode_str(&once).decode_utf8_lossy().into_owned();
    let default_password = twice.split('&').any(|pair| {
        pair.split_once('=').is_some_and(|(hash, value)| {
            hash.eq_ignore_ascii_case(ADMIN_PASSWORD) && value.trim() == DEFAULT
        })
    });
    if default_password && phone.deny_default_password.swap(false, Ordering::Relaxed) {
        return busy();
    }
    let mut changed = false;
    for pair in twice.split('&') {
        let Some((hash, value)) = pair.split_once('=') else {
            continue;
        };
        let value = value.trim();
        let Some(hash) = PARAMETERS
            .into_iter()
            .find(|known| known.eq_ignore_ascii_case(hash))
        else {
            continue;
        };
        if hash == ADMIN_PASSWORD {
            let password = (value != DEFAULT).then(|| value.to_owned());
            let mut saved = phone.saved.lock().unwrap();
            if phone.admin_password_at_restart.load(Ordering::Relaxed) {
                saved.admin_password = Some(password);
            } else {
                saved.admin_password = None;
                *phone.admin_password.lock().unwrap() = password;
            }
        } else if hash == XML_ACCEPT || hash == XML_PASSWORD {
            if phone.leave_xml_settings.load(Ordering::Relaxed) {
                continue;
            }
            let value = (value != DEFAULT).then(|| value.to_owned());
            let mut xml = saved_xml(phone);
            changed = true;
            if hash == XML_ACCEPT {
                xml.accept = value;
                if let Some(delay) = phone.xml_takes.lock().unwrap().take() {
                    *phone.refuses_pushes_until.lock().unwrap() = Some(Instant::now() + delay);
                }
            } else {
                xml.password = value;
            }
            let mut saved = phone.saved.lock().unwrap();
            if phone.xml_at_restart.load(Ordering::Relaxed) {
                saved.xml = Some(xml);
            } else {
                saved.xml = None;
                *phone.xml.lock().unwrap() = xml;
            }
        } else if !phone.leave_line_keys.load(Ordering::Relaxed) {
            let mut settings = phone.settings.lock().unwrap();
            changed = true;
            if value == DEFAULT {
                settings.remove(hash);
            } else {
                settings.insert(hash, value.into());
            }
        }
    }
    let reboot = changed && phone.reboot_for_settings.load(Ordering::Relaxed);
    submit_page(
        "Configuration Update Successful",
        if reboot {
            "Configuration has been modified. Please reboot system to let new settings take \
             effect."
        } else {
            "New configuration will take effect shortly."
        },
    )
}

fn reboot(phone: &Arc<Inner>) -> String {
    let message = if phone.in_call.load(Ordering::Relaxed) {
        "Phone is in use, Reboot is scheduled."
    } else {
        restart(phone, Duration::from_millis(1500));
        "Rebooting now, please refresh this page in a few seconds"
    };
    submit_page("Rebooting System", message)
}

/// While the phone restarts, its web server is away for `down`; when it is
/// back, it has forgotten its challenge, and has taken what it saved.
fn restart(phone: &Arc<Inner>, down: Duration) {
    phone.restarts.fetch_add(1, Ordering::Relaxed);
    *phone.nonce.lock().unwrap() = fresh_nonce();
    let saved = std::mem::take(&mut *phone.saved.lock().unwrap());
    if let Some(password) = saved.admin_password {
        *phone.admin_password.lock().unwrap() = password;
    }
    if let Some(xml) = saved.xml {
        *phone.xml.lock().unwrap() = xml;
    }
    let odp = phone.odp_at_restart.lock().unwrap().take();
    let inner = Arc::clone(phone);
    tokio::spawn(async move {
        inner.down.store(true, Ordering::Relaxed);
        tokio::time::sleep(down).await;
        if odp.is_some() {
            *inner.restarted.lock().unwrap() = odp;
        }
        *inner.started.lock().unwrap() = Some(Instant::now());
        inner.down.store(false, Ordering::Relaxed);
    });
}
