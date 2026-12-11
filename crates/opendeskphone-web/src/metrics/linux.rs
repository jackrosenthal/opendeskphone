//! The Open Desk Phone side of `/metrics`: the state store, `/proc`,
//! `/sys`, and `statvfs`, all answered from kernel memory; none waits on
//! flash or the network.  Ended calls are counted from `CallEnded` events
//! on the web server's own task.

use super::{
    CallCounters, CallState, Direction, DspStatus, EndCause, Health, Link, Mtd, NetPhase, Port,
    Rtp, Scrape, Subsystem, SubsystemState,
};
use crate::App;
use crate::rpc::Body;
use bytes::Bytes;
use http::{HeaderValue, Request, Response, header};
use opendeskphone_state::{self as st, Subscription, TopicSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Instant;

/// What `/metrics` keeps between scrapes.
pub(crate) struct Metrics {
    /// Delivers `CallEnded` events; taken from the bind onward, so no call
    /// goes uncounted.
    events: Subscription,
    counters: Mutex<Counters>,
    cache: Mutex<super::Cache<Bytes>>,
    epoch: Instant,
    nvdata: PathBuf,
}

#[derive(Default)]
struct Counters {
    calls: CallCounters,
    rtp: Rtp,
    events_lost: u64,
}

fn end_cause(c: &st::EndCause) -> EndCause {
    match c {
        st::EndCause::LocalHangup => EndCause::LocalHangup,
        st::EndCause::RemoteHangup => EndCause::RemoteHangup,
        st::EndCause::Rejected => EndCause::Rejected,
        st::EndCause::Canceled {
            answered_elsewhere: false,
        } => EndCause::Canceled,
        st::EndCause::Canceled {
            answered_elsewhere: true,
        } => EndCause::AnsweredElsewhere,
        st::EndCause::Busy => EndCause::Busy,
        st::EndCause::NoAnswer => EndCause::NoAnswer,
        st::EndCause::Transferred => EndCause::Transferred,
        st::EndCause::Failed { .. } => EndCause::Failed,
        st::EndCause::Error(_) => EndCause::Error,
    }
}

impl Metrics {
    pub fn new(store: &st::Store, nvdata: PathBuf) -> Self {
        Metrics {
            events: store.subscribe_events(TopicSet::NONE),
            counters: Mutex::default(),
            cache: Mutex::default(),
            epoch: Instant::now(),
            nvdata,
        }
    }

    fn absorb(&self, wake: st::Wake) {
        let mut c = self.counters.lock().unwrap_or_else(|p| p.into_inner());
        c.events_lost += wake.lost_events;
        for event in wake.events {
            if let st::Event::CallEnded { call } = event {
                let direction = match call.direction {
                    st::Direction::Incoming => Direction::Incoming,
                    st::Direction::Outgoing => Direction::Outgoing,
                };
                let cause = match &call.state {
                    st::CallState::Ended(cause) => end_cause(cause),
                    _ => EndCause::Error,
                };
                c.calls.record(direction, cause);
                c.rtp.received += u64::from(call.stats.rx_packets);
                c.rtp.sent += u64::from(call.stats.tx_packets);
                c.rtp.lost += u64::from(call.stats.rx_lost);
            }
        }
    }

    /// Counts calls as they end.  Runs for as long as the server does, on
    /// the server's own task.
    pub async fn run(&self) {
        loop {
            let wake = self.events.changed().await;
            self.absorb(wake);
        }
    }
}

/// Answers `GET /metrics`.
pub(crate) fn respond<B>(app: &App, req: &Request<B>) -> Response<Body> {
    let now = app.metrics.epoch.elapsed().as_millis() as u64;
    let mut cache = app.metrics.cache.lock().unwrap_or_else(|p| p.into_inner());
    let body = match cache.fresh(now) {
        Some(body) => body,
        None => {
            let body = Bytes::from(super::render(&scrape(app)));
            cache.store(now, body.clone());
            body
        }
    };
    drop(cache);
    let accept = req
        .headers()
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok());
    let mut resp = Response::new(Body::Empty);
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(super::content_type(accept)),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(body.len()));
    if req.method() != http::Method::HEAD {
        *resp.body_mut() = Body::from(body);
    }
    resp
}

fn subsystem(s: st::Subsystem) -> Subsystem {
    match s {
        st::Subsystem::Core => Subsystem::Core,
        st::Subsystem::Config => Subsystem::Config,
        st::Subsystem::Net => Subsystem::Net,
        st::Subsystem::Sip => Subsystem::Sip,
        st::Subsystem::Media => Subsystem::Media,
        st::Subsystem::Dpma => Subsystem::Dpma,
        st::Subsystem::Ui => Subsystem::Ui,
        st::Subsystem::Apps => Subsystem::Apps,
        st::Subsystem::Web => Subsystem::Web,
        st::Subsystem::Ssh => Subsystem::Ssh,
        st::Subsystem::Update => Subsystem::Update,
    }
}

