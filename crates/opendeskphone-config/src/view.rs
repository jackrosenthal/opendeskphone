//! A typed, read-only view of one generation of the effective
//! configuration: the board defaults, what the server provisions, and what
//! is set on the phone, resolved by [`dpma_proto::config::layers`].
//!
//! [`Config::effective`] is the resolved message; the accessors read what
//! the rest of the firmware needs out of it, with the stock vocabulary
//! where subsystems compare text.

use alloc::borrow::ToOwned;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::net::Ipv4Addr;

use buffa::{EnumValue, Enumeration};
use dpma_proto::config::layers::Resolved as Layers;
use dpma_proto::config::{self as pb, Fields as _};
use opendeskphone_tones::ToneSet;

use crate::model::Model;
use crate::settings::{
    self, IdleSoftkey, IdleSoftkeys, Resolved, SettingSource, Theme, ThemeChoice, WifiNetwork,
};

/// One generation of the configuration.  Cheap to share behind an `Arc`.
#[derive(Clone, Debug)]
pub struct Config {
    layers: Arc<Layers>,
    generation: u64,
    model: Model,
    g729_authorized: bool,
}

/// The known value of an optional enum field.
fn known<E: Enumeration + Copy>(v: &Option<EnumValue<E>>) -> Option<E> {
    v.as_ref().and_then(|e| e.as_known())
}

fn nonempty(v: &Option<String>) -> Option<String> {
    v.as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
}

/// A host's address: not unspecified, loopback, multicast, or reserved.
pub(crate) fn host_ipv4(text: &str) -> Option<Ipv4Addr> {
    let a: Ipv4Addr = text.trim().parse().ok()?;
    let first = a.octets()[0];
    (first != 0 && first != 127 && first < 224).then_some(a)
}

/// `a.b.c.d/n` for a host on a network: `n` is 1 to 30, and the address is
/// neither the network's own nor its broadcast address.
pub(crate) fn host_with_prefix(text: &str) -> Option<(Ipv4Addr, u8)> {
    let (address, prefix) = text.trim().split_once('/')?;
    let address = host_ipv4(address)?;
    let prefix: u8 = prefix.parse().ok().filter(|p| (1..=30).contains(p))?;
    let host_mask = u32::MAX >> prefix;
    let host = u32::from(address) & host_mask;
    (host != 0 && host != host_mask).then_some((address, prefix))
}

/// Wired network settings, with stock's spellings of the modes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetworkSettings {
    pub dhcp: bool,
    pub static_ip: Option<Ipv4Addr>,
    pub subnet_mask: Option<Ipv4Addr>,
    pub gateway: Option<Ipv4Addr>,
    pub dns: Vec<Ipv4Addr>,
    pub domain: Option<String>,
    pub ipv6_enabled: bool,
    pub ipv6_preferred: bool,
    pub ipv6_static: Option<String>,
    pub ipv6_mask: Option<String>,
    pub ipv6_gateway: Option<String>,
    pub disable_arping: bool,
    /// `LLDP`, `MANUAL`, or `NONE`.
    pub vlan_discovery_mode: String,
    pub vlan_id: Option<u16>,
    pub pc_vlan_id: Option<u16>,
    pub pc_qos: u8,
    /// `auto`, `10hd`, `100fd`, and so on.
    pub lan_port_mode: String,
    pub pc_port_mode: String,
    pub sip_dscp: u8,
    pub rtp_dscp: u8,
    pub sip_qos: u8,
    pub rtp_qos: u8,
    /// DSCP values to use when LLDP gives a network policy.
    pub sip_dscp_lldp: Option<u8>,
    pub rtp_dscp_lldp: Option<u8>,
    pub dot1x_passthrough: bool,
    pub dot1x_eapol_on_disconnect: bool,
}

/// A static IPv4 arrangement in effect; see [`Config::static_ipv4`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StaticIpv4 {
    pub address: Ipv4Addr,
    pub prefix_len: u8,
    pub gateway: Option<Ipv4Addr>,
    pub dns: Vec<Ipv4Addr>,
    pub domain: Option<String>,
    /// Where `network.dhcp` came from.
    pub source: SettingSource,
    /// The server locks the address: local settings have no effect.
    pub locked: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SipSettings {
    pub udp_enabled: bool,
    pub udp_port: u16,
    pub tcp_enabled: bool,
    pub tcp_port: u16,
    pub tls_allowed: bool,
    pub tls_port: u16,
    pub tls_allow_wildcard_certs: bool,
    pub allow_insecure_ssl: bool,
    /// `any`, `host`, or `none`.
    pub accept_local_calls: String,
    pub default_dial_plan: String,
    pub udp_keepalive_interval: Option<u32>,
    pub enable_check_sync: bool,
    pub send_mac_with_useragent: bool,
    pub retransmit_until_response: bool,
    pub switchvox: bool,
    pub g729_authorized: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimeSettings {
    /// IANA zone name.
    pub time_zone: String,
    /// `ntp` or `manual`.
    pub time_source: String,
    pub ntp_server: String,
    pub ntp_resync_secs: u32,
    pub ntp_prefer_option42: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogSettings {
    /// Stock vocabulary: `error`, `warning`, `information`, or `debug`.
    pub level: String,
    pub remote_enabled: bool,
    pub server: Option<String>,
    pub port: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccessSettings {
    pub web_ui_enabled: bool,
    pub ssh_enabled: bool,
    /// Whether a provisioned firmware entry is ignored (development aid;
    /// by default the server's firmware is followed, as on stock).
    pub ignore_provisioned_firmware: bool,
}

pub use opendeskphone_sip_core::Transport;

/// The primary or alternate host of an account.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Host {
    pub server: String,
    pub port: u16,
    pub transport: Transport,
    /// SRTP keyed with SDES.
    pub srtp: bool,
    /// Registration lifetime in seconds (stock default 300).
    pub reregister: u32,
    /// Seconds between registration retries (stock default 20).
    pub retry: u32,
    pub num_retries: Option<u32>,
    /// Host-specific credentials; `None` falls back to the account's.
    pub authname: Option<String>,
    pub password: Option<String>,
    pub mwi_subscription_uri: Option<String>,
    pub need_mwi_subscription: Option<bool>,
}

/// A SIP account, with stock's fallbacks applied.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Account {
    /// Position in the line keys, from 0.
    pub index: u32,
    pub account_id: String,
    pub username: String,
    /// Authentication name: `authname`, else `username`.
    pub authname: String,
    pub password: String,
    pub passcode: String,
    pub caller_id: String,
    pub number: String,
    pub display: String,
    pub line_label: String,
    pub dial_plan: Option<String>,
    pub register: bool,
    pub enabled: bool,
    /// For example, `sip`.
    pub kind: String,
    pub outbound_proxy: Option<String>,
    pub outbound_port: Option<u16>,
    pub plar_number: Option<String>,
    pub subscription_extension: Option<String>,
    pub visual_voicemail: bool,
    pub voicemail: Option<String>,
    pub needs_mwi_subscription: Option<bool>,
    pub mwi_subscription_uri: Option<String>,
    pub primary: Option<Host>,
    pub alternate: Option<Host>,
    /// The account's codecs; empty: the device's ([`Config::codecs`]).
    pub codecs: Vec<Codec>,
}

/// A codec, in priority order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Codec {
    /// The SDP name: `PCMU`, `PCMA`, `G722`, `G729`, and so on.
    pub id: String,
    pub enabled: bool,
    /// Packetization time in milliseconds.
    pub packetization: u32,
    pub jitter_min: u32,
    pub jitter_max: u32,
    pub jitter_target: u32,
}

