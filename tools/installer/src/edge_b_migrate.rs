//! The installer's half of moving a stock Edge B to Open Desk Phone's boot
//! loader and recovery system: it serves `odp-edge-b-migrate` by TFTP and the
//! program's inputs by HTTP, keeps the backups the program uploads, and
//! follows the program's steps ([`odp_edge_b_migrate::protocol`]).

use std::convert::Infallible;
use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::path::{Component, Path, PathBuf};
use std::pin::{Pin, pin};
use std::sync::Arc;
use std::task::{Context as TaskContext, Poll};
use std::time::Duration;

use anyhow::{Context, anyhow};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use odp_edge_b_migrate::protocol::{BACKUP, LOADER, NO_TOOL, RECOVERY, STATUS, Status, TOOL};
use odp_edge_b_migrate::script::{self, EXITED, Migrate, Payload};
use rand::distr::{Alphanumeric, SampleString};
use sha2::{Digest, Sha256};
use tftp_rs::handler::{Handler, HandlerError, ReadRequest, Upload, WriteRequest};
use tftp_rs::server::ServerConfig;
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::edge_b::After;
use crate::family::Progress;
use crate::serve::local_address_for;

/// How long the program may go without a word once it runs.
const SILENCE: Duration = Duration::from_secs(5 * 60);

/// What the program migrates with.
#[derive(Clone)]
pub struct Inputs {
    pub program: Bytes,
    pub loader: Bytes,
    pub recovery: Bytes,
}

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
    payload: String,
    events: mpsc::UnboundedReceiver<Event>,
    after: Option<oneshot::Sender<After>>,
    _stop_tftp: watch::Sender<bool>,
    tasks: Vec<JoinHandle<()>>,
}

impl Drop for Session {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
    }
}

