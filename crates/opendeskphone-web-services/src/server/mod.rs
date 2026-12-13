//! The web UI's server for platforms without an OS: the frontend and its
//! Connect RPC services over HTTPS (port 443), with port 80 redirecting
//! there, and the Prometheus endpoint `GET /metrics` on both ports.  The
//! server owns the sessions and refuses what a session must allow, and
//! answers the RPCs with the shared handlers over the [`App`].

mod assets;
mod connect;
mod http;
mod rpc;

use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use core::net::Ipv4Addr;

use buffa::Message;
use embassy_futures::join::{join, join_array};
use embassy_time::{Duration, Instant, Timer, with_timeout};
use opendeskphone_config::nvstore::ConfigStore;
use opendeskphone_logs::LogRing;
use opendeskphone_platform::{Net, TcpStream};
use opendeskphone_state::{self as st, Command, Reply, Store};
use opendeskphone_web_auth::{self as web_auth, Sessions};

use crate::services::auth::is_public;
use crate::services::status::snapshot;
use crate::{Code, Error, json_string, metrics, pb};
use http::{Conn, Method, Request, Response};
pub use rpc::{Application, Recovery, Services};
use rpc::{Rpc, update_received, update_started};

/// HTTPS connections served at once: as many as a browser opens to one
/// host.
const HTTPS_WORKERS: usize = 6;
const SESSION_IDLE_MS: u64 = 60 * 60 * 1000;
const RPC_LIMIT: usize = 64 * 1024;
const RPC_PREFIX: &str = "/opendeskphone.v1.";
/// How often a status stream checks for changes.
const WATCH_TICK: Duration = Duration::from_secs(1);
/// A status stream resends an unchanged status this often, for the uptime.
const WATCH_REFRESH: Duration = Duration::from_secs(10);
/// The reboot reasons of the web UI.
const REQUESTED: &str = "web interface";
const INSTALLED: &str = "firmware installed from the web interface";
const CSP: &str = "default-src 'self'; img-src 'self' data: blob:; style-src 'self' 'unsafe-inline'; \
                   connect-src 'self'; frame-ancestors 'none'; base-uri 'self'; form-action 'self'";

/// What the server asks of the firmware: the parts of a [`Host`](crate::Host)
/// that do not depend on the request.  Methods take `&self`; the server
/// calls them from several connections at once.
pub trait App {
    type Tls<T: TcpStream>: TcpStream;
    /// The services beyond those every image serves.
    type Services: Services;

    /// Accepts TLS on `tcp`; `None` drops the connection.
    async fn tls<T: TcpStream>(&self, tcp: T) -> Option<Self::Tls<T>>;
    /// The state the handlers read; its `Update` topic follows the web
    /// UI's firmware installs.
    fn store(&self) -> &Store;
    fn fill_random(&self, buf: &mut [u8]);
    /// As [`Host::command`](crate::Host::command), but for `Reboot` and
    /// `FactoryReset`, which the server runs through [`App::reboot`] and
    /// [`App::factory_reset`] once the response is sent.
    async fn command(&self, command: Command) -> Result<Reply, Error>;
    /// As [`Host::read_settings`](crate::Host::read_settings).
    fn read_settings<R>(&self, f: impl FnOnce(&ConfigStore, u64) -> R) -> R;
    /// As [`Host::change`](crate::Host::change).
    async fn change<R>(
        &self,
        apply: bool,
        f: impl FnOnce(&mut ConfigStore) -> Result<R, Error>,
    ) -> Result<(R, u64), Error>;
    /// Receives an uploaded firmware image as it arrives, checks it, and
    /// keeps it for [`App::install_upload`]; returns its version and
    /// whether it is stock firmware.  With `allow_other_model`, an image
    /// for another model passes the model check
    /// ([`crate::ALLOW_OTHER_MODEL`]).
    async fn receive_firmware<R: embedded_io_async::Read>(
        &self,
        image: &mut R,
        allow_other_model: bool,
    ) -> Result<(String, bool), Error>;
    /// Installs the image [`App::receive_firmware`] kept; a reboot follows.
    async fn install_upload(&self) -> Result<(), Error>;
    /// Drops the image [`App::receive_firmware`] kept.
    async fn discard_upload(&self);
    /// As [`Host::setting_choices`](crate::Host::setting_choices).
    fn setting_choices(&self, _id: &str) -> Vec<pb::SettingChoice> {
        Vec::new()
    }
    /// The log the Logs page shows.
    fn logs(&self) -> &LogRing {
        self.store().log()
    }
    /// As [`Host::fxs_lines`](crate::Host::fxs_lines).
    fn fxs_lines(&self) -> Vec<pb::FxsLineStatus> {
        Vec::new()
    }
    /// As [`Host::memory_kib`](crate::Host::memory_kib).
    fn memory_kib(&self) -> Option<(u32, u32)> {
        None
    }
    /// As [`Host::user_agent`](crate::Host::user_agent).
    fn user_agent(&self) -> Option<String> {
        None
    }
    /// As [`Host::subsystems`](crate::Host::subsystems).
    fn subsystems(&self) -> &'static [st::Subsystem] {
        &st::Subsystem::ALL
    }
    /// As [`Host::health`](crate::Host::health).
    fn health(&self) -> Option<Vec<st::SubsystemHealth>> {
        None
    }
    /// What `/metrics` reports beyond the state's and the server's
    /// figures.
    async fn scrape(&self) -> metrics::Scrape;
    /// Called after the response is sent, with why; need not return.
    async fn reboot(&self, reason: &'static str);
    /// Called after the response is sent; need not return.
    async fn factory_reset(&self);
}

