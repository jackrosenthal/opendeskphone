//! The Wi-Fi station: scanning, choosing among the saved networks, joining
//! one, and keeping its keys current.  Addressing is the manager's.

use std::collections::HashMap;
use std::future::pending;
use std::io;
use std::time::Duration;

use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, sleep, sleep_until};

use crate::config::{EspAdapter, WifiNetwork, WifiSecurity};
use crate::eapol::ETH_P_PAE;
use crate::netlink::Netlink;
use crate::nl80211::{self, Bss, ConnectParams, Nl80211};
use crate::packet::PacketSocket;
use crate::state::{NetState, ScanEntry, ScanSecurity, WifiFailure, WifiState, WifiStatus};
use crate::sys::{self, MacAddr};
use crate::wpa::{self, Reject, Supplicant};

const SCAN_TIMEOUT: Duration = Duration::from_secs(15);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const BACKOFF_MIN: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(60);

pub(crate) enum Command {
    Scan,
    /// Join the saved networks until told to leave.
    Join,
    Leave,
    Networks(Vec<WifiNetwork>),
    /// Join this saved network now, if joining.
    Prefer(Vec<u8>),
    /// The network in use gave no address.
    NoAddress,
}

pub(crate) enum Event {
    /// Associated, keys installed, and the port open.
    Up(WifiNetwork),
    Down,
}

/// Handle to the station task: nl80211's, or an ESP32-C3 adapter's.
pub(crate) struct Station {
    pub iface: String,
    pub adapter: Option<EspAdapter>,
    cmd: mpsc::Sender<Command>,
    pub events: mpsc::Receiver<Event>,
    task: tokio::task::JoinHandle<()>,
}

impl Station {
    pub fn spawn(
        iface: String,
        adapter: Option<EspAdapter>,
        networks: Vec<WifiNetwork>,
        state: watch::Sender<NetState>,
    ) -> Self {
        let (cmd, cmd_rx) = mpsc::channel(16);
        let (ev_tx, events) = mpsc::channel(4);
        let task = match adapter.clone() {
            None => tokio::spawn(run(iface.clone(), networks, state, cmd_rx, ev_tx)),
            Some(a) => tokio::spawn(crate::espwifi::run(
                iface.clone(),
                a,
                networks,
                state,
                cmd_rx,
                ev_tx,
            )),
        };
        Self {
            iface,
            adapter,
            cmd,
            events,
            task,
        }
    }

    pub fn send(&self, c: Command) {
        if self.cmd.try_send(c).is_err() {
            log::warn!("net: Wi-Fi station is not keeping up with commands");
        }
    }

    /// Disconnect and stop.
    pub async fn stop(mut self) {
        let _ = self.cmd.send(Command::Leave).await;
        let _ = tokio::time::timeout(Duration::from_secs(2), async {
            while let Some(Event::Up(_)) = self.events.recv().await {}
        })
        .await;
    }
}

impl Drop for Station {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Why the join loop stopped what it was doing.
enum Abort {
    Leave,
    Reselect,
    NoAddress,
    /// The interface is gone, or nl80211 failed.
    Lost(io::Error),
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
    Nl(nl80211::Event),
    Eapol(Vec<u8>, MacAddr),
    Timeout,
}

struct Sta {
    nl: Nl80211,
    events: nl80211::Events,
    ifindex: u32,
    mac: MacAddr,
    state: watch::Sender<NetState>,
    cmd: mpsc::Receiver<Command>,
    ev: mpsc::Sender<Event>,
    networks: Vec<WifiNetwork>,
    joining: bool,
    prefer: Option<Vec<u8>>,
    /// Tried last in the next round.
    last_failed: Option<Vec<u8>>,
    /// The network joined, from association until it is left.
    current: Option<WifiNetwork>,
    up: bool,
    eapol: Option<PacketSocket>,
    bss: Vec<Bss>,
    scan_generation: u64,
    pmks: HashMap<(Vec<u8>, String), [u8; 32]>,
}

pub(crate) fn update(state: &watch::Sender<NetState>, f: impl FnOnce(&mut WifiState)) {
    state.send_if_modified(|s| {
        let old = s.wifi.clone();
        f(&mut s.wifi);
        s.wifi != old
    });
}

pub(crate) fn ssid_text(ssid: &[u8]) -> String {
    String::from_utf8_lossy(ssid).into_owned()
}

/// One entry per SSID, its strongest access point, strongest first.
/// Hidden networks' beacons, which carry no SSID, are left out.
pub(crate) fn scan_entries(bss: &[Bss]) -> Vec<ScanEntry> {
    let mut best: Vec<ScanEntry> = Vec::new();
    for b in bss {
        let Some(ssid) = b
            .ssid()
            .filter(|s| !s.is_empty() && s.iter().any(|&c| c != 0))
        else {
            continue;
        };
        let e = ScanEntry {
            ssid: ssid.to_vec(),
            bssid: b.bssid,
            signal_dbm: b.signal_dbm(),
            freq_mhz: b.freq_mhz as u16,
            security: b.security(),
        };
        match best.iter_mut().find(|x| x.ssid == e.ssid) {
            Some(x) if x.signal_dbm < e.signal_dbm => *x = e,
            Some(_) => {}
            None => best.push(e),
        }
    }
    best.sort_by_key(|e| std::cmp::Reverse(e.signal_dbm));
    best
}

/// The saved networks in range, each with its strongest compatible access
/// point, in the order to try them.
pub(crate) fn candidates(
    networks: &[WifiNetwork],
    bss: &[Bss],
    prefer: Option<&[u8]>,
    last_failed: Option<&[u8]>,
) -> Vec<(WifiNetwork, Bss)> {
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
            bss.iter()
                .filter(|b| b.ssid() == Some(n.ssid.as_slice()) && b.security() == want)
                .max_by_key(|b| b.signal_mbm)
                .map(|b| (n.clone(), b.clone()))
        })
        .collect()
}

