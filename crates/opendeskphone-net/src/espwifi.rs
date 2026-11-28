//! The Wi-Fi station of an ESP32 adapter on a serial port
//! (`opendeskphone-espwifi`).  The adapter's station associates; this side
//! chooses the network, as [`crate::wifi`] does, and carries Ethernet
//! frames between the adapter and a TAP interface with the adapter's MAC
//! address.

use std::collections::VecDeque;
use std::future::pending;
use std::io;
use std::path::PathBuf;
use std::time::Duration;

use opendeskphone_espwifi::{
    self as proto, AdapterHello, Channel, Credits, Decoder, Frame, INITIAL_BAUD, Join, MAX_ENCODED, MAX_ETHERNET,
    Message, Reason, Security, State, Status, ToAdapter, ToHost, capability, channel,
};
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, sleep, sleep_until};

use crate::config::{EspAdapter, WifiNetwork, WifiSecurity};
use crate::netlink::Netlink;
use crate::state::{NetState, ScanEntry, ScanSecurity, WifiFailure, WifiState, WifiStatus};
use crate::sys::{self, Fd, MacAddr};
use crate::wifi::{Command, Event, ssid_text, update};

/// The adapter's frames of each channel this side takes before it must
/// hear that they were handled.  Each is handled as it arrives, so this is
/// only a burst.
const RX_SLOTS: u16 = 16;
/// Ethernet frames from the TAP interface waiting for the adapter's
/// credit.  Beyond this, frames wait in the interface's queue.
const QUEUE: usize = 32;
/// Bytes waiting for the port beyond which no Ethernet frame is encoded, so
/// that a frame of another channel waits behind little.
const ETHERNET_HIGH: usize = 2048;
/// The same for every channel.
const OUT_HIGH: usize = 8192;
/// What this side uses of what an adapter offers.
const CAPABILITIES: u32 = capability::WIFI;
const SCAN_TIMEOUT: Duration = Duration::from_secs(15);
/// Longer than the adapter's own wait for an access point.
const JOIN_TIMEOUT: Duration = Duration::from_secs(30);
/// A command the adapter's status does not show yet is sent again.
const RESEND: Duration = Duration::from_millis(1500);
/// A scan longer than this is asked for again.
const SCAN_RESEND: Duration = Duration::from_secs(5);
const REOPEN: Duration = Duration::from_secs(2);
const BAUD_RETRY: Duration = Duration::from_secs(1);
const BACKOFF_MIN: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(60);
/// Rates tried below the configured highest, fastest first.
const BAUDS: [u32; 8] = [4_000_000, 3_000_000, 2_000_000, 1_500_000, 1_000_000, 921_600, 460_800, 230_400];

/// A command to the adapter's station.
#[derive(Clone)]
enum Out {
    Scan { id: u8 },
    Join { id: u8, net: WifiNetwork, bssid: Option<MacAddr>, freq_mhz: u16 },
    Leave { id: u8 },
}

impl Out {
    fn id(&self) -> u8 {
        match self {
            Out::Scan { id } | Out::Join { id, .. } | Out::Leave { id } => *id,
        }
    }
}

/// One access point a scan found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Ap {
    pub ssid: Vec<u8>,
    pub bssid: MacAddr,
    pub rssi: i16,
    pub freq_mhz: u16,
    pub security: ScanSecurity,
}

enum LinkEvent {
    Scan(u8, Ap),
    Status(Status),
}

struct Session {
    hello: AdapterHello,
    /// The Wi-Fi and Ethernet channels.
    channels: [Channel; 2],
    last_rx: Instant,
    last_tx: Instant,
    /// After a rate change: the rate to return to, and when.
    probation: Option<(u32, Instant)>,
    /// A rate asked for: the rate, when to ask again, and how many times
    /// more.
    asking: Option<(u32, Instant, u8)>,
    /// The adapter agreed to this rate; the port changes once its output
    /// is sent.
    switch: Option<u32>,
}

/// The serial port and the session on it.
struct Link {
    path: PathBuf,
    max_baud: u32,
    port: Option<Fd>,
    baud: u32,
    reopen_at: Instant,
    warned: bool,
    decoder: Box<Decoder>,
    session: Option<Session>,
    /// Counts sessions, so that a restart is told from a continuing session.
    generation: u64,
    /// Rates that failed, and the adapter boot they failed with.
    failed: (u32, Vec<u32>),
    out: Vec<u8>,
    /// Commands, sent ahead of Ethernet frames.
    queue: VecDeque<Out>,
    ethernet: VecDeque<Vec<u8>>,
    events: VecDeque<LinkEvent>,
    /// Frames of a channel or kind this side does not know.
    ignored: u64,
}

impl Link {
    fn new(adapter: &EspAdapter) -> Self {
        Self {
            path: adapter.tty.clone(),
            max_baud: adapter.max_baud,
            port: None,
            baud: INITIAL_BAUD,
            reopen_at: Instant::now(),
            warned: false,
            decoder: Box::new(Decoder::new()),
            session: None,
            generation: 0,
            failed: (0, Vec::new()),
            out: Vec::new(),
            queue: VecDeque::new(),
            ethernet: VecDeque::new(),
            events: VecDeque::new(),
            ignored: 0,
        }
    }

