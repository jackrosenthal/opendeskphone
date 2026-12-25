//! State store types to protobuf messages.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::net::Ipv4Addr;

use crate::pb;
use opendeskphone_state as st;
use opendeskphone_state::clock::mono_ms;

fn secs_until(mono: u64) -> u32 {
    (mono.saturating_sub(mono_ms()) / 1000).min(u32::MAX as u64) as u32
}

pub fn model(m: st::Model) -> pb::Model {
    match m {
        st::Model::D40 => pb::Model::MODEL_D40,
        st::Model::D45 => pb::Model::MODEL_D45,
        st::Model::D50 => pb::Model::MODEL_D50,
        st::Model::D60 => pb::Model::MODEL_D60,
        st::Model::D62 => pb::Model::MODEL_D62,
        st::Model::D65 => pb::Model::MODEL_D65,
        st::Model::D70 => pb::Model::MODEL_D70,
        st::Model::D80 => pb::Model::MODEL_D80,
        st::Model::B10 => pb::Model::MODEL_B10,
        st::Model::B20 => pb::Model::MODEL_B20,
        st::Model::B30 => pb::Model::MODEL_B30,
        st::Model::Vvx101 => pb::Model::MODEL_VVX101,
        st::Model::Vvx150 => pb::Model::MODEL_VVX150,
        st::Model::Vvx201 => pb::Model::MODEL_VVX201,
        st::Model::Vvx300 => pb::Model::MODEL_VVX300,
        st::Model::Vvx301 => pb::Model::MODEL_VVX301,
        st::Model::Vvx310 => pb::Model::MODEL_VVX310,
        st::Model::Vvx311 => pb::Model::MODEL_VVX311,
        st::Model::Vvx400 => pb::Model::MODEL_VVX400,
        st::Model::Vvx401 => pb::Model::MODEL_VVX401,
        st::Model::Vvx410 => pb::Model::MODEL_VVX410,
        st::Model::Vvx411 => pb::Model::MODEL_VVX411,
        st::Model::Vvx250 => pb::Model::MODEL_VVX250,
        st::Model::Vvx350 => pb::Model::MODEL_VVX350,
        st::Model::Vvx450 => pb::Model::MODEL_VVX450,
        st::Model::Vvx500 => pb::Model::MODEL_VVX500,
        st::Model::Vvx600 => pb::Model::MODEL_VVX600,
        st::Model::T53 => pb::Model::MODEL_T53,
        st::Model::T53C => pb::Model::MODEL_T53C,
        st::Model::T53W => pb::Model::MODEL_T53W,
        st::Model::T54 => pb::Model::MODEL_T54,
        st::Model::T54W => pb::Model::MODEL_T54W,
        st::Model::T57 => pb::Model::MODEL_T57,
        st::Model::T57W => pb::Model::MODEL_T57W,
        st::Model::Ht502 => pb::Model::MODEL_HT502,
        st::Model::Ht503 => pb::Model::MODEL_HT503,
        st::Model::Gxw4004 => pb::Model::MODEL_GXW4004,
        st::Model::Gxw4008 => pb::Model::MODEL_GXW4008,
    }
}

pub fn skin(model: st::Model) -> pb::Skin {
    match model.skin() {
        Some(st::Skin::SmallGray) => pb::Skin::SmallGray,
        Some(st::Skin::LargeGray) => pb::Skin::LargeGray,
        Some(st::Skin::Color) => pb::Skin::Color,
        Some(st::Skin::Touch) => pb::Skin::Touch,
        Some(st::Skin::Mono) => pb::Skin::Mono,
        Some(st::Skin::SmallColor) => pb::Skin::SmallColor,
        None => pb::Skin::Unspecified,
    }
}