/// A provisioned firmware entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Firmware {
    pub model: String,
    pub version: String,
    pub url: String,
    /// Open DPMA's identity of the image; empty when the server states none.
    pub checksum: String,
    pub public: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlfItem {
    /// `main`, `side`, or `expansion`.
    pub location: String,
    pub index: u32,
    pub paging: bool,
    pub contact_id: Option<String>,
    pub app_id: Option<String>,
    pub blank: bool,
    /// The expansion module, for `expansion`.
    pub node: u32,
}

/// A contact list, or any other file a configuration names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContactSource {
    pub id: String,
    pub url: String,
    pub md5: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tone {
    pub id: String,
    pub display: String,
    pub url: Option<String>,
    pub md5: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Alert {
    pub alert_info: String,
    pub ringtone_id: String,
    /// `normal`, `answer`, `ring-answer`, and so on.
    pub ring_type: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ringtones {
    /// The provisioned ones; the built-in ones are the firmware's.
    pub tones: Vec<Tone>,
    pub alerts: Vec<Alert>,
    /// `audio.ringtone`, else `audio.default_ringtone`.
    pub active: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MulticastListener {
    pub id: String,
    pub name: String,
    pub addr: String,
    pub port: u16,
    pub priority: u32,
    /// What a page does while a call is connected: 0 does not interrupt
    /// it, 1 puts it on hold and plays the page, and 2 drops the page.
    pub interrupt_calls: u8,
    /// A page is also dropped while the connected call is with this
    /// extension (the page's own source).
    pub extension: String,
}

/// A group this phone can page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MulticastBroadcast {
    pub id: String,
    pub name: String,
    pub addr: String,
    pub port: u16,
    /// `PCMU` (the default), `PCMA`, or `G722`.
    pub codec: String,
}

/// Lamp behavior for a line state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Indicator {
    /// `green`, `red`, or `amber`.
    pub color: String,
    /// `off`, `on`, `slow`, or `fast`.
    pub state: String,
}

/// The static IPv4 arrangement in effect, or `None` for DHCP: with
/// `network.dhcp` off, an address that is a host on its network.  A
/// gateway or DNS server that is not an address is left out.
pub fn static_ipv4(layers: &Layers) -> Option<StaticIpv4> {
    let n = &layers.config.network;
    if n.dhcp.unwrap_or(true) {
        return None;
    }
    let s = &n.static_ipv4;
    let (address, prefix_len) = host_with_prefix(&format!(
        "{}/{}",
        s.address.as_deref().unwrap_or(""),
        s.prefix_length.unwrap_or(0)
    ))?;
    let mut dns: Vec<Ipv4Addr> = Vec::new();
    for server in s.dns.items.iter().filter_map(|d| host_ipv4(d)) {
        if !dns.contains(&server) {
            dns.push(server);
        }
    }
    Some(StaticIpv4 {
        address,
        prefix_len,
        gateway: s.gateway.as_deref().and_then(host_ipv4),
        dns,
        domain: nonempty(&s.domain),
        source: layers
            .source("network.dhcp")
            .map(SettingSource::from)
            .unwrap_or(SettingSource::Default),
        locked: layers.is_locked("network.dhcp") || layers.is_locked("network.static_ipv4"),
    })
}

pub fn logging(config: &pb::Config) -> LogSettings {
    let l = &config.logging;
    let server = nonempty(&l.server);
    LogSettings {
        level: match known(&l.level) {
            Some(pb::LogLevel::LOG_LEVEL_ERROR) => "error",
            Some(pb::LogLevel::LOG_LEVEL_WARNING) => "warning",
            Some(pb::LogLevel::LOG_LEVEL_DEBUG) => "debug",
            _ => "information",
        }
        .to_owned(),
        remote_enabled: l.enabled.unwrap_or(false) && server.is_some(),
        server,
        port: l.port.and_then(|p| u16::try_from(p).ok()).unwrap_or(514),
    }
}

impl LogSettings {
    /// The level as the `log` crate filters by.
    pub fn filter(&self) -> log::LevelFilter {
        match self.level.as_str() {
            "error" => log::LevelFilter::Error,
            "warning" => log::LevelFilter::Warn,
            "debug" => log::LevelFilter::Debug,
            _ => log::LevelFilter::Info,
        }
    }

    /// Where remote syslog goes; `None` when off.
    pub fn syslog(&self) -> Option<opendeskphone_logs::syslog::Target> {
        let host = self.server.as_ref().filter(|_| self.remote_enabled)?;
        Some(opendeskphone_logs::syslog::Target {
            host: host.clone(),
            port: self.port,
            level: opendeskphone_logs::syslog::level_from_setting(&self.level),
        })
    }
}

/// The SIP settings; `g729_authorized` is false: the factory record
/// decides it ([`Config::sip`]).
pub fn sip(config: &pb::Config) -> SipSettings {
    let s = &config.sip;
    let port =
        |v: Option<u32>, default: u16| v.and_then(|v| u16::try_from(v).ok()).unwrap_or(default);
    SipSettings {
        udp_enabled: s.udp_enabled.unwrap_or(true),
        udp_port: port(s.udp_port, 5060),
        tcp_enabled: s.tcp_enabled.unwrap_or(true),
        tcp_port: port(s.tcp_port, 5060),
        tls_allowed: s.tls_enabled.unwrap_or(true),
        tls_port: port(s.tls_port, 5061),
        tls_allow_wildcard_certs: s.tls_allow_wildcard_certs.unwrap_or(true),
        allow_insecure_ssl: s.allow_insecure_tls.unwrap_or(false),
        accept_local_calls: match known(&s.accept_local_calls) {
            Some(pb::AcceptLocalCalls::ACCEPT_LOCAL_CALLS_HOST) => "host",
            Some(pb::AcceptLocalCalls::ACCEPT_LOCAL_CALLS_NONE) => "none",
            _ => "any",
        }
        .to_owned(),
        default_dial_plan: s.default_dial_plan.clone().unwrap_or_default(),
        udp_keepalive_interval: s.udp_keepalive_seconds,
        enable_check_sync: s.check_sync.unwrap_or(true),
        send_mac_with_useragent: s.send_mac_in_user_agent.unwrap_or(false),
        retransmit_until_response: s.retransmit_until_response.unwrap_or(false),
        switchvox: s.switchvox.unwrap_or(false),
        g729_authorized: false,
    }
}

/// Stock's `ntp_server`.
pub const NTP_SERVER: &str = "pool.ntp.org";
/// Stock's `ntp_resync`, a day.
const NTP_RESYNC_SECS: u32 = 86_400;

pub fn time(config: &pb::Config) -> TimeSettings {
    let t = &config.time;
    TimeSettings {
        time_zone: nonempty(&t.time_zone).unwrap_or_else(|| "America/Los_Angeles".to_owned()),
        time_source: match known(&t.source) {
            Some(pb::TimeSource::TIME_SOURCE_MANUAL) => "manual",
            _ => "ntp",
        }
        .to_owned(),
        ntp_server: nonempty(&t.ntp_server).unwrap_or_else(|| NTP_SERVER.to_owned()),
        ntp_resync_secs: t.ntp_resync_seconds.unwrap_or(NTP_RESYNC_SECS),
        ntp_prefer_option42: t.ntp_prefer_option42.unwrap_or(true),
    }
}

impl TimeSettings {
    /// Whether NTP sets the clock: off when the time is set by hand.
    pub fn ntp_enabled(&self) -> bool {
        self.time_source != "manual"
    }

    /// The time between NTP syncs; an `ntp_resync` of zero is stock's
    /// default.
    pub fn ntp_resync(&self) -> core::time::Duration {
        let secs = match self.ntp_resync_secs {
            0 => NTP_RESYNC_SECS,
            s => s,
        };
        core::time::Duration::from_secs(u64::from(secs))
    }
}

/// An NTP server to ask.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NtpServer<'a, A> {
    /// The first server DHCP option 42 names.
    Dhcp(A),
    /// A host name or an address.
    Host(&'a str),
}

impl<A: core::fmt::Display> core::fmt::Display for NtpServer<'_, A> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Dhcp(a) => a.fmt(f),
            Self::Host(h) => f.write_str(h),
        }
    }
}

