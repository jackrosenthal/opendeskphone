//! A user agent on an `embassy-executor` thread over host sockets, and a
//! scripted SIP peer that the test thread drives with blocking sockets.

#![allow(dead_code)]

use core::future::Future;
use core::net::{IpAddr, Ipv4Addr, SocketAddrV4};
use core::pin::Pin;
use embassy_executor::{Executor, SendSpawner, Spawner};
use embassy_time::Timer;
use opendeskphone_platform::{
    Net, NetConfig, NetError, Service, TcpStream, TlsConnector, UdpSocket,
};
use opendeskphone_sip::transport::embassy::Network;
use opendeskphone_sip::{
    AccountConfig, AccountId, CallEvent, CallId, Dial, IncomingMessage, MediaOffer, SipError, Ua,
    UaConfig, UaEvent,
};
use std::io::{ErrorKind, Read, Write};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::Duration;

pub const WAIT: Duration = Duration::from_secs(5);

// ---------------------------------------------------------------- the net

pub struct HostNet {
    configured: AtomicBool,
    dialed: Dialed,
}

/// What a harness dialed, TCP or TLS: every address, and the
/// connections made.
#[derive(Default)]
struct Dials {
    addrs: Vec<SocketAddrV4>,
    open: Vec<std::net::TcpStream>,
}

type Dialed = Arc<Mutex<Dials>>;

fn connect(dialed: &Dialed, to: SocketAddrV4) -> Result<HostTcp, NetError> {
    let mut d = dialed.lock().unwrap();
    d.addrs.push(to);
    let s = std::net::TcpStream::connect(to).map_err(|_| NetError::Refused)?;
    s.set_nonblocking(true).unwrap();
    d.open.push(s.try_clone().unwrap());
    Ok(HostTcp(s))
}

pub struct HostUdp(std::net::UdpSocket);

pub struct HostTcp(std::net::TcpStream);

impl UdpSocket for HostUdp {
    async fn send_to(&self, data: &[u8], to: SocketAddrV4) -> Result<(), NetError> {
        self.0
            .send_to(data, to)
            .map(|_| ())
            .map_err(|_| NetError::NoRoute)
    }

    async fn recv_from(&self, buf: &mut [u8]) -> Result<(usize, SocketAddrV4), NetError> {
        loop {
            match self.0.recv_from(buf) {
                Ok((n, SocketAddr::V4(from))) => return Ok((n, from)),
                Ok(_) => {}
                Err(e) if e.kind() == ErrorKind::WouldBlock => Timer::after_millis(1).await,
                Err(_) => return Err(NetError::Reset),
            }
        }
    }

    fn local_addr(&self) -> SocketAddrV4 {
        match self.0.local_addr().unwrap() {
            SocketAddr::V4(a) => a,
            _ => unreachable!(),
        }
    }
}

impl TcpStream for HostTcp {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, NetError> {
        loop {
            match self.0.read(buf) {
                Ok(n) => return Ok(n),
                Err(e) if e.kind() == ErrorKind::WouldBlock => Timer::after_millis(1).await,
                Err(_) => return Err(NetError::Reset),
            }
        }
    }

    async fn write_all(&mut self, mut data: &[u8]) -> Result<(), NetError> {
        while !data.is_empty() {
            match self.0.write(data) {
                Ok(n) => data = &data[n..],
                Err(e) if e.kind() == ErrorKind::WouldBlock => Timer::after_millis(1).await,
                Err(_) => return Err(NetError::Reset),
            }
        }
        Ok(())
    }

    async fn close(&mut self) {
        let _ = self.0.shutdown(std::net::Shutdown::Both);
    }
}

impl Net for HostNet {
    type Udp = HostUdp;
    type Tcp = HostTcp;

    async fn config(&self) -> NetConfig {
        if self.configured.swap(true, Ordering::SeqCst) {
            core::future::pending::<()>().await;
        }
        NetConfig {
            address: Ipv4Addr::LOCALHOST,
            prefix_len: 8,
            gateway: None,
            dns: heapless::Vec::new(),
            ntp: None,
            tftp_server_name: None,
        }
    }