pub fn system(s: &st::System, uptime_secs: u64) -> pb::SystemInfo {
    pb::SystemInfo {
        model: model(s.model).into(),
        version: s.version.dotted(),
        phase: match s.phase {
            st::Phase::Starting => pb::SystemPhase::Starting,
            st::Phase::NetworkWait => pb::SystemPhase::NetworkWait,
            st::Phase::Provisioning => pb::SystemPhase::Provisioning,
            st::Phase::Running => pb::SystemPhase::Running,
            st::Phase::Recovery => pb::SystemPhase::Recovery,
            st::Phase::ShuttingDown => pb::SystemPhase::ShuttingDown,
        }
        .into(),
        storage_fault: match s.storage_fault {
            None => pb::StorageFault::Unspecified,
            Some(st::StorageFault::Damaged) => pb::StorageFault::Damaged,
            Some(st::StorageFault::Encrypted) => pb::StorageFault::Encrypted,
            Some(st::StorageFault::Full) => pb::StorageFault::Full,
        }
        .into(),
        mac: s.mac_string(),
        hostname: s.hostname.clone(),
        time_synced: s.time_synced,
        timezone: s.timezone.clone(),
        last_reboot_reason: s.last_reboot_reason.clone(),
        simulated: s.simulated,
        mem_total_kib: s.mem_total_kib,
        uptime_secs,
        unix_time: st::clock::unix_secs(),
        skin: skin(s.model).into(),
        user_agent: s.model.user_agent(&s.version),
        has_expansion: s.model.expansion_modules(),
        fxs_lines: match s.model.family() {
            st::Family::Ata => u32::from(s.model.lines()),
            _ => 0,
        },
        firmware_suffix: String::from(match s.model.family() {
            st::Family::Ata => ".bin",
            st::Family::EdgeB => ".zip,.fw",
            st::Family::Vvx => ".zip,.ld",
            st::Family::T5x => ".rom",
            _ => ".eff",
        }),
        ..Default::default()
    }
}

fn link(l: &st::PortLink) -> pb::PortLink {
    pb::PortLink {
        up: l.up,
        speed: l.speed as u32,
        full_duplex: l.full_duplex,
    }
}

/// A prefix length as a dotted subnet mask.
pub fn subnet_mask(prefix_len: u8) -> Ipv4Addr {
    u32::MAX
        .checked_shl(32 - u32::from(prefix_len.min(32)))
        .unwrap_or(0)
        .into()
}

#[cfg(feature = "phone")]
pub fn wifi_security(s: st::WifiSecurity) -> pb::WifiSecurity {
    match s {
        st::WifiSecurity::Open => pb::WifiSecurity::Open,
        st::WifiSecurity::Wpa2Personal => pb::WifiSecurity::Wpa2Personal,
        st::WifiSecurity::Unsupported => pb::WifiSecurity::Unsupported,
    }
}

#[cfg(feature = "phone")]
fn wifi_ipv4(a: &st::WifiIpv4) -> pb::WifiIpv4 {
    match a {
        st::WifiIpv4::Dhcp => pb::WifiIpv4 {
            dhcp: true,
            ..Default::default()
        },
        st::WifiIpv4::Static {
            address,
            prefix_len,
            gateway,
            dns,
        } => pb::WifiIpv4 {
            dhcp: false,
            static_ip: address.to_string(),
            subnet_mask: subnet_mask(*prefix_len).to_string(),
            gateway: gateway.map(|g| g.to_string()).unwrap_or_default(),
            primary_dns: dns.first().map(|a| a.to_string()).unwrap_or_default(),
            secondary_dns: dns.get(1).map(|a| a.to_string()).unwrap_or_default(),
        },
    }
}