/// The NTP server to ask: DHCP's, when `prefer_dhcp` (`ntp_prefer_option42`)
/// and DHCP names one, else `configured` (`ntp_server`), else
/// [`NTP_SERVER`].
pub fn ntp_server<A>(
    prefer_dhcp: bool,
    dhcp: Option<A>,
    configured: Option<&str>,
) -> NtpServer<'_, A> {
    match (dhcp.filter(|_| prefer_dhcp), configured.map(str::trim)) {
        (Some(a), _) => NtpServer::Dhcp(a),
        (None, Some(h)) if !h.is_empty() => NtpServer::Host(h),
        (None, _) => NtpServer::Host(NTP_SERVER),
    }
}

/// The time and date formats of a locale, for the locales the firmware
/// has.
const LOCALES: &[(&str, &str, &str)] = &[("en_US", "h:mm a", "M/d/yy")];

fn vlan_mode(v: Option<pb::VlanDiscovery>) -> &'static str {
    match v {
        Some(pb::VlanDiscovery::VLAN_DISCOVERY_NONE) => "NONE",
        Some(pb::VlanDiscovery::VLAN_DISCOVERY_MANUAL) => "MANUAL",
        _ => "LLDP",
    }
}

fn port_mode(v: Option<pb::PortMode>) -> &'static str {
    use pb::PortMode::*;
    match v {
        Some(PORT_MODE_10_HALF) => "10hd",
        Some(PORT_MODE_10_FULL) => "10fd",
        Some(PORT_MODE_100_HALF) => "100hd",
        Some(PORT_MODE_100_FULL) => "100fd",
        Some(PORT_MODE_1000_FULL) => "1000fd",
        Some(PORT_MODE_OFF) => "off",
        _ => "auto",
    }
}