    fn name(&self) -> std::path::Display<'_> {
        self.path.display()
    }

    fn open(&mut self) {
        let opened = sys::open_tty(&self.path).and_then(|fd| {
            sys::set_tty_raw(std::os::fd::AsRawFd::as_raw_fd(&fd), INITIAL_BAUD)?;
            sys::tty_flush_input(std::os::fd::AsRawFd::as_raw_fd(&fd));
            Fd::new(fd)
        });
        match opened {
            Ok(fd) => {
                log::info!("net: Wi-Fi adapter: listening on {}", self.name());
                self.port = Some(fd);
                self.baud = INITIAL_BAUD;
                self.warned = false;
                self.decoder.reset();
            }
            Err(e) => {
                if !self.warned {
                    log::info!("net: Wi-Fi adapter: opening {}: {e}", self.name());
                    self.warned = true;
                }
                self.reopen_at = Instant::now() + REOPEN;
            }
        }
    }

    fn close(&mut self, why: &io::Error) {
        log::warn!("net: Wi-Fi adapter on {}: {why}", self.name());
        self.port = None;
        self.reopen_at = Instant::now() + REOPEN;
        self.end();
    }

    fn set_baud(&mut self, baud: u32) {
        let Some(fd) = &self.port else {
            return;
        };
        if let Err(e) = sys::set_tty_raw(fd.raw(), baud) {
            log::warn!("net: Wi-Fi adapter: {baud} baud: {e}");
            return;
        }
        self.baud = baud;
        self.decoder.reset();
    }

    fn end(&mut self) {
        if self.session.take().is_some() {
            log::info!("net: Wi-Fi adapter on {}: session ended", self.name());
        }
        self.out.clear();
        self.queue.clear();
        self.ethernet.clear();
        self.events.clear();
        if self.baud != INITIAL_BAUD {
            self.set_baud(INITIAL_BAUD);
        }
    }

    fn hello(&self) -> Option<AdapterHello> {
        self.session.as_ref().map(|s| s.hello)
    }

    fn start(&mut self, hello: AdapterHello) {
        self.end();
        let now = Instant::now();
        if self.failed.0 != hello.boot_id {
            self.failed = (hello.boot_id, Vec::new());
        }
        log::info!(
            "net: Wi-Fi adapter {} on {}: session started{}",
            MacAddr(hello.mac),
            self.name(),
            if hello.max_baud == 0 { ", no rate to set".to_string() } else { format!(", up to {} baud", hello.max_baud) }
        );
        let mut s = Session {
            hello,
            channels: [Channel::new(channel::WIFI, RX_SLOTS), Channel::new(channel::ETHERNET, RX_SLOTS)],
            last_rx: now,
            last_tx: now,
            probation: None,
            asking: None,
            switch: None,
        };
        s.asking = self.next_baud(hello).map(|b| (b, now, 3));
        self.session = Some(s);
        self.generation += 1;
        self.encode(&ToAdapter::Hello { capabilities: CAPABILITIES });
        self.send_credits();
    }

    /// The fastest rate both sides take that has not failed.
    fn next_baud(&self, hello: AdapterHello) -> Option<u32> {
        let top = self.max_baud.min(hello.max_baud);
        if hello.max_baud == 0 || top <= INITIAL_BAUD {
            return None;
        }
        std::iter::once(top)
            .chain(BAUDS.into_iter().filter(|&b| b < top))
            .find(|b| *b > INITIAL_BAUD && !self.failed.1.contains(b))
    }

    fn encode(&mut self, msg: &impl Message) {
        let Some(s) = &mut self.session else {
            return;
        };
        s.last_tx = Instant::now();
        let (seq, limit) = match s.channels.iter_mut().find(|c| c.id == msg.channel()) {
            Some(c) => {
                c.advertised = c.rx.limit();
                (c.tx.take(), c.advertised)
            }
            None => (0, 0),
        };
        let mut buf = [0u8; MAX_ENCODED];
        let n = proto::encode(msg, seq, limit, &mut buf);
        self.out.extend_from_slice(&buf[..n]);
    }

    fn send_credits(&mut self) {
        let Some(s) = &mut self.session else {
            return;
        };
        let credits = Credits::new(&s.channels.map(|c| c.credit()));
        for c in &mut s.channels {
            c.advertised = c.rx.limit();
        }
        self.encode(&ToAdapter::Credit(credits));
    }

    fn can_send(&self, ch: u8) -> bool {
        self.session.as_ref().is_some_and(|s| s.switch.is_none() && s.channels.iter().any(|c| c.id == ch && c.tx.can_send()))
    }

    fn ignore(&mut self, f: &Frame<'_>, e: proto::Error) {
        self.ignored += 1;
        if self.ignored.is_power_of_two() {
            log::info!(
                "net: Wi-Fi adapter: {} frames ignored, the last on channel {} of kind {:#04x}: {e:?}",
                self.ignored,
                f.channel,
                f.kind
            );
        }
    }

    fn encode_out(&mut self, m: &Out) {
        match m {
            Out::Scan { id } => self.encode(&ToAdapter::Scan { id: *id, ssid: &[] }),
            Out::Leave { id } => self.encode(&ToAdapter::Leave { id: *id }),
            Out::Join { id, net, bssid, freq_mhz } => {
                let (security, passphrase) = match &net.security {
                    WifiSecurity::Open => (Security::Open, &[][..]),
                    WifiSecurity::Wpa2Psk { passphrase } => (Security::Wpa2Psk, passphrase.as_bytes()),
                };
                self.encode(&ToAdapter::Join(Join {
                    id: *id,
                    ssid: &net.ssid,
                    security,
                    passphrase,
                    hidden: net.hidden,
                    bssid: bssid.map(|b| b.0),
                    freq_mhz: *freq_mhz,
                }));
            }
        }
    }

    fn on_bytes(&mut self, bytes: &[u8], tap: Option<&Tap>) {
        for &b in bytes {
            let frame = match self.decoder.feed(b) {
                Some(Ok(f)) => f,
                Some(Err(e)) => {
                    log::debug!("net: Wi-Fi adapter: frame dropped: {e:?}");
                    continue;
                }
                None => continue,
            };
            // A copy: the decoder holds the frame's bytes.
            let payload = frame.payload.to_vec();
            let frame = Frame { payload: &payload, ..frame };
            self.on_frame(&frame, tap);
        }
    }

    fn on_frame(&mut self, f: &Frame<'_>, tap: Option<&Tap>) {
        let msg = match f.to_host() {
            Ok(m) => m,
            Err(e) => {
                if let Some(s) = &mut self.session {
                    s.last_rx = Instant::now();
                    // A known channel's frame of an unknown kind still had
                    // a number.
                    if let Some(c) = s.channels.iter_mut().find(|c| c.id == f.channel) {
                        c.rx.on_next(f.seq.wrapping_add(1));
                    }
                }
                self.ignore(f, e);
                return;
            }
        };
        if let ToHost::Hello(h) = msg {
            if h.version != proto::VERSION || h.capabilities & CAPABILITIES == 0 {
                if !self.warned {
                    log::warn!(
                        "net: Wi-Fi adapter on {}: protocol version {}, offering {:#x}; this side takes version {} and uses {:#x}",
                        self.name(),
                        h.version,
                        h.capabilities,
                        proto::VERSION,
                        CAPABILITIES
                    );
                    self.warned = true;
                }
                return;
            }
            // A hello in a session: the adapter started over.
            self.start(h);
            return;
        }
        let Some(s) = &mut self.session else {
            return;
        };
        s.last_rx = Instant::now();
        s.probation = None;
        match msg {
            ToHost::Credit(credits) => {
                for e in credits.iter() {
                    if let Some(c) = s.channels.iter_mut().find(|c| c.id == e.channel) {
                        c.on_credit(e);
                    }
                }
                return;
            }
            ToHost::BaudAck(b) => {
                if let Some((want, ..)) = s.asking {
                    if b == want {
                        s.switch = Some(b);
                    } else if b == 0 {
                        log::info!("net: Wi-Fi adapter: keeps {} baud", self.baud);
                    }
                    s.asking = None;
                }
                return;
            }
            _ => {}
        }
        let Some(c) = s.channels.iter_mut().find(|c| c.id == f.channel) else {
            return;
        };
        c.tx.on_limit(f.limit);
        if !c.rx.on_frame(f.seq) {
            log::debug!("net: Wi-Fi adapter: frame {} of channel {} beyond the credits", f.seq, f.channel);
            return;
        }
        c.rx.release();
        match msg {
            ToHost::Ethernet(e) => {
                if let Some(t) = tap {
                    let _ = t.fd.try_write(e);
                }
            }
            ToHost::Status(st) => self.events.push_back(LinkEvent::Status(st)),
            ToHost::ScanResult(r) => self.events.push_back(LinkEvent::Scan(
                r.id,
                Ap {
                    ssid: r.ssid.to_vec(),
                    bssid: MacAddr(r.bssid),
                    rssi: r.rssi.into(),
                    freq_mhz: r.freq_mhz,
                    security: match r.security {
                        Security::Open => ScanSecurity::Open,
                        Security::Wpa2Psk => ScanSecurity::Wpa2Psk,
                        Security::Unsupported => ScanSecurity::Unsupported,
                    },
                },
            )),
            _ => {}
        }
    }

    /// Timers, the rate, and what to send next.
    fn pump(&mut self) {
        let now = Instant::now();
        if self.port.is_none() {
            if now >= self.reopen_at {
                self.open();
            }
            return;
        }
        let Some(s) = &mut self.session else {
            return;
        };
        if now >= s.last_rx + proto::SESSION_TIMEOUT {
            log::info!("net: Wi-Fi adapter on {}: no answer", self.name());
            self.end();
            return;
        }
        if let Some(b) = s.switch {
            if !self.out.is_empty() {
                return;
            }
            s.switch = None;
            let old = self.baud;
            if let Some(fd) = &self.port {
                let _ = sys::tty_drain(fd.raw());
            }
            self.set_baud(b);
            let s = self.session.as_mut().unwrap();
            s.probation = Some((old, now + proto::BAUD_TIMEOUT));
            log::info!("net: Wi-Fi adapter: {b} baud");
            self.send_credits();
            return;
        }
        if let Some((old, at)) = s.probation
            && now >= at
        {
            let failed = self.baud;
            log::warn!("net: Wi-Fi adapter: nothing heard at {failed} baud");
            s.probation = None;
            s.last_rx = now;
            let hello = s.hello;
            self.set_baud(old);
            self.failed.1.push(failed);
            let next = self.next_baud(hello);
            let s = self.session.as_mut().unwrap();
            s.asking = next.map(|b| (b, now + BAUD_RETRY, 3));
            return;
        }
        if let Some((b, at, left)) = s.asking
            && now >= at
        {
            s.asking = (left > 0).then(|| (b, now + BAUD_RETRY, left - 1));
            if left > 0 {
                self.encode(&ToAdapter::SetBaud(b));
            }
        }
        // Commands first; an Ethernet frame only while little waits.
        while self.out.len() < OUT_HIGH && self.can_send(channel::WIFI) {
            let Some(m) = self.queue.pop_front() else {
                break;
            };
            self.encode_out(&m);
        }
        while self.out.len() < ETHERNET_HIGH && self.can_send(channel::ETHERNET) {
            let Some(f) = self.ethernet.pop_front() else {
                break;
            };
            self.encode(&ToAdapter::Ethernet(&f));
        }
        let Some(s) = &self.session else {
            return;
        };
        if s.channels.iter().any(|c| c.credit_due()) || now >= s.last_tx + proto::HEARTBEAT_INTERVAL {
            self.send_credits();
        }
    }

    /// When [`Link::pump`] has more to do.
    fn deadline(&self) -> Instant {
        let Some(s) = &self.session else {
            return if self.port.is_none() { self.reopen_at } else { Instant::now() + Duration::from_secs(3600) };
        };
        let mut t = (s.last_tx + proto::HEARTBEAT_INTERVAL).min(s.last_rx + proto::SESSION_TIMEOUT);
        if let Some((_, at)) = s.probation {
            t = t.min(at);
        }
        if let Some((_, at, _)) = s.asking {
            t = t.min(at);
        }
        t
    }

    fn flush(&mut self) {
        let Some(fd) = &self.port else {
            return;
        };
        match fd.try_write(&self.out) {
            Ok(n) => {
                self.out.drain(..n);
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(e) => self.close(&e),
        }
    }

    async fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        match &self.port {
            Some(fd) => fd.read(buf).await,
            None => pending().await,
        }
    }

    async fn writable(&self) -> io::Result<()> {
        match &self.port {
            Some(fd) if !self.out.is_empty() => fd.writable().await,
            _ => pending().await,
        }
    }
}