fn link(port: Port, l: &st::PortLink) -> Link {
    Link {
        port,
        up: l.up,
        speed_mbps: Some(u32::from(l.speed)),
        full_duplex: Some(l.full_duplex),
    }
}

/// Reads everything one scrape reports.
fn scrape(app: &App) -> Scrape {
    // Anything still queued counts in this scrape.
    if let Some(wake) = app.metrics.events.try_take() {
        app.metrics.absorb(wake);
    }
    let s = app.store.snapshot();
    let now = st::clock::mono_ms();
    let age = |at: u64| now.saturating_sub(at);
    let net = &s.network;
    let mut out = Scrape {
        version: s.system.version.dotted(),
        model: s.system.model.name().into(),
        phase: Some(super::system_phase(s.system.phase)),
        time_synced: Some(s.system.time_synced),
        healthy: Some(s.health.healthy),
        subsystems: st::Subsystem::ALL
            .iter()
            .map(|&sub| SubsystemState {
                subsystem: subsystem(sub),
                health: match s.health.status(sub) {
                    st::HealthStatus::Stopped => Health::Stopped,
                    st::HealthStatus::Starting => Health::Starting,
                    st::HealthStatus::Ok => Health::Ok,
                    st::HealthStatus::Degraded(_) => Health::Degraded,
                    st::HealthStatus::Failed(_) => Health::Failed,
                },
                heartbeat_age_ms: app.store.last_heartbeat(sub).map(age),
            })
            .collect(),
        network_phase: Some(match net.phase {
            st::NetPhase::Down => NetPhase::Down,
            st::NetPhase::Configuring => NetPhase::Configuring,
            st::NetPhase::Up => NetPhase::Up,
            st::NetPhase::Failed => NetPhase::Failed,
        }),
        links: vec![link(Port::Lan, &net.lan), link(Port::Pc, &net.pc)],
        ipv4_address: Some(net.ipv4.address.is_some()),
        ipv6_address: Some(!net.ipv6.is_empty()),
        dhcp_lease_remaining_ms: (net.ipv4.source == st::AddrSource::Dhcp
            && net.ipv4.address.is_some())
        .then(|| {
            let end = net.ipv4.lease_obtained_mono_ms + u64::from(net.ipv4.lease_secs) * 1000;
            end.saturating_sub(now)
        }),
        ntp_sync_age_ms: net.ntp_synced_mono_ms.map(age),
        accounts: Some(super::accounts(&s.accounts, now)),
        calls: Some(
            s.calls
                .live()
                .map(|c| match c.state {
                    st::CallState::Dialing
                    | st::CallState::Proceeding
                    | st::CallState::Ringback { .. } => CallState::Setup,
                    st::CallState::Ringing => CallState::Ringing,
                    st::CallState::Held { .. } => CallState::Held,
                    _ => CallState::Active,
                })
                .collect(),
        ),
        rtp_jitter_ms: Some(
            s.calls
                .live()
                .map(|c| u64::from(c.stats.jitter_ms))
                .max()
                .unwrap_or(0),
        ),
        dsp: Some(match s.audio.dsp {
            st::DspStatus::NotStarted => DspStatus::NotStarted,
            st::DspStatus::Starting => DspStatus::Starting,
            st::DspStatus::Running => DspStatus::Running,
            st::DspStatus::Failed(_) => DspStatus::Failed,
        }),
        provisioning_phase: Some(super::provision_phase(&s.provisioning.phase)),
        provisioning_attached: Some(s.provisioning.attached),
        provisioning_last_success: s.provisioning.last_success_unix,
        config_generation: Some(s.config.generation),
        config_restart_needed: Some(s.config.restart_needed),
        config_error: Some(!s.config.error.is_empty()),
        firmware: Some(super::firmware(&s.update)),
        apps_installed: Some(s.apps.installed.len() as u64),
        apps_running: Some(s.apps.installed.iter().filter(|a| a.running).count() as u64),
        ssh_listening: app.ssh.as_ref().and_then(|s| s.listening()),
        web_sessions: Some(app.sessions.count() as u64),
        web_shells: Some(app.shells.count() as u64),
        log_lines: Some(app.store.log().last_seq()),
        ..Default::default()
    };
    {
        let c = app
            .metrics
            .counters
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        out.calls_ended = Some(c.calls.clone());
        out.rtp = Some(c.rtp);
        out.events_lost = Some(c.events_lost);
    }
    read_os(&mut out, &app.metrics.nvdata);
    out
}

// ------------------------------------------------------ operating system

fn read(path: &str) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

fn number<T: std::str::FromStr>(path: &Path) -> Option<T> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// Parses the kernel's `123.45` figures into thousandths.
fn milli(text: &str) -> Option<u64> {
    let (whole, frac) = text.split_once('.').unwrap_or((text, "0"));
    let whole: u64 = whole.parse().ok()?;
    let mut digits = frac
        .bytes()
        .take(2)
        .map(|b| b.is_ascii_digit().then(|| u64::from(b - b'0')));
    let tenths = digits.next().unwrap_or(Some(0))?;
    let hundredths = digits.next().unwrap_or(Some(0))?;
    Some(whole * 1000 + tenths * 100 + hundredths * 10)
}