fn host(h: &pb::Host) -> Host {
    let transport = match known(&h.transport) {
        Some(pb::Transport::TRANSPORT_TCP) => Transport::Tcp,
        Some(pb::Transport::TRANSPORT_TLS) => Transport::Tls,
        _ => Transport::Udp,
    };
    Host {
        server: h.server.clone().unwrap_or_default(),
        port: h.port.and_then(|p| u16::try_from(p).ok()).unwrap_or(
            if transport == Transport::Tls {
                5061
            } else {
                5060
            },
        ),
        transport,
        srtp: known(&h.media_encryption) == Some(pb::MediaEncryption::MEDIA_ENCRYPTION_SDES),
        reregister: h.reregister_seconds.unwrap_or(300),
        retry: h.retry_seconds.unwrap_or(20),
        num_retries: h.retries,
        authname: nonempty(&h.authname),
        password: nonempty(&h.password),
        mwi_subscription_uri: nonempty(&h.mwi_subscription_uri),
        need_mwi_subscription: h.mwi_subscribe,
    }
}

/// The account of line `index` (from 0); `None` when it has no username.
pub fn account(config: &pb::Config, index: u32) -> Option<Account> {
    let a = config
        .accounts
        .items
        .iter()
        .find(|a| a.index == Some(index + 1))?;
    Some(Account::from_config(index, a)).filter(|a| !a.username.is_empty())
}

/// The codecs of `list`, highest priority first.
pub fn codecs(list: &pb::Codecs) -> Vec<Codec> {
    list.items
        .iter()
        .filter_map(|c| {
            Some(Codec {
                id: nonempty(&c.name)?,
                enabled: c.enabled.unwrap_or(false),
                packetization: c.packetization_ms.unwrap_or(20),
                jitter_min: c.jitter_min_ms.unwrap_or(0),
                jitter_max: c.jitter_max_ms.unwrap_or(0),
                jitter_target: c.jitter_target_ms.unwrap_or(0),
            })
        })
        .collect()
}

/// `region.tone_set`.
pub fn tone_set(config: &pb::Config) -> ToneSet {
    match config.region.tone_set.and_then(|s| s.as_known()) {
        Some(pb::ToneSet::TONE_SET_5XB) => ToneSet::No5Crossbar,
        _ => ToneSet::Precise,
    }
}