struct Tap {
    fd: Fd,
    index: u32,
    mac: MacAddr,
}

impl Tap {
    async fn read(tap: Option<&Tap>, buf: &mut [u8]) -> io::Result<usize> {
        match tap {
            Some(t) => t.fd.read(buf).await,
            None => pending().await,
        }
    }

    fn carrier(&self, on: bool) {
        if let Err(e) = sys::set_tap_carrier(self.fd.raw(), on) {
            log::debug!("net: Wi-Fi adapter: TAP carrier: {e}");
        }
    }
}

/// Why the join loop stopped what it was doing.
enum Abort {
    Leave,
    Reselect,
    NoAddress,
    /// The session ended or started over.
    Lost,
    Closed,
}

enum Stop {
    Abort(Abort),
    Fail(WifiFailure),
}

impl From<Abort> for Stop {
    fn from(a: Abort) -> Self {
        Stop::Abort(a)
    }
}

enum Wake {
    Status(Status),
    /// A session started; only while not serving one.
    Session,
    ScanDone,
    Timeout,
}

struct Sta {
    iface: String,
    link: Link,
    tap: Option<Tap>,
    state: watch::Sender<NetState>,
    cmd: mpsc::Receiver<Command>,
    ev: mpsc::Sender<Event>,
    networks: Vec<WifiNetwork>,
    joining: bool,
    prefer: Option<Vec<u8>>,
    last_failed: Option<Vec<u8>>,
    current: Option<WifiNetwork>,
    up: bool,
    /// The session being served, by [`Link::generation`].
    serving: Option<u64>,
    next_id: u8,
    /// The last join or leave, until the adapter's status shows it, and
    /// when it was sent.
    unacked: Option<(Out, Instant)>,
    /// The scan running: its id, and when it was started and last asked
    /// for.
    scan: Option<(u8, Instant, Instant)>,
    found: Vec<Ap>,
    aps: Vec<Ap>,
    scan_generation: u64,
}