fn meminfo(text: &str, key: &str) -> Option<u64> {
    let rest = text
        .lines()
        .find_map(|l| l.strip_prefix(key)?.strip_prefix(':'))?;
    rest.split_whitespace()
        .next()?
        .parse::<u64>()
        .ok()
        .map(|kib| kib * 1024)
}

fn read_os(os: &mut Scrape, nvdata: &Path) {
    // SAFETY: `sysconf` only reads its argument.
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    let hz = if hz > 0 { hz as u64 } else { 100 };
    // SAFETY: as above.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    let page = if page > 0 { page as u64 } else { 4096 };

    os.uptime_ms = read("/proc/uptime").and_then(|t| milli(t.split_whitespace().next()?));
    os.load_milli = read("/proc/loadavg").and_then(|t| {
        let mut it = t.split_whitespace().map(milli);
        Some([it.next()??, it.next()??, it.next()??])
    });
    if let Some(text) = read("/proc/meminfo") {
        os.memory_total = meminfo(&text, "MemTotal");
        os.memory_available = meminfo(&text, "MemAvailable");
        os.memory_free = meminfo(&text, "MemFree");
    }
    // The command name (field 2) may hold spaces; the rest follows the
    // last ')'.  Fields below are numbered as in proc(5).
    if let Some(stat) = read("/proc/self/stat")
        && let Some((_, rest)) = stat.rsplit_once(')')
    {
        let f: Vec<&str> = rest.split_whitespace().collect();
        let field = |n: usize| f.get(n - 3).and_then(|v| v.parse::<u64>().ok());
        if let (Some(utime), Some(stime)) = (field(14), field(15)) {
            os.process_cpu_ms = Some((utime + stime) * 1000 / hz);
        }
        os.process_threads = field(20);
        os.process_virtual = field(23);
        os.process_resident = field(24).map(|pages| pages * page);
        if let (Some(start), Some(uptime)) = (field(22), os.uptime_ms) {
            let age = uptime.saturating_sub(start * 1000 / hz);
            os.process_start_time_ms = Some(st::clock::unix_ms().saturating_sub(age));
        }
    }
    os.process_open_fds = std::fs::read_dir("/proc/self/fd")
        .ok()
        .map(|d| d.count().saturating_sub(1) as u64);

    if let Ok(path) = std::ffi::CString::new(nvdata.as_os_str().as_encoded_bytes()) {
        // SAFETY: `path` is a NUL-terminated string and `vfs` is a
        // properly sized, writable `statvfs` structure.
        let mut vfs: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(path.as_ptr(), &mut vfs) } == 0 {
            let unit = vfs.f_frsize as u64;
            os.nvdata_size = Some(vfs.f_blocks as u64 * unit);
            os.nvdata_available = Some(vfs.f_bavail as u64 * unit);
        }
    }

    // The phones have nine partitions; the cap bounds a strange host.
    for n in 0..16 {
        let dir = PathBuf::from(format!("/sys/class/mtd/mtd{n}"));
        let Some(name) = read(&format!("/sys/class/mtd/mtd{n}/name")) else {
            break;
        };
        os.mtd.push(Mtd {
            name,
            ecc_corrected: number(&dir.join("corrected_bits")),
            ecc_failures: number(&dir.join("ecc_failures")),
            bad_blocks: number(&dir.join("bad_blocks")),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meminfo_lines() {
        let text = "MemTotal:         115200 kB\nMemFree:           20480 kB\nMemAvailable:      61440 kB\n";
        assert_eq!(meminfo(text, "MemTotal"), Some(115_200 * 1024));
        assert_eq!(meminfo(text, "MemAvailable"), Some(61_440 * 1024));
        assert_eq!(meminfo(text, "Mem"), None);
        assert_eq!(meminfo(text, "SwapTotal"), None);
    }

    #[test]
    fn kernel_decimals() {
        assert_eq!(milli("566001.07"), Some(566_001_070));
        assert_eq!(milli("0.98"), Some(980));
        assert_eq!(milli("12"), Some(12_000));
        assert_eq!(milli("3.5"), Some(3_500));
        assert_eq!(milli("1.2345"), Some(1_230));
        assert_eq!(milli("x.1"), None);
        assert_eq!(milli("1.x"), None);
    }

    #[test]
    fn os_figures_on_this_machine() {
        let mut os = Scrape::default();
        read_os(&mut os, Path::new("/"));
        assert!(os.uptime_ms.unwrap() > 0);
        assert!(os.process_resident.unwrap() > 0);
        assert!(os.process_threads.unwrap() >= 1);
        assert!(os.process_open_fds.unwrap() >= 3);
        assert!(os.memory_total.unwrap() > 0);
        assert!(os.nvdata_size.unwrap() > 0);
        assert!(os.process_cpu_ms.is_some() && os.process_start_time_ms.is_some());
    }
}
