//! The installer's half of moving a stock VVX to Open Desk Phone's boot
//! loader: it serves the software upgrade image and the migration
//! program's inputs by HTTP, the script that starts the program and the
//! program by TFTP, keeps the backups the program uploads, and follows the
//! program's steps ([`odp_vvx_migrate::protocol`]).
//!
//! The phone's updater runs [`Session::command`], which fetches and runs
//! [`GO`]; the script fetches the program, checks its SHA-1, and starts
//! it.  The stock BusyBox has no `wget` and no `sha256sum`.

use std::collections::HashMap;
use std::convert::Infallible;
use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, anyhow, ensure};
use bytes::Bytes;
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use odp_vvx_migrate::protocol::{BACKUP, LOADER, Package, RECOVERY, STATUS, Status, TOOL};
use rand::distr::{Alphanumeric, SampleString};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use tftp_rs::handler::{Handler, HandlerError, ReadRequest, WriteRequest};
use tftp_rs::server::ServerConfig;
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::family::Progress;
use crate::migrate::{Inputs, NoUpload, body_text, from_the_phone, reply, store_backup, verdict};
use crate::serve::local_address_for;
use crate::vvx_install::{self, Stock};

/// The script the phone's updater runs, which starts the program.
pub const GO: &str = "go";
/// The script asks the TFTP server for this when the program did not
/// arrive whole; the installer learns so from the name.
pub const NO_PROGRAM: &str = "no-program";
/// Followed by the program's exit status, as the script asks for it.
pub const EXITED: &str = "exited-";
/// Where the phone keeps what it fetches.
const TMP: &str = "/tmp";
/// The program's log on the phone.
const LOG: &str = "/tmp/odp-vvx-migrate.log";
/// What the phone's CPE Username, which holds the command, may be long.
const COMMAND_MAX: usize = 257;
/// Seconds: the updater must not go on once the command ends, since it
/// would install the upgrade image over the phone's software.
const FOREVER: u32 = i32::MAX as u32;
/// How long the program may go without a word once it runs.
const SILENCE: Duration = Duration::from_secs(5 * 60);

/// What the phone did, as the servers saw it.
enum Event {
    /// The phone asked the TFTP server for this name in the visit's
    /// directory.
    Asked(String),
    /// The program reported; the installer answers whether it goes on.
    Status(Status, oneshot::Sender<bool>),
}

