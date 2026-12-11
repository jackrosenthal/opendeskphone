//! `GET /metrics`: a Prometheus scrape endpoint, shared by Open Desk Phone
//! and odp-smol.  A firmware fills a [`Scrape`] with what it can measure
//! and serves [`render`]'s text.
//!
//! The endpoint is served **without authentication**, so that a stock
//! Prometheus can scrape the device with no credentials.  It is on by
//! default ([`ENABLED_BY_DEFAULT`]) and can be switched off (`metrics_enabled`
//! in the settings, or `opendeskphone_metrics_enabled` from provisioning on
//! the desk phones; it then answers 404), independently of whether web
//! configuration is enabled.  For that reason it carries nothing that
//! identifies a person or a peer: no names, numbers, SIP identities, host
//! names, addresses, key or token material, or free-form text.  Labels are
//! the firmware version, the model, and small fixed vocabularies
//! (subsystem, port, account index, state names, flash partition names).
//!
//! The body is OpenMetrics text.  A scraper that asks for
//! `application/openmetrics-text` gets that media type; anything else (a
//! browser, `curl`) gets the same body as `text/plain; version=0.0.4`, which
//! the classic parser also accepts ([`content_type`]).
//!
//! Cost is bounded for an open endpoint: every value is read when a scrape
//! arrives, the set of series is fixed (a few hundred lines, under 20 KiB at
//! most), and a [`Cache`] reuses the rendered body for [`MIN_INTERVAL_MS`],
//! so however many requests arrive, the device renders at most once a
//! second.  The only state kept between scrapes is the [`CallCounters`] and
//! the [`Rtp`] totals.
//!
//! # Metrics
//!
//! A family whose value a device cannot measure is left out, never
//! reported as zero.
//!
//! | Name | Type | Labels |
//! | --- | --- | --- |
//! | `opendeskphone_build_info` | gauge (1) | `version`, `model` |
//! | `opendeskphone_system_uptime_seconds` | gauge | |
//! | `opendeskphone_system_phase` | gauge (0/1) | `phase` |
//! | `opendeskphone_time_synced` | gauge (0/1) | |
//! | `opendeskphone_healthy` | gauge (0/1) | |
//! | `opendeskphone_subsystem_health` | gauge (0/1) | `subsystem`, `status` |
//! | `opendeskphone_subsystem_heartbeat_age_seconds` | gauge | `subsystem` |
//! | `opendeskphone_network_phase` | gauge (0/1) | `phase` |
//! | `opendeskphone_network_link_up` | gauge (0/1) | `port` |
//! | `opendeskphone_network_link_speed_bytes` | gauge (bytes per second) | `port` |
//! | `opendeskphone_network_link_full_duplex` | gauge (0/1) | `port` |
//! | `opendeskphone_network_address_present` | gauge (0/1) | `family` |
//! | `opendeskphone_network_dhcp_lease_remaining_seconds` | gauge | |
//! | `opendeskphone_ntp_last_sync_age_seconds` | gauge | |
//! | `opendeskphone_accounts` | gauge | |
//! | `opendeskphone_account_registration` | gauge (0/1) | `account`, `state` |
//! | `opendeskphone_account_registration_expires_seconds` | gauge | `account` |
//! | `opendeskphone_calls_active` | gauge | `state` |
//! | `opendeskphone_calls_total` | counter | `direction`, `cause` |
//! | `opendeskphone_rtp_received_packets_total` | counter | |
//! | `opendeskphone_rtp_sent_packets_total` | counter | |
//! | `opendeskphone_rtp_lost_packets_total` | counter | |
//! | `opendeskphone_rtp_jitter_seconds` | gauge (worst live call) | |
//! | `opendeskphone_events_lost_total` | counter | |
//! | `opendeskphone_dsp_status` | gauge (0/1) | `status` |
//! | `opendeskphone_provisioning_phase` | gauge (0/1) | `phase` |
//! | `opendeskphone_provisioning_attached` | gauge (0/1) | |
//! | `opendeskphone_provisioning_last_success_timestamp_seconds` | gauge | |
//! | `opendeskphone_config_generation` | gauge | |
//! | `opendeskphone_config_restart_needed` | gauge (0/1) | |
//! | `opendeskphone_config_error` | gauge (0/1) | |
//! | `opendeskphone_firmware_running_bank` | gauge (0/1) | `bank` |
//! | `opendeskphone_firmware_update_phase` | gauge (0/1) | `phase` |
//! | `opendeskphone_firmware_trial` | gauge (0/1) | `state` |
//! | `opendeskphone_apps_installed`, `opendeskphone_apps_running` | gauge | |
//! | `opendeskphone_ssh_listening` | gauge (0/1) | |
//! | `opendeskphone_web_sessions`, `opendeskphone_web_shells` | gauge | |
//! | `opendeskphone_log_lines_total` | counter | |
//! | `opendeskphone_memory_total_bytes`, `_available_bytes`, `_free_bytes` | gauge | |
//! | `opendeskphone_load_average` | gauge | `window` |
//! | `opendeskphone_nvdata_size_bytes`, `opendeskphone_nvdata_available_bytes` | gauge | |
//! | `opendeskphone_mtd_ecc_corrected_total`, `opendeskphone_mtd_ecc_failures_total` | counter | `partition` |
//! | `opendeskphone_mtd_bad_blocks` | gauge | `partition` |
//! | `process_resident_memory_bytes`, `process_virtual_memory_bytes` | gauge | |
//! | `process_cpu_seconds_total` | counter | |
//! | `process_threads`, `process_open_fds` | gauge | |
//! | `process_start_time_seconds` | gauge | |
//!
//! The `process_*` names are the ones every Prometheus client library uses,
//! so stock dashboards work.  Call and RTP counters start at zero when the
//! firmware starts.  RTP counters grow when a call ends, by that call's
//! totals.

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::{self, Write as _};