async fn run(
    iface: String,
    networks: Vec<WifiNetwork>,
    state: watch::Sender<NetState>,
    mut cmd: mpsc::Receiver<Command>,
    ev: mpsc::Sender<Event>,
) {
    let mut networks = networks;
    let mut joining = false;
    let mut warned = false;
    loop {
        // Wait for the interface; the driver may still be loading.
        let found = async {
            let mut nl = Nl80211::new().await?;
            let index =
                sys::if_index(&iface).ok_or_else(|| io::Error::from_raw_os_error(libc::ENODEV))?;
            let i = nl
                .interface(index)
                .await?
                .ok_or_else(|| io::Error::from_raw_os_error(libc::ENODEV))?;
            io::Result::Ok((nl, i))
        }
        .await;
        let (nl, i) = match found {
            Ok(f) => f,
            Err(e) => {
                if !warned {
                    log::info!("net: waiting for Wi-Fi interface {iface}: {e}");
                    warned = true;
                }
                update(&state, |w| *w = WifiState::default());
                tokio::select! {
                    _ = sleep(Duration::from_secs(2)) => {}
                    c = cmd.recv() => match c {
                        None => return,
                        Some(Command::Networks(n)) => networks = n,
                        Some(Command::Join) => joining = true,
                        Some(Command::Leave) => joining = false,
                        Some(_) => {}
                    },
                }
                continue;
            }
        };
        warned = false;
        let events = match nl.events() {
            Ok(e) => e,
            Err(e) => {
                log::warn!("net: nl80211 events: {e}");
                sleep(Duration::from_secs(2)).await;
                continue;
            }
        };
        if let Ok(mut rt) = Netlink::new() {
            if let Err(e) = rt.set_up(i.index, true).await {
                log::warn!("net: bringing up {iface}: {e}");
            }
        }
        log::info!("net: Wi-Fi interface {iface} ({}) is present", i.mac);
        update(&state, |w| {
            w.present = true;
            w.status = WifiStatus::Disconnected;
        });
        let mut sta = Sta {
            nl,
            events,
            ifindex: i.index,
            mac: i.mac,
            state: state.clone(),
            cmd,
            ev: ev.clone(),
            networks: std::mem::take(&mut networks),
            joining,
            prefer: None,
            last_failed: None,
            current: None,
            up: false,
            eapol: None,
            bss: Vec::new(),
            scan_generation: 0,
            pmks: HashMap::new(),
        };
        let _ = sta.nl.disconnect(sta.ifindex).await;
        let closed = sta.serve().await;
        if closed {
            return;
        }
        // The interface went away.
        networks = sta.networks;
        joining = sta.joining;
        cmd = sta.cmd;
        update(&state, |w| *w = WifiState::default());
    }
}

impl Sta {
    fn update(&self, f: impl FnOnce(&mut WifiState)) {
        update(&self.state, f);
    }

    fn status(&self, s: WifiStatus) {
        self.update(|w| w.status = s);
    }