/// `network.mac_override`, as `00:0b:82:01:02:03` or without separators.
pub fn mac_override(config: &pb::Config) -> Option<[u8; 6]> {
    let text = config.network.mac_override.as_deref()?;
    let hex: Vec<u8> = text
        .trim()
        .bytes()
        .filter(|b| *b != b':' && *b != b'-')
        .collect();
    if hex.len() != 12 {
        return None;
    }
    let mut mac = [0; 6];
    for (m, pair) in mac.iter_mut().zip(hex.chunks(2)) {
        *m = u8::from_str_radix(core::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(mac)
}

impl Account {
    pub fn from_config(index: u32, a: &pb::Account) -> Account {
        let username = a.username.clone().unwrap_or_default();
        let or_user = |v: &Option<String>| nonempty(v).unwrap_or_else(|| username.clone());
        let with_server = |h: Option<&pb::Host>| {
            h.filter(|h| h.server.as_deref().is_some_and(|s| !s.is_empty()))
                .map(host)
        };
        Account {
            index,
            account_id: or_user(&a.account_id),
            authname: or_user(&a.authname),
            password: a.password.clone().unwrap_or_default(),
            passcode: a.passcode.clone().unwrap_or_default(),
            caller_id: a.caller_id.clone().unwrap_or_default(),
            number: or_user(&a.number),
            display: or_user(&a.display),
            line_label: or_user(&a.line_label),
            dial_plan: nonempty(&a.dial_plan),
            register: a.register.unwrap_or(true),
            enabled: a.enabled.unwrap_or(true),
            kind: nonempty(&a.account_type).unwrap_or_else(|| "sip".to_owned()),
            outbound_proxy: nonempty(&a.outbound_proxy),
            outbound_port: a.outbound_port.and_then(|p| u16::try_from(p).ok()),
            plar_number: nonempty(&a.plar_number),
            subscription_extension: nonempty(&a.subscription_extension),
            visual_voicemail: a.visual_voicemail.unwrap_or(false),
            voicemail: nonempty(&a.voicemail),
            needs_mwi_subscription: a.mwi_subscribe,
            mwi_subscription_uri: nonempty(&a.mwi_subscription_uri),
            primary: with_server(a.primary.as_option()),
            alternate: with_server(a.alternate.as_option()),
            codecs: codecs(&a.codecs),
            username,
        }
    }
}

impl Config {
    pub fn new(layers: Arc<Layers>, generation: u64, model: Model, g729_authorized: bool) -> Self {
        Config {
            layers,
            generation,
            model,
            g729_authorized: g729_authorized
                || matches!(
                    model.family(),
                    opendeskphone_state::Family::Vvx | opendeskphone_state::Family::T5x
                ),
        }
    }

    /// The view of what `store` resolves.
    pub fn from_store(store: &crate::nvstore::ConfigStore, generation: u64, model: Model) -> Self {
        let g729 = store
            .factory()
            .and_then(|f| f.g729_authorized)
            .unwrap_or(false);
        Config::new(store.config(), generation, model, g729)
    }

    /// The board defaults alone (for tests and tools).
    pub fn defaults(model: Model) -> Self {
        Self::of(model, &pb::PhoneConfig::default(), &pb::Config::default())
    }

    /// The board defaults below a served configuration and local settings
    /// (for tests and tools).
    pub fn of(model: Model, served: &pb::PhoneConfig, local: &pb::Config) -> Self {
        let layers = dpma_proto::config::layers::resolve(
            &crate::model::defaults(model),
            served,
            None,
            local,
        );
        Config::new(Arc::new(layers), 0, model, false)
    }

    /// The effective configuration.
    pub fn effective(&self) -> &pb::Config {
        &self.layers.config
    }

    /// The layers it was resolved from.
    pub fn layers(&self) -> &Layers {
        &self.layers
    }

    /// Counter that increases with every change.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn model(&self) -> Model {
        self.model
    }

    /// The id of the network profile in effect, if any.
    pub fn selected_network(&self) -> Option<&str> {
        self.layers.profile.as_deref()
    }

    // ---- paths ---------------------------------------------------------------

    /// A setting's effective value as text; `None` when no layer sets it.
    pub fn get(&self, path: &str) -> Option<String> {
        self.effective().get_path(path).ok().flatten()
    }

    /// Where a setting's effective value comes from.
    pub fn source(&self, path: &str) -> SettingSource {
        self.layers
            .source(path)
            .map(SettingSource::from)
            .unwrap_or(SettingSource::Default)
    }

    /// Whether the server locks the setting.
    pub fn locked(&self, path: &str) -> bool {
        self.layers.is_locked(path)
    }

    /// Every setting in effect, by path, with its value as text.
    pub fn settings(&self) -> Vec<(String, String)> {
        self.effective().settings()
    }

    fn resolved<T>(&self, path: &str, value: T) -> Resolved<T> {
        Resolved {
            value,
            source: self.source(path),
            locked: self.locked(path),
        }
    }

    fn resolved_bool(&self, path: &str, value: Option<bool>, default: bool) -> Resolved<bool> {
        self.resolved(path, value.unwrap_or(default))
    }

    // ---- access ------------------------------------------------------------

    fn access_message(&self) -> &pb::Access {
        &self.effective().access
    }

    /// Whether the SSH server runs (default off).
    pub fn ssh_enabled(&self) -> Resolved<bool> {
        self.resolved_bool(
            "access.ssh_enabled",
            self.access_message().ssh_enabled,
            false,
        )
    }

    /// Whether provisioned firmware is ignored (default off: the server's
    /// firmware is followed, as on stock).
    pub fn ignore_provisioned_firmware(&self) -> Resolved<bool> {
        self.resolved_bool(
            "provisioning.ignore_firmware",
            self.effective().provisioning.ignore_firmware,
            false,
        )
    }

    /// The https: URL of the satellite tunnel to the DPMA server; empty when
    /// the phone has none.
    pub fn satellite_url(&self) -> Resolved<String> {
        self.resolved(
            "provisioning.satellite.url",
            self.effective()
                .provisioning
                .satellite
                .url
                .clone()
                .unwrap_or_default(),
        )
    }

    /// The PEM text of the satellite tunnel's certificates and key; empty
    /// when the phone has none.
    pub fn satellite_credentials(&self) -> Resolved<String> {
        self.resolved(
            "provisioning.satellite.credentials",
            self.effective()
                .provisioning
                .satellite
                .credentials
                .clone()
                .unwrap_or_default(),
        )
    }

    /// Whether the serial console has UART A (default off).  When off, the
    /// UART belongs to the EHS headset adapter (`audio.ehs`).
    pub fn serial_console(&self) -> Resolved<bool> {
        self.resolved_bool(
            "access.serial_console",
            self.access_message().serial_console,
            false,
        )
    }

    /// Whether the unauthenticated `GET /metrics` endpoint is served
    /// (default on).  Independent of `access.web_ui_enabled`.
    pub fn metrics_enabled(&self) -> Resolved<bool> {
        self.resolved_bool(
            "access.metrics_enabled",
            self.access_message().metrics_enabled,
            true,
        )
    }

    /// Whether the MCP server is served at `/mcp` (default off).
    pub fn mcp_enabled(&self) -> Resolved<bool> {
        self.resolved_bool(
            "access.mcp_enabled",
            self.access_message().mcp_enabled,
            false,
        )
    }

    /// The password MCP clients must send; empty when they need none.
    pub fn mcp_password(&self) -> Resolved<String> {
        self.resolved(
            "access.mcp_password",
            self.access_message()
                .mcp_password
                .clone()
                .unwrap_or_default(),
        )
    }

    pub fn access(&self) -> AccessSettings {
        AccessSettings {
            web_ui_enabled: self.access_message().web_ui_enabled.unwrap_or(true),
            ssh_enabled: self.ssh_enabled().value,
            ignore_provisioned_firmware: self.ignore_provisioned_firmware().value,
        }
    }

    /// SSH public keys the configuration supplies, in `authorized_keys`
    /// line form.  They are accepted in addition to the keys added on the
    /// phone (`/nvdata/opendeskphone/authorized_keys`).  Entries that are
    /// not plain public-key lines are left out.
    pub fn provisioned_ssh_keys(&self) -> Vec<String> {
        let mut keys: Vec<String> = Vec::new();
        for k in &self.access_message().ssh_keys.items {
            let line = k.key.as_deref().unwrap_or("").trim();
            if settings::valid_public_key_line(line) && !keys.iter().any(|x| x == line) {
                keys.push(line.to_owned());
            }
        }
        keys
    }

    // ---- display -----------------------------------------------------------

    /// The idle screen's softkeys: the list in effect, or the model's
    /// default list when no layer sets one.  A list with no softkey left
    /// counts as not set.
    pub fn idle_softkeys(&self) -> IdleSoftkeys {
        const PATH: &str = "display.idle_softkeys";
        let set = self
            .effective()
            .display
            .idle_softkeys
            .as_option()
            .map(|l| &l.items);
        let keys: Vec<IdleSoftkey> = set
            .into_iter()
            .flatten()
            .filter_map(IdleSoftkey::from_config)
            .collect();
        let skipped = set.map_or(0, |l| l.len() - keys.len());
        if keys.is_empty() {
            return IdleSoftkeys {
                keys: settings::default_idle_softkeys(self.model),
                source: SettingSource::Default,
                locked: false,
                skipped,
            };
        }
        IdleSoftkeys {
            keys,
            source: self.source(PATH),
            locked: self.locked(PATH),
            skipped,
        }
    }

    /// The apps that are switched off: those with `disabled` set.
    pub fn disabled_apps(&self) -> Vec<String> {
        self.effective()
            .apps
            .items
            .iter()
            .filter(|a| a.disabled == Some(true))
            .filter_map(|a| a.id.clone())
            .collect()
    }

    /// The configuration of one app, by id.
    pub fn app(&self, id: &str) -> Option<&pb::App> {
        self.effective()
            .apps
            .items
            .iter()
            .find(|a| a.id.as_deref() == Some(id))
    }

    /// The theme of a color model.  A provisioned wallpaper picture goes
    /// first unless a local theme name overrides an unlocked picture;
    /// otherwise the name in effect, else the default.
    pub fn theme(&self) -> Theme {
        let display = &self.effective().display;
        let name = display
            .theme
            .as_deref()
            .map(|v| v.trim().to_ascii_lowercase())
            .filter(|v| !v.is_empty());
        let picture = display
            .wallpaper
            .url
            .as_deref()
            .is_some_and(|u| !u.trim().is_empty());
        let picture_locked = picture && self.locked("display.wallpaper");
        let name_source = self.source("display.theme");
        let name_locked = name.is_some() && self.locked("display.theme");
        let builtin = name.clone().unwrap_or_default();
        let (choice, source, locked) = if picture_locked {
            (ThemeChoice::Picture, SettingSource::Provisioned, true)
        } else if let (Some(n), true) = (&name, name_locked) {
            (ThemeChoice::Builtin(n.clone()), name_source, true)
        } else if let (Some(n), SettingSource::Local) = (&name, name_source) {
            (ThemeChoice::Builtin(n.clone()), SettingSource::Local, false)
        } else if picture {
            (ThemeChoice::Picture, SettingSource::Provisioned, false)
        } else if let Some(n) = name {
            (ThemeChoice::Builtin(n), name_source, false)
        } else {
            (
                ThemeChoice::Builtin(String::new()),
                SettingSource::Default,
                false,
            )
        };
        Theme {
            choice,
            source,
            locked,
            builtin,
        }
    }

    /// The wallpaper picture the configuration names, if any.
    pub fn wallpaper(&self) -> Option<&pb::Resource> {
        self.effective()
            .display
            .wallpaper
            .as_option()
            .filter(|r| r.url.as_deref().is_some_and(|u| !u.trim().is_empty()))
    }

    /// The palette file for the wallpaper picture, if any.
    pub fn palette(&self) -> Option<&pb::Resource> {
        self.effective()
            .display
            .palette
            .as_option()
            .filter(|r| r.url.as_deref().is_some_and(|u| !u.trim().is_empty()))
    }

    pub fn palette_file_named(&self) -> bool {
        self.palette().is_some()
    }

    /// The time format: the configuration's, else the locale's, else
    /// `en_US`'s.
    pub fn time_format(&self) -> String {
        self.locale_format(&self.effective().display.time_format, |l| l.1)
    }

    /// The date format, as [`Config::time_format`].
    pub fn date_format(&self) -> String {
        self.locale_format(&self.effective().display.date_format, |l| l.2)
    }

    fn locale_format(
        &self,
        set: &Option<String>,
        pick: fn(&(&str, &'static str, &'static str)) -> &'static str,
    ) -> String {
        if let Some(f) = nonempty(set) {
            return f;
        }
        let locale = self
            .effective()
            .display
            .locale
            .as_deref()
            .unwrap_or("en_US");
        let entry = LOCALES
            .iter()
            .find(|l| l.0.eq_ignore_ascii_case(locale))
            .unwrap_or(&LOCALES[0]);
        pick(entry).to_owned()
    }

    /// Whether the time format is a 24-hour one.
    pub fn clock_24h(&self) -> bool {
        let f = self.time_format();
        f.contains('H') || f.contains('k')
    }

    // ---- network -----------------------------------------------------------

    pub fn network(&self) -> NetworkSettings {
        let n = &self.effective().network;
        let s = &n.static_ipv4;
        let ip = |v: &Option<String>| v.as_deref().and_then(|v| v.trim().parse::<Ipv4Addr>().ok());
        let small =
            |v: Option<u32>, default: u8| v.and_then(|v| u8::try_from(v).ok()).unwrap_or(default);
        let qos = &n.qos;
        NetworkSettings {
            dhcp: n.dhcp.unwrap_or(true),
            static_ip: ip(&s.address),
            subnet_mask: s
                .prefix_length
                .filter(|p| *p <= 32)
                .map(|p| Ipv4Addr::from(u32::MAX.checked_shl(32 - p).unwrap_or(0))),
            gateway: ip(&s.gateway),
            dns: s
                .dns
                .items
                .iter()
                .filter_map(|d| d.trim().parse().ok())
                .collect(),
            domain: nonempty(&s.domain),
            ipv6_enabled: n.ipv6.enabled.unwrap_or(false),
            ipv6_preferred: n.ipv6.preferred.unwrap_or(false),
            ipv6_static: nonempty(&n.ipv6.address),
            ipv6_mask: n.ipv6.prefix_length.map(|p| p.to_string()),
            ipv6_gateway: nonempty(&n.ipv6.gateway),
            disable_arping: !n.arp_probe.unwrap_or(true),
            vlan_discovery_mode: vlan_mode(known(&n.vlan.discovery)).to_owned(),
            vlan_id: n.vlan.id.and_then(|v| u16::try_from(v).ok()),
            pc_vlan_id: n.vlan.pc_id.and_then(|v| u16::try_from(v).ok()),
            pc_qos: small(n.vlan.pc_priority, 1),
            lan_port_mode: port_mode(known(&n.lan_port_mode)).to_owned(),
            pc_port_mode: port_mode(known(&n.pc_port_mode)).to_owned(),
            sip_dscp: small(qos.sip_dscp, 26),
            rtp_dscp: small(qos.rtp_dscp, 46),
            sip_qos: small(qos.sip_priority, 3),
            rtp_qos: small(qos.rtp_priority, 6),
            sip_dscp_lldp: qos.sip_dscp_lldp.filter(|v| *v < 64).map(|v| v as u8),
            rtp_dscp_lldp: qos.rtp_dscp_lldp.filter(|v| *v < 64).map(|v| v as u8),
            dot1x_passthrough: n.dot1x.passthrough.unwrap_or(false),
            dot1x_eapol_on_disconnect: n.dot1x.eapol_on_disconnect.unwrap_or(false),
        }
    }

    /// See [`static_ipv4`].
    pub fn static_ipv4(&self) -> Option<StaticIpv4> {
        static_ipv4(&self.layers)
    }

    /// The Wi-Fi networks the configuration supplies, in its order.
    /// Entries that break a rule are left out.
    pub fn provisioned_wifi_networks(&self) -> Vec<WifiNetwork> {
        self.layers
            .provisioned()
            .wifi
            .networks
            .iter()
            .filter_map(|n| WifiNetwork::from_config(n, SettingSource::Provisioned))
            .collect()
    }

    /// The Wi-Fi networks in the order they are tried: the ones saved on
    /// the phone, in their order, then the provisioned ones but those with
    /// the SSID of one saved on the phone.
    pub fn wifi_networks(&self) -> Vec<WifiNetwork> {
        let local: Vec<&str> = self
            .layers
            .local()
            .wifi
            .networks
            .iter()
            .filter_map(|n| n.ssid.as_deref())
            .collect();
        let effective = &self.effective().wifi.networks;
        let by_ssid = |ssid: &str| effective.iter().find(|n| n.ssid.as_deref() == Some(ssid));
        let mut out: Vec<WifiNetwork> = local
            .iter()
            .filter_map(|ssid| WifiNetwork::from_config(by_ssid(ssid)?, SettingSource::Local))
            .collect();
        for n in effective
            .iter()
            .filter(|n| !n.ssid.as_deref().is_some_and(|s| local.contains(&s)))
            .filter_map(|n| WifiNetwork::from_config(n, SettingSource::Provisioned))
        {
            if !out.iter().any(|m| m.ssid == n.ssid) {
                out.push(n);
            }
        }
        out
    }

    pub fn sip(&self) -> SipSettings {
        SipSettings {
            g729_authorized: self.g729_authorized,
            ..sip(self.effective())
        }
    }

    pub fn time(&self) -> TimeSettings {
        time(self.effective())
    }

    pub fn logging(&self) -> LogSettings {
        logging(self.effective())
    }

    // ---- accounts and codecs -----------------------------------------------

    /// The most accounts the model has lines for.
    pub fn max_accounts(&self) -> usize {
        usize::from(self.model.max_accounts())
    }

    /// Configured accounts on the model's lines, in line order.  An
    /// account without a username leaves its line key blank.
    pub fn accounts(&self) -> Vec<Account> {
        (0..self.max_accounts() as u32)
            .filter_map(|i| account(self.effective(), i))
            .collect()
    }

    /// All codecs, highest priority first.
    pub fn codecs(&self) -> Vec<Codec> {
        codecs(&self.effective().codecs)
    }

    /// Enabled codecs, highest priority first.  G.729 is left out unless
    /// the phone is licensed for it or is a VVX.
    pub fn enabled_codecs(&self) -> Vec<Codec> {
        self.codecs()
            .into_iter()
            .filter(|c| c.enabled && (self.g729_authorized || c.id != "G729"))
            .collect()
    }

    // ---- BLF, contacts, ringtones, firmware --------------------------------

    pub fn blf_items(&self) -> Vec<BlfItem> {
        self.effective()
            .blf
            .items
            .items
            .iter()
            .map(|e| BlfItem {
                location: match known(&e.location) {
                    Some(pb::BlfLocation::BLF_LOCATION_SIDE) => "side",
                    Some(pb::BlfLocation::BLF_LOCATION_EXPANSION) => "expansion",
                    _ => "main",
                }
                .to_owned(),
                index: e.index.unwrap_or(0),
                paging: e.paging.unwrap_or(true),
                contact_id: nonempty(&e.contact_id),
                app_id: nonempty(&e.app_id),
                blank: e.blank.unwrap_or(false),
                node: e.node.unwrap_or(0),
            })
            .collect()
    }

    pub fn contact_sources(&self) -> Vec<ContactSource> {
        self.effective()
            .contacts
            .lists
            .items
            .iter()
            .filter_map(|r| {
                Some(ContactSource {
                    id: r.id.clone().unwrap_or_default(),
                    url: nonempty(&r.url)?,
                    md5: nonempty(&r.md5),
                })
            })
            .collect()
    }

    pub fn ringtones(&self) -> Ringtones {
        let r = &self.effective().ringtones;
        let audio = &self.effective().audio;
        Ringtones {
            tones: r
                .tones
                .items
                .iter()
                .filter_map(|t| {
                    let id = nonempty(&t.file.id)?;
                    Some(Tone {
                        display: nonempty(&t.display).unwrap_or_else(|| id.clone()),
                        url: nonempty(&t.file.url),
                        md5: nonempty(&t.file.md5),
                        id,
                    })
                })
                .collect(),
            alerts: r
                .alerts
                .items
                .iter()
                .map(|a| Alert {
                    alert_info: a.alert_info.clone().unwrap_or_default(),
                    ringtone_id: a.ringtone.clone().unwrap_or_default(),
                    ring_type: match known(&a.ring_type) {
                        Some(pb::RingType::RING_TYPE_ANSWER) => "answer",
                        Some(pb::RingType::RING_TYPE_RING_ANSWER) => "ring-answer",
                        Some(pb::RingType::RING_TYPE_VISUAL) => "visual",
                        _ => "normal",
                    }
                    .to_owned(),
                })
                .collect(),
            active: nonempty(&audio.ringtone)
                .or_else(|| nonempty(&audio.default_ringtone))
                .unwrap_or_default(),
        }
    }

    /// Provisioned firmware entries (all models, public ones included).
    pub fn firmwares(&self) -> Vec<Firmware> {
        self.effective()
            .firmwares
            .items
            .iter()
            .map(|f| Firmware {
                model: f.model.clone().unwrap_or_default(),
                version: f.version.clone().unwrap_or_default(),
                url: f.url.clone().unwrap_or_default(),
                checksum: f.checksum.clone().unwrap_or_default(),
                public: f.public.unwrap_or(false),
            })
            .collect()
    }

    pub fn multicast_listeners(&self) -> Vec<MulticastListener> {
        self.effective()
            .paging
            .listeners
            .items
            .iter()
            .map(|l| MulticastListener {
                id: l.id.clone().unwrap_or_default(),
                name: l.name.clone().unwrap_or_default(),
                addr: l.address.clone().unwrap_or_default(),
                port: l.port.and_then(|p| u16::try_from(p).ok()).unwrap_or(0),
                priority: l.priority.unwrap_or(0),
                interrupt_calls: match known(&l.interrupt_calls) {
                    Some(pb::PageInterrupt::PAGE_INTERRUPT_HOLD) => 1,
                    Some(pb::PageInterrupt::PAGE_INTERRUPT_DROP) => 2,
                    _ => 0,
                },
                extension: l.extension.clone().unwrap_or_default(),
            })
            .collect()
    }

    /// Groups this phone can page.  Entries without an `id`, address, or
    /// port are dropped, and of two with the same `id` the first counts, as
    /// in stock.
    pub fn multicast_broadcasts(&self) -> Vec<MulticastBroadcast> {
        let mut out: Vec<MulticastBroadcast> = Vec::new();
        for b in &self.effective().paging.broadcasts.items {
            let b = MulticastBroadcast {
                id: b.id.clone().unwrap_or_default(),
                name: b.name.clone().unwrap_or_default(),
                addr: b.address.clone().unwrap_or_default(),
                port: b.port.and_then(|p| u16::try_from(p).ok()).unwrap_or(0),
                codec: match known(&b.codec) {
                    Some(pb::PagingCodec::PAGING_CODEC_PCMA) => "PCMA",
                    Some(pb::PagingCodec::PAGING_CODEC_G722) => "G722",
                    _ => "PCMU",
                }
                .to_owned(),
            };
            if b.id.is_empty()
                || b.addr.is_empty()
                || b.port == 0
                || out.iter().any(|o| o.id == b.id)
            {
                continue;
            }
            out.push(b);
        }
        out
    }

    /// Lamp behavior for a line state (`idle`, `hold`, `ringing`, ...).
    pub fn activity_indicator(&self, state: &str) -> Option<Indicator> {
        let i = self
            .effective()
            .indicators
            .items
            .iter()
            .find(|i| i.line_state.as_deref() == Some(state))?;
        let color = match known(&i.color)? {
            pb::LampColor::LAMP_COLOR_GREEN => "green",
            pb::LampColor::LAMP_COLOR_RED => "red",
            pb::LampColor::LAMP_COLOR_AMBER => "amber",
            pb::LampColor::LAMP_COLOR_UNSPECIFIED => return None,
        };
        let pattern = match known(&i.pattern)? {
            pb::LampPattern::LAMP_PATTERN_OFF => "off",
            pb::LampPattern::LAMP_PATTERN_ON => "on",
            pb::LampPattern::LAMP_PATTERN_SLOW => "slow",
            pb::LampPattern::LAMP_PATTERN_FAST => "fast",
            pb::LampPattern::LAMP_PATTERN_UNSPECIFIED => return None,
        };
        Some(Indicator {
            color: color.to_owned(),
            state: pattern.to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ntp_server_order() {
        let dhcp = Some(Ipv4Addr::new(10, 0, 0, 1));
        assert_eq!(
            ntp_server(true, dhcp, Some("ntp.example")),
            NtpServer::Dhcp(Ipv4Addr::new(10, 0, 0, 1))
        );
        assert_eq!(
            ntp_server(false, dhcp, Some(" ntp.example ")),
            NtpServer::Host("ntp.example")
        );
        assert_eq!(
            ntp_server(true, None::<Ipv4Addr>, Some(" ")),
            NtpServer::Host(NTP_SERVER)
        );
    }

    #[test]
    fn mac() {
        let mut c = pb::Config::default();
        c.set_path("network.mac_override", "00:0B:82:01:02:03")
            .unwrap();
        assert_eq!(mac_override(&c), Some([0, 0x0b, 0x82, 1, 2, 3]));
    }
}
