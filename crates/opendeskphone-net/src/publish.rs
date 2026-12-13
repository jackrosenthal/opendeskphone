//! The manager's state in the state store's `Network` topic.

use opendeskphone_state as st;

use crate::state::{
    AddressSource, NetState, Phase, PortState, ScanSecurity, Uplink, VlanSource, WifiFailure,
    WifiState, WifiStatus,
};
use crate::{NetConfig, PcPort, PortMode};

/// Copies `state`, from a manager running `active`, into `store`.
pub fn publish(store: &st::Store, state: &NetState, active: &NetConfig) {
    let port = |p: &PortState| st::PortLink {
        up: p.present && p.link,
        speed: if p.link {
            p.speed.unwrap_or(0).min(u16::MAX as u32) as u16
        } else {
            0
        },
        full_duplex: p.link && p.full_duplex.unwrap_or(false),
    };
    let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
    let synced = state.time_synced;
    store.update::<st::Network, _>(|n| {
        n.phase = match state.phase {
            Phase::Up => st::NetPhase::Up,
            Phase::Starting | Phase::WaitingForInterfaces | Phase::WaitingForLink => {
                st::NetPhase::Down
            }
            Phase::LldpDiscovery | Phase::AcquiringAddress => st::NetPhase::Configuring,
        };
        n.detail = state.last_error.clone().unwrap_or_default();
        n.lan = port(&state.lan);
        n.pc = port(&state.pc);
        n.pc_port_enabled =
            active.pc_port == PcPort::Bridged && active.pc_port_mode != PortMode::Off;
        n.vlan.voice_id = state.vlan_id;
        n.vlan.source = match state.vlan_source {
            Some(VlanSource::Manual) => st::VlanSource::Config,
            Some(VlanSource::Lldp) => st::VlanSource::Lldp,
            None => st::VlanSource::None,
        };
        n.vlan.voice_priority = state.qos.rtp_pcp;
        n.vlan.dscp = state.qos.rtp_dscp;
        n.vlan.pc_id = active.pc_vlan_id;
        n.ipv4 = match &state.ipv4 {
            Some(v) => {
                let keep = n.ipv4.address == Some(v.address) && n.ipv4.lease_obtained_mono_ms != 0;
                st::Ipv4State {
                    source: match v.source {
                        AddressSource::Dhcp => st::AddrSource::Dhcp,
                        AddressSource::Static => st::AddrSource::Static,
                        // The state has no link-local source.
                        AddressSource::LinkLocal => st::AddrSource::None,
                    },
                    address: Some(v.address),
                    prefix_len: v.prefix_len,
                    gateway: v.gateways.first().copied(),
                    lease_secs: v.lease_secs.unwrap_or(0),
                    lease_obtained_mono_ms: if keep {
                        n.ipv4.lease_obtained_mono_ms
                    } else {
                        st::clock::mono_ms()
                    },
                    dhcp_server: v.dhcp_server,
                }
            }
            None => st::Ipv4State::default(),
        };
        n.ipv6 = state
            .ipv6
            .iter()
            .map(|a| st::Ipv6Address {
                address: *a,
                prefix_len: 64,
                source: st::AddrSource::Slaac,
            })
            .collect();
        n.dns = state.dns.clone();
        n.domain = state.domain.clone().unwrap_or_default();
        n.dhcp_tftp_server = state.tftp_server.clone().unwrap_or_default();
        n.ntp_servers = state.ntp_servers.iter().map(|a| a.to_string()).collect();
        if synced && n.ntp_synced_mono_ms.is_none() {
            n.ntp_synced_mono_ms = Some(st::clock::mono_ms());
        }
        n.lldp = state.lldp_neighbors.first().map(|l| st::LldpNeighbor {
            chassis_id: hex(&l.chassis_id),
            port_id: hex(&l.port_id),
            system_name: l.system_name.clone().unwrap_or_default(),
            port_description: l.port_description.clone().unwrap_or_default(),
        });
        n.uplink = match state.uplink {
            Uplink::Ethernet => st::Uplink::Ethernet,
            Uplink::Wifi => st::Uplink::Wifi,
        };
        publish_wifi(&mut n.wifi, &state.wifi);
    });
    if synced {
        store.update::<st::System, _>(|s| s.time_synced = true);
    }
}

fn publish_wifi(to: &mut st::Wifi, w: &WifiState) {
    let text = |ssid: &[u8]| String::from_utf8_lossy(ssid).into_owned();
    let scan: Vec<st::WifiAp> = w
        .scan
        .iter()
        .map(|e| st::WifiAp {
            ssid: text(&e.ssid),
            bssid: e.bssid.to_string(),
            signal_dbm: e.signal_dbm,
            freq_mhz: e.freq_mhz,
            security: match e.security {
                ScanSecurity::Open => st::WifiSecurity::Open,
                ScanSecurity::Wpa2Psk => st::WifiSecurity::Wpa2Personal,
                ScanSecurity::Unsupported => st::WifiSecurity::Unsupported,
            },
        })
        .collect();
    // A scan that ended, or new results without the start of the scan
    // ever seen here.
    if (to.scanning && !w.scanning) || (!w.scanning && scan != to.scan) {
        to.last_scan_mono_ms = Some(st::clock::mono_ms());
    }
    to.present = w.present;
    to.scanning = w.scanning;
    to.scan = scan;
    to.adapter_update = w.adapter_update;
    to.adapter_update_failure = w.adapter_update_failure.map(|f| {
        use crate::state::AdapterUpdateFailure as F;
        match f {
            F::Lost => st::AdapterUpdateFailure::Lost,
            F::BadHash => st::AdapterUpdateFailure::BadHash,
            F::TooLarge => st::AdapterUpdateFailure::TooLarge,
            F::WrongImage => st::AdapterUpdateFailure::WrongImage,
            F::Flash => st::AdapterUpdateFailure::Flash,
            F::Dropped => st::AdapterUpdateFailure::Dropped,
            F::TimedOut => st::AdapterUpdateFailure::TimedOut,
            F::NoRestart => st::AdapterUpdateFailure::NoRestart,
            F::RolledBack => st::AdapterUpdateFailure::RolledBack,
            F::NoReturn => st::AdapterUpdateFailure::NoReturn,
        }
    });
    to.status = match &w.status {
        WifiStatus::Disconnected => st::WifiStatus::Disconnected,
        WifiStatus::Connecting { ssid } => st::WifiStatus::Connecting { ssid: text(ssid) },
        WifiStatus::Connected {
            ssid,
            bssid,
            signal_dbm,
            freq_mhz,
        } => st::WifiStatus::Connected {
            ssid: text(ssid),
            bssid: bssid.to_string(),
            signal_dbm: *signal_dbm,
            freq_mhz: *freq_mhz,
        },
        WifiStatus::Failed { ssid, failure } => st::WifiStatus::Failed {
            ssid: text(ssid),
            failure: match failure {
                WifiFailure::WrongPassphrase => st::WifiFailure::WrongPassphrase,
                WifiFailure::NotFound => st::WifiFailure::NotFound,
                WifiFailure::Rejected(detail) => st::WifiFailure::Rejected {
                    detail: detail.clone(),
                },
                WifiFailure::NoAddress => st::WifiFailure::NoAddress,
                WifiFailure::Other(detail) => st::WifiFailure::Other {
                    detail: detail.clone(),
                },
            },
        },
    };
}