    /// Returns true when the manager has gone away, false when the
    /// interface has.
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
            self.leave().await;
            match r {
                Abort::Closed => return true,
                Abort::Lost(e) => {
                    log::warn!("net: Wi-Fi: {e}");
                    return false;
                }
                Abort::Leave => self.status(WifiStatus::Disconnected),
                Abort::Reselect => {}
                Abort::NoAddress => {}
            }
        }
    }

    /// Disconnect from the network in use, if any.
    async fn leave(&mut self) {
        if self.current.take().is_some() || self.eapol.is_some() {
            if let Err(e) = self.nl.disconnect(self.ifindex).await {
                log::warn!("net: Wi-Fi: disconnecting: {e}");
            }
            log::info!("net: Wi-Fi: left the network");
        }
        self.eapol = None;
        if self.up {
            self.up = false;
            let _ = self.ev.send(Event::Down).await;
        }
    }

    async fn on_command(&mut self, c: Option<Command>) -> Option<Abort> {
        match c? {
            Command::Scan => {
                self.start_scan(false).await;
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
                    // Try the new list now rather than after the backoff.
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
                self.status(WifiStatus::Failed {
                    ssid: c.ssid.clone(),
                    failure: WifiFailure::NoAddress,
                });
                self.last_failed = Some(c.ssid.clone());
                Some(Abort::NoAddress)
            }
        }
    }

    /// Wait for an event of this interface, an EAPOL frame, or `deadline`,
    /// handling commands and scan results meanwhile.
    async fn next(&mut self, deadline: Option<Instant>) -> Result<Wake, Abort> {
        let mut buf = vec![0u8; 2048];
        loop {
            let eapol = async {
                match &self.eapol {
                    Some(s) => s.recv(&mut buf).await,
                    None => pending().await,
                }
            };
            let timeout = async {
                match deadline {
                    Some(d) => sleep_until(d).await,
                    None => pending().await,
                }
            };
            tokio::select! {
                c = self.cmd.recv() => {
                    if c.is_none() {
                        return Err(Abort::Closed);
                    }
                    if let Some(a) = self.on_command(c).await {
                        return Err(a);
                    }
                }
                ev = self.events.next() => match ev {
                    Ok(e) => {
                        let ifindex = match &e {
                            nl80211::Event::ScanDone { ifindex }
                            | nl80211::Event::ScanAborted { ifindex }
                            | nl80211::Event::Connect { ifindex, .. }
                            | nl80211::Event::Disconnect { ifindex, .. } => *ifindex,
                        };
                        if ifindex != self.ifindex {
                            continue;
                        }
                        match e {
                            nl80211::Event::ScanDone { .. } => self.scan_done(true).await?,
                            nl80211::Event::ScanAborted { .. } => self.scan_done(false).await?,
                            _ => {}
                        }
                        return Ok(Wake::Nl(e));
                    }
                    Err(e) => return Err(Abort::Lost(e)),
                },
                r = eapol => match r {
                    Ok((n, src)) => return Ok(Wake::Eapol(buf[..n].to_vec(), src)),
                    Err(e) => {
                        log::debug!("net: Wi-Fi EAPOL socket: {e}");
                        sleep(Duration::from_millis(200)).await;
                    }
                },
                _ = timeout => return Ok(Wake::Timeout),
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

    /// Start a scan, probing for the hidden saved networks when `hidden`.
    async fn start_scan(&mut self, hidden: bool) {
        let ssids: Vec<Vec<u8>> = if hidden {
            self.networks
                .iter()
                .filter(|n| n.hidden)
                .map(|n| n.ssid.clone())
                .collect()
        } else {
            Vec::new()
        };
        let refs: Vec<&[u8]> = ssids.iter().map(|s| s.as_slice()).collect();
        match self.nl.trigger_scan(self.ifindex, &refs).await {
            // EBUSY: a scan is already running, and its results will do.
            Err(e) if e.raw_os_error() != Some(libc::EBUSY) => {
                log::info!("net: Wi-Fi scan: {e}");
                return;
            }
            _ => {}
        }
        self.update(|w| w.scanning = true);
    }

    async fn scan_done(&mut self, complete: bool) -> Result<(), Abort> {
        if complete {
            match self.nl.scan_results(self.ifindex).await {
                Ok(b) => self.bss = b,
                Err(e) if e.raw_os_error() == Some(libc::ENODEV) => return Err(Abort::Lost(e)),
                Err(e) => log::info!("net: Wi-Fi scan results: {e}"),
            }
        }
        self.scan_generation += 1;
        let entries = scan_entries(&self.bss);
        let bss = self.bss.clone();
        self.update(|w| {
            w.scanning = false;
            w.scan = entries;
            if let WifiStatus::Connected {
                bssid, signal_dbm, ..
            } = &mut w.status
            {
                if let Some(b) = bss.iter().find(|b| b.bssid == *bssid) {
                    *signal_dbm = b.signal_dbm();
                }
            }
        });
        Ok(())
    }

    /// Scan and wait for the results.
    async fn scan_for_join(&mut self) -> Result<(), Abort> {
        let generation = self.scan_generation;
        self.start_scan(true).await;
        let until = Instant::now() + SCAN_TIMEOUT;
        while self.scan_generation == generation {
            if let Wake::Timeout = self.next(Some(until)).await? {
                log::info!("net: Wi-Fi scan timed out");
                break;
            }
        }
        Ok(())
    }

    async fn join_loop(&mut self) -> Abort {
        let mut backoff = BACKOFF_MIN;
        loop {
            match self.join_round(&mut backoff).await {
                Ok(()) => {}
                Err(a) => return a,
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
        let list = candidates(
            &self.networks,
            &self.bss,
            prefer.as_deref(),
            self.last_failed.as_deref(),
        );
        if list.is_empty() {
            let ssid = prefer.unwrap_or_default();
            if self.networks.is_empty() {
                self.status(WifiStatus::Disconnected);
            } else {
                self.status(WifiStatus::Failed {
                    ssid,
                    failure: WifiFailure::NotFound,
                });
            }
            return Ok(());
        }
        for (net, bss) in list {
            let ssid = net.ssid.clone();
            log::info!(
                "net: Wi-Fi: joining {} at {} ({} MHz, {} dBm)",
                ssid_text(&ssid),
                bss.bssid,
                bss.freq_mhz,
                bss.signal_dbm()
            );
            self.status(WifiStatus::Connecting { ssid: ssid.clone() });
            match self.connect(&net, &bss).await {
                Ok(mut sup) => {
                    *backoff = BACKOFF_MIN;
                    self.status(WifiStatus::Connected {
                        ssid: ssid.clone(),
                        bssid: bss.bssid,
                        signal_dbm: bss.signal_dbm(),
                        freq_mhz: bss.freq_mhz as u16,
                    });
                    log::info!("net: Wi-Fi: joined {}", ssid_text(&ssid));
                    self.up = true;
                    let _ = self.ev.send(Event::Up(net.clone())).await;
                    self.stay(bss.bssid, sup.as_mut()).await?;
                    log::info!("net: Wi-Fi: lost {}", ssid_text(&ssid));
                    self.last_failed = Some(ssid.clone());
                    self.leave().await;
                    self.status(WifiStatus::Disconnected);
                    return Ok(());
                }
                Err(Stop::Abort(a)) => return Err(a),
                Err(Stop::Fail(f)) => {
                    log::info!("net: Wi-Fi: joining {} failed: {f:?}", ssid_text(&ssid));
                    self.last_failed = Some(ssid.clone());
                    self.leave().await;
                    self.status(WifiStatus::Failed { ssid, failure: f });
                }
            }
        }
        Ok(())
    }

    fn pmk(&mut self, ssid: &[u8], passphrase: &str) -> Option<[u8; 32]> {
        let key = (ssid.to_vec(), passphrase.to_string());
        if let Some(p) = self.pmks.get(&key) {
            return Some(*p);
        }
        let p = wpa::pmk(passphrase, ssid)?;
        self.pmks.insert(key, p);
        Some(p)
    }

    async fn connect(&mut self, net: &WifiNetwork, bss: &Bss) -> Result<Option<Supplicant>, Stop> {
        let mut sup = match &net.security {
            WifiSecurity::Open => None,
            WifiSecurity::Wpa2Psk { passphrase } => {
                let pmk = self
                    .pmk(&net.ssid, passphrase)
                    .ok_or(Stop::Fail(WifiFailure::WrongPassphrase))?;
                let rsn = bss.rsn_element().unwrap_or_default();
                let s = Supplicant::new(pmk, bss.bssid, self.mac, rsn, wpa::random_nonce)
                    .ok_or_else(|| Stop::Fail(WifiFailure::Other("unsupported security".into())))?;
                Some(s)
            }
        };
        if sup.is_some() {
            self.eapol = Some(
                PacketSocket::new(self.ifindex, ETH_P_PAE)
                    .map_err(|e| Stop::Fail(WifiFailure::Other(format!("EAPOL socket: {e}"))))?,
            );
        }
        let own_rsn = sup
            .as_ref()
            .map(|s| (s.own_rsn().to_vec(), s.group_cipher()));
        let params = ConnectParams {
            ssid: &net.ssid,
            bssid: bss.bssid,
            freq_mhz: bss.freq_mhz,
            rsn: own_rsn.as_ref().map(|(ie, g)| (ie.as_slice(), *g)),
        };
        self.current = Some(net.clone());
        if let Err(e) = self.nl.connect(self.ifindex, &params).await {
            if e.raw_os_error() == Some(libc::ENODEV) {
                return Err(Abort::Lost(e).into());
            }
            return Err(Stop::Fail(WifiFailure::Other(format!("connect: {e}"))));
        }
        let mut early = Vec::new();
        let until = Instant::now() + CONNECT_TIMEOUT;
        loop {
            match self.next(Some(until)).await? {
                Wake::Nl(nl80211::Event::Connect { status: 0, .. }) => break,
                Wake::Nl(nl80211::Event::Connect {
                    timed_out: true, ..
                }) => {
                    return Err(Stop::Fail(WifiFailure::Rejected(
                        "no response from the access point".into(),
                    )));
                }
                Wake::Nl(nl80211::Event::Connect { status, .. }) => {
                    return Err(Stop::Fail(WifiFailure::Rejected(format!(
                        "status code {status}"
                    ))));
                }
                Wake::Nl(nl80211::Event::Disconnect { reason, .. }) => {
                    return Err(Stop::Fail(WifiFailure::Rejected(format!(
                        "reason code {reason}"
                    ))));
                }
                Wake::Eapol(f, src) => early.push((f, src)),
                Wake::Timeout => {
                    return Err(Stop::Fail(WifiFailure::Rejected(
                        "no response from the access point".into(),
                    )));
                }
                Wake::Nl(_) => {}
            }
        }
        let Some(s) = sup.as_mut() else {
            return Ok(None);
        };
        self.handshake(s, bss.bssid, early).await?;
        Ok(sup)
    }

    /// Run the 4-way handshake to completion.
    async fn handshake(
        &mut self,
        s: &mut Supplicant,
        bssid: MacAddr,
        early: Vec<(Vec<u8>, MacAddr)>,
    ) -> Result<(), Stop> {
        let mut answered = false;
        let mut early = early.into_iter();
        let until = Instant::now() + HANDSHAKE_TIMEOUT;
        let failure = |answered: bool, what: String| {
            Stop::Fail(if answered {
                WifiFailure::WrongPassphrase
            } else {
                WifiFailure::Rejected(what)
            })
        };
        loop {
            let wake = match early.next() {
                Some((f, src)) => Wake::Eapol(f, src),
                None => self.next(Some(until)).await?,
            };
            match wake {
                Wake::Eapol(f, src) if src == bssid => match self.on_eapol(s, bssid, &f).await? {
                    Some(true) => return Ok(()),
                    Some(false) => answered = true,
                    None => {}
                },
                Wake::Nl(nl80211::Event::Disconnect { reason, .. }) => {
                    return Err(failure(answered, format!("reason code {reason}")));
                }
                Wake::Timeout => {
                    return Err(failure(
                        answered,
                        "no key handshake from the access point".into(),
                    ));
                }
                _ => {}
            }
        }
    }

    /// Handle an EAPOL frame: `Some(true)` when the 4-way handshake
    /// completed, `Some(false)` when another frame was answered.
    async fn on_eapol(
        &mut self,
        s: &mut Supplicant,
        bssid: MacAddr,
        f: &[u8],
    ) -> Result<Option<bool>, Stop> {
        let step = match s.on_frame(f) {
            Ok(step) => step,
            Err(Reject::Mic) => {
                log::info!("net: Wi-Fi: EAPOL-Key MIC failure");
                return Err(Stop::Fail(WifiFailure::WrongPassphrase));
            }
            Err(r) => {
                log::debug!("net: Wi-Fi: EAPOL frame dropped: {r:?}");
                return Ok(None);
            }
        };
        if let (Some(reply), Some(sock)) = (&step.reply, &self.eapol) {
            if let Err(e) = sock.send(bssid, reply).await {
                log::warn!("net: Wi-Fi: sending EAPOL: {e}");
            }
        }
        let fail =
            |what: &str, e: io::Error| Stop::Fail(WifiFailure::Other(format!("{what}: {e}")));
        if let Some(tk) = step.pairwise {
            self.nl
                .new_key(self.ifindex, 0, Some(bssid), wpa::CIPHER_CCMP, &tk, &[])
                .await
                .map_err(|e| fail("pairwise key", e))?;
        }
        if let Some(g) = &step.group {
            self.nl
                .new_key(self.ifindex, g.index, None, g.cipher, &g.key, &g.rsc)
                .await
                .map_err(|e| fail("group key", e))?;
        }
        if step.complete {
            if let Err(e) = self.nl.authorize(self.ifindex, bssid).await {
                // Drivers that keep the port themselves refuse this.
                log::debug!("net: Wi-Fi: authorizing the port: {e}");
            }
        }
        Ok(Some(step.complete))
    }

    /// Stay associated, answering rekeys, until the association ends.
    async fn stay(
        &mut self,
        bssid: MacAddr,
        mut sup: Option<&mut Supplicant>,
    ) -> Result<(), Abort> {
        loop {
            match self.next(None).await? {
                Wake::Nl(nl80211::Event::Disconnect { reason, by_ap, .. }) => {
                    log::info!(
                        "net: Wi-Fi: disconnected, reason code {reason}{}",
                        if by_ap { ", by the access point" } else { "" }
                    );
                    return Ok(());
                }
                Wake::Eapol(f, src) if src == bssid => {
                    if let Some(s) = sup.as_deref_mut() {
                        match self.on_eapol(s, bssid, &f).await {
                            Ok(_) => {}
                            Err(Stop::Abort(a)) => return Err(a),
                            Err(Stop::Fail(f)) => {
                                log::warn!("net: Wi-Fi: rekeying failed: {f:?}");
                                return Ok(());
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Ipv4Config;

    fn bss(ssid: &[u8], last: u8, dbm: i32, rsn: bool) -> Bss {
        let mut ies = vec![0, ssid.len() as u8];
        ies.extend_from_slice(ssid);
        if rsn {
            ies.extend(wpa::station_rsn(wpa::CIPHER_CCMP));
        }
        Bss {
            bssid: MacAddr([2, 0, 0, 0, 0, last]),
            freq_mhz: 2412,
            signal_mbm: dbm * 100,
            capability: if rsn { 0x11 } else { 0x01 },
            ies,
        }
    }

    fn net(ssid: &[u8], psk: bool) -> WifiNetwork {
        WifiNetwork {
            ssid: ssid.to_vec(),
            security: if psk {
                WifiSecurity::Wpa2Psk {
                    passphrase: "password".into(),
                }
            } else {
                WifiSecurity::Open
            },
            hidden: false,
            ipv4: Ipv4Config::Dhcp {
                arp_check: false,
                requested_ip: None,
                link_local: false,
            },
        }
    }

    #[test]
    fn one_entry_per_ssid() {
        let list = [
            bss(b"a", 1, -70, true),
            bss(b"b", 2, -50, false),
            bss(b"a", 3, -60, true),
            bss(b"", 4, -40, true),
        ];
        let e = scan_entries(&list);
        let got: Vec<_> = e
            .iter()
            .map(|e| (e.ssid.as_slice(), e.bssid.0[5], e.signal_dbm))
            .collect();
        assert_eq!(got, [(&b"b"[..], 2, -50), (&b"a"[..], 3, -60)]);
    }

    #[test]
    fn candidate_order() {
        let list = [
            bss(b"a", 1, -70, true),
            bss(b"a", 2, -60, true),
            bss(b"b", 3, -50, true),
            bss(b"c", 4, -40, false),
        ];
        let nets = [
            net(b"a", true),
            net(b"b", true),
            net(b"c", true),
            net(b"d", true),
        ];
        let order = |prefer: Option<&[u8]>, failed: Option<&[u8]>| -> Vec<(Vec<u8>, u8)> {
            candidates(&nets, &list, prefer, failed)
                .into_iter()
                .map(|(n, b)| (n.ssid, b.bssid.0[5]))
                .collect()
        };
        // Saved order, the strongest access point of each, and "c" left
        // out: it is open, but saved as WPA2.
        assert_eq!(order(None, None), [(b"a".to_vec(), 2), (b"b".to_vec(), 3)]);
        assert_eq!(
            order(None, Some(b"a")),
            [(b"b".to_vec(), 3), (b"a".to_vec(), 2)]
        );
        assert_eq!(
            order(Some(b"b"), None),
            [(b"b".to_vec(), 3), (b"a".to_vec(), 2)]
        );
    }
}