/// One visit's servers, which stop when the session is dropped.
pub struct Session {
    command: String,
    url: String,
    events: mpsc::UnboundedReceiver<Event>,
    settled: Option<oneshot::Sender<bool>>,
    start_timeout: Duration,
    /// Set once the servers stop, for the connections still open.
    closed: Arc<AtomicBool>,
    _stop_tftp: watch::Sender<bool>,
    tasks: Vec<JoinHandle<()>>,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Session {
    /// Starts the servers on the address of the interface that reaches
    /// `device`, for a phone of `model` (e.g., `VVX400`) on the stock
    /// software image `stock`, which the program checks unless `force`.
    /// The program may take `start_timeout` from the software upgrade to
    /// its first report.  Backups go into `backups`, which must not exist
    /// yet; without `backups`, the servers take no backup.  The program
    /// tells the recovery where to fetch `package`.
    #[allow(clippy::too_many_arguments)]
    pub async fn start(
        device: IpAddr,
        stock: Stock,
        model: &str,
        force: bool,
        inputs: Inputs,
        backups: Option<PathBuf>,
        package: Option<Package>,
        start_timeout: Duration,
    ) -> anyhow::Result<Session> {
        let local = local_address_for(device)
            .with_context(|| format!("finding the local address that reaches {device}"))?;
        if let Some(backups) = &backups {
            tokio::fs::create_dir_all(backups.parent().unwrap_or(std::path::Path::new(".")))
                .await
                .with_context(|| format!("creating the parent of {}", backups.display()))?;
            tokio::fs::create_dir(backups)
                .await
                .with_context(|| format!("creating {}", backups.display()))?;
        }
        let dir = Alphanumeric.sample_string(&mut rand::rng(), 16);
        let (events, received) = mpsc::unbounded_channel();

        let udp = std::net::UdpSocket::bind((local, 0)).context("binding the TFTP server")?;
        let tftp = udp.local_addr()?;
        let tcp = TcpListener::bind((local, 0))
            .await
            .context("binding the HTTP server")?;
        let http = tcp.local_addr()?;
        let script = script(&Script {
            tftp,
            http,
            dir: &dir,
            model,
            force,
            inputs: &inputs,
            package,
        });
        let (host, port) = (tftp.ip(), tftp.port());
        let sha1 = hex::encode(Sha1::digest(&script));
        let command = format!(
            "tftp -g -r {dir}/{GO} -l {TMP}/{GO} {host} {port};\
             if sha1sum {TMP}/{GO}|grep -q ^{sha1};then sh {TMP}/{GO};fi;\
             sleep {FOREVER}"
        );
        // The phone's web interface takes the CPE Username only as printable
        // characters, each of these five as an XML entity, which the
        // updater's copy of the configuration may not give back.
        ensure!(
            command.len() <= COMMAND_MAX,
            "the command is {} characters, and the phone takes {COMMAND_MAX}",
            command.len()
        );
        ensure!(
            command.chars().all(|c| c.is_ascii_graphic() || c == ' ')
                && !command.contains(['"', '&', '\'', '<', '>']),
            "the command holds a character the phone's web interface does not take as it is"
        );

        let (stop_tftp, stopped) = watch::channel(false);
        let (transfers, mut log) = mpsc::unbounded_channel();
        let handler = Tftp {
            device,
            dir: format!("{dir}/"),
            files: [
                (GO.to_owned(), Bytes::from(script)),
                (TOOL.to_owned(), inputs.program.clone()),
            ]
            .into_iter()
            .collect(),
            events: events.clone(),
        };
        let config = ServerConfig {
            enable_write: false,
            ..ServerConfig::default()
        };
        let serve_tftp = tokio::spawn(async move {
            if let Err(e) =
                tftp_rs::server::run_with_socket(udp, handler, transfers, stopped, config).await
            {
                log::warn!("TFTP server: {e:#}");
            }
        });
        let log_tftp = tokio::spawn(async move {
            while let Some(e) = log.recv().await {
                log::debug!("TFTP: {e:?}");
            }
        });

        let closed = Arc::new(AtomicBool::new(false));
        let files = Arc::new(Files {
            device,
            closed: closed.clone(),
            dir: format!("/{dir}/"),
            loader: inputs.loader.clone(),
            recovery: inputs.recovery.clone(),
            image: vvx_install::build(&stock).into(),
            backups,
            events,
        });
        let serve_http = tokio::spawn(serve(tcp, files));
        log::info!("{device}: migration servers on TFTP {tftp} and HTTP {http}");

        Ok(Session {
            command,
            url: format!("http://{http}/{dir}/"),
            events: received,
            settled: None,
            start_timeout,
            closed,
            _stop_tftp: stop_tftp,
            tasks: vec![serve_tftp, log_tftp, serve_http],
        })
    }

    /// The command for the phone's updater: it fetches [`GO`] by TFTP,
    /// runs it once its SHA-1 holds, and then sleeps for good.
    pub fn command(&self) -> &str {
        &self.command
    }

    /// Where the phone's software upgrade gets its image from: the
    /// visit's directory on the HTTP server, ending in `/`.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// How the migration ended, for the visit that waits for it: the
    /// phone left its stock firmware, or the visit puts the phone's
    /// settings back.  [`Session::run`] answers.
    pub fn settled(&mut self) -> impl Future<Output = bool> + use<> {
        let (tx, rx) = oneshot::channel();
        self.settled = Some(tx);
        async move { rx.await.unwrap_or(false) }
    }

    /// Stops the servers.  A phone that starts again asks for the upgrade
    /// image once more, and must not get it.
    fn stop(&mut self) {
        self.closed.store(true, Ordering::Relaxed);
        for t in &self.tasks {
            t.abort();
        }
    }

    fn tell_settled(&mut self, left: bool) {
        if let Some(tx) = self.settled.take() {
            let _ = tx.send(left);
        }
    }

    /// Follows the program from the software upgrade to the phone's
    /// leaving its stock firmware.  `visit` runs the web interface's side:
    /// it ends `upgraded` once it asked the phone to upgrade, and puts the
    /// phone's settings back unless the phone leaves.  `cancel` stops the
    /// program before its next step.
    pub async fn run(
        &mut self,
        visit: impl Future<Output = anyhow::Result<()>>,
        upgraded: oneshot::Receiver<()>,
        progress: &Progress,
        cancel: &CancellationToken,
    ) -> anyhow::Result<()> {
        let mut visit = pin!(visit);
        let mut upgraded = pin!(upgraded);
        let mut visited: Option<anyhow::Result<()>> = None;
        let mut asked = false;
        let mut running = false;
        let mut stage = String::new();
        let mut stop = false;
        let outcome = loop {
            let event = tokio::select! {
                r = &mut visit, if visited.is_none() => {
                    let failed = r.is_err();
                    visited = Some(r);
                    // The visit ends early only when it failed before the
                    // upgrade.
                    if failed && !running {
                        break Ok(false);
                    }
                    continue;
                }
                _ = &mut upgraded, if !asked => {
                    asked = true;
                    progress.report("Waiting for the phone to start the migration program", None);
                    continue;
                }
                () = cancel.cancelled(), if !stop => {
                    stop = true;
                    if asked && !running {
                        break Err(anyhow!("canceled while the phone starts the migration program"));
                    }
                    continue;
                }
                () = tokio::time::sleep(self.start_timeout), if asked && !running => {
                    break Err(anyhow!(
                        "the phone did not start the migration program within {} minutes of its \
                         software upgrade",
                        self.start_timeout.as_secs() / 60
                    ));
                }
                () = tokio::time::sleep(SILENCE), if running => {
                    break Err(anyhow!(
                        "the phone has not reported for {} minutes",
                        SILENCE.as_secs() / 60
                    ));
                }
                e = self.events.recv() => e.expect("the servers hold a sender"),
            };
            match event {
                Event::Asked(name) if name == TOOL => {
                    // The script starts the program once the program arrives.
                    progress.report("Sending the migration program", None)
                }
                Event::Asked(name) if name == NO_PROGRAM => {
                    break Err(anyhow!(
                        "the phone did not receive the migration program whole"
                    ));
                }
                Event::Asked(name) => match name.strip_prefix(EXITED) {
                    Some(code) => {
                        break Err(anyhow!(
                            "the migration program exited with status {code} before it reported an \
                         outcome; its log is {LOG} on the phone"
                        ));
                    }
                    None => log::debug!("the phone asked for {name}"),
                },
                // A step's first report names the step.
                Event::Status(Status::Running { text, done, .. }, answer) => {
                    running = true;
                    if done.is_none() {
                        stage = text;
                    }
                    progress.report(stage.clone(), done);
                    let _ = answer.send(!stop);
                }
                Event::Status(Status::Failed { step, why }, answer) => {
                    let _ = answer.send(true);
                    break Err(anyhow!(
                        "the migration stopped at its {} step: {why}",
                        step.name()
                    ));
                }
                // The program loads the RAM-boot module on 200, and does
                // not return.
                Event::Status(Status::Ready, answer) => {
                    running = true;
                    let go = !stop;
                    let _ = answer.send(go);
                    if go {
                        break Ok(true);
                    }
                }
            }
        };
        self.stop();
        // The phone leaves its stock firmware, or the visit puts its settings back.
        self.tell_settled(matches!(outcome, Ok(true)));
        let visited = match visited {
            Some(v) => v,
            None => visit.await,
        };
        match (outcome, visited) {
            (Ok(true), Ok(())) => Ok(()),
            // The phone leaves its stock firmware whatever became of the visit.
            (Ok(true), Err(e)) => {
                log::warn!("{e:#}");
                Ok(())
            }
            (Ok(false), Err(e)) => Err(e),
            (Ok(false), Ok(())) => unreachable!("the loop ends early only on a failed visit"),
            (Err(e), Ok(())) => Err(e),
            (Err(e), Err(visit)) => Err(anyhow!("{e:#}; {visit:#}")),
        }
    }
}

/// What the script takes from the visit.
struct Script<'a> {
    tftp: SocketAddr,
    http: SocketAddr,
    dir: &'a str,
    model: &'a str,
    force: bool,
    inputs: &'a Inputs,
    package: Option<Package>,
}