use opendeskphone_sip_core::call::{self as sip, CallEvent, CallId};
use opendeskphone_state as st;

/// A rendered body is reused for this long, which caps the work that
/// requests from the network can cause.
pub const MIN_INTERVAL_MS: u64 = 1000;

/// Whether the endpoint is on when no setting says otherwise.
pub const ENABLED_BY_DEFAULT: bool = true;

const OPENMETRICS: &str = "application/openmetrics-text; version=1.0.0; charset=utf-8";
const TEXT: &str = "text/plain; version=0.0.4; charset=utf-8";

/// The `Content-Type` of the body for a request's `Accept` header.
pub fn content_type(accept: Option<&str>) -> &'static str {
    if accept.is_some_and(|v| v.contains("application/openmetrics-text")) {
        OPENMETRICS
    } else {
        TEXT
    }
}

/// The last rendered body, reused for [`MIN_INTERVAL_MS`].  Times are
/// milliseconds on any monotonic clock the caller keeps.
pub struct Cache<T> {
    last: Option<(u64, T)>,
}

impl<T> Default for Cache<T> {
    fn default() -> Self {
        Cache { last: None }
    }
}

impl<T: Clone> Cache<T> {
    /// The body stored within the last [`MIN_INTERVAL_MS`], if any.
    pub fn fresh(&self, now_ms: u64) -> Option<T> {
        self.last
            .as_ref()
            .filter(|(at, _)| now_ms.saturating_sub(*at) < MIN_INTERVAL_MS)
            .map(|(_, body)| body.clone())
    }

    pub fn store(&mut self, now_ms: u64, body: T) {
        self.last = Some((now_ms, body));
    }
}

// ----------------------------------------------------------- vocabularies

macro_rules! vocabulary {
    ($(#[$meta:meta])* $name:ident { $($variant:ident = $label:literal,)* }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum $name {
            $($variant,)*
        }

        #[allow(dead_code)]
        impl $name {
            const ALL: &[$name] = &[$($name::$variant,)*];

            fn label(self) -> &'static str {
                match self {
                    $($name::$variant => $label,)*
                }
            }
        }
    };
}

vocabulary!(
    /// Where the firmware is in its life.
    SystemPhase {
        Starting = "starting",
        NetworkWait = "network_wait",
        Provisioning = "provisioning",
        Running = "running",
        Recovery = "recovery",
        ShuttingDown = "shutting_down",
    }
);

vocabulary!(Subsystem {
    Core = "core",
    Config = "config",
    Net = "net",
    Sip = "sip",
    Media = "media",
    Dpma = "dpma",
    Ui = "ui",
    Apps = "apps",
    Web = "web",
    Ssh = "ssh",
    Update = "update",
});

vocabulary!(Health {
    Stopped = "stopped",
    Starting = "starting",
    Ok = "ok",
    Degraded = "degraded",
    Failed = "failed",
});

vocabulary!(NetPhase {
    Down = "down",
    Configuring = "configuring",
    Up = "up",
    Failed = "failed",
});

vocabulary!(
    /// An Ethernet jack: the network (`Lan`), or the one bridged to it for
    /// a computer (`Pc`).
    Port {
        Lan = "lan",
        Pc = "pc",
    }
);

vocabulary!(Registration {
    Disabled = "disabled",
    Unregistered = "unregistered",
    Registering = "registering",
    Registered = "registered",
    Failed = "failed",
});

vocabulary!(
    /// A call in progress: `Setup` until the far end alerts or answers an
    /// outgoing call, `Ringing` for an incoming call not yet answered.
    CallState {
        Setup = "setup",
        Ringing = "ringing",
        Active = "active",
        Held = "held",
    }
);

vocabulary!(Direction {
    Incoming = "incoming",
    Outgoing = "outgoing",
});

vocabulary!(
    /// Why a call ended.  `Rejected`: we declined an incoming call.
    /// `Canceled`: the caller gave up.  `Failed`: a SIP failure response
    /// other than busy or no answer.  `Error`: a transport or media
    /// failure.
    EndCause {
        LocalHangup = "local_hangup",
        RemoteHangup = "remote_hangup",
        Rejected = "rejected",
        Canceled = "canceled",
        AnsweredElsewhere = "answered_elsewhere",
        Busy = "busy",
        NoAnswer = "no_answer",
        Transferred = "transferred",
        Failed = "failed",
        Error = "error",
    }
);

vocabulary!(DspStatus {
    NotStarted = "not_started",
    Starting = "starting",
    Running = "running",
    Failed = "failed",
});