/// The sessions, and the clock they run on.
pub struct Auth {
    epoch: Instant,
    sessions: RefCell<Sessions<Ipv4Addr>>,
}

impl Auth {
    /// Milliseconds since the server started.
    pub fn now(&self) -> u64 {
        self.epoch.elapsed().as_millis()
    }

    /// Runs `f` on the sessions and the time.
    pub fn sessions<R>(&self, f: impl FnOnce(&mut Sessions<Ipv4Addr>, u64) -> R) -> R {
        f(&mut self.sessions.borrow_mut(), self.now())
    }
}

/// What to do once the response is sent.
#[derive(Clone, Copy)]
enum After {
    Nothing,
    /// With the reason.
    Reboot(&'static str),
    FactoryReset,
}

/// Serves the web UI over HTTPS on port 443 and redirects port 80 there,
/// except for `/metrics`, which both ports serve; never returns.
pub async fn serve<N: Net, A: App>(net: &N, app: &A) {
    let server = Server {
        app,
        auth: Auth {
            epoch: Instant::now(),
            sessions: RefCell::new(Sessions::new(SESSION_IDLE_MS)),
        },
        metrics_cache: RefCell::default(),
        upload: RefCell::new(None),
    };
    let https: [_; HTTPS_WORKERS] = core::array::from_fn(|_| server.https(net));
    join(join_array(https), server.redirect(net)).await;
}

struct Server<'a, A> {
    app: &'a A,
    auth: Auth,
    /// The last `/metrics` body.
    metrics_cache: RefCell<metrics::Cache<Rc<[u8]>>>,
    /// The firmware upload that waits for its install.
    upload: RefCell<Option<pb::UploadedFirmware>>,
}