/// The script the command runs ([`GO`]): it fetches the program by TFTP,
/// starts it once its SHA-1 holds, and tells the installer how the program
/// ended.
fn script(s: &Script<'_>) -> String {
    let sha256 = |data: &[u8]| hex::encode(Sha256::digest(data));
    format!(
        "#!/bin/sh\n\
         # Written by the Open Desk Phone installer.\n\
         tftp -g -r {dir}/{TOOL} -l {TMP}/{TOOL} {host} {port}\n\
         if sha1sum {TMP}/{TOOL}|grep -q ^{program};then\n\
         chmod 755 {TMP}/{TOOL}\n\
         {TMP}/{TOOL} --installer http://{http}/{dir}/ --model {model} --loader-sha256 {loader} \
         --recovery-sha256 {recovery}{package}{force} >{LOG} 2>&1\n\
         tftp -g -r {dir}/{EXITED}$? -l /dev/null {host} {port}\n\
         else\n\
         tftp -g -r {dir}/{NO_PROGRAM} -l /dev/null {host} {port}\n\
         fi\n",
        dir = s.dir,
        host = s.tftp.ip(),
        port = s.tftp.port(),
        program = hex::encode(Sha1::digest(&s.inputs.program)),
        http = s.http,
        model = s.model,
        loader = sha256(&s.inputs.loader),
        recovery = sha256(&s.inputs.recovery),
        package = s
            .package
            .map_or(String::new(), |package| format!(" --package {package}")),
        force = if s.force { " --force" } else { "" },
    )
}