#[cfg(feature = "phone")]
fn wifi(w: &st::Wifi) -> pb::WifiStatus {
    let mut out = pb::WifiStatus {
        present: w.present,
        scanning: w.scanning,
        found: w
            .scan
            .iter()
            .map(|ap| pb::WifiAccessPoint {
                ssid: ap.ssid.clone(),
                bssid: ap.bssid.clone(),
                signal_dbm: ap.signal_dbm.into(),
                freq_mhz: ap.freq_mhz.into(),
                security: wifi_security(ap.security).into(),
            })
            .collect(),
        scan_age_secs: w
            .last_scan_mono_ms
            .map(|t| (mono_ms().saturating_sub(t) / 1000).min(u32::MAX as u64) as u32),
        saved: w
            .saved
            .iter()
            .map(|n| pb::WifiSavedNetwork {
                ssid: n.ssid.clone(),
                security: wifi_security(n.security).into(),
                hidden: n.hidden,
                ipv4: Some(wifi_ipv4(&n.ipv4)).into(),
                provisioned: n.source == st::WifiSource::Provisioned,
            })
            .collect(),
        ..Default::default()
    };
    out.state = match &w.status {
        st::WifiStatus::Disconnected => pb::WifiState::Disconnected,
        st::WifiStatus::Connecting { ssid } => {
            out.ssid = ssid.clone();
            pb::WifiState::Connecting
        }
        st::WifiStatus::Connected {
            ssid,
            bssid,
            signal_dbm,
            freq_mhz,
        } => {
            out.ssid = ssid.clone();
            out.bssid = bssid.clone();
            out.signal_dbm = (*signal_dbm).into();
            out.freq_mhz = (*freq_mhz).into();
            pb::WifiState::Connected
        }
        st::WifiStatus::Failed { ssid, failure } => {
            out.ssid = ssid.clone();
            let (failure, detail) = match failure {
                st::WifiFailure::WrongPassphrase => (pb::WifiFailure::WrongPassphrase, ""),
                st::WifiFailure::NotFound => (pb::WifiFailure::NotFound, ""),
                st::WifiFailure::Rejected { detail } => {
                    (pb::WifiFailure::Rejected, detail.as_str())
                }
                st::WifiFailure::NoAddress => (pb::WifiFailure::NoAddress, ""),
                st::WifiFailure::Other { detail } => (pb::WifiFailure::Other, detail.as_str()),
            };
            out.failure = failure.into();
            out.failure_detail = detail.into();
            pb::WifiState::Failed
        }
    }
    .into();
    out
}

pub fn network(n: &st::Network, system: &st::System) -> pb::NetworkStatus {
    let opt = |a: Option<Ipv4Addr>| a.map(|a| a.to_string()).unwrap_or_default();
    let lldp = n.lldp.clone().unwrap_or_default();
    pb::NetworkStatus {
        phase: match n.phase {
            st::NetPhase::Down => pb::NetPhase::Down,
            st::NetPhase::Configuring => pb::NetPhase::Configuring,
            st::NetPhase::Up => pb::NetPhase::Up,
            st::NetPhase::Failed => pb::NetPhase::Failed,
        }
        .into(),
        detail: n.detail.clone(),
        lan: Some(link(&n.lan)).into(),
        pc: Some(link(&n.pc)).into(),
        pc_port_enabled: n.pc_port_enabled,
        mac: system.mac_string(),
        ipv4_source: match n.ipv4.source {
            st::AddrSource::Dhcp => pb::Ipv4Source::Dhcp,
            st::AddrSource::Static => pb::Ipv4Source::Static,
            st::AddrSource::None | st::AddrSource::Slaac | st::AddrSource::Dhcp6 => {
                pb::Ipv4Source::Unspecified
            }
        }
        .into(),
        ipv4_address: opt(n.ipv4.address),
        ipv4_prefix_len: n.ipv4.prefix_len as u32,
        ipv4_gateway: opt(n.ipv4.gateway),
        lease_secs: n.ipv4.lease_secs,
        dhcp_server: opt(n.ipv4.dhcp_server),
        ipv6_addresses: n
            .ipv6
            .iter()
            .map(|a| pb::Ipv6Address {
                address: a.address.to_string(),
                prefix_len: a.prefix_len as u32,
            })
            .collect(),
        dns_servers: n
            .dns
            .iter()
            .map(|a| pb::DnsServer {
                address: a.to_string(),
            })
            .collect(),
        domain: n.domain.clone(),
        dhcp_tftp_server: n.dhcp_tftp_server.clone(),
        ntp_servers: n
            .ntp_servers
            .iter()
            .map(|host| pb::NtpServer { host: host.clone() })
            .collect(),
        ntp_synced: n.ntp_synced_mono_ms.is_some(),
        vlan_source: match n.vlan.source {
            st::VlanSource::None => pb::VlanSource::Unspecified,
            st::VlanSource::Config => pb::VlanSource::Config,
            st::VlanSource::Lldp => pb::VlanSource::Lldp,
            st::VlanSource::Dhcp => pb::VlanSource::Dhcp,
        }
        .into(),
        voice_vlan: n.vlan.voice_id.map(u32::from),
        pc_vlan: n.vlan.pc_id.map(u32::from),
        vlan_priority: n.vlan.voice_priority as u32,
        dscp: n.vlan.dscp as u32,
        lldp_present: n.lldp.is_some(),
        lldp_system_name: lldp.system_name,
        lldp_port_id: lldp.port_id,
        lldp_chassis_id: lldp.chassis_id,
        lldp_port_description: lldp.port_description,
        profile: n.profile.clone(),
        uplink: match n.uplink {
            st::Uplink::Ethernet => pb::Uplink::Ethernet,
            st::Uplink::Wifi => pb::Uplink::Wifi,
        }
        .into(),
        #[cfg(feature = "phone")]
        wifi: system.model.any_wifi().then(|| wifi(&n.wifi)).into(),
        ..Default::default()
    }
}