impl Session {
    /// Starts the servers on the address of the interface that reaches
    /// `device`, for a phone of `model` (e.g., `B10`), which the program
    /// checks unless `force`.  The program makes the first run, or with
    /// `after_spare`, the run after the flip's phase 1.  Backups go into
    /// `backups`, which must not exist yet; without `backups`, the servers
    /// take no backup.
    pub async fn start(
        device: IpAddr,
        model: &str,
        force: bool,
        after_spare: bool,
        inputs: Inputs,
        backups: Option<PathBuf>,
    ) -> anyhow::Result<Session> {
        let local = local_address_for(device)
            .with_context(|| format!("finding the local address that reaches {device}"))?;
        if let Some(backups) = &backups {
            tokio::fs::create_dir_all(backups.parent().unwrap_or(Path::new(".")))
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
        let (stop_tftp, stopped) = watch::channel(false);
        let (transfers, mut log) = mpsc::unbounded_channel();
        let handler = Tftp {
            device,
            dir: format!("{dir}/"),
            program: inputs.program.clone(),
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

        let tcp = TcpListener::bind((local, 0))
            .await
            .context("binding the HTTP server")?;
        let http = tcp.local_addr()?;
        let files = Arc::new(Files {
            device,
            dir: format!("/{dir}/"),
            loader: inputs.loader.clone(),
            recovery: inputs.recovery.clone(),
            backups,
            events,
        });
        let serve_http = tokio::spawn(serve(tcp, files));
        log::info!("{device}: migration servers on TFTP {tftp} and HTTP {http}");

        let migrate = Migrate {
            installer: format!("http://{http}/{dir}/"),
            model: model.into(),
            loader_sha256: Sha256::digest(&inputs.loader).into(),
            recovery_sha256: Sha256::digest(&inputs.recovery).into(),
            force,
            after_spare,
        };
        let payload = script::payload(&Payload {
            tftp,
            dir: &dir,
            tool_sha256: Sha256::digest(&inputs.program).into(),
            migrate: &migrate,
        })?;
        Ok(Session {
            payload,
            events: received,
            after: None,
            _stop_tftp: stop_tftp,
            tasks: vec![serve_tftp, log_tftp, serve_http],
        })
    }

    /// The shell script that fetches and starts the program on the phone.
    pub fn payload(&self) -> &str {
        &self.payload
    }

    /// What the phone does once the program is over, for the visit that
    /// runs the payload: it restarts once the program armed a phase of the
    /// switch to the loader, and runs on otherwise.  [`Session::run`] answers.
    pub fn after(&mut self) -> impl Future<Output = After> + use<> {
        let (tx, rx) = oneshot::channel();
        self.after = Some(tx);
        async move { rx.await.unwrap_or(After::RunsOn) }
    }

    fn tell_after(&mut self, after: After) {
        if let Some(tx) = self.after.take() {
            let _ = tx.send(after);
        }
    }

    /// Follows the program until it has armed a phase of the phone's switch
    /// to the loader.  `visit` runs [`payload`](Session::payload) on the phone and
    /// ends once it has put the phone's settings back; the program's report
    /// that it armed the switch is answered only then, since the phone
    /// restarts on the answer.  `cancel` stops the program before its next
    /// step.
    pub async fn run(
        &mut self,
        visit: impl Future<Output = anyhow::Result<()>>,
        progress: &Progress,
        cancel: &CancellationToken,
    ) -> anyhow::Result<()> {
        let mut visit = pin!(visit);
        let mut visited: Option<anyhow::Result<()>> = None;
        let mut running = false;
        let mut stage = String::new();
        let mut stop = false;
        let mut armed: Option<oneshot::Sender<bool>> = None;
        let outcome = loop {
            let watch_silence = armed.is_none() && (running || visited.is_some());
            let event = tokio::select! {
                r = &mut visit, if visited.is_none() => {
                    let failed = r.is_err();
                    visited = Some(r);
                    if failed && !running {
                        break Ok(false);
                    }
                    if let Some(reply) = armed.take() {
                        let _ = reply.send(true);
                        break Ok(true);
                    }
                    continue;
                }
                () = cancel.cancelled(), if !stop => {
                    stop = true;
                    continue;
                }
                () = tokio::time::sleep(SILENCE), if watch_silence => {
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
                    running = true;
                    progress.report("Sending the migration program", None)
                }
                Event::Asked(name) if name == NO_TOOL => {
                    break Err(anyhow!(
                        "the phone did not receive the migration program whole"
                    ));
                }
                Event::Asked(name) => match name.strip_prefix(EXITED) {
                    Some(code) => {
                        break Err(anyhow!(
                            "the migration program exited with status {code} before it reported \
                             an outcome; its log is {}/log on the phone",
                            script::DIR
                        ));
                    }
                    None => log::debug!("the phone asked for {name}"),
                },
                // A step's first report names the step.
                Event::Status(Status::Running { text, done, .. }, reply) => {
                    running = true;
                    if done.is_none() {
                        stage = text;
                    }
                    progress.report(stage.clone(), done);
                    let _ = reply.send(!stop);
                }
                Event::Status(Status::Failed { step, why }, reply) => {
                    let _ = reply.send(true);
                    break Err(anyhow!(
                        "the migration stopped at its {} step: {why}",
                        step.name()
                    ));
                }
                Event::Status(Status::Armed(_), reply) => match &visited {
                    Some(_) => {
                        let _ = reply.send(true);
                        break Ok(true);
                    }
                    None => {
                        armed = Some(reply);
                        self.tell_after(After::Restarts);
                    }
                },
            }
        };
        // The program is over, or the installer gives up on it.
        self.tell_after(After::RunsOn);
        // The phone's settings go back before the installer gives up on it.
        let visited = match visited {
            Some(v) => v,
            None => visit.await,
        };
        match (outcome, visited) {
            (Ok(true), Ok(())) => Ok(()),
            // The phone leaves its stock firmware.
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

/// Serves the program, and tells the session every name in the visit's
/// directory the phone asks for.
struct Tftp {
    device: IpAddr,
    /// The visit's directory, ending in `/`.
    dir: String,
    program: Bytes,
    events: mpsc::UnboundedSender<Event>,
}

impl Handler for Tftp {
    type Reader = io::Cursor<Bytes>;
    type Writer = NoUpload;

    async fn read(
        &self,
        request: ReadRequest<'_>,
    ) -> Result<(Self::Reader, Option<u64>), HandlerError> {
        if request.peer.ip() != self.device {
            return Err(HandlerError::access_violation(anyhow!(
                "{} is not the phone",
                request.peer
            )));
        }
        let Some(name) = request.filename.strip_prefix(&self.dir) else {
            return Err(HandlerError::not_found(anyhow!("not offered")));
        };
        let _ = self.events.send(Event::Asked(name.into()));
        match name == TOOL {
            true => Ok((
                io::Cursor::new(self.program.clone()),
                Some(self.program.len() as u64),
            )),
            false => Err(HandlerError::not_found(anyhow!("not offered"))),
        }
    }

    async fn write(&self, _: WriteRequest<'_>) -> Result<Self::Writer, HandlerError> {
        Err(HandlerError::access_violation(anyhow!("no uploads")))
    }
}

/// The TFTP server takes no uploads.
enum NoUpload {}

impl AsyncWrite for NoUpload {
    fn poll_write(
        self: Pin<&mut Self>,
        _: &mut TaskContext<'_>,
        _: &[u8],
    ) -> Poll<io::Result<usize>> {
        match *self {}
    }
    fn poll_flush(self: Pin<&mut Self>, _: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        match *self {}
    }
    fn poll_shutdown(self: Pin<&mut Self>, _: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        match *self {}
    }
}

impl Upload for NoUpload {
    async fn commit(self) -> Result<(), HandlerError> {
        match self {}
    }
}

struct Files {
    device: IpAddr,
    /// The visit's directory, with a `/` at either end.
    dir: String,
    loader: Bytes,
    recovery: Bytes,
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

fn reply(status: StatusCode, body: impl Into<Bytes>) -> Response<Full<Bytes>> {
    let mut r = Response::new(Full::new(body.into()));
    *r.status_mut() = status;
    r
}

async fn respond(files: &Files, peer: SocketAddr, req: Request<Incoming>) -> Response<Full<Bytes>> {
    if peer.ip() != files.device {
        return reply(StatusCode::FORBIDDEN, "");
    }
    let path = req.uri().path().to_owned();
    let Some(name) = path.strip_prefix(&files.dir) else {
        return reply(StatusCode::NOT_FOUND, "");
    };
    match (req.method(), name) {
        (&Method::GET, LOADER) => reply(StatusCode::OK, files.loader.clone()),
        (&Method::GET, RECOVERY) => reply(StatusCode::OK, files.recovery.clone()),
        (&Method::POST, STATUS) => {
            let status = match req.into_body().collect().await {
                Ok(body) => String::from_utf8_lossy(&body.to_bytes()).parse::<Status>(),
                Err(e) => return reply(StatusCode::BAD_REQUEST, e.to_string()),
            };
            let status = match status {
                Ok(s) => s,
                Err(e) => return reply(StatusCode::BAD_REQUEST, e.to_string()),
            };
            log::info!("{peer}: {status}");
            let (answer, answered) = oneshot::channel();
            let _ = files.events.send(Event::Status(status, answer));
            match answered.await {
                Ok(true) => reply(StatusCode::OK, ""),
                _ => reply(StatusCode::CONFLICT, ""),
            }
        }
        (&Method::PUT, name) if name.starts_with(BACKUP) => {
            let Some(root) = &files.backups else {
                return reply(StatusCode::NOT_FOUND, "");
            };
            let name = &name[BACKUP.len()..];
            let Some(path) = backup_path(root, name) else {
                return reply(
                    StatusCode::BAD_REQUEST,
                    format!("{name:?} is no backup name"),
                );
            };
            match store(&path, req.into_body()).await {
                Ok(sha) => {
                    log::info!("{peer}: stored {}", path.display());
                    reply(StatusCode::OK, hex::encode(sha))
                }
                Err(e) => {
                    log::warn!("{peer}: storing {}: {e:#}", path.display());
                    reply(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"))
                }
            }
        }
        _ => reply(StatusCode::NOT_FOUND, ""),
    }
}

/// Where the backup `name`, a relative path, goes under `root`.
fn backup_path(root: &Path, name: &str) -> Option<PathBuf> {
    let relative = Path::new(name);
    let plain = !name.is_empty()
        && !name.contains('\\')
        && name.split('/').all(|c| !c.is_empty())
        && relative
            .components()
            .all(|c| matches!(c, Component::Normal(_)));
    plain.then(|| root.join(relative))
}

/// Writes a backup to a new file, durably, and returns its SHA-256.  A
/// backup that does not arrive whole leaves no file.
async fn store(path: &Path, mut body: Incoming) -> anyhow::Result<[u8; 32]> {
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .await?;
    let written = async {
        let mut sha = Sha256::new();
        while let Some(frame) = body.frame().await {
            if let Ok(data) = frame?.into_data() {
                sha.update(&data);
                file.write_all(&data).await?;
            }
        }
        file.sync_all().await?;
        anyhow::Ok(sha.finalize().into())
    }
    .await;
    if written.is_err() {
        let _ = tokio::fs::remove_file(path).await;
    }
    written
}

/// Where the installer keeps backups: in the user's data directory.
pub fn backups() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("opendeskphone-installer")
        .join("backups")
}

/// Where the backups of a phone go: a new directory for each migration,
/// under `root`.
pub fn backup_dir(root: &Path, device: &crate::family::Device) -> PathBuf {
    let when = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let who = device
        .mac
        .clone()
        .unwrap_or_else(|| device.address.to_string())
        .replace([':', '.'], "-");
    root.join(format!("{who}-{when}"))
}

/// The backup directories under `root`, earliest first.
pub async fn backup_dirs(root: &Path) -> Vec<PathBuf> {
    let Ok(mut entries) = tokio::fs::read_dir(root).await else {
        return Vec::new();
    };
    let mut dirs = Vec::new();
    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();
        let when = path
            .file_name()
            .and_then(|name| name.to_str()?.rsplit_once('-')?.1.parse::<u64>().ok());
        if let Some(when) = when {
            dirs.push((when, path));
        }
    }
    dirs.sort();
    dirs.into_iter().map(|(_, path)| path).collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    use odp_edge_b_migrate::protocol::Step;
    use tokio::net::UdpSocket;

    use super::*;
    use crate::fake;

    const PHONE: IpAddr = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);

    /// The phone's side: what the payload tells the program, and the
    /// program's requests.
    pub(crate) struct Phone {
        tftp: SocketAddr,
        dir: String,
        installer: String,
        http: reqwest::Client,
    }

    impl Phone {
        pub(crate) fn new(payload: &str) -> Phone {
            let word_after = |key: &str| {
                let at = payload.find(key).unwrap() + key.len();
                payload[at..].split_whitespace().next().unwrap().to_owned()
            };
            let installer = word_after("--installer ");
            let dir = installer.trim_end_matches('/').rsplit('/').next().unwrap();
            let tftp = word_after(&format!("-r {dir}/\"$2\" "));
            let port = word_after(&format!("-r {dir}/\"$2\" {tftp} "));
            Phone {
                tftp: SocketAddr::new(
                    tftp.parse().unwrap(),
                    port.trim_end_matches(';').parse().unwrap(),
                ),
                dir: dir.into(),
                installer,
                http: reqwest::Client::new(),
            }
        }

        /// What busybox's `tftp -g` gets for `name`; `None` for an error.
        pub(crate) async fn tftp(&self, name: &str) -> Option<Vec<u8>> {
            let socket = UdpSocket::bind("0.0.0.0:0").await.unwrap();
            let request = [
                &[0, 1][..],
                self.dir.as_bytes(),
                b"/",
                name.as_bytes(),
                b"\0octet\0",
            ];
            socket.send_to(&request.concat(), self.tftp).await.unwrap();
            let mut data = Vec::new();
            let mut packet = [0; 516];
            loop {
                let (n, from) = socket.recv_from(&mut packet).await.unwrap();
                if packet[..2] != [0, 3] {
                    return None;
                }
                data.extend_from_slice(&packet[4..n]);
                socket
                    .send_to(&[0, 4, packet[2], packet[3]], from)
                    .await
                    .unwrap();
                if n < packet.len() {
                    return Some(data);
                }
            }
        }

        pub(crate) async fn get(&self, name: &str) -> Bytes {
            let r = self.http.get(format!("{}{name}", self.installer));
            r.send().await.unwrap().bytes().await.unwrap()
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

    /// A session for the first run, or with `after_spare`, for the run
    /// after the flip's phase 1, which takes no backup.
    async fn bench_for(after_spare: bool) -> Bench {
        let name = Alphanumeric.sample_string(&mut rand::rng(), 12);
        let backups = std::env::temp_dir().join(format!("odp-installer-test-{name}"));
        let inputs = Inputs {
            program: vec![9; 1500].into(),
            loader: Bytes::from_static(b"loader"),
            recovery: Bytes::from_static(b"recovery"),
        };
        let kept = (!after_spare).then(|| backups.clone());
        let session = Session::start(PHONE, "B10", false, after_spare, inputs, kept)
            .await
            .unwrap();
        let phone = Phone::new(session.payload());
        Bench {
            session,
            phone,
            backups,
        }
    }

    async fn bench() -> Bench {
        bench_for(false).await
    }

    pub(crate) fn running(step: Step, text: &str) -> String {
        let status = Status::Running {
            step,
            done: None,
            text: text.into(),
        };
        status.to_string()
    }

    #[tokio::test]
    async fn follows_the_program_until_the_phone_is_armed() {
        let mut b = bench().await;
        let (progress, steps) = fake::progress();
        let cancel = CancellationToken::new();
        let (restored, restoring) = oneshot::channel::<()>();
        let after = b.session.after();
        let visit = async {
            assert!(matches!(after.await, After::Restarts));
            restoring.await.unwrap();
            Ok(())
        };
        let answered = Mutex::new(None);
        let phone = async {
            let phone = &b.phone;
            assert_eq!(phone.tftp(TOOL).await.unwrap(), vec![9; 1500]);
            assert_eq!(
                phone
                    .report(&running(Step::Check, "Checking the phone"))
                    .await,
                200
            );
            assert_eq!(&phone.get(LOADER).await[..], b"loader");
            assert_eq!(&phone.get(RECOVERY).await[..], b"recovery");
            assert_eq!(
                phone.report(&running(Step::Backup, "Backing up")).await,
                200
            );
            let sha = hex::encode(Sha256::digest(b"block 0"));
            assert_eq!(
                phone.backup("mtd0-u-boot.bin", b"block 0").await,
                (200, sha)
            );
            assert_eq!(phone.backup("firmware/css/a.bin", b"css").await.0, 200);
            assert_eq!(phone.backup("firmware//a.bin", b"x").await.0, 400);
            assert_eq!(phone.backup("mtd0-u-boot.bin", b"again").await.0, 500);
            let armed = Status::Armed(Step::Spare).to_string();
            let mut armed = pin!(phone.report(&armed));
            // The answer waits for the phone's settings.
            tokio::select! {
                _ = &mut armed => panic!("answered before the settings were back"),
                () = tokio::time::sleep(Duration::from_millis(200)) => {}
            }
            restored.send(()).unwrap();
            *answered.lock().unwrap() = Some(armed.await);
        };
        let (run, ()) = tokio::join!(b.session.run(visit, &progress, &cancel), phone);
        run.unwrap();
        assert_eq!(*answered.lock().unwrap(), Some(200));
        let stages: Vec<_> = steps
            .lock()
            .unwrap()
            .iter()
            .map(|s| s.stage.clone())
            .collect();
        assert_eq!(
            stages,
            [
                "Sending the migration program",
                "Checking the phone",
                "Backing up"
            ]
        );
        let stored = |name| std::fs::read(b.backups.join(name)).unwrap();
        assert_eq!(stored("mtd0-u-boot.bin"), b"block 0");
        assert_eq!(stored("firmware/css/a.bin"), b"css");
    }

    #[tokio::test]
    async fn stops_the_program_before_its_next_step_when_canceled() {
        let mut b = bench().await;
        let progress = fake::progress().0;
        let cancel = CancellationToken::new();
        let failing = AtomicBool::new(false);
        let after = b.session.after();
        let visit = async {
            assert!(matches!(after.await, After::RunsOn));
            assert!(
                failing.load(Ordering::SeqCst),
                "the phone runs on before the program ends"
            );
            Ok(())
        };
        let phone = async {
            let phone = &b.phone;
            assert_eq!(
                phone
                    .report(&running(Step::Check, "Checking the phone"))
                    .await,
                200
            );
            cancel.cancel();
            assert_eq!(
                phone.report(&running(Step::Backup, "Backing up")).await,
                409
            );
            let failed = Status::Failed {
                step: Step::Backup,
                why: "the installer stopped the migration; flash unchanged".into(),
            };
            failing.store(true, Ordering::SeqCst);
            assert_eq!(phone.report(&failed.to_string()).await, 200);
        };
        let (run, ()) = tokio::join!(b.session.run(visit, &progress, &cancel), phone);
        assert_eq!(
            run.unwrap_err().to_string(),
            "the migration stopped at its backup step: the installer stopped the migration; \
             flash unchanged"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn gives_up_on_a_program_that_does_not_report() {
        let mut b = bench().await;
        let progress = fake::progress().0;
        let cancel = CancellationToken::new();
        let after = b.session.after();
        let visit = async {
            assert!(matches!(after.await, After::RunsOn));
            Ok(())
        };
        let phone = async {
            b.phone.tftp(TOOL).await;
        };
        let (run, ()) = tokio::join!(b.session.run(visit, &progress, &cancel), phone);
        assert_eq!(
            run.unwrap_err().to_string(),
            "the phone has not reported for 5 minutes"
        );
    }

    #[tokio::test]
    async fn ends_with_the_visit_when_the_program_does_not_run() {
        let progress = fake::progress().0;
        let cancel = CancellationToken::new();
        let mut b = bench().await;
        let visit = async { Err(anyhow!("nobody pressed the line keys")) };
        let run = b.session.run(visit, &progress, &cancel).await;
        assert_eq!(run.unwrap_err().to_string(), "nobody pressed the line keys");

        let mut b = bench().await;
        let phone = async {
            assert!(b.phone.tftp(NO_TOOL).await.is_none());
        };
        let visit = async { Ok(()) };
        let (run, ()) = tokio::join!(b.session.run(visit, &progress, &cancel), phone);
        assert_eq!(
            run.unwrap_err().to_string(),
            "the phone did not receive the migration program whole"
        );
    }

    #[tokio::test]
    async fn takes_no_backup_after_phase_1() {
        let b = bench_for(true).await;
        assert_eq!(b.phone.backup("mtd0-u-boot.bin", b"block 0").await.0, 404);
    }

    #[test]
    fn takes_backup_names_inside_the_directory() {
        let root = Path::new("/backups");
        assert_eq!(
            backup_path(root, "firmware/a.bin"),
            Some(root.join("firmware/a.bin"))
        );
        for name in [
            "",
            "/etc/passwd",
            "../x",
            "a/../../x",
            "a//b",
            "./a",
            "a\\b",
        ] {
            assert_eq!(backup_path(root, name), None, "{name:?}");
        }
    }
}