/// Serves the program and the script, and tells the session every name in
/// the visit's directory the phone asks for.
struct Tftp {
    device: IpAddr,
    /// The visit's directory, ending in `/`.
    dir: String,
    files: HashMap<String, Bytes>,
    events: mpsc::UnboundedSender<Event>,
}

impl Handler for Tftp {
    type Reader = io::Cursor<Bytes>;
    type Writer = NoUpload;

    async fn read(
        &self,
        request: ReadRequest<'_>,
    ) -> Result<(Self::Reader, Option<u64>), HandlerError> {
        from_the_phone(request.peer, self.device)?;
        let Some(name) = request.filename.strip_prefix(&self.dir) else {
            return Err(HandlerError::not_found(anyhow!("not offered")));
        };
        let _ = self.events.send(Event::Asked(name.into()));
        match self.files.get(name) {
            Some(data) => Ok((io::Cursor::new(data.clone()), Some(data.len() as u64))),
            None => Err(HandlerError::not_found(anyhow!("not offered"))),
        }
    }

    async fn write(&self, _: WriteRequest<'_>) -> Result<Self::Writer, HandlerError> {
        Err(HandlerError::access_violation(anyhow!("no uploads")))
    }
}

struct Files {
    device: IpAddr,
    /// Set once the servers stop.
    closed: Arc<AtomicBool>,
    /// The visit's directory, with a `/` at either end.
    dir: String,
    loader: Bytes,
    recovery: Bytes,
    /// The software upgrade image.
    image: Bytes,
    backups: Option<PathBuf>,
    events: mpsc::UnboundedSender<Event>,
}

async fn serve(tcp: TcpListener, files: Arc<Files>) {
    loop {
        let Ok((stream, peer)) = tcp.accept().await else {
            continue;
        };
        let files = files.clone();
        tokio::spawn(async move {
            let service = hyper::service::service_fn(move |req| {
                let files = files.clone();
                async move { Ok::<_, Infallible>(respond(&files, peer, req).await) }
            });
            if let Err(e) = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(stream), service)
                .await
            {
                log::debug!("migration server connection from {peer}: {e}");
            }
        });
    }
}