fn server(s: &st::DiscoveredServer) -> pb::ProvisioningServer {
    pb::ProvisioningServer {
        source: match s.source {
            st::DiscoverySource::Saved => pb::DiscoverySource::Saved,
            st::DiscoverySource::DhcpOption66 => pb::DiscoverySource::Dhcp,
            st::DiscoverySource::Mdns => pb::DiscoverySource::Mdns,
            st::DiscoverySource::Manual => pb::DiscoverySource::Manual,
        }
        .into(),
        name: s.name.clone(),
        address: s.address.clone(),
    }
}

pub fn provisioning(p: &st::Provisioning) -> pb::ProvisioningStatus {
    use pb::ProvisionPhase as P;
    let (phase, failure_reason, failure_code) = match &p.phase {
        st::ProvisionPhase::Idle => (P::Idle, String::new(), None),
        st::ProvisionPhase::Discovering => (P::Discovering, String::new(), None),
        st::ProvisionPhase::AwaitingServer => (P::AwaitingServer, String::new(), None),
        st::ProvisionPhase::Handshaking => (P::Handshaking, String::new(), None),
        st::ProvisionPhase::AwaitingUser => (P::AwaitingUser, String::new(), None),
        st::ProvisionPhase::FetchingConfig => (P::FetchingConfig, String::new(), None),
        st::ProvisionPhase::Applying => (P::Applying, String::new(), None),
        st::ProvisionPhase::Provisioned => (P::Provisioned, String::new(), None),
        st::ProvisionPhase::Standalone => (P::Standalone, String::new(), None),
        // Whoever reads the web page set the phone up: the technical
        // line too.
        st::ProvisionPhase::Failed {
            reason,
            code,
            detail,
        } if !detail.is_empty() => (P::Failed, format!("{reason} ({detail})"), *code),
        st::ProvisionPhase::Failed { reason, code, .. } => (P::Failed, reason.clone(), *code),
    };
    pb::ProvisioningStatus {
        phase: phase.into(),
        failure_reason,
        failure_code,
        discovered: p.discovered.iter().map(server).collect(),
        server: p.server.as_ref().map(server).into(),
        server_user_agent: p.server_user_agent.clone(),
        users: p
            .users
            .iter()
            .map(|u| pb::ProvisionUser {
                id: u.id.clone(),
                name: u.name.clone(),
                needs_pin: u.needs_pin,
            })
            .collect(),
        assigned_user: p.assigned_user.clone(),
        attached: p.attached,
        config_md5: p.config_md5.clone(),
        offered_firmware: p.offered_firmware.clone().unwrap_or_default(),
        last_success_unix: p.last_success_unix.unwrap_or(0),
        ..Default::default()
    }
}

#[cfg(feature = "phone")]
pub fn satellite(s: &st::Satellite, config: &opendeskphone_config::Config) -> pb::Satellite {
    let url = config.satellite_url();
    let credentials = config.satellite_credentials();
    pb::Satellite {
        phase: match s.phase {
            st::SatellitePhase::Off => pb::SatellitePhase::Off,
            st::SatellitePhase::Standby => pb::SatellitePhase::Standby,
            st::SatellitePhase::Connecting => pb::SatellitePhase::Connecting,
            st::SatellitePhase::Connected => pb::SatellitePhase::Connected,
        }
        .into(),
        error: s.error.clone(),
        locked: url.locked || credentials.locked,
        url: url.value,
        has_credentials: !credentials.value.is_empty(),
    }
}