vocabulary!(ProvisionPhase {
    Idle = "idle",
    Discovering = "discovering",
    AwaitingServer = "awaiting_server",
    Handshaking = "handshaking",
    AwaitingUser = "awaiting_user",
    FetchingConfig = "fetching_config",
    Applying = "applying",
    Provisioned = "provisioned",
    Standalone = "standalone",
    Failed = "failed",
});

vocabulary!(
    /// A firmware slot of an A/B pair.
    Bank {
        A = "a",
        B = "b",
    }
);

vocabulary!(UpdatePhase {
    Idle = "idle",
    Receiving = "receiving",
    Checking = "checking",
    Erasing = "erasing",
    WritingKernel = "writing_kernel",
    WritingRootfs = "writing_rootfs",
    Verifying = "verifying",
    Committing = "committing",
    Complete = "complete",
    Failed = "failed",
});

vocabulary!(
    /// After an update: `Pending` until the new firmware is confirmed;
    /// `RolledBack` when the device went back to the older firmware.
    Trial {
        None = "none",
        Pending = "pending",
        RolledBack = "rolled_back",
    }
);

// ------------------------------------------------------------------ input

/// Ended calls, counted as they end.
#[derive(Clone, Debug, Default)]
pub struct CallCounters {
    ended: [[u64; EndCause::ALL.len()]; Direction::ALL.len()],
}

impl CallCounters {
    pub fn record(&mut self, direction: Direction, cause: EndCause) {
        self.ended[direction as usize][cause as usize] += 1;
    }
}

/// RTP packet totals of ended calls.
#[derive(Clone, Copy, Debug, Default)]
pub struct Rtp {
    pub received: u64,
    pub sent: u64,
    pub lost: u64,
}

/// Counts calls as they end, from a user agent's events, for a firmware
/// without a state store to count them from.
#[derive(Debug, Default)]
pub struct CallTally {
    /// The calls in progress that are incoming or answered.
    seen: Vec<CallSeen>,
    pub ended: CallCounters,
}

#[derive(Debug)]
struct CallSeen {
    id: CallId,
    incoming: bool,
    answered: bool,
}

impl CallTally {
    pub fn incoming(&mut self, id: CallId) {
        self.seen.push(CallSeen {
            id,
            incoming: true,
            answered: false,
        });
    }

    /// Notes our answer of an incoming call.
    pub fn answered(&mut self, id: CallId) {
        if let Some(c) = self.seen.iter_mut().find(|c| c.id == id) {
            c.answered = true;
        }
    }

    /// Counts a call we hung up or rejected.
    pub fn hung_up(&mut self, id: CallId) {
        let seen = self.take(id);
        let rejected = seen.as_ref().is_some_and(|c| c.incoming && !c.answered);
        let cause = if rejected {
            EndCause::Rejected
        } else {
            EndCause::LocalHangup
        };
        self.ended.record(direction(seen.as_ref()), cause);
    }

    /// Notes an outgoing call's answer, and counts a call that ended.
    pub fn event(&mut self, id: CallId, ev: &CallEvent) {
        match ev {
            CallEvent::Answered { .. } => {
                if !self.seen.iter().any(|c| c.id == id) {
                    self.seen.push(CallSeen {
                        id,
                        incoming: false,
                        answered: true,
                    });
                }
            }
            CallEvent::Ended(cause) => {
                let seen = self.take(id);
                self.ended
                    .record(direction(seen.as_ref()), end_cause(cause));
            }
            _ => {}
        }
    }

    fn take(&mut self, id: CallId) -> Option<CallSeen> {
        let at = self.seen.iter().position(|c| c.id == id)?;
        Some(self.seen.swap_remove(at))
    }
}

fn direction(seen: Option<&CallSeen>) -> Direction {
    if seen.is_some_and(|c| c.incoming) {
        Direction::Incoming
    } else {
        Direction::Outgoing
    }
}

fn end_cause(cause: &sip::EndCause) -> EndCause {
    use sip::EndCause as S;
    match cause {
        S::LocalHangup => EndCause::LocalHangup,
        S::RemoteHangup => EndCause::RemoteHangup,
        S::Rejected => EndCause::Rejected,
        S::Canceled {
            answered_elsewhere: false,
        } => EndCause::Canceled,
        S::Canceled {
            answered_elsewhere: true,
        } => EndCause::AnsweredElsewhere,
        S::Busy => EndCause::Busy,
        S::NoAnswer => EndCause::NoAnswer,
        S::Transferred => EndCause::Transferred,
        S::Failed { .. } => EndCause::Failed,
        S::Error(_) => EndCause::Error,
    }
}

#[derive(Clone, Copy, Debug)]
pub struct SubsystemState {
    pub subsystem: Subsystem,
    pub health: Health,
    /// Since the subsystem last reported in, when it has.
    pub heartbeat_age_ms: Option<u64>,
}

#[derive(Clone, Copy, Debug)]
pub struct Link {
    pub port: Port,
    pub up: bool,
    /// Negotiated, in Mb/s.
    pub speed_mbps: Option<u32>,
    pub full_duplex: Option<bool>,
}

#[derive(Clone, Copy, Debug)]
pub struct Account {
    /// The account's index in the configuration.
    pub index: u32,
    pub registration: Registration,
    /// Until a current registration expires.
    pub expires_in_ms: Option<u64>,
}