/// One entry per SSID, its strongest access point, strongest first.
/// Hidden networks are left out.
pub(crate) fn scan_entries(aps: &[Ap]) -> Vec<ScanEntry> {
    let mut best: Vec<ScanEntry> = Vec::new();
    for a in aps.iter().filter(|a| !a.ssid.is_empty() && a.ssid.iter().any(|&c| c != 0)) {
        let e = ScanEntry { ssid: a.ssid.clone(), bssid: a.bssid, signal_dbm: a.rssi, freq_mhz: a.freq_mhz, security: a.security };
        match best.iter_mut().find(|x| x.ssid == e.ssid) {
            Some(x) if x.signal_dbm < e.signal_dbm => *x = e,
            Some(_) => {}
            None => best.push(e),
        }
    }
    best.sort_by_key(|e| std::cmp::Reverse(e.signal_dbm));
    best
}

/// The saved networks to try, in order: each in range with its strongest
/// compatible access point, and each hidden one not seen, to probe for by
/// name.
pub(crate) fn candidates(
    networks: &[WifiNetwork],
    aps: &[Ap],
    prefer: Option<&[u8]>,
    last_failed: Option<&[u8]>,
) -> Vec<(WifiNetwork, Option<Ap>)> {
    let mut order: Vec<&WifiNetwork> = networks.iter().collect();
    if let Some(p) = last_failed {
        order.sort_by_key(|n| n.ssid == p);
    }
    if let Some(p) = prefer {
        order.sort_by_key(|n| n.ssid != p);
    }
    order
        .into_iter()
        .filter_map(|n| {
            let want = match n.security {
                WifiSecurity::Open => ScanSecurity::Open,
                WifiSecurity::Wpa2Psk { .. } => ScanSecurity::Wpa2Psk,
            };
            let ap = aps.iter().filter(|a| a.ssid == n.ssid && a.security == want).max_by_key(|a| a.rssi);
            match ap {
                Some(a) => Some((n.clone(), Some(a.clone()))),
                None if n.hidden => Some((n.clone(), None)),
                None => None,
            }
        })
        .collect()
}