pub fn transport(t: st::Transport) -> pb::SipTransport {
    match t {
        st::Transport::Udp => pb::SipTransport::Udp,
        st::Transport::Tcp => pb::SipTransport::Tcp,
        st::Transport::Tls => pb::SipTransport::Tls,
    }
}

pub fn accounts(a: &st::Accounts) -> Vec<pb::AccountStatus> {
    a.accounts
        .iter()
        .map(|acc| {
            use pb::RegistrationState as R;
            let mut out = pb::AccountStatus {
                index: acc.id.0 as u32,
                label: if acc.label.is_empty() {
                    acc.user.clone()
                } else {
                    acc.label.clone()
                },
                user: acc.user.clone(),
                server: acc.server.clone(),
                dpma: acc.dpma,
                transport: transport(acc.transport).into(),
                is_default: a.default_account == Some(acc.id),
                ..Default::default()
            };
            out.state = match &acc.registration {
                st::Registration::Disabled => R::Disabled,
                st::Registration::Unregistered => R::Unregistered,
                st::Registration::Registering => R::Registering,
                st::Registration::Registered {
                    host,
                    expires_mono_ms,
                } => {
                    out.on_alternate_host = *host == st::ActiveHost::Alternate;
                    out.expires_in_secs = secs_until(*expires_mono_ms);
                    R::Registered
                }
                st::Registration::Failed {
                    code,
                    reason,
                    retry_mono_ms,
                } => {
                    out.code = *code as u32;
                    out.reason = reason.clone();
                    out.retry_in_secs = secs_until(*retry_mono_ms);
                    R::Failed
                }
            }
            .into();
            out
        })
        .collect()
}

pub fn party(p: &st::Party) -> pb::Party {
    pb::Party {
        name: p.name.clone(),
        number: p.number.clone(),
        uri: p.uri.clone(),
    }
}

pub fn audio_path(p: st::AudioPath) -> pb::AudioPath {
    match p {
        st::AudioPath::None => pb::AudioPath::None,
        st::AudioPath::Handset => pb::AudioPath::Handset,
        st::AudioPath::Headset => pb::AudioPath::Headset,
        st::AudioPath::Speaker => pb::AudioPath::Speaker,
    }
}

fn codec(c: st::Codec) -> pb::Codec {
    match c {
        st::Codec::Pcmu => pb::Codec::CODEC_PCMU,
        st::Codec::Pcma => pb::Codec::CODEC_PCMA,
        st::Codec::G722 => pb::Codec::CODEC_G722,
        st::Codec::G726_32 => pb::Codec::CODEC_G726_32,
        st::Codec::G729 => pb::Codec::CODEC_G729,
        st::Codec::Ilbc => pb::Codec::CODEC_ILBC,
        st::Codec::Opus => pb::Codec::CODEC_OPUS,
        st::Codec::L16 => pb::Codec::CODEC_L16,
        st::Codec::L16Wide => pb::Codec::CODEC_L16_WIDE,
        // Only FXS lines negotiate these.
        st::Codec::G723 | st::Codec::G726_16 | st::Codec::G726_24 | st::Codec::G726_40 => {
            pb::Codec::CODEC_UNSPECIFIED
        }
    }
}

/// The cause, and the SIP status code and the text of the causes that
/// carry them.
fn end_cause(c: &st::EndCause) -> (pb::EndCause, u32, String) {
    use pb::EndCause as E;
    match c {
        st::EndCause::LocalHangup => (E::LocalHangup, 0, String::new()),
        st::EndCause::RemoteHangup => (E::RemoteHangup, 0, String::new()),
        st::EndCause::Rejected => (E::Rejected, 0, String::new()),
        st::EndCause::Canceled {
            answered_elsewhere: true,
        } => (E::AnsweredElsewhere, 0, String::new()),
        st::EndCause::Canceled {
            answered_elsewhere: false,
        } => (E::Canceled, 0, String::new()),
        st::EndCause::Busy => (E::Busy, 0, String::new()),
        st::EndCause::NoAnswer => (E::NoAnswer, 0, String::new()),
        st::EndCause::Transferred => (E::Transferred, 0, String::new()),
        st::EndCause::Failed { code, reason } => (E::Failed, u32::from(*code), reason.clone()),
        st::EndCause::Error(e) => (E::Error, 0, e.clone()),
    }
}