async fn respond(files: &Files, peer: SocketAddr, req: Request<Incoming>) -> Response<Full<Bytes>> {
    if let Err(e) = from_the_phone(peer, files.device) {
        log::debug!("{peer}: {e}");
        return reply(StatusCode::FORBIDDEN, "");
    }
    if files.closed.load(Ordering::Relaxed) {
        return reply(StatusCode::SERVICE_UNAVAILABLE, "");
    }
    let path = req.uri().path().to_owned();
    let Some(name) = path.strip_prefix(&files.dir) else {
        return reply(StatusCode::NOT_FOUND, "");
    };
    match (req.method(), name) {
        (&Method::GET, LOADER) => reply(StatusCode::OK, files.loader.clone()),
        (&Method::GET, RECOVERY) => reply(StatusCode::OK, files.recovery.clone()),
        (&Method::POST, STATUS) => {
            let status = match body_text(req.into_body()).await.and_then(|text| {
                text.parse::<Status>()
                    .map_err(|e| reply(StatusCode::BAD_REQUEST, e))
            }) {
                Ok(status) => status,
                Err(answer) => return answer,
            };
            log::info!("{peer}: {status}");
            let (answer, answered) = oneshot::channel();
            let _ = files.events.send(Event::Status(status, answer));
            verdict(answered.await)
        }
        (&Method::PUT, name) if name.starts_with(BACKUP) => {
            store_backup(files.backups.as_deref(), &name[BACKUP.len()..], req).await
        }
        // The stock software asks for the upgrade image under a name of
        // its own, which ends in `.updater.ld`.
        (&Method::GET, name) => {
            log::info!("{peer}: served the upgrade image as {name}");
            reply(StatusCode::OK, files.image.clone())
        }
        _ => reply(StatusCode::NOT_FOUND, ""),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use anyhow::Context;
    use odp_vvx_migrate::protocol::Step;
    use tokio::sync::oneshot;

    use super::*;
    use crate::fake;
    use crate::mock_phone;
    use crate::vvx_install::VVX_300;

    const PHONE: IpAddr = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);
    /// The name the stock software asks its software upgrade for.
    const UPGRADE: &str = "3111-46157-002.updater.ld";
    const START: Duration = Duration::from_secs(2 * 60);

    /// The migration program's side of a visit: the installer's URL, and
    /// the program's requests.
    pub(crate) struct Program {
        installer: String,
        http: reqwest::Client,
    }

    impl Program {
        /// From the program's arguments, as the script on the phone holds
        /// them.
        pub(crate) fn new(args: &[String]) -> anyhow::Result<Program> {
            let at = args
                .iter()
                .position(|a| a == "--installer")
                .context("no --installer")?;
            Ok(Program::at(&args[at + 1]))
        }

        /// The arguments the script starts the program with.
        pub(crate) fn arguments(script: &str) -> &str {
            let line = script
                .lines()
                .find(|line| line.starts_with(&format!("{TMP}/{TOOL} --installer")))
                .unwrap();
            line.split_once(' ').unwrap().1.split(" >").next().unwrap()
        }

        pub(crate) fn at(installer: &str) -> Program {
            Program {
                installer: installer.into(),
                http: reqwest::Client::new(),
            }
        }

        pub(crate) fn installer(&self) -> &str {
            &self.installer
        }

        pub(crate) async fn get(&self, name: &str) -> Bytes {
            self.http
                .get(format!("{}{name}", self.installer))
                .send()
                .await
                .unwrap()
                .bytes()
                .await
                .unwrap()
        }

        pub(crate) async fn backup(&self, name: &str, data: &'static [u8]) -> (u16, String) {
            let url = format!("{}{BACKUP}{name}", self.installer);
            let r = self.http.put(url).body(data).send().await.unwrap();
            (r.status().as_u16(), r.text().await.unwrap())
        }

        pub(crate) async fn report(&self, status: &str) -> u16 {
            let url = format!("{}{STATUS}", self.installer);
            let r = self.http.post(url).body(status.to_owned()).send().await;
            r.unwrap().status().as_u16()
        }
    }

    /// The phone's side: the TFTP server and the visit's directory, as the
    /// command names them, and the program's side.
    struct Phone {
        tftp: SocketAddr,
        dir: String,
        program: Program,
    }

    impl Phone {
        fn new(session: &Session) -> Phone {
            let command = session.command();
            let word_after = |key: &str| {
                let at = command.find(key).unwrap() + key.len();
                command[at..].split_whitespace().next().unwrap().to_owned()
            };
            let remote = word_after("-r ");
            let dir = remote.strip_suffix(&format!("/{GO}")).unwrap().to_owned();
            let host = word_after(&format!("-l {TMP}/{GO} "));
            let port = word_after(&format!("{host} "));
            let port = port.split(';').next().unwrap();
            Phone {
                tftp: format!("{host}:{port}").parse().unwrap(),
                dir,
                program: Program::at(session.url()),
            }
        }

        /// What busybox's `tftp -g` gets for `name`; `None` for an error.
        async fn tftp(&self, name: &str) -> Option<Vec<u8>> {
            mock_phone::tftp(self.tftp, &format!("{}/{name}", self.dir))
                .await
                .ok()
        }
    }

    struct Bench {
        session: Session,
        phone: Phone,
        backups: PathBuf,
    }

    impl Drop for Bench {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.backups);
        }
    }

    fn package() -> Package {
        Package {
            server: "192.0.2.1:6969".parse().unwrap(),
            size: 4096,
            sha256: [7; 32],
        }
    }

    async fn bench() -> Bench {
        let name = Alphanumeric.sample_string(&mut rand::rng(), 12);
        let backups = std::env::temp_dir().join(format!("odp-installer-test-{name}"));
        let inputs = Inputs {
            program: vec![9; 1500].into(),
            loader: Bytes::from_static(b"loader"),
            recovery: Bytes::from_static(b"recovery"),
        };
        let session = Session::start(
            PHONE,
            VVX_300,
            "VVX400",
            false,
            inputs,
            Some(backups.clone()),
            Some(package()),
            START,
        )
        .await
        .unwrap();
        let phone = Phone::new(&session);
        Bench {
            session,
            phone,
            backups,
        }
    }

    pub(crate) fn running(step: Step, text: &str) -> String {
        Status::Running {
            step,
            done: None,
            text: text.into(),
        }
        .to_string()
    }

    /// A visit that asked the phone to upgrade, and goes on until the
    /// session says how the migration ended.
    fn visiting(
        session: &mut Session,
    ) -> (
        impl Future<Output = anyhow::Result<()>> + use<>,
        oneshot::Receiver<()>,
    ) {
        let settled = session.settled();
        let (asked, upgraded) = oneshot::channel();
        let visit = async move {
            asked.send(()).unwrap();
            let _ = settled.await;
            Ok(())
        };
        (visit, upgraded)
    }

    #[tokio::test]
    async fn follows_the_program_until_the_phone_leaves_its_stock_firmware() {
        let mut b = bench().await;
        let (progress, steps) = fake::progress();
        let cancel = CancellationToken::new();
        let (visit, upgraded) = visiting(&mut b.session);
        let phone = async {
            // The visit asks for the upgrade first.
            tokio::task::yield_now().await;
            let phone = &b.phone;
            let script = phone.tftp(GO).await.unwrap();
            let script = String::from_utf8(script).unwrap();
            assert_eq!(
                Program::arguments(&script),
                format!(
                    "--installer {} --model VVX400 --loader-sha256 {} --recovery-sha256 {} \
                     --package {}",
                    phone.program.installer(),
                    hex::encode(Sha256::digest(b"loader")),
                    hex::encode(Sha256::digest(b"recovery")),
                    package()
                )
            );
            let image = phone.program.get(UPGRADE).await;
            assert_eq!(&image[..], &vvx_install::build(&VVX_300)[..]);
            assert_eq!(&phone.program.get(LOADER).await[..], b"loader");
            assert_eq!(&phone.program.get(RECOVERY).await[..], b"recovery");
            assert_eq!(phone.tftp(TOOL).await.unwrap(), vec![9; 1500]);
            assert_eq!(
                phone
                    .program
                    .report(&running(Step::Check, "Checking the phone"))
                    .await,
                200
            );
            assert_eq!(
                phone
                    .program
                    .report(&running(Step::Backup, "Backing up"))
                    .await,
                200
            );
            let sha = hex::encode(Sha256::digest(b"block 0"));
            assert_eq!(
                phone.program.backup("mtd0-boot.bin", b"block 0").await,
                (200, sha)
            );
            assert_eq!(phone.program.report("ramboot done").await, 200);
        };
        let (run, ()) = tokio::join!(b.session.run(visit, upgraded, &progress, &cancel), phone);
        run.unwrap();
        let stages: Vec<_> = steps
            .lock()
            .unwrap()
            .iter()
            .map(|s| s.stage.clone())
            .collect();
        assert_eq!(
            stages,
            [
                "Waiting for the phone to start the migration program",
                "Sending the migration program",
                "Checking the phone",
                "Backing up"
            ]
        );
        assert_eq!(
            std::fs::read(b.backups.join("mtd0-boot.bin")).unwrap(),
            b"block 0"
        );
    }

    #[tokio::test]
    async fn stops_the_program_before_its_next_step_when_canceled() {
        let mut b = bench().await;
        let progress = fake::progress().0;
        let cancel = CancellationToken::new();
        let (visit, upgraded) = visiting(&mut b.session);
        let phone = async {
            tokio::task::yield_now().await;
            let phone = &b.phone;
            assert_eq!(
                phone
                    .program
                    .report(&running(Step::Check, "Checking the phone"))
                    .await,
                200
            );
            cancel.cancel();
            assert_eq!(
                phone
                    .program
                    .report(&running(Step::Backup, "Backing up"))
                    .await,
                409
            );
            let failed = Status::Failed {
                step: Step::Backup,
                why: "the installer stopped the migration; flash unchanged".into(),
            };
            assert_eq!(phone.program.report(&failed.to_string()).await, 200);
        };
        let (run, ()) = tokio::join!(b.session.run(visit, upgraded, &progress, &cancel), phone);
        assert_eq!(
            run.unwrap_err().to_string(),
            "the migration stopped at its backup step: the installer stopped the migration; \
             flash unchanged"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn gives_up_on_a_phone_that_does_not_start_the_program() {
        let mut b = bench().await;
        let progress = fake::progress().0;
        let cancel = CancellationToken::new();
        let (visit, upgraded) = visiting(&mut b.session);
        let run = b.session.run(visit, upgraded, &progress, &cancel).await;
        assert_eq!(
            run.unwrap_err().to_string(),
            "the phone did not start the migration program within 2 minutes of its software \
             upgrade"
        );
    }

    #[tokio::test]
    async fn ends_when_the_program_does_not_run() {
        let progress = fake::progress().0;
        let cancel = CancellationToken::new();

        let mut b = bench().await;
        let (visit, upgraded) = visiting(&mut b.session);
        let phone = async {
            assert!(b.phone.tftp(NO_PROGRAM).await.is_none());
        };
        let (run, ()) = tokio::join!(b.session.run(visit, upgraded, &progress, &cancel), phone);
        assert_eq!(
            run.unwrap_err().to_string(),
            "the phone did not receive the migration program whole"
        );

        let mut b = bench().await;
        let (visit, upgraded) = visiting(&mut b.session);
        let phone = async {
            assert!(b.phone.tftp("exited-3").await.is_none());
        };
        let (run, ()) = tokio::join!(b.session.run(visit, upgraded, &progress, &cancel), phone);
        assert_eq!(
            run.unwrap_err().to_string(),
            "the migration program exited with status 3 before it reported an outcome; its log \
             is /tmp/odp-vvx-migrate.log on the phone"
        );
    }

    #[tokio::test]
    async fn serves_the_phone_only() {
        let b = bench().await;
        let other = reqwest::Client::builder()
            .local_address(Some("127.0.0.2".parse().unwrap()))
            .build()
            .unwrap();
        let upgrade = format!("{}{UPGRADE}", b.phone.program.installer());
        let refused = other.get(&upgrade).send().await.unwrap();
        assert_eq!(refused.status().as_u16(), 403);
        assert_eq!(
            b.phone
                .program
                .http
                .get(&upgrade)
                .send()
                .await
                .unwrap()
                .status()
                .as_u16(),
            200
        );
    }
}