fn failure(s: &Status) -> WifiFailure {
    match s.reason {
        Reason::WrongPassphrase => WifiFailure::WrongPassphrase,
        Reason::NotFound => WifiFailure::NotFound,
        Reason::Rejected => WifiFailure::Rejected(format!("reason code {}", s.code)),
        Reason::None | Reason::Left | Reason::Lost => WifiFailure::Other(format!("adapter reason {:?}", s.reason)),
    }
}

pub(crate) async fn run(
    iface: String,
    adapter: EspAdapter,
    networks: Vec<WifiNetwork>,
    state: watch::Sender<NetState>,
    cmd: mpsc::Receiver<Command>,
    ev: mpsc::Sender<Event>,
) {
    let mut sta = Sta {
        iface,
        link: Link::new(&adapter),
        tap: None,
        state,
        cmd,
        ev,
        networks,
        joining: false,
        prefer: None,
        last_failed: None,
        current: None,
        up: false,
        serving: None,
        next_id: 0,
        unacked: None,
        scan: None,
        found: Vec::new(),
        aps: Vec::new(),
        scan_generation: 0,
    };
    update(&sta.state, |w| *w = WifiState::default());
    loop {
        // Until an adapter announces itself.
        loop {
            match sta.next(None).await {
                Ok(Wake::Session) => break,
                Err(Abort::Closed) => return,
                _ => {}
            }
        }
        let Some(hello) = sta.link.hello() else {
            continue;
        };
        sta.serving = Some(sta.link.generation);
        if let Err(e) = sta.tap_for(MacAddr(hello.mac)).await {
            log::warn!("net: Wi-Fi adapter: the interface {}: {e}", sta.iface);
            sta.link.end();
            sta.serving = None;
            sleep(REOPEN).await;
            continue;
        }
        update(&sta.state, |w| {
            *w = WifiState::default();
            w.present = true;
        });
        if sta.serve().await {
            return;
        }
        sta.serving = None;
        sta.unacked = None;
        sta.scan = None;
        sta.current = None;
        if sta.up {
            sta.up = false;
            let _ = sta.ev.send(Event::Down).await;
        }
        if let Some(t) = &sta.tap {
            t.carrier(false);
        }
        update(&sta.state, |w| *w = WifiState::default());
    }
}

impl Sta {
    fn status(&self, s: WifiStatus) {
        update(&self.state, |w| w.status = s);
    }

    fn new_id(&mut self) -> u8 {
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.next_id
    }

    /// Create the TAP interface, or give it the adapter's address.
    async fn tap_for(&mut self, mac: MacAddr) -> io::Result<()> {
        let mut nl = Netlink::new()?;
        if self.tap.is_none() {
            let fd = Fd::new(sys::open_tap(&self.iface)?)?;
            let index = sys::if_index(&self.iface).ok_or_else(|| io::Error::from_raw_os_error(libc::ENODEV))?;
            self.tap = Some(Tap { fd, index, mac: MacAddr::default() });
        }
        let tap = self.tap.as_mut().unwrap();
        tap.carrier(false);
        if tap.mac != mac {
            nl.set_mac(tap.index, mac).await?;
            tap.mac = mac;
        }
        nl.set_up(tap.index, true).await
    }