#[derive(Clone, Copy, Debug)]
pub struct Firmware {
    /// `None` when running neither bank, e.g., a recovery image.
    pub running_bank: Option<Bank>,
    pub update: UpdatePhase,
    pub trial: Trial,
}

/// A flash partition's error counters.
#[derive(Clone, Debug)]
pub struct Mtd {
    /// Reduced to a plain label by [`render`].
    pub name: String,
    pub ecc_corrected: Option<u64>,
    pub ecc_failures: Option<u64>,
    pub bad_blocks: Option<u64>,
}

/// Everything one scrape reports.  `None` (or an empty list) leaves the
/// family out.  Durations and fractional figures are in thousandths.
#[derive(Clone, Debug, Default)]
pub struct Scrape {
    pub version: String,
    pub model: String,
    pub uptime_ms: Option<u64>,
    pub phase: Option<SystemPhase>,
    pub time_synced: Option<bool>,
    pub healthy: Option<bool>,
    pub subsystems: Vec<SubsystemState>,
    pub network_phase: Option<NetPhase>,
    pub links: Vec<Link>,
    pub ipv4_address: Option<bool>,
    pub ipv6_address: Option<bool>,
    pub dhcp_lease_remaining_ms: Option<u64>,
    pub ntp_sync_age_ms: Option<u64>,
    pub accounts: Option<Vec<Account>>,
    /// One entry per call in progress.
    pub calls: Option<Vec<CallState>>,
    pub calls_ended: Option<CallCounters>,
    pub rtp: Option<Rtp>,
    /// The worst receive jitter among calls in progress, in milliseconds.
    pub rtp_jitter_ms: Option<u64>,
    pub events_lost: Option<u64>,
    pub dsp: Option<DspStatus>,
    pub provisioning_phase: Option<ProvisionPhase>,
    pub provisioning_attached: Option<bool>,
    /// Seconds since 1970.
    pub provisioning_last_success: Option<u64>,
    pub config_generation: Option<u64>,
    pub config_restart_needed: Option<bool>,
    pub config_error: Option<bool>,
    pub firmware: Option<Firmware>,
    pub apps_installed: Option<u64>,
    pub apps_running: Option<u64>,
    pub ssh_listening: Option<bool>,
    pub web_sessions: Option<u64>,
    pub web_shells: Option<u64>,
    pub log_lines: Option<u64>,
    pub memory_total: Option<u64>,
    pub memory_available: Option<u64>,
    pub memory_free: Option<u64>,
    /// Over 1, 5, and 15 minutes, in thousandths.
    pub load_milli: Option<[u64; 3]>,
    pub nvdata_size: Option<u64>,
    pub nvdata_available: Option<u64>,
    pub mtd: Vec<Mtd>,
    pub process_resident: Option<u64>,
    pub process_virtual: Option<u64>,
    pub process_cpu_ms: Option<u64>,
    pub process_threads: Option<u64>,
    pub process_open_fds: Option<u64>,
    /// Seconds since 1970, in thousandths.
    pub process_start_time_ms: Option<u64>,
}

// ------------------------------------------------------------ from state

pub fn system_phase(p: st::Phase) -> SystemPhase {
    match p {
        st::Phase::Starting => SystemPhase::Starting,
        st::Phase::NetworkWait => SystemPhase::NetworkWait,
        st::Phase::Provisioning => SystemPhase::Provisioning,
        st::Phase::Running => SystemPhase::Running,
        st::Phase::Recovery => SystemPhase::Recovery,
        st::Phase::ShuttingDown => SystemPhase::ShuttingDown,
    }
}

pub fn provision_phase(p: &st::ProvisionPhase) -> ProvisionPhase {
    match p {
        st::ProvisionPhase::Idle => ProvisionPhase::Idle,
        st::ProvisionPhase::Discovering => ProvisionPhase::Discovering,
        st::ProvisionPhase::AwaitingServer => ProvisionPhase::AwaitingServer,
        st::ProvisionPhase::Handshaking => ProvisionPhase::Handshaking,
        st::ProvisionPhase::AwaitingUser => ProvisionPhase::AwaitingUser,
        st::ProvisionPhase::FetchingConfig => ProvisionPhase::FetchingConfig,
        st::ProvisionPhase::Applying => ProvisionPhase::Applying,
        st::ProvisionPhase::Provisioned => ProvisionPhase::Provisioned,
        st::ProvisionPhase::Standalone => ProvisionPhase::Standalone,
        st::ProvisionPhase::Failed { .. } => ProvisionPhase::Failed,
    }
}

/// The accounts' registrations; `now` is [`st::clock::mono_ms`].
pub fn accounts(a: &st::Accounts, now: u64) -> Vec<Account> {
    a.accounts
        .iter()
        .map(|a| Account {
            index: a.id.0.into(),
            registration: match a.registration {
                st::Registration::Disabled => Registration::Disabled,
                st::Registration::Unregistered => Registration::Unregistered,
                st::Registration::Registering => Registration::Registering,
                st::Registration::Registered { .. } => Registration::Registered,
                st::Registration::Failed { .. } => Registration::Failed,
            },
            expires_in_ms: match a.registration {
                st::Registration::Registered {
                    expires_mono_ms, ..
                } => Some(expires_mono_ms.saturating_sub(now)),
                _ => None,
            },
        })
        .collect()
}