impl<A: App> Server<'_, A> {
    async fn https<N: Net>(&self, net: &N) {
        loop {
            let tcp = match net.tcp_accept(443).await {
                Ok(tcp) => tcp,
                Err(_) => {
                    Timer::after_millis(200).await;
                    continue;
                }
            };
            let peer = tcp.remote_addr().map(|a| *a.ip());
            let Some(mut stream) = self.app.tls(tcp).await else {
                continue;
            };
            let after = self.connection(&mut stream, peer).await;
            stream.close().await;
            match after {
                After::Nothing => {}
                After::Reboot(reason) => self.app.reboot(reason).await,
                After::FactoryReset => self.app.factory_reset().await,
            }
        }
    }

    /// Port 80: `/metrics`, and otherwise a permanent redirect to the same
    /// path over HTTPS.
    async fn redirect<N: Net>(&self, net: &N) {
        loop {
            let Ok(mut tcp) = net.tcp_accept(80).await else {
                Timer::after_millis(200).await;
                continue;
            };
            let mut conn = Conn::new(&mut tcp);
            if let Ok(req) = conn.request().await {
                if req.path == "/metrics" && matches!(req.method, Method::Get | Method::Head) {
                    let _ = self.serve_metrics(&mut conn, &req).await;
                    tcp.close().await;
                    continue;
                }
                let host = match req.headers.host.rsplit_once(':') {
                    Some((h, port)) if port.bytes().all(|b| b.is_ascii_digit()) => h,
                    _ => req.headers.host.as_str(),
                };
                let host = if host.is_empty() {
                    match with_timeout(Duration::from_secs(1), net.config()).await {
                        Ok(c) => c.address.to_string(),
                        Err(_) => String::new(),
                    }
                } else {
                    host.to_string()
                };
                let query = req
                    .query
                    .as_deref()
                    .map_or(String::new(), |q| format!("?{q}"));
                let resp = Response::new(301, "text/plain", b"")
                    .header("Location", format!("https://{host}{}{query}", req.path))
                    .header("Connection", "close");
                let _ = conn.respond(&resp, false).await;
            }
            tcp.close().await;
        }
    }

    async fn connection<S: TcpStream>(&self, stream: &mut S, peer: Option<Ipv4Addr>) -> After {
        let mut conn = Conn::new(stream);
        loop {
            let mut req = match conn.request().await {
                Ok(r) => r,
                Err(e) => {
                    if let Some(status) = error_status(&e) {
                        let _ = conn.respond(&closing(status), false).await;
                    }
                    return After::Nothing;
                }
            };
            let mut ctx = Rpc {
                app: self.app,
                auth: &self.auth,
                peer: peer.unwrap_or(Ipv4Addr::UNSPECIFIED),
                session: None,
                set_cookie: RefCell::new(None),
                after: Cell::new(After::Nothing),
                upload: &self.upload,
            };
            let keep = match self.route(&mut conn, &mut req, &mut ctx).await {
                Ok(keep) => keep,
                Err(e) => {
                    if let Some(status) = error_status(&e) {
                        let _ = conn.respond(&closing(status), false).await;
                    }
                    false
                }
            };
            if !matches!(ctx.after.get(), After::Nothing) {
                return ctx.after.get();
            }
            if !keep || req.close || !conn.finish_body(&mut req).await {
                return After::Nothing;
            }
        }
    }

    /// Answers one request; false when the connection must close after.
    async fn route<S: TcpStream>(
        &self,
        conn: &mut Conn<'_, S>,
        req: &mut Request,
        ctx: &mut Rpc<'_, A>,
    ) -> Result<bool, http::Error> {
        if let Some(method) = req.path.strip_prefix(RPC_PREFIX) {
            let method = method.to_string();
            return self.rpc(conn, req, ctx, &method).await;
        }
        if req.path == "/upload/firmware" {
            return self.upload(conn, req, ctx).await;
        }
        let head_only = req.method == Method::Head;
        if !matches!(req.method, Method::Get | Method::Head) {
            conn.respond(&plain(405, "Method not allowed."), false)
                .await?;
            return Ok(true);
        }
        if req.path == "/metrics" {
            self.serve_metrics(conn, req).await?;
            return Ok(true);
        }
        conn.respond(&static_file(req), head_only).await?;
        Ok(true)
    }

    /// Finds the request's session and checks its CSRF token; `Err` is the
    /// reason to refuse the request.
    fn authorize(&self, req: &Request, ctx: &mut Rpc<'_, A>) -> Result<(), Error> {
        let token = req
            .headers
            .cookie
            .as_deref()
            .and_then(web_auth::cookie_token);
        ctx.session = token.and_then(|t| self.auth.sessions(|s, now| s.touch(t, now)));
        let Some(session) = &ctx.session else {
            return Err(Error::new(Code::Unauthenticated, "Log in first."));
        };
        if !req
            .headers
            .csrf
            .as_deref()
            .is_some_and(|h| session.csrf_ok(h))
        {
            return Err(Error::new(
                Code::PermissionDenied,
                "The request lacks the session's CSRF token.",
            ));
        }
        Ok(())
    }

    async fn rpc<S: TcpStream>(
        &self,
        conn: &mut Conn<'_, S>,
        req: &mut Request,
        ctx: &mut Rpc<'_, A>,
        method: &str,
    ) -> Result<bool, http::Error> {
        if req.method != Method::Post {
            conn.respond(&plain(405, "Use POST."), false).await?;
            return Ok(true);
        }
        let content_type = req
            .headers
            .content_type
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let streaming = content_type.eq_ignore_ascii_case(connect::STREAM);
        if !streaming && !content_type.eq_ignore_ascii_case(connect::UNARY) {
            conn.respond(&plain(415, "Send application/proto."), false)
                .await?;
            return Ok(true);
        }
        let body = conn.body(req, RPC_LIMIT).await?;
        let mut gate = if req.same_origin() {
            Ok(())
        } else {
            Err(Error::new(Code::PermissionDenied, "Cross-origin request."))
        };
        if gate.is_ok() {
            let authorized = self.authorize(req, ctx);
            if !is_public(method) {
                gate = authorized;
            }
        }
        if streaming {
            let message = gate.and_then(|()| connect::unenvelope(&body));
            self.stream(conn, ctx, method, message).await?;
            return Ok(false);
        }
        let result = match gate {
            Ok(()) => rpc::unary(ctx, method, &body).await,
            Err(e) => Err(e),
        };
        let mut headers = alloc::vec![("Cache-Control", String::from("no-store"))];
        if let Some(cookie) = ctx.set_cookie.take() {
            headers.push(("Set-Cookie", cookie));
        }
        let (status, content_type, body) = match &result {
            Ok(reply) => (200, connect::UNARY, reply.clone()),
            Err(e) => (
                e.code.http_status(),
                "application/json",
                e.json().into_bytes(),
            ),
        };
        conn.respond(
            &Response {
                status,
                content_type: Some(content_type),
                headers,
                body: &body,
            },
            false,
        )
        .await?;
        Ok(true)
    }

    /// A server-streaming call: `WatchStatus` or `TailLogs`, given the
    /// request's message.
    async fn stream<S: TcpStream>(
        &self,
        conn: &mut Conn<'_, S>,
        ctx: &Rpc<'_, A>,
        method: &str,
        message: Result<&[u8], Error>,
    ) -> Result<(), http::Error> {
        let headers = [
            ("Cache-Control", String::from("no-store")),
            ("Connection", String::from("close")),
        ];
        conn.start_chunked(200, connect::STREAM, &headers).await?;
        let ended = || Some(Error::new(Code::Unauthenticated, "The session ended."));
        let error = match message {
            Err(e) => Some(e),
            Ok(_) if method == "StatusService/WatchStatus" => {
                self.watch_status(conn, ctx).await?;
                ended()
            }
            Ok(m) if method == "LogsService/TailLogs" => {
                match pb::TailLogsRequest::decode_from_slice(m) {
                    Ok(req) => {
                        self.tail_logs(conn, ctx, &req).await?;
                        ended()
                    }
                    Err(e) => Some(e.into()),
                }
            }
            Ok(_) => Some(Error::unimplemented()),
        };
        conn.chunk(&connect::end_stream(error.as_ref())).await?;
        conn.end_chunks().await
    }

    /// Keeps the stream's session alive; false once the session has
    /// ended.
    fn touch(&self, ctx: &Rpc<'_, A>) -> bool {
        let token = ctx.session.as_ref().map_or("", |s| s.token.as_str());
        self.auth.sessions(|s, now| s.touch(token, now).is_some())
    }

    /// Sends the status whenever it changes until the client goes away
    /// (`Err`) or the session ends (`Ok`).
    async fn watch_status<S: TcpStream>(
        &self,
        conn: &mut Conn<'_, S>,
        ctx: &Rpc<'_, A>,
    ) -> Result<(), http::Error> {
        let mut last: Option<(Vec<u8>, Instant)> = None;
        loop {
            if !self.touch(ctx) {
                return Ok(());
            }
            let mut snapshot = snapshot(ctx);
            // The clock fields and the free memory change every second;
            // they alone do not make a new status worth sending.
            let clock = snapshot.system.as_option_mut().map(|s| {
                (
                    core::mem::take(&mut s.uptime_secs),
                    core::mem::take(&mut s.unix_time),
                    core::mem::take(&mut s.mem_available_kib),
                )
            });
            let key = snapshot.encode_to_vec();
            if let (Some(s), Some((uptime, unix, available))) =
                (snapshot.system.as_option_mut(), clock)
            {
                s.uptime_secs = uptime;
                s.unix_time = unix;
                s.mem_available_kib = available;
            }
            let fresh = last
                .as_ref()
                .is_none_or(|(k, at)| *k != key || at.elapsed() >= WATCH_REFRESH);
            if fresh {
                let reply = pb::WatchStatusResponse {
                    status: Some(core::mem::take(&mut snapshot)).into(),
                    ..Default::default()
                };
                conn.chunk(&connect::envelope(0, &reply.encode_to_vec()))
                    .await?;
                last = Some((key, Instant::now()));
            }
            if conn.closed_within(WATCH_TICK).await {
                return Err(http::Error::Net);
            }
        }
    }

    /// Sends the log as it grows until the client goes away (`Err`) or
    /// the session ends (`Ok`).
    async fn tail_logs<S: TcpStream>(
        &self,
        conn: &mut Conn<'_, S>,
        ctx: &Rpc<'_, A>,
        req: &pb::TailLogsRequest,
    ) -> Result<(), http::Error> {
        let mut tail = opendeskphone_logs::Tail::new(req);
        loop {
            if !self.touch(ctx) {
                return Ok(());
            }
            for msg in tail.messages(self.app.logs()) {
                conn.chunk(&connect::envelope(0, &msg.encode_to_vec()))
                    .await?;
            }
            if conn.closed_within(WATCH_TICK).await {
                return Err(http::Error::Net);
            }
        }
    }

    /// `POST /upload/firmware`: the image as the body, received as it
    /// arrives.  The reply is an `UploadedFirmware` in JSON.
    async fn upload<S: TcpStream>(
        &self,
        conn: &mut Conn<'_, S>,
        req: &mut Request,
        ctx: &mut Rpc<'_, A>,
    ) -> Result<bool, http::Error> {
        let gate = if req.method != Method::Post {
            Err(Error::new(Code::InvalidArgument, "Use POST."))
        } else if !req.same_origin() {
            Err(Error::new(Code::PermissionDenied, "Cross-origin request."))
        } else {
            self.authorize(req, ctx)
        };
        let result = match gate {
            Ok(()) => self.receive_firmware(conn, req).await,
            Err(e) => Err(e),
        };
        let (status, json) = match result {
            Ok(up) => (
                200,
                format!(
                    "{{\"uploadId\":\"{}\",\"size\":\"{}\",\"version\":{},\"model\":\"{}\",\
                     \"isStock\":{}}}",
                    up.upload_id,
                    up.size,
                    json_string(&up.version),
                    buffa::Enumeration::proto_name(&crate::convert::model(
                        self.app.store().model()
                    )),
                    up.is_stock,
                ),
            ),
            Err(e) => (e.code.http_status(), e.json()),
        };
        let resp = Response::new(status, "application/json", json.as_bytes())
            .header("Cache-Control", "no-store")
            // A refused upload leaves its body unread.
            .header("Connection", "close");
        conn.respond(&resp, false).await?;
        Ok(false)
    }

    async fn receive_firmware<S: TcpStream>(
        &self,
        conn: &mut Conn<'_, S>,
        req: &mut Request,
    ) -> Result<pb::UploadedFirmware, Error> {
        let allow_other_model = req.query.as_deref().is_some_and(crate::allows_other_model);
        let mut body = Body {
            conn,
            req,
            size: 0,
            broke: false,
        };
        self.upload.take();
        update_started(self.app.store());
        let result = self
            .app
            .receive_firmware(&mut body, allow_other_model)
            .await;
        let result = match result {
            Err(_) if body.broke => Err(Error::new(Code::Canceled, "The upload stopped.")),
            other => other,
        };
        update_received(self.app.store(), &result);
        let (version, is_stock) = result?;
        let mut id = [0; 8];
        self.app.fill_random(&mut id);
        let up = pb::UploadedFirmware {
            upload_id: format!("{:016x}", u64::from_le_bytes(id)),
            size: body.size as u64,
            version,
            model: crate::convert::model(self.app.store().model()).into(),
            is_stock,
            ..Default::default()
        };
        *self.upload.borrow_mut() = Some(up.clone());
        Ok(up)
    }
}