    /// Send a join, leave, or scan, and send it again until the adapter's
    /// status shows it.
    fn command(&mut self, m: Out) {
        self.link.queue.push_back(m.clone());
        if !matches!(m, Out::Scan { .. }) {
            self.unacked = Some((m, Instant::now()));
        }
    }

    fn on_status(&mut self, s: &Status) {
        if self.unacked.as_ref().is_some_and(|(m, _)| m.id() == s.command) {
            self.unacked = None;
        }
        if let Some((id, ..)) = self.scan
            && s.scan == id
        {
            self.scan_done();
        }
        if s.state == State::Connected {
            update(&self.state, |w| {
                if let WifiStatus::Connected { signal_dbm, .. } = &mut w.status {
                    *signal_dbm = s.rssi.into();
                }
            });
        }
    }

    fn scan_done(&mut self) {
        self.scan = None;
        self.aps = std::mem::take(&mut self.found);
        self.scan_generation += 1;
        let entries = scan_entries(&self.aps);
        update(&self.state, |w| {
            w.scanning = false;
            w.scan = entries;
        });
    }

    fn start_scan(&mut self) {
        if self.scan.is_some() {
            return;
        }
        let id = self.new_id();
        let now = Instant::now();
        self.scan = Some((id, now, now));
        self.found.clear();
        self.command(Out::Scan { id });
        update(&self.state, |w| w.scanning = true);
    }

    /// Resend what the adapter has not shown it acted on.  Returns true
    /// when the scan running timed out.
    fn resend(&mut self) -> bool {
        let now = Instant::now();
        if let Some((m, at)) = &mut self.unacked
            && now >= *at + RESEND
        {
            *at = now;
            self.link.queue.push_back(m.clone());
        }
        if let Some((id, started, asked)) = &mut self.scan {
            if now >= *started + SCAN_TIMEOUT {
                log::info!("net: Wi-Fi adapter: scan timed out");
                self.found.clear();
                self.scan_done();
                return true;
            } else if now >= *asked + SCAN_RESEND {
                *asked = now;
                let id = *id;
                self.link.queue.push_back(Out::Scan { id });
            }
        }
        false
    }

    fn resend_at(&self) -> Option<Instant> {
        let a = self.unacked.as_ref().map(|(_, at)| *at + RESEND);
        let b = self.scan.map(|(_, started, asked)| (asked + SCAN_RESEND).min(started + SCAN_TIMEOUT));
        a.into_iter().chain(b).min()
    }

    async fn on_command(&mut self, c: Command) -> Option<Abort> {
        match c {
            Command::Scan => {
                if self.serving.is_some() {
                    self.start_scan();
                }
                None
            }
            Command::Join if !self.joining => {
                self.joining = true;
                Some(Abort::Reselect)
            }
            Command::Join => None,
            Command::Leave if self.joining => {
                self.joining = false;
                Some(Abort::Leave)
            }
            Command::Leave => None,
            Command::Networks(n) if n != self.networks => {
                self.networks = n;
                match &self.current {
                    Some(c) if !self.networks.contains(c) => {
                        log::info!("net: Wi-Fi: the network in use was removed or changed");
                        Some(Abort::Reselect)
                    }
                    Some(_) => None,
                    None => self.joining.then_some(Abort::Reselect),
                }
            }
            Command::Networks(_) => None,
            Command::Prefer(ssid) if self.joining => {
                if self.current.as_ref().is_some_and(|c| c.ssid == ssid) {
                    return None;
                }
                if !self.networks.iter().any(|n| n.ssid == ssid) {
                    log::info!("net: Wi-Fi: {} is not a saved network", ssid_text(&ssid));
                    return None;
                }
                self.prefer = Some(ssid);
                Some(Abort::Reselect)
            }
            Command::Prefer(_) => None,
            Command::NoAddress => {
                let c = self.current.as_ref()?;
                log::info!("net: Wi-Fi: no address on {}", ssid_text(&c.ssid));
                self.status(WifiStatus::Failed { ssid: c.ssid.clone(), failure: WifiFailure::NoAddress });
                self.last_failed = Some(c.ssid.clone());
                Some(Abort::NoAddress)
            }
        }
    }