pub fn firmware(u: &st::Update) -> Firmware {
    Firmware {
        running_bank: u.running_bank.map(|b| match b {
            st::Bank::A => Bank::A,
            st::Bank::B => Bank::B,
        }),
        update: match u.phase {
            st::UpdatePhase::Idle => UpdatePhase::Idle,
            st::UpdatePhase::Receiving { .. } => UpdatePhase::Receiving,
            st::UpdatePhase::Checking => UpdatePhase::Checking,
            st::UpdatePhase::Erasing { .. } => UpdatePhase::Erasing,
            st::UpdatePhase::WritingKernel { .. } => UpdatePhase::WritingKernel,
            st::UpdatePhase::WritingRootfs { .. } => UpdatePhase::WritingRootfs,
            st::UpdatePhase::Verifying { .. } => UpdatePhase::Verifying,
            st::UpdatePhase::Committing => UpdatePhase::Committing,
            st::UpdatePhase::Complete => UpdatePhase::Complete,
            st::UpdatePhase::Failed(_) => UpdatePhase::Failed,
        },
        trial: match u.trial {
            st::TrialBoot::None => Trial::None,
            st::TrialBoot::Pending { .. } => Trial::Pending,
            st::TrialBoot::RolledBack { .. } => Trial::RolledBack,
        },
    }
}

// --------------------------------------------------------------- encoding

/// A value in thousandths, written as a decimal.
struct Milli(u64);

impl fmt::Display for Milli {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (whole, mut frac) = (self.0 / 1000, self.0 % 1000);
        if frac == 0 {
            return write!(f, "{whole}");
        }
        let mut digits = 3;
        while frac % 10 == 0 {
            frac /= 10;
            digits -= 1;
        }
        write!(f, "{whole}.{frac:0digits$}")
    }
}

/// A flash partition name as a label value: the names come from the boot
/// loader, so they are kept to a plain, short vocabulary.
fn partition_label(name: &str) -> String {
    name.trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        .take(24)
        .collect()
}

type Labels<'a> = &'a [(&'static str, &'a str)];

/// Writes one metric family; the `# HELP` and `# TYPE` lines go out with
/// the first sample, so a family without samples is left out.
struct Family<'o> {
    out: &'o mut String,
    name: &'static str,
    help: &'static str,
    counter: bool,
    started: bool,
}

impl Family<'_> {
    fn put(&mut self, labels: Labels<'_>, value: impl fmt::Display) -> fmt::Result {
        let out = &mut *self.out;
        if !self.started {
            self.started = true;
            let kind = if self.counter { "counter" } else { "gauge" };
            writeln!(out, "# HELP {} {}", self.name, self.help)?;
            writeln!(out, "# TYPE {} {kind}", self.name)?;
        }
        out.push_str(self.name);
        if self.counter {
            out.push_str("_total");
        }
        for (i, (key, value)) in labels.iter().enumerate() {
            out.push(if i == 0 { '{' } else { ',' });
            out.push_str(key);
            out.push_str("=\"");
            for c in value.chars() {
                match c {
                    '\\' => out.push_str("\\\\"),
                    '"' => out.push_str("\\\""),
                    '\n' => out.push_str("\\n"),
                    c => out.push(c),
                }
            }
            out.push('"');
        }
        if !labels.is_empty() {
            out.push('}');
        }
        writeln!(out, " {value}")
    }

    fn int(&mut self, labels: Labels<'_>, value: u64) -> fmt::Result {
        self.put(labels, value)
    }

    fn milli(&mut self, labels: Labels<'_>, value: u64) -> fmt::Result {
        self.put(labels, Milli(value))
    }

    fn flag(&mut self, labels: Labels<'_>, value: bool) -> fmt::Result {
        self.put(labels, u8::from(value))
    }

    /// One 0/1 series per member of a vocabulary.
    fn one_of<V: Copy + PartialEq>(
        &mut self,
        fixed: Labels<'_>,
        key: &'static str,
        all: &[V],
        label: fn(V) -> &'static str,
        current: V,
    ) -> fmt::Result {
        for v in all {
            let mut labels: Vec<(&'static str, &str)> = fixed.to_vec();
            labels.push((key, label(*v)));
            self.flag(&labels, *v == current)?;
        }
        Ok(())
    }
}

struct Encoder {
    out: String,
}

impl Encoder {
    fn family(&mut self, name: &'static str, help: &'static str, counter: bool) -> Family<'_> {
        Family {
            out: &mut self.out,
            name,
            help,
            counter,
            started: false,
        }
    }

    fn gauge(&mut self, name: &'static str, help: &'static str) -> Family<'_> {
        self.family(name, help, false)
    }

    /// `name` is given without `_total`, which the samples carry.
    fn counter(&mut self, name: &'static str, help: &'static str) -> Family<'_> {
        self.family(name, help, true)
    }
}

/// The exposition text of `s`.
pub fn render(s: &Scrape) -> String {
    let mut e = Encoder {
        out: String::with_capacity(16 << 10),
    };
    // Writing to a `String` cannot fail.
    let _ = encode(&mut e, s);
    e.out.push_str("# EOF\n");
    e.out
}