/// A request body as a reader.
struct Body<'c, 'b, S: TcpStream> {
    conn: &'c mut Conn<'b, S>,
    req: &'c mut Request,
    size: usize,
    broke: bool,
}

impl<S: TcpStream> embedded_io_async::ErrorType for Body<'_, '_, S> {
    type Error = embedded_io_async::ErrorKind;
}

impl<S: TcpStream> embedded_io_async::Read for Body<'_, '_, S> {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, Self::Error> {
        match self.conn.read_body(self.req, buf).await {
            Ok(n) => {
                self.size += n;
                Ok(n)
            }
            Err(_) => {
                self.broke = true;
                Err(embedded_io_async::ErrorKind::ConnectionAborted)
            }
        }
    }
}

fn error_status(e: &http::Error) -> Option<u16> {
    match e {
        http::Error::Bad => Some(400),
        http::Error::TooLarge => Some(413),
        http::Error::Net | http::Error::Timeout => None,
    }
}

fn plain(status: u16, text: &'static str) -> Response<'static> {
    Response::new(status, "text/plain; charset=utf-8", text.as_bytes())
}

/// An error status, before the connection closes.
fn closing(status: u16) -> Response<'static> {
    plain(status, http::reason(status)).header("Connection", "close")
}

fn static_file(req: &Request) -> Response<'static> {
    let Some(asset) = assets::find(&req.path) else {
        return plain(404, "Not found.");
    };
    let html = asset.mime.starts_with("text/html");
    if !req.accepts("zstd") {
        let resp = if html {
            Response::new(200, "text/html; charset=utf-8", assets::NO_ZSTD)
        } else {
            plain(406, "This file is served zstd-compressed only.")
        };
        return resp
            .header("Cache-Control", "no-store")
            .header("Vary", "Accept-Encoding");
    }
    let cache = if asset.immutable {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    let matches = req
        .headers
        .if_none_match
        .as_deref()
        .is_some_and(|tags| tags.split(',').any(|t| t.trim() == asset.etag));
    let mut resp = if matches {
        Response {
            status: 304,
            content_type: None,
            headers: Vec::new(),
            body: &[],
        }
    } else {
        Response::new(200, asset.mime, asset.zstd).header("Content-Encoding", "zstd")
    };
    resp = resp
        .header("ETag", asset.etag)
        .header("Cache-Control", cache)
        .header("Vary", "Accept-Encoding");
    if html {
        resp = resp.header("Content-Security-Policy", CSP);
    }
    resp
}