pub fn call(c: &st::Call, focused: bool) -> pb::Call {
    use pb::CallState as S;
    let (mut held_locally, mut held_remotely) = (false, false);
    let mut cause = (pb::EndCause::Unspecified, 0, String::new());
    let state = match &c.state {
        st::CallState::Dialing => S::Dialing,
        st::CallState::Proceeding => S::Proceeding,
        st::CallState::Ringback { .. } => S::Ringback,
        st::CallState::Ringing => S::Ringing,
        st::CallState::Active => S::Active,
        st::CallState::Held { local, remote } => {
            held_locally = *local;
            held_remotely = *remote;
            S::Held
        }
        st::CallState::Transferring => S::Transferring,
        st::CallState::Ended(e) => {
            cause = end_cause(e);
            S::Ended
        }
    };
    pb::Call {
        id: c.id.0,
        account: c.account.0 as u32,
        direction: match c.direction {
            st::Direction::Incoming => pb::CallDirection::Incoming,
            st::Direction::Outgoing => pb::CallDirection::Outgoing,
        }
        .into(),
        state: state.into(),
        remote: Some(party(&c.remote)).into(),
        started_unix: c.started_unix,
        duration_secs: c.duration_secs(mono_ms()),
        codec: c.codec.map(codec).unwrap_or_default().into(),
        srtp: c.srtp,
        muted: c.muted,
        in_conference: c.in_conference,
        held_locally,
        held_remotely,
        end_cause: cause.0.into(),
        focused,
        rx_packets: c.stats.rx_packets,
        tx_packets: c.stats.tx_packets,
        rx_lost: c.stats.rx_lost,
        jitter_ms: c.stats.jitter_ms as u32,
        paging: c.paging,
        end_code: cause.1,
        end_reason: cause.2,
    }
}

pub fn audio(a: &st::Audio) -> pb::AudioStatus {
    let (dsp, dsp_detail) = match &a.dsp {
        st::DspStatus::NotStarted => (pb::DspState::NotStarted, String::new()),
        st::DspStatus::Starting => (pb::DspState::Starting, String::new()),
        st::DspStatus::Running => (pb::DspState::Running, String::new()),
        st::DspStatus::Failed(e) => (pb::DspState::Failed, e.clone()),
    };
    pb::AudioStatus {
        path: audio_path(a.path).into(),
        off_hook: a.off_hook,
        headset_mode: a.headset_mode,
        muted: a.muted,
        handset_volume: a.handset_volume as u32,
        headset_volume: a.headset_volume as u32,
        speaker_volume: a.speaker_volume as u32,
        ringer_volume: a.ringer_volume as u32,
        ringing: a.ringing,
        dsp: dsp.into(),
        dsp_detail,
    }
}

#[cfg_attr(not(feature = "phone"), allow(unused_variables))]
pub fn calls_snapshot(s: &st::State) -> pb::CallsSnapshot {
    pb::CallsSnapshot {
        #[cfg(feature = "phone")]
        calls: s
            .calls
            .calls
            .iter()
            .map(|c| call(c, s.calls.focused == Some(c.id)))
            .collect(),
        #[cfg(feature = "phone")]
        audio: Some(audio(&s.audio)).into(),
        #[cfg(feature = "phone")]
        features: Some(pb::FeatureStatus {
            dnd: s.features.dnd,
            forward_always: s.features.forward.always.clone(),
            forward_busy: s.features.forward.busy.clone(),
            forward_no_answer: s.features.forward.no_answer.clone(),
            forward_no_answer_secs: s.features.forward.no_answer_secs as u32,
        })
        .into(),
        #[cfg(feature = "phone")]
        mwi: s
            .mwi
            .accounts
            .iter()
            .map(|m| pb::MwiStatus {
                account: m.account.0 as u32,
                waiting: m.waiting,
                new_messages: m.new,
                old_messages: m.old,
            })
            .collect(),
        #[cfg(feature = "phone")]
        missed_unseen: s.call_log.missed_unseen,
        ..Default::default()
    }
}