    /// Run the link until the adapter's next status, a command that ends
    /// what the caller does, the end of the session, or `deadline`.
    async fn next(&mut self, deadline: Option<Instant>) -> Result<Wake, Abort> {
        let mut rbuf = vec![0u8; 4096];
        let mut tbuf = vec![0u8; MAX_ETHERNET + 64];
        loop {
            if self.resend() {
                return Ok(Wake::ScanDone);
            }
            self.link.pump();
            match self.serving {
                Some(g) if g != self.link.generation || self.link.session.is_none() => return Err(Abort::Lost),
                None if self.link.session.is_some() => return Ok(Wake::Session),
                _ => {}
            }
            if let Some(e) = self.link.events.pop_front() {
                match e {
                    LinkEvent::Scan(id, ap) => {
                        if self.scan.is_some_and(|(s, ..)| s == id) {
                            self.found.push(ap);
                        }
                    }
                    LinkEvent::Status(s) => {
                        self.on_status(&s);
                        return Ok(Wake::Status(s));
                    }
                }
                continue;
            }
            let now = Instant::now();
            if deadline.is_some_and(|d| now >= d) {
                return Ok(Wake::Timeout);
            }
            let mut wake = self.link.deadline();
            for t in [deadline, self.resend_at()].into_iter().flatten() {
                wake = wake.min(t);
            }
            let forward = self.up && self.link.ethernet.len() < QUEUE;
            let tap = if forward { self.tap.as_ref() } else { None };
            tokio::select! {
                c = self.cmd.recv() => {
                    let Some(c) = c else {
                        return Err(Abort::Closed);
                    };
                    if let Some(a) = self.on_command(c).await
                        && self.serving.is_some()
                    {
                        return Err(a);
                    }
                }
                r = self.link.read(&mut rbuf) => match r {
                    Ok(0) => self.link.close(&io::Error::from(io::ErrorKind::UnexpectedEof)),
                    Ok(n) => self.link.on_bytes(&rbuf[..n], self.tap.as_ref()),
                    Err(e) => self.link.close(&e),
                },
                r = self.link.writable() => match r {
                    Ok(()) => self.link.flush(),
                    Err(e) => self.link.close(&e),
                },
                r = Tap::read(tap, &mut tbuf) => match r {
                    Ok(n) if n <= MAX_ETHERNET => self.link.ethernet.push_back(tbuf[..n].to_vec()),
                    Ok(_) => {}
                    Err(e) => log::debug!("net: Wi-Fi adapter: reading {}: {e}", self.iface),
                },
                _ = sleep_until(wake) => {}
            }
        }
    }

    async fn sleep(&mut self, d: Duration) -> Result<(), Abort> {
        let until = Instant::now() + d;
        loop {
            if let Wake::Timeout = self.next(Some(until)).await? {
                return Ok(());
            }
        }
    }

    /// Returns true when the manager has gone away, false when the session
    /// has.
    async fn serve(&mut self) -> bool {
        loop {
            let r = if self.joining {
                self.join_loop().await
            } else {
                loop {
                    if let Err(a) = self.next(None).await {
                        break a;
                    }
                }
            };
            // A new session starts with the adapter disconnected.
            if let Abort::Lost = r {
                self.current = None;
            }
            self.leave().await;
            match r {
                Abort::Closed => return true,
                Abort::Lost => return false,
                Abort::Leave => self.status(WifiStatus::Disconnected),
                Abort::Reselect | Abort::NoAddress => {}
            }
        }
    }

    async fn leave(&mut self) {
        if self.current.take().is_some() {
            let id = self.new_id();
            self.command(Out::Leave { id });
            log::info!("net: Wi-Fi: left the network");
        }
        if self.up {
            self.up = false;
            if let Some(t) = &self.tap {
                t.carrier(false);
            }
            let _ = self.ev.send(Event::Down).await;
        }
    }

    async fn scan_for_join(&mut self) -> Result<(), Abort> {
        let generation = self.scan_generation;
        self.start_scan();
        while self.scan_generation == generation {
            self.next(None).await?;
        }
        Ok(())
    }

    async fn join_loop(&mut self) -> Abort {
        let mut backoff = BACKOFF_MIN;
        loop {
            if let Err(a) = self.join_round(&mut backoff).await {
                return a;
            }
            if let Err(a) = self.sleep(backoff).await {
                return a;
            }
            backoff = (backoff * 2).min(BACKOFF_MAX);
        }
    }

    /// Try each saved network in range once; stays while one holds.
    async fn join_round(&mut self, backoff: &mut Duration) -> Result<(), Abort> {
        self.scan_for_join().await?;
        let prefer = self.prefer.take();
        let list = candidates(&self.networks, &self.aps, prefer.as_deref(), self.last_failed.as_deref());
        if list.is_empty() {
            let ssid = prefer.unwrap_or_default();
            if self.networks.is_empty() {
                self.status(WifiStatus::Disconnected);
            } else {
                self.status(WifiStatus::Failed { ssid, failure: WifiFailure::NotFound });
            }
            return Ok(());
        }
        for (net, ap) in list {
            let ssid = net.ssid.clone();
            match &ap {
                Some(a) => log::info!("net: Wi-Fi: joining {} at {} ({} MHz, {} dBm)", ssid_text(&ssid), a.bssid, a.freq_mhz, a.rssi),
                None => log::info!("net: Wi-Fi: joining {}, which hides its name", ssid_text(&ssid)),
            }
            self.status(WifiStatus::Connecting { ssid: ssid.clone() });
            match self.connect(&net, ap.as_ref()).await {
                Ok((id, s)) => {
                    *backoff = BACKOFF_MIN;
                    self.status(WifiStatus::Connected {
                        ssid: ssid.clone(),
                        bssid: MacAddr(s.bssid),
                        signal_dbm: s.rssi.into(),
                        freq_mhz: s.freq_mhz,
                    });
                    log::info!("net: Wi-Fi: joined {}", ssid_text(&ssid));
                    if let Some(t) = &self.tap {
                        t.carrier(true);
                    }
                    self.up = true;
                    let _ = self.ev.send(Event::Up(net.clone())).await;
                    self.stay(id).await?;
                    log::info!("net: Wi-Fi: lost {}", ssid_text(&ssid));
                    self.last_failed = Some(ssid.clone());
                    // The adapter has left already.
                    self.current = None;
                    self.leave().await;
                    self.status(WifiStatus::Disconnected);
                    return Ok(());
                }
                Err(Stop::Abort(a)) => return Err(a),
                Err(Stop::Fail(f)) => {
                    log::info!("net: Wi-Fi: joining {} failed: {f:?}", ssid_text(&ssid));
                    self.last_failed = Some(ssid.clone());
                    self.current = None;
                    self.leave().await;
                    self.status(WifiStatus::Failed { ssid, failure: f });
                }
            }
        }
        Ok(())
    }

