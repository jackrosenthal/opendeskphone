//! The observable result of network bring-up.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use crate::lldp::Neighbor;
use crate::qos::QosMarks;
use crate::sys::MacAddr;

/// Where bring-up stands.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Starting,
    /// The switch interfaces have not appeared yet (drivers still loading).
    WaitingForInterfaces,
    WaitingForLink,
    /// Listening for the switch's LLDP-MED policy.
    LldpDiscovery,
    /// Interfaces are set up; waiting for an address.
    AcquiringAddress,
    /// An address is configured.
    Up,
}

/// One switch port.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PortState {
    pub present: bool,
    pub link: bool,
    /// Mb/s.
    pub speed: Option<u32>,
    pub full_duplex: Option<bool>,
}

/// How the voice VLAN was chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VlanSource {
    Manual,
    Lldp,
}

/// How the IPv4 address was obtained.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddressSource {
    Dhcp,
    Static,
    /// Claimed in `169.254.0.0/16` while DHCP has no lease; see
    /// [`crate::Ipv4Config::Dhcp`].
    LinkLocal,
}

/// The configured IPv4 address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ipv4State {
    pub address: Ipv4Addr,
    pub prefix_len: u8,
    pub gateways: Vec<Ipv4Addr>,
    pub source: AddressSource,
    /// DHCP only.
    pub dhcp_server: Option<Ipv4Addr>,
    /// DHCP only; `u32::MAX` is infinite.
    pub lease_secs: Option<u32>,
}

/// Everything consumers need to know about the network.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NetState {
    pub phase: Phase,
    pub lan: PortState,
    pub pc: PortState,
    pub mac: Option<MacAddr>,
    /// The interface that carries the phone's IP traffic: the bridge, the
    /// LAN port, or a VLAN device on one of them.  (Stock wrote this to
    /// `/var/tmp/network-interface`.)
    pub interface: String,
    /// Whether the PC and LAN jacks are bridged.
    pub bridged: bool,
    pub vlan_id: Option<u16>,
    pub vlan_source: Option<VlanSource>,
    /// Markings for SIP and RTP sockets, after LLDP-MED overrides.
    pub qos: QosMarks,
    pub ipv4: Option<Ipv4State>,
    /// Global IPv6 addresses on the IP interface.
    pub ipv6: Vec<Ipv6Addr>,
    /// Resolvers in use, in order.
    pub dns: Vec<IpAddr>,
    pub domain: Option<String>,
    /// DHCP option 42.
    pub ntp_servers: Vec<IpAddr>,
    /// DHCP option 66; a `sip:` value names the provisioning proxy.
    pub tftp_server: Option<String>,
    /// DHCP option 67.
    pub bootfile: Option<String>,
    /// Every option in the current DHCPv4 lease.
    pub dhcp_options: BTreeMap<u8, Vec<u8>>,
    /// Whether SNTP has succeeded since boot.
    pub time_synced: bool,
    pub lldp_neighbors: Vec<Neighbor>,
    /// The phone's address on the expansion-module VLAN, once the
    /// interface for it exists.
    pub expansion: Option<Ipv4Addr>,
    /// The most recent problem worth showing a user, if any.
    pub last_error: Option<String>,
    /// The link `interface`, the addresses, and the resolvers belong to.
    pub uplink: Uplink,
    pub wifi: WifiState,
}

/// The link that carries the phone's IP traffic.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Uplink {
    #[default]
    Ethernet,
    /// Taken when the LAN port has been without link for the Ethernet
    /// grace period, and kept until Ethernet has an IPv4 address again.
    Wifi,
}

/// How a scanned network is secured.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScanSecurity {
    Open,
    Wpa2Psk,
    /// WEP, WPA with TKIP only, WPA3-only, Enterprise, or management frame
    /// protection required.
    Unsupported,
}

/// One network found by a scan: its strongest access point.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScanEntry {
    pub ssid: Vec<u8>,
    pub bssid: MacAddr,
    pub signal_dbm: i16,
    pub freq_mhz: u16,
    pub security: ScanSecurity,
}

/// Why joining failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WifiFailure {
    WrongPassphrase,
    /// No saved network is in range.  The status's `ssid` is the one asked
    /// for with [`crate::NetManager::wifi_connect`], or empty.
    NotFound,
    /// Authentication or association refused.
    Rejected(String),
    /// Associated, but no address was obtained.
    NoAddress,
    Other(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum WifiStatus {
    #[default]
    Disconnected,
    Connecting {
        ssid: Vec<u8>,
    },
    Connected {
        ssid: Vec<u8>,
        bssid: MacAddr,
        signal_dbm: i16,
        freq_mhz: u16,
    },
    Failed {
        ssid: Vec<u8>,
        failure: WifiFailure,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WifiState {
    /// The Wi-Fi interface exists.
    pub present: bool,
    pub status: WifiStatus,
    pub scanning: bool,
    /// From the last scan, one entry per SSID, strongest first.
    pub scan: Vec<ScanEntry>,
    /// An update of the Wi-Fi adapter's firmware is under way: how much of
    /// the image the adapter has, in percent.
    pub adapter_update: Option<u8>,
    /// Why the last update of the adapter's firmware failed.
    pub adapter_update_failure: Option<AdapterUpdateFailure>,
}

/// Why an update of the Wi-Fi adapter's firmware failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdapterUpdateFailure {
    /// The adapter stopped answering during the transfer.
    Lost,
    /// The image the adapter wrote has another SHA-256 than the phone's.
    BadHash,
    /// The image is larger than the adapter's free app slot.
    TooLarge,
    /// The image is not for the adapter's chip.
    WrongImage,
    /// The adapter could not write to flash.
    Flash,
    /// The adapter ended the update without a reason.
    Dropped,
    /// The transfer took longer than three minutes.
    TimedOut,
    /// The adapter installed the image, but did not restart.
    NoRestart,
    /// The adapter restarted with the old firmware: the new firmware did
    /// not start.
    RolledBack,
    /// The adapter did not answer after restarting.
    NoReturn,
}

impl std::fmt::Display for AdapterUpdateFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            AdapterUpdateFailure::Lost => "the adapter stopped answering during the transfer",
            AdapterUpdateFailure::BadHash => "the image the adapter wrote has the wrong SHA-256",
            AdapterUpdateFailure::TooLarge => {
                "the image is larger than the adapter's free app slot"
            }
            AdapterUpdateFailure::WrongImage => "the image is not for the adapter's chip",
            AdapterUpdateFailure::Flash => "the adapter could not write to flash",
            AdapterUpdateFailure::Dropped => "the adapter ended the update",
            AdapterUpdateFailure::TimedOut => "the transfer took longer than three minutes",
            AdapterUpdateFailure::NoRestart => "the adapter did not restart into the new firmware",
            AdapterUpdateFailure::RolledBack => {
                "the new firmware did not start, and the adapter went back to the old firmware"
            }
            AdapterUpdateFailure::NoReturn => "the adapter did not answer after restarting",
        })
    }
}

impl NetState {
    /// True once an IPv4 or global IPv6 address is configured.
    pub fn has_address(&self) -> bool {
        self.ipv4.is_some() || !self.ipv6.is_empty()
    }
}