fn encode(e: &mut Encoder, s: &Scrape) -> fmt::Result {
    // ----------------------------------------------------------- system
    e.gauge(
        "opendeskphone_build_info",
        "Firmware version and phone model",
    )
    .int(&[("version", &s.version), ("model", &s.model)], 1)?;
    if let Some(v) = s.uptime_ms {
        e.gauge(
            "opendeskphone_system_uptime_seconds",
            "Time since the kernel started",
        )
        .milli(&[], v)?;
    }
    if let Some(v) = s.phase {
        e.gauge(
            "opendeskphone_system_phase",
            "Where the firmware is in its life",
        )
        .one_of(&[], "phase", SystemPhase::ALL, SystemPhase::label, v)?;
    }
    if let Some(v) = s.time_synced {
        e.gauge(
            "opendeskphone_time_synced",
            "The clock has been set from a time server",
        )
        .flag(&[], v)?;
    }

    // ----------------------------------------------------------- health
    if let Some(v) = s.healthy {
        e.gauge(
            "opendeskphone_healthy",
            "The firmware has declared itself healthy",
        )
        .flag(&[], v)?;
    }
    {
        let mut f = e.gauge(
            "opendeskphone_subsystem_health",
            "Declared status of each subsystem",
        );
        for sub in &s.subsystems {
            f.one_of(
                &[("subsystem", sub.subsystem.label())],
                "status",
                Health::ALL,
                Health::label,
                sub.health,
            )?;
        }
    }
    {
        let mut f = e.gauge(
            "opendeskphone_subsystem_heartbeat_age_seconds",
            "Time since each subsystem last reported in",
        );
        for sub in &s.subsystems {
            if let Some(age) = sub.heartbeat_age_ms {
                f.milli(&[("subsystem", sub.subsystem.label())], age)?;
            }
        }
    }

    // ---------------------------------------------------------- network
    if let Some(v) = s.network_phase {
        e.gauge(
            "opendeskphone_network_phase",
            "State of the network connection",
        )
        .one_of(&[], "phase", NetPhase::ALL, NetPhase::label, v)?;
    }
    {
        let mut f = e.gauge(
            "opendeskphone_network_link_up",
            "Ethernet link state of each jack",
        );
        for l in &s.links {
            f.flag(&[("port", l.port.label())], l.up)?;
        }
    }
    {
        let mut f = e.gauge(
            "opendeskphone_network_link_speed_bytes",
            "Negotiated link speed in bytes per second",
        );
        for l in &s.links {
            if let Some(mbps) = l.speed_mbps {
                f.int(&[("port", l.port.label())], u64::from(mbps) * 125_000)?;
            }
        }
    }
    {
        let mut f = e.gauge(
            "opendeskphone_network_link_full_duplex",
            "The link is full duplex",
        );
        for l in &s.links {
            if let Some(fd) = l.full_duplex {
                f.flag(&[("port", l.port.label())], l.up && fd)?;
            }
        }
    }
    {
        let mut f = e.gauge(
            "opendeskphone_network_address_present",
            "The phone has an address of this family",
        );
        for (family, present) in [("ipv4", s.ipv4_address), ("ipv6", s.ipv6_address)] {
            if let Some(present) = present {
                f.flag(&[("family", family)], present)?;
            }
        }
    }
    if let Some(v) = s.dhcp_lease_remaining_ms {
        e.gauge(
            "opendeskphone_network_dhcp_lease_remaining_seconds",
            "Time left on the DHCP lease",
        )
        .milli(&[], v)?;
    }
    if let Some(v) = s.ntp_sync_age_ms {
        e.gauge(
            "opendeskphone_ntp_last_sync_age_seconds",
            "Time since the last answer from a time server",
        )
        .milli(&[], v)?;
    }

    // --------------------------------------------------------- accounts
    if let Some(accounts) = &s.accounts {
        e.gauge("opendeskphone_accounts", "Configured SIP accounts")
            .int(&[], accounts.len() as u64)?;
        let mut f = e.gauge(
            "opendeskphone_account_registration",
            "Registration state of each SIP account, by account index",
        );
        for a in accounts {
            let index = alloc::format!("{}", a.index);
            f.one_of(
                &[("account", &index)],
                "state",
                Registration::ALL,
                Registration::label,
                a.registration,
            )?;
        }
        let mut f = e.gauge(
            "opendeskphone_account_registration_expires_seconds",
            "Time until each account's registration expires",
        );
        for a in accounts {
            if let Some(ms) = a.expires_in_ms {
                f.milli(&[("account", &alloc::format!("{}", a.index))], ms)?;
            }
        }
    }

    // ------------------------------------------------------------ calls
    if let Some(calls) = &s.calls {
        let mut f = e.gauge("opendeskphone_calls_active", "Calls in progress");
        for state in CallState::ALL {
            let n = calls.iter().filter(|c| *c == state).count();
            f.int(&[("state", state.label())], n as u64)?;
        }
    }
    if let Some(c) = &s.calls_ended {
        let mut f = e.counter(
            "opendeskphone_calls",
            "Calls ended since the firmware started",
        );
        for direction in Direction::ALL {
            for cause in EndCause::ALL {
                f.int(
                    &[("direction", direction.label()), ("cause", cause.label())],
                    c.ended[*direction as usize][*cause as usize],
                )?;
            }
        }
    }
    if let Some(rtp) = s.rtp {
        e.counter(
            "opendeskphone_rtp_received_packets",
            "RTP packets received in ended calls",
        )
        .int(&[], rtp.received)?;
        e.counter(
            "opendeskphone_rtp_sent_packets",
            "RTP packets sent in ended calls",
        )
        .int(&[], rtp.sent)?;
        e.counter(
            "opendeskphone_rtp_lost_packets",
            "RTP packets lost in ended calls",
        )
        .int(&[], rtp.lost)?;
    }
    if let Some(v) = s.rtp_jitter_ms {
        e.gauge(
            "opendeskphone_rtp_jitter_seconds",
            "Worst receive jitter among calls in progress",
        )
        .milli(&[], v)?;
    }
    if let Some(v) = s.events_lost {
        e.counter(
            "opendeskphone_events_lost",
            "Events the call counters missed",
        )
        .int(&[], v)?;
    }
    if let Some(v) = s.dsp {
        e.gauge("opendeskphone_dsp_status", "State of the voice DSP")
            .one_of(&[], "status", DspStatus::ALL, DspStatus::label, v)?;
    }

    // ----------------------------------------------------- provisioning
    if let Some(v) = s.provisioning_phase {
        e.gauge("opendeskphone_provisioning_phase", "State of provisioning")
            .one_of(&[], "phase", ProvisionPhase::ALL, ProvisionPhase::label, v)?;
    }
    if let Some(v) = s.provisioning_attached {
        e.gauge(
            "opendeskphone_provisioning_attached",
            "The provisioning session is up",
        )
        .flag(&[], v)?;
    }
    if let Some(v) = s.provisioning_last_success {
        e.gauge(
            "opendeskphone_provisioning_last_success_timestamp_seconds",
            "When provisioning last succeeded",
        )
        .int(&[], v)?;
    }

    // ----------------------------------------------- configuration, flash
    if let Some(v) = s.config_generation {
        e.gauge(
            "opendeskphone_config_generation",
            "Configuration merges since the firmware started",
        )
        .int(&[], v)?;
    }
    if let Some(v) = s.config_restart_needed {
        e.gauge(
            "opendeskphone_config_restart_needed",
            "A setting changed that needs a restart",
        )
        .flag(&[], v)?;
    }
    if let Some(v) = s.config_error {
        e.gauge(
            "opendeskphone_config_error",
            "The last configuration merge failed",
        )
        .flag(&[], v)?;
    }
    if let Some(fw) = s.firmware {
        let mut f = e.gauge(
            "opendeskphone_firmware_running_bank",
            "The flash bank the phone booted from",
        );
        for bank in Bank::ALL {
            f.flag(&[("bank", bank.label())], fw.running_bank == Some(*bank))?;
        }
        e.gauge(
            "opendeskphone_firmware_update_phase",
            "State of a firmware update",
        )
        .one_of(
            &[],
            "phase",
            UpdatePhase::ALL,
            UpdatePhase::label,
            fw.update,
        )?;
        e.gauge(
            "opendeskphone_firmware_trial",
            "Trial-boot state after an update",
        )
        .one_of(&[], "state", Trial::ALL, Trial::label, fw.trial)?;
    }

    // ---------------------------------------------------- apps, access
    if let Some(v) = s.apps_installed {
        e.gauge("opendeskphone_apps_installed", "Installed phone apps")
            .int(&[], v)?;
    }
    if let Some(v) = s.apps_running {
        e.gauge("opendeskphone_apps_running", "Running phone apps")
            .int(&[], v)?;
    }
    if let Some(v) = s.ssh_listening {
        e.gauge(
            "opendeskphone_ssh_listening",
            "The SSH server is accepting connections",
        )
        .flag(&[], v)?;
    }
    if let Some(v) = s.web_sessions {
        e.gauge("opendeskphone_web_sessions", "Logged-in web sessions")
            .int(&[], v)?;
    }
    if let Some(v) = s.web_shells {
        e.gauge("opendeskphone_web_shells", "Open web terminals")
            .int(&[], v)?;
    }
    if let Some(v) = s.log_lines {
        e.counter(
            "opendeskphone_log_lines",
            "Lines written to the log since the firmware started",
        )
        .int(&[], v)?;
    }

    // ----------------------------------------------------------- memory
    if let Some(v) = s.memory_total {
        e.gauge("opendeskphone_memory_total_bytes", "Usable RAM")
            .int(&[], v)?;
    }
    if let Some(v) = s.memory_available {
        e.gauge(
            "opendeskphone_memory_available_bytes",
            "RAM available without swapping",
        )
        .int(&[], v)?;
    }
    if let Some(v) = s.memory_free {
        e.gauge("opendeskphone_memory_free_bytes", "Unused RAM")
            .int(&[], v)?;
    }
    if let Some(load) = s.load_milli {
        let mut f = e.gauge("opendeskphone_load_average", "System load average");
        for (window, v) in ["1m", "5m", "15m"].into_iter().zip(load) {
            f.milli(&[("window", window)], v)?;
        }
    }
    if let Some(v) = s.nvdata_size {
        e.gauge(
            "opendeskphone_nvdata_size_bytes",
            "Size of the settings file system",
        )
        .int(&[], v)?;
    }
    if let Some(v) = s.nvdata_available {
        e.gauge(
            "opendeskphone_nvdata_available_bytes",
            "Free space in the settings file system",
        )
        .int(&[], v)?;
    }
    let partitions: Vec<String> = s.mtd.iter().map(|m| partition_label(&m.name)).collect();
    {
        let mut f = e.counter(
            "opendeskphone_mtd_ecc_corrected",
            "Flash bit errors corrected, by partition",
        );
        for (m, name) in s.mtd.iter().zip(&partitions) {
            if let Some(v) = m.ecc_corrected {
                f.int(&[("partition", name)], v)?;
            }
        }
    }
    {
        let mut f = e.counter(
            "opendeskphone_mtd_ecc_failures",
            "Flash reads with uncorrectable errors, by partition",
        );
        for (m, name) in s.mtd.iter().zip(&partitions) {
            if let Some(v) = m.ecc_failures {
                f.int(&[("partition", name)], v)?;
            }
        }
    }
    {
        let mut f = e.gauge(
            "opendeskphone_mtd_bad_blocks",
            "Bad flash blocks, by partition",
        );
        for (m, name) in s.mtd.iter().zip(&partitions) {
            if let Some(v) = m.bad_blocks {
                f.int(&[("partition", name)], v)?;
            }
        }
    }

    // ---------------------------------------------------------- process
    if let Some(v) = s.process_resident {
        e.gauge(
            "process_resident_memory_bytes",
            "Resident memory of the firmware process",
        )
        .int(&[], v)?;
    }
    if let Some(v) = s.process_virtual {
        e.gauge(
            "process_virtual_memory_bytes",
            "Virtual memory of the firmware process",
        )
        .int(&[], v)?;
    }
    if let Some(v) = s.process_cpu_ms {
        e.counter(
            "process_cpu_seconds",
            "CPU time used by the firmware process",
        )
        .milli(&[], v)?;
    }
    if let Some(v) = s.process_threads {
        e.gauge("process_threads", "Threads in the firmware process")
            .int(&[], v)?;
    }
    if let Some(v) = s.process_open_fds {
        e.gauge("process_open_fds", "Open file descriptors")
            .int(&[], v)?;
    }
    if let Some(v) = s.process_start_time_ms {
        e.gauge(
            "process_start_time_seconds",
            "When the firmware process started, in Unix time",
        )
        .milli(&[], v)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;

    #[test]
    fn thousandths() {
        assert_eq!(Milli(566_001_070).to_string(), "566001.07");
        assert_eq!(Milli(12).to_string(), "0.012");
        assert_eq!(Milli(12_000).to_string(), "12");
        assert_eq!(Milli(3_500).to_string(), "3.5");
    }

    #[test]
    fn partition_names_are_plain() {
        assert_eq!(partition_label("nvdata\n"), "nvdata");
        assert_eq!(partition_label("a\"b{c}\\d e"), "abcde");
        assert_eq!(partition_label(&"x".repeat(100)).len(), 24);
    }

    #[test]
    fn label_values_are_escaped() {
        let s = Scrape {
            version: "1\"2\\3\n".into(),
            ..Default::default()
        };
        assert!(render(&s).contains(r#"version="1\"2\\3\n""#));
    }

    #[test]
    fn unmeasured_families_are_left_out() {
        let s = Scrape {
            links: alloc::vec![Link {
                port: Port::Lan,
                up: true,
                speed_mbps: None,
                full_duplex: None,
            }],
            ..Default::default()
        };
        let text = render(&s);
        assert!(text.contains("opendeskphone_network_link_up{port=\"lan\"} 1\n"));
        assert!(!text.contains("link_speed") && !text.contains("full_duplex"));
        assert!(!text.contains("subsystem_health"));
    }

    #[test]
    fn rendering_waits_out_the_interval() {
        let mut cache = Cache::default();
        assert_eq!(cache.fresh(0), None);
        cache.store(5_000, 1);
        assert_eq!(cache.fresh(5_999), Some(1));
        assert_eq!(cache.fresh(6_000), None);
    }

    #[test]
    fn negotiation() {
        assert_eq!(
            content_type(Some("application/openmetrics-text;version=1.0.0;q=0.5")),
            OPENMETRICS
        );
        assert_eq!(content_type(Some("*/*")), TEXT);
        assert_eq!(content_type(None), TEXT);
    }

    #[test]
    fn how_calls_end() {
        use Direction as D;
        use EndCause as C;
        let mut t = CallTally::default();
        let count = |t: &CallTally, d: D, c: C| t.ended.ended[d as usize][c as usize];
        t.incoming(CallId(1));
        t.hung_up(CallId(1));
        assert_eq!(count(&t, D::Incoming, C::Rejected), 1);
        t.incoming(CallId(2));
        t.answered(CallId(2));
        t.hung_up(CallId(2));
        assert_eq!(count(&t, D::Incoming, C::LocalHangup), 1);
        t.hung_up(CallId(3));
        assert_eq!(count(&t, D::Outgoing, C::LocalHangup), 1);
        let elsewhere = sip::EndCause::Canceled {
            answered_elsewhere: true,
        };
        t.incoming(CallId(4));
        t.event(CallId(4), &CallEvent::Ended(elsewhere));
        assert_eq!(count(&t, D::Incoming, C::AnsweredElsewhere), 1);
        assert!(t.seen.is_empty());
    }
}