pub fn firmware(u: &st::Update, version: &st::FirmwareVersion) -> pb::FirmwareStatus {
    use pb::UpdatePhase as P;
    let (phase, percent, error) = match &u.phase {
        st::UpdatePhase::Idle => (P::Idle, 0, String::new()),
        st::UpdatePhase::Receiving { percent } => (P::Receiving, *percent, String::new()),
        st::UpdatePhase::Checking => (P::Checking, 0, String::new()),
        st::UpdatePhase::Erasing { percent } => (P::Erasing, *percent, String::new()),
        st::UpdatePhase::WritingKernel { percent } => (P::WritingKernel, *percent, String::new()),
        st::UpdatePhase::WritingRootfs { percent } => (P::WritingRootfs, *percent, String::new()),
        st::UpdatePhase::Verifying { percent } => (P::Verifying, *percent, String::new()),
        st::UpdatePhase::Committing => (P::Committing, 0, String::new()),
        st::UpdatePhase::Complete => (P::Complete, 100, String::new()),
        st::UpdatePhase::Failed(e) => (P::Failed, 0, e.clone()),
    };
    let (trial, trial_boots_left, rollback_reason) = match &u.trial {
        st::TrialBoot::None => (pb::TrialBoot::Unspecified, 0, String::new()),
        st::TrialBoot::Pending { boots_left } => {
            (pb::TrialBoot::Pending, *boots_left as u32, String::new())
        }
        st::TrialBoot::RolledBack { reason } => (pb::TrialBoot::RolledBack, 0, reason.clone()),
    };
    pb::FirmwareStatus {
        phase: phase.into(),
        percent: percent as u32,
        error,
        running_version: version.dotted(),
        running_bank: match u.running_bank {
            Some(st::Bank::A) => pb::Bank::BANK_A,
            Some(st::Bank::B) => pb::Bank::BANK_B,
            None => pb::Bank::BANK_UNSPECIFIED,
        }
        .into(),
        trial: trial.into(),
        trial_boots_left,
        rollback_reason,
        incoming_version: u.incoming_version.clone(),
        incoming_is_stock: u.incoming_is_stock,
        uploaded: None.into(),
    }
}

fn subsystem(s: st::Subsystem) -> pb::Subsystem {
    match s {
        st::Subsystem::Core => pb::Subsystem::Core,
        st::Subsystem::Config => pb::Subsystem::Config,
        st::Subsystem::Net => pb::Subsystem::Net,
        st::Subsystem::Sip => pb::Subsystem::Sip,
        st::Subsystem::Media => pb::Subsystem::Media,
        st::Subsystem::Dpma => pb::Subsystem::Dpma,
        st::Subsystem::Ui => pb::Subsystem::Ui,
        st::Subsystem::Apps => pb::Subsystem::Apps,
        st::Subsystem::Web => pb::Subsystem::Web,
        st::Subsystem::Ssh => pb::Subsystem::Ssh,
        st::Subsystem::Update => pb::Subsystem::Update,
    }
}

/// The health of `subsystems`; those without a report are stopped.
pub fn health(h: &st::Health, subsystems: &[st::Subsystem]) -> Vec<pb::SubsystemHealth> {
    subsystems
        .iter()
        .map(|s| {
            use pb::HealthState as H;
            let (state, detail) = match h.status(*s) {
                st::HealthStatus::Stopped => (H::Stopped, String::new()),
                st::HealthStatus::Starting => (H::Starting, String::new()),
                st::HealthStatus::Ok => (H::Ok, String::new()),
                st::HealthStatus::Degraded(d) => (H::Degraded, d.clone()),
                st::HealthStatus::Failed(d) => (H::Failed, d.clone()),
            };
            pb::SubsystemHealth {
                subsystem: subsystem(*s).into(),
                state: state.into(),
                detail,
            }
        })
        .collect()
}