    fn link_up(&self) -> bool {
        true
    }

    fn udp_bind(&self, port: u16) -> Result<HostUdp, NetError> {
        let s = std::net::UdpSocket::bind(("127.0.0.1", port)).map_err(|_| NetError::NoMemory)?;
        s.set_nonblocking(true).unwrap();
        Ok(HostUdp(s))
    }

    async fn tcp_connect(&self, to: SocketAddrV4) -> Result<HostTcp, NetError> {
        connect(&self.dialed, to)
    }

    async fn tcp_accept(&self, _: u16) -> Result<HostTcp, NetError> {
        Err(NetError::Refused)
    }

    async fn resolve(&self, name: &str) -> Result<Ipv4Addr, NetError> {
        match name {
            "localhost" | "pbx.test" => Ok(Ipv4Addr::LOCALHOST),
            _ => Err(NetError::NotFound),
        }
    }

    async fn browse(&self, _: &str, _: embassy_time::Duration) -> heapless::Vec<Service, 4> {
        heapless::Vec::new()
    }

    fn unix_time(&self) -> Option<u64> {
        None
    }
}

/// TLS for the harness: plain TCP, so the TLS path is tested without
/// certificates (the server name is recorded), or real TLS that trusts
/// any server.
#[derive(Clone)]
pub enum TestTls {
    Plain,
    Real(Arc<rustls::ClientConfig>),
}

impl TestTls {
    pub fn real() -> TestTls {
        let config = opendeskphone_tls::client_config(
            Arc::new(rustls_rustcrypto::provider()),
            Arc::new(rustls::time_provider::DefaultTimeProvider),
            opendeskphone_tls::Verify::Any,
        )
        .unwrap();
        TestTls::Real(Arc::new(config))
    }
}

pub static TLS_SERVER_NAME: Mutex<String> = Mutex::new(String::new());

struct HarnessTls {
    tls: TestTls,
    dialed: Dialed,
}

enum TestStream {
    Plain(HostTcp),
    Tls(Box<opendeskphone_tls::TlsStream<HostTcp>>),
}

impl TcpStream for TestStream {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, NetError> {
        match self {
            TestStream::Plain(s) => s.read(buf).await,
            TestStream::Tls(s) => s.read(buf).await,
        }
    }

    async fn write_all(&mut self, data: &[u8]) -> Result<(), NetError> {
        match self {
            TestStream::Plain(s) => s.write_all(data).await,
            TestStream::Tls(s) => s.write_all(data).await,
        }
    }

    async fn close(&mut self) {
        match self {
            TestStream::Plain(s) => s.close().await,
            TestStream::Tls(s) => s.close().await,
        }
    }
}

impl TlsConnector for HarnessTls {
    type Stream = TestStream;
    async fn connect(&self, server_name: &str, to: SocketAddrV4) -> Result<TestStream, NetError> {
        *TLS_SERVER_NAME.lock().unwrap() = server_name.to_string();
        let tcp = connect(&self.dialed, to)?;
        match &self.tls {
            TestTls::Plain => Ok(TestStream::Plain(tcp)),
            TestTls::Real(config) => opendeskphone_tls::TlsStream::connect(
                tcp,
                config.clone(),
                server_name,
                &opendeskphone_platform::Inline,
            )
            .await
            .map(|s| TestStream::Tls(Box::new(s)))
            .map_err(|_| NetError::Refused),
        }
    }
}

// ---------------------------------------------------------- the executor