    /// Join `net`; returns the join's id and the adapter's status.
    async fn connect(&mut self, net: &WifiNetwork, ap: Option<&Ap>) -> Result<(u8, Status), Stop> {
        let id = self.new_id();
        self.current = Some(net.clone());
        self.command(Out::Join { id, net: net.clone(), bssid: ap.map(|a| a.bssid), freq_mhz: ap.map_or(0, |a| a.freq_mhz) });
        let until = Instant::now() + JOIN_TIMEOUT;
        loop {
            match self.next(Some(until)).await? {
                Wake::Status(s) if s.command == id => match s.state {
                    State::Connecting => {}
                    State::Connected => return Ok((id, s)),
                    State::Disconnected => return Err(Stop::Fail(failure(&s))),
                },
                Wake::Timeout => {
                    return Err(Stop::Fail(WifiFailure::Rejected("no answer from the Wi-Fi adapter".into())));
                }
                _ => {}
            }
        }
    }

    /// Stay associated until the adapter's status says otherwise.
    async fn stay(&mut self, id: u8) -> Result<(), Abort> {
        loop {
            if let Wake::Status(s) = self.next(None).await?
                && (s.command != id || s.state != State::Connected)
            {
                log::info!("net: Wi-Fi: disconnected: {:?}, code {}", s.reason, s.code);
                return Ok(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Ipv4Config;

    fn ap(ssid: &[u8], last: u8, rssi: i16, security: ScanSecurity) -> Ap {
        Ap { ssid: ssid.to_vec(), bssid: MacAddr([2, 0, 0, 0, 0, last]), rssi, freq_mhz: 2412, security }
    }

    fn net(ssid: &[u8], hidden: bool) -> WifiNetwork {
        WifiNetwork {
            ssid: ssid.to_vec(),
            security: WifiSecurity::Wpa2Psk { passphrase: "password".into() },
            hidden,
            ipv4: Ipv4Config::Dhcp { arp_check: false, requested_ip: None },
        }
    }

    #[test]
    fn candidate_order() {
        let aps = [
            ap(b"a", 1, -70, ScanSecurity::Wpa2Psk),
            ap(b"a", 2, -60, ScanSecurity::Wpa2Psk),
            ap(b"c", 3, -40, ScanSecurity::Open),
            ap(b"", 4, -30, ScanSecurity::Wpa2Psk),
        ];
        let nets = [net(b"a", false), net(b"b", false), net(b"c", false), net(b"h", true)];
        let got: Vec<_> = candidates(&nets, &aps, None, None)
            .into_iter()
            .map(|(n, a)| (n.ssid, a.map(|a| a.bssid.0[5])))
            .collect();
        // "b" is not in range, "c" is open but saved as WPA2, and "h" hides
        // its name, so it is probed for.
        assert_eq!(got, [(b"a".to_vec(), Some(2)), (b"h".to_vec(), None)]);
        let got: Vec<_> = candidates(&nets, &aps, Some(b"h"), None).into_iter().map(|(n, _)| n.ssid).collect();
        assert_eq!(got, [b"h".to_vec(), b"a".to_vec()]);
    }

    #[test]
    fn entries_hide_hidden_networks() {
        let aps = [ap(b"x", 1, -70, ScanSecurity::Open), ap(b"x", 2, -50, ScanSecurity::Open), ap(b"", 3, -20, ScanSecurity::Open)];
        let e = scan_entries(&aps);
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].bssid.0[5], 2);
    }

    #[test]
    fn rates() {
        let link = |max_baud| Link::new(&EspAdapter { tty: "/dev/null".into(), max_baud });
        let hello = |max_baud| AdapterHello { version: 1, capabilities: capability::WIFI, mac: [0; 6], max_baud, boot_id: 1 };
        assert_eq!(link(3_000_000).next_baud(hello(5_000_000)), Some(3_000_000));
        assert_eq!(link(2_500_000).next_baud(hello(5_000_000)), Some(2_500_000));
        assert_eq!(link(3_000_000).next_baud(hello(0)), None);
        assert_eq!(link(INITIAL_BAUD).next_baud(hello(5_000_000)), None);
        let mut l = link(3_000_000);
        l.failed = (1, vec![3_000_000, 2_000_000]);
        assert_eq!(l.next_baud(hello(5_000_000)), Some(1_500_000));
    }
}
