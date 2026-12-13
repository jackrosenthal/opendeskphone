//! Open Desk Phone networking.
//!
//! One crate for everything between the kernel's network devices and the
//! phone's SIP, provisioning, and web code:
//!
//! * [`netlink`]: links, addresses, routes, bridges, and VLANs over rtnetlink.
//! * [`nl80211`], [`wpa`]: a Wi-Fi station with WPA2-Personal.  A model
//!   without Wi-Fi takes an ESP32-C3 adapter on a serial port instead, through
//!   a TAP interface.
//! * [`topology`]: the PC-port bridge, PC-port VLAN, voice VLAN, and
//!   802.1X pass-through on the mainline DSA switch driver.
//! * [`dhcp4`], [`dhcp6`]: address configuration.
//! * [`ipv4ll`]: an IPv4 link-local address when DHCP has no lease.
//! * [`dns`]: a stub resolver with the record types SIP needs.
//! * [`sntp`]: the clock.
//! * [`lldp`]: LLDP with LLDP-MED, and the stock voice-VLAN selection rule.
//! * [`mdns`]: discovery of `_digiumproxy._udp` provisioning servers.
//! * [`eapol`]: EAPOL logoff for a PC unplugged from the PC jack.
//! * [`qos`]: DSCP and 802.1p marking for sockets.
//! * [`manager`]: [`NetManager`], which runs all of the above from one
//!   [`NetConfig`] and publishes a [`NetState`].
//!
//! Everything is async for a single-threaded tokio runtime, has no C
//! dependencies, and knows nothing about the other `opendeskphone-*` crates
//! but the adapter's link protocol, `opendeskphone-espwifi`.

#![allow(clippy::collapsible_if, clippy::chunks_exact_to_as_chunks)]

pub mod config;
pub mod dhcp4;
pub mod dhcp6;
pub mod dns;
pub mod eapol;
mod espwifi;
pub mod ethtool;
pub mod ipv4ll;
pub mod lldp;
pub mod manager;
pub mod mdns;
pub mod netlink;
pub mod nl80211;
#[doc(hidden)]
pub mod packet;
pub mod qos;
pub mod sntp;
pub mod state;
mod sys;
pub mod topology;
mod wifi;
pub mod wpa;

pub use config::{
    DEFAULT_ETHERNET_GRACE, EspAdapter, IfaceNames, Ipv4Config, Ipv6Config, LldpConfig, NetConfig,
    NtpConfig, PcPort, QosConfig, VlanDiscovery, WifiConfig, WifiNetwork, WifiSecurity,
};
pub use dns::Resolver;
pub use espwifi::set_in_call;
pub use ethtool::PortMode;
pub use manager::NetManager;
pub use qos::{QosMarks, TrafficClass};
pub use state::{
    AdapterUpdateFailure, AddressSource, Ipv4State, NetState, Phase, PortState, ScanEntry,
    ScanSecurity, Uplink, VlanSource, WifiFailure, WifiState, WifiStatus,
};
pub use sys::{MacAddr, if_index, parse_enet_cfg_mac, set_realtime_clock};