pub type TestUa = Ua;
type TestNet = Network<HostNet, HarnessTls>;
type Cmd = Box<dyn FnOnce(&'static TestUa) -> Pin<Box<dyn Future<Output = ()>>> + Send>;

static SPAWNER: OnceLock<SendSpawner> = OnceLock::new();

#[embassy_executor::task(pool_size = 256)]
async fn boxed(f: Pin<Box<dyn Future<Output = ()> + Send>>) {
    f.await
}

fn spawn_boxed(f: Box<dyn Future<Output = ()> + Send>) {
    SPAWNER
        .get()
        .unwrap()
        .spawn(boxed(Box::into_pin(f)).expect("the task pool is big enough"));
}

fn fill_random(buf: &mut [u8]) {
    static STATE: AtomicU64 = AtomicU64::new(0x9e37_79b9_7f4a_7c15);
    for b in buf {
        let mut x = STATE.load(Ordering::Relaxed);
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        STATE.store(x, Ordering::Relaxed);
        *b = x as u8;
    }
}

#[embassy_executor::task]
async fn run_ua(net: &'static TestNet, ua: &'static TestUa) {
    net.run(ua).await
}

#[embassy_executor::task]
async fn forward_events(ua: &'static TestUa, tx: mpsc::Sender<UaEvent>) {
    loop {
        let _ = tx.send(ua.next_event().await);
    }
}

#[embassy_executor::task]
async fn forward_messages(ua: &'static TestUa, tx: mpsc::Sender<IncomingMessage>) {
    loop {
        let _ = tx.send(ua.next_message().await);
    }
}

#[embassy_executor::task]
async fn driver(ua: &'static TestUa, rx: mpsc::Receiver<Cmd>) {
    // Polled with the task's waker (see `jobs.rs` in the crate).
    let mut jobs: Vec<Pin<Box<dyn Future<Output = ()>>>> = Vec::new();
    loop {
        while let Ok(c) = rx.try_recv() {
            jobs.push(c(ua));
        }
        core::future::poll_fn(|cx| {
            jobs.retain_mut(|j| j.as_mut().poll(cx).is_pending());
            core::task::Poll::Ready(())
        })
        .await;
        Timer::after_millis(1).await;
    }
}

pub struct Harness {
    cmds: mpsc::Sender<Cmd>,
    events: mpsc::Receiver<UaEvent>,
    pub messages: mpsc::Receiver<IncomingMessage>,
    /// The user agent's SIP port.
    pub port: u16,
    dialed: Dialed,
}

pub fn free_port() -> u16 {
    std::net::UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

impl Harness {
    pub fn start() -> Harness {
        Harness::start_with(TestTls::Plain)
    }

    pub fn start_with(tls: TestTls) -> Harness {
        init_log();
        let dialed = Dialed::default();
        let dialed2 = dialed.clone();
        let port = free_port();
        let (cmd_tx, cmd_rx) = mpsc::channel::<Cmd>();
        let (ev_tx, ev_rx) = mpsc::channel();
        let (msg_tx, msg_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let executor = Box::leak(Box::new(Executor::new()));
            executor.run(move |spawner: Spawner| {
                let _ = SPAWNER.set(spawner.make_send());
                let host = HostNet {
                    configured: AtomicBool::new(false),
                    dialed: dialed2.clone(),
                };
                let net: &'static TestNet = Box::leak(Box::new(Network::new(
                    host,
                    HarnessTls {
                        tls,
                        dialed: dialed2,
                    },
                    port,
                    spawn_boxed,
                    fill_random,
                )));
                let mut cfg =
                    UaConfig::new("opendeskphone-sip-test", IpAddr::V4(Ipv4Addr::UNSPECIFIED));
                // The peer reads every datagram as a message.
                cfg.udp_keepalive_secs = 0;
                let ua: &'static TestUa = Box::leak(Box::new(Ua::new(
                    cfg,
                    port,
                    net.transports(),
                    net.resolver(),
                )));
                spawner.spawn(run_ua(net, ua).unwrap());
                spawner.spawn(forward_events(ua, ev_tx).unwrap());
                spawner.spawn(forward_messages(ua, msg_tx).unwrap());
                spawner.spawn(driver(ua, cmd_rx).unwrap());
            })
        });
        Harness {
            cmds: cmd_tx,
            events: ev_rx,
            messages: msg_rx,
            port,
            dialed,
        }
    }

    /// The addresses dialed so far.
    pub fn dialed(&self) -> Vec<SocketAddrV4> {
        self.dialed.lock().unwrap().addrs.clone()
    }

    /// Breaks every connection dialed so far, as a network that drops
    /// them would.
    pub fn cut(&self) {
        for s in self.dialed.lock().unwrap().open.drain(..) {
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
    }

    /// Runs `f` on the executor thread and returns its result.
    pub fn with<R: Send + 'static>(
        &self,
        f: impl FnOnce(&'static TestUa) -> R + Send + 'static,
    ) -> R {
        let (tx, rx) = mpsc::channel();
        self.cmds
            .send(Box::new(move |ua| {
                let _ = tx.send(f(ua));
                Box::pin(async {})
            }))
            .unwrap();
        rx.recv_timeout(WAIT).expect("the executor answers")
    }

    /// Starts `f` on the executor thread; its result arrives on the
    /// receiver.
    pub fn spawn<R, F>(
        &self,
        f: impl FnOnce(&'static TestUa) -> F + Send + 'static,
    ) -> mpsc::Receiver<R>
    where
        R: Send + 'static,
        F: Future<Output = R> + 'static,
    {
        let (tx, rx) = mpsc::channel();
        self.cmds
            .send(Box::new(move |ua| {
                Box::pin(async move {
                    let _ = tx.send(f(ua).await);
                })
            }))
            .unwrap();
        rx
    }

    /// The next event, past 100 Trying and subscriptions, which the tests
    /// do not follow.
    #[track_caller]
    pub fn event(&self) -> UaEvent {
        loop {
            let e = self.events.recv_timeout(WAIT).expect("an event");
            if followed(&e) {
                return e;
            }
        }
    }

    /// Adds or replaces an account.
    pub fn set_account(&self, cfg: AccountConfig) {
        let done = self.spawn(move |ua| async move {
            let mut c = ua.config();
            c.accounts.retain(|a| a.id != cfg.id);
            c.accounts.push(cfg);
            c.accounts.sort_by_key(|a| a.id);
            ua.reconfigure(c).await
        });
        done.recv_timeout(WAIT).expect("reconfigured");
    }

    pub fn dial(&self, dial: Dial) -> Result<CallId, SipError> {
        self.with(move |ua| {
            let id = ua.next_call_id();
            ua.call(id, dial).map(|_| id)
        })
    }

    pub fn call(
        &self,
        account: AccountId,
        target: &str,
        media: MediaOffer,
    ) -> Result<CallId, SipError> {
        self.dial(Dial::new(account, target, media))
    }

    pub fn no_event(&self) {
        while let Ok(e) = self.events.recv_timeout(Duration::from_millis(300)) {
            assert!(!followed(&e), "unexpected event {e:?}");
        }
    }
}

fn followed(e: &UaEvent) -> bool {
    !matches!(
        e,
        UaEvent::Call(_, CallEvent::Proceeding)
            | UaEvent::WatchesDropped { .. }
            | UaEvent::Watching { .. }
    )
}

// ------------------------------------------------------------- messages

#[derive(Clone, Debug)]
pub struct Msg {
    pub start: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

fn full_name(name: &str) -> &str {
    match name {
        "v" => "Via",
        "f" => "From",
        "t" => "To",
        "i" => "Call-ID",
        "m" => "Contact",
        "l" => "Content-Length",
        "c" => "Content-Type",
        "k" => "Supported",
        "r" => "Refer-To",
        "b" => "Referred-By",
        "o" => "Event",
        n => n,
    }
}

impl Msg {
    pub fn parse(text: &str) -> Msg {
        let (head, body) = text.split_once("\r\n\r\n").unwrap_or((text, ""));
        let mut lines = head.split("\r\n");
        let start = lines.next().unwrap().to_string();
        let headers = lines
            .filter_map(|l| l.split_once(':'))
            .map(|(k, v)| (full_name(k.trim()).to_string(), v.trim().to_string()))
            .collect();
        Msg {
            start,
            headers,
            body: body.to_string(),
        }
    }

    pub fn method(&self) -> &str {
        if self.start.starts_with("SIP/") {
            ""
        } else {
            self.start.split(' ').next().unwrap()
        }
    }

    pub fn status(&self) -> Option<u16> {
        let rest = self.start.strip_prefix("SIP/2.0 ")?;
        rest.split(' ').next()?.parse().ok()
    }

    pub fn uri(&self) -> &str {
        self.start.split(' ').nth(1).unwrap()
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn all(&self, name: &str) -> Vec<&str> {
        self.headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
            .collect()
    }

    pub fn cseq(&self) -> (u32, String) {
        let c = self.header("CSeq").unwrap();
        let (n, m) = c.split_once(' ').unwrap();
        (n.parse().unwrap(), m.trim().to_string())
    }

    /// A tag parameter of a From or To value.
    pub fn tag(value: &str) -> Option<&str> {
        value
            .split(';')
            .skip(1)
            .find_map(|p| p.trim().strip_prefix("tag="))
    }

    /// The URI inside `<>` of a header value.
    pub fn uri_of(value: &str) -> &str {
        match (value.find('<'), value.find('>')) {
            (Some(a), Some(b)) => &value[a + 1..b],
            _ => value.split(';').next().unwrap(),
        }
    }

    /// A response to this request, with our tag on To.
    pub fn reply(&self, code: u16, reason: &str, extra: &[(&str, &str)], body: &str) -> String {
        let mut s = format!("SIP/2.0 {code} {reason}\r\n");
        for v in self.all("Via") {
            s += &format!("Via: {v}\r\n");
        }
        s += &format!("From: {}\r\n", self.header("From").unwrap());
        let to = self.header("To").unwrap();
        if Msg::tag(to).is_some() || code == 100 {
            s += &format!("To: {to}\r\n");
        } else {
            s += &format!(
                "To: {to};tag=peer{}\r\n",
                self.header("Call-ID").unwrap().len()
            );
        }
        s += &format!("Call-ID: {}\r\n", self.header("Call-ID").unwrap());
        s += &format!("CSeq: {}\r\n", self.header("CSeq").unwrap());
        for (k, v) in extra {
            s += &format!("{k}: {v}\r\n");
        }
        s += &format!("Content-Length: {}\r\n\r\n{body}", body.len());
        s
    }
}

// ---------------------------------------------------------------- the peer

pub struct Peer {
    pub sock: std::net::UdpSocket,
    pub ua: SocketAddr,
    next: std::cell::Cell<u32>,
}

impl Peer {
    pub fn new(ua_port: u16) -> Peer {
        let sock = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        sock.set_read_timeout(Some(WAIT)).unwrap();
        Peer {
            sock,
            ua: SocketAddr::from(([127, 0, 0, 1], ua_port)),
            next: std::cell::Cell::new(1),
        }
    }

    pub fn port(&self) -> u16 {
        self.sock.local_addr().unwrap().port()
    }

    pub fn recv(&self) -> Msg {
        let mut buf = [0u8; 8192];
        let (n, _) = self
            .sock
            .recv_from(&mut buf)
            .expect("a message from the UA");
        Msg::parse(std::str::from_utf8(&buf[..n]).unwrap())
    }

    /// The next request, skipping responses and retransmissions of other
    /// methods.
    pub fn recv_req(&self, method: &str) -> Msg {
        loop {
            let m = self.recv();
            if m.method() == method {
                return m;
            }
            eprintln!("peer: skipping {}", m.start);
        }
    }

    /// The next response to a `method` request.
    pub fn recv_resp(&self, method: &str) -> Msg {
        loop {
            let m = self.recv();
            if m.status().is_some() && m.cseq().1 == method {
                return m;
            }
            eprintln!("peer: skipping {}", m.start);
        }
    }

    pub fn send(&self, text: &str) {
        self.sock.send_to(text.as_bytes(), self.ua).unwrap();
    }

    pub fn branch(&self) -> String {
        let n = self.next.get();
        self.next.set(n + 1);
        format!("z9hG4bKpeer{n}")
    }

    pub fn via(&self) -> String {
        format!(
            "SIP/2.0/UDP 127.0.0.1:{};branch={}",
            self.port(),
            self.branch()
        )
    }

    pub fn contact(&self, user: &str) -> String {
        format!("<sip:{user}@127.0.0.1:{}>", self.port())
    }
}

/// A dialog from the peer's side.
pub struct PeerDialog {
    pub call_id: String,
    /// Our From header value (with tag) in requests we send.
    pub local: String,
    /// Our To header value (with the UA's tag).
    pub remote: String,
    pub target: String,
    pub cseq: u32,
}

impl PeerDialog {
    /// From an INVITE we received and the 200 we sent for it.
    pub fn from_uas(invite: &Msg, ok: &Msg) -> PeerDialog {
        PeerDialog {
            call_id: invite.header("Call-ID").unwrap().into(),
            local: ok.header("To").unwrap().into(),
            remote: invite.header("From").unwrap().into(),
            target: Msg::uri_of(invite.header("Contact").unwrap()).into(),
            cseq: 100,
        }
    }

    /// From an INVITE we sent and the 200 the UA sent.
    pub fn from_uac(ok: &Msg) -> PeerDialog {
        PeerDialog {
            call_id: ok.header("Call-ID").unwrap().into(),
            local: ok.header("From").unwrap().into(),
            remote: ok.header("To").unwrap().into(),
            target: Msg::uri_of(ok.header("Contact").unwrap()).into(),
            cseq: ok.cseq().0,
        }
    }

    pub fn request(
        &mut self,
        peer: &Peer,
        method: &str,
        extra: &[(&str, &str)],
        body: &str,
    ) -> String {
        if method != "ACK" {
            self.cseq += 1;
        }
        let mut s = format!(
            "{method} {} SIP/2.0\r\nVia: {}\r\nMax-Forwards: 70\r\nFrom: {}\r\nTo: {}\r\nCall-ID: {}\r\nCSeq: {} {method}\r\nContact: {}\r\n",
            self.target,
            peer.via(),
            self.local,
            self.remote,
            self.call_id,
            self.cseq,
            peer.contact("peer"),
        );
        for (k, v) in extra {
            s += &format!("{k}: {v}\r\n");
        }
        s += &format!("Content-Length: {}\r\n\r\n{body}", body.len());
        s
    }
}

/// The digest response of RFC 2617 without qop.
pub fn digest(
    user: &str,
    realm: &str,
    password: &str,
    method: &str,
    uri: &str,
    nonce: &str,
) -> String {
    use md5::{Digest, Md5};
    let h = |s: String| hex::encode(Md5::digest(s.as_bytes()));
    let ha1 = h(format!("{user}:{realm}:{password}"));
    let ha2 = h(format!("{method}:{uri}"));
    h(format!("{ha1}:{nonce}:{ha2}"))
}

/// The value of `name="..."` (or unquoted) in a digest header.
pub fn digest_param<'a>(value: &'a str, name: &str) -> Option<&'a str> {
    value
        .trim_start_matches("Digest")
        .split(',')
        .filter_map(|p| p.trim().split_once('='))
        .find(|(k, _)| k.trim().eq_ignore_ascii_case(name))
        .map(|(_, v)| v.trim().trim_matches('"'))
}

pub fn sdp(port: u16, codecs: &str, extra: &str) -> String {
    let pts: Vec<&str> = codecs
        .split(' ')
        .map(|c| match c {
            "PCMU" => "0",
            "PCMA" => "8",
            _ => "101",
        })
        .collect();
    let mut s = format!(
        "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=peer\r\nc=IN IP4 127.0.0.1\r\nt=0 0\r\nm=audio {port} RTP/AVP {}\r\n",
        pts.join(" ")
    );
    for (c, pt) in codecs.split(' ').zip(&pts) {
        if *pt == "101" {
            s += "a=rtpmap:101 telephone-event/8000\r\na=fmtp:101 0-16\r\n";
        } else {
            s += &format!("a=rtpmap:{pt} {c}/8000\r\n");
        }
    }
    s + extra
}

struct StderrLog;

impl log::Log for StderrLog {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }
    fn log(&self, r: &log::Record) {
        eprintln!("{} {}: {}", r.level(), r.target(), r.args());
    }
    fn flush(&self) {}
}

/// Prints the user agent's log, with `RUST_LOG` set.
pub fn init_log() {
    if std::env::var_os("RUST_LOG").is_some() {
        let _ = log::set_logger(&StderrLog);
        log::set_max_level(log::LevelFilter::Debug);
    }
}