impl<A: App> Server<'_, A> {
    /// The response to `GET /metrics`, or `None` while the setting is off;
    /// the body is the second value.
    async fn metrics(&self, req: &Request) -> Option<(&'static str, Rc<[u8]>)> {
        let enabled = self.app.read_settings(|s, _| {
            s.config()
                .config
                .access
                .metrics_enabled
                .unwrap_or(metrics::ENABLED_BY_DEFAULT)
        });
        if !enabled {
            return None;
        }
        let content_type = metrics::content_type(req.headers.accept.as_deref());
        let now = self.auth.now();
        if let Some(body) = self.metrics_cache.borrow().fresh(now) {
            return Some((content_type, body));
        }
        let mut scrape = self.app.scrape().await;
        self.fill_scrape(&mut scrape);
        scrape.web_sessions = Some(self.auth.sessions(|s, now| s.count(now)) as u64);
        let body: Rc<[u8]> = metrics::render(&scrape).into_bytes().into();
        self.metrics_cache.borrow_mut().store(now, body.clone());
        Some((content_type, body))
    }

    /// Adds the state's figures to a scrape.
    fn fill_scrape(&self, s: &mut metrics::Scrape) {
        let state = self.app.store().snapshot();
        s.version = state.system.version.dotted();
        s.model = state.system.model.name().into();
        s.uptime_ms = Some(Instant::now().as_millis());
        s.phase = Some(metrics::system_phase(state.system.phase));
        s.time_synced = Some(state.system.time_synced);
        s.ipv4_address = Some(state.network.ipv4.address.is_some());
        s.firmware = Some(metrics::firmware(&state.update));
        if A::Services::RECOVERY {
            return;
        }
        s.accounts = Some(metrics::accounts(&state.accounts, st::clock::mono_ms()));
        s.provisioning_phase = Some(metrics::provision_phase(&state.provisioning.phase));
        s.provisioning_attached = Some(state.provisioning.attached);
        s.provisioning_last_success = state.provisioning.last_success_unix;
    }

    /// Answers `GET` or `HEAD /metrics`; 404 while the setting is off.
    async fn serve_metrics<S: TcpStream>(
        &self,
        conn: &mut Conn<'_, S>,
        req: &Request,
    ) -> Result<(), http::Error> {
        let head_only = req.method == Method::Head;
        match self.metrics(req).await {
            Some((content_type, body)) => {
                let resp =
                    Response::new(200, content_type, &body).header("Cache-Control", "no-store");
                conn.respond(&resp, head_only).await
            }
            None => conn.respond(&plain(404, "Not found."), head_only).await,
        }
    }
}
