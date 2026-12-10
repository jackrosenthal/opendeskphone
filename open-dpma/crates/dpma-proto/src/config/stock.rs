//! The setting IDs of the stock D-series firmware (`<setting id=".."
//! value=".."/>`) and the [`Config`] paths they map to, in one table for
//! both directions: a server writing stock XML from a [`Config`], and a
//! phone moving its stock settings into one.

use super::*;
use crate::prelude::*;
use alloc::borrow::ToOwned;

/// How a stock value is read and written.  An empty stock value is unset.
#[derive(Clone, Copy, Debug)]
pub enum Conversion {
    /// As it is.
    Text,
    /// A decimal number; blanks around it are skipped.
    Number,
    /// `1` or `0`; `true`, `yes`, and `on` and their opposites are read too.
    Bool,
    /// As [`Conversion::Bool`], for a setting of the opposite sense.
    InvertedBool,
    /// Stock spellings, read in any case, with the enum values they stand
    /// for.
    Enum(&'static [(&'static str, &'static str)]),
    /// A dotted netmask for a prefix length.
    Netmask,
    /// A number; a negative one is unset.
    UnsetIfNegative,
    /// The address of the static IPv4 DNS server at this position of
    /// `network.static_ipv4.dns`, as it is.
    StaticDns(usize),
}

#[derive(Clone, Copy, Debug)]
pub struct StockSetting {
    pub id: &'static str,
    pub path: &'static str,
    pub conversion: Conversion,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StockError {
    /// The table has no such setting ID.
    UnknownId,
    BadValue,
}

impl core::fmt::Display for StockError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            StockError::UnknownId => "not a setting of Open Desk Phone",
            StockError::BadValue => "not a value of this setting",
        })
    }
}

#[cfg(feature = "std")]
impl std::error::Error for StockError {}

const PORT_MODES: &[(&str, &str)] = &[
    ("auto", "PORT_MODE_AUTO"),
    ("10hd", "PORT_MODE_10_HALF"),
    ("10fd", "PORT_MODE_10_FULL"),
    ("100hd", "PORT_MODE_100_HALF"),
    ("100fd", "PORT_MODE_100_FULL"),
    ("1000fd", "PORT_MODE_1000_FULL"),
    ("off", "PORT_MODE_OFF"),
];

macro_rules! table {
    ($($id:literal => $path:literal, $conversion:expr;)*) => {
        pub static SETTINGS: &[StockSetting] = &[
            $(StockSetting { id: $id, path: $path, conversion: $conversion },)*
        ];
    };
}

use Conversion::*;

table! {
    "network_enable_dhcp" => "network.dhcp", Bool;
    "network_static_ip_address" => "network.static_ipv4.address", Text;
    "network_subnet_mask" => "network.static_ipv4.prefix_length", Netmask;
    "network_default_gateway" => "network.static_ipv4.gateway", Text;
    "network_primary_dns_server" => "network.static_ipv4.dns", StaticDns(0);
    "network_secondary_dns_server" => "network.static_ipv4.dns", StaticDns(1);
    "network_domain_name" => "network.static_ipv4.domain", Text;
    "network_disable_arping" => "network.arp_probe", InvertedBool;
    "network_ipv6_enabled" => "network.ipv6.enabled", Bool;
    "network_ipv6_preferred" => "network.ipv6.preferred", Bool;
    "network6_static_ip_address" => "network.ipv6.address", Text;
    "network6_mask" => "network.ipv6.prefix_length", Number;
    "network6_default_gateway" => "network.ipv6.gateway", Text;
    "network_vlan_discovery_mode" => "network.vlan.discovery", Enum(&[
        ("NONE", "VLAN_DISCOVERY_NONE"),
        ("LLDP", "VLAN_DISCOVERY_LLDP"),
        ("MANUAL", "VLAN_DISCOVERY_MANUAL"),
    ]);
    "network_vlan_id" => "network.vlan.id", Number;
    "pc_vlan_id" => "network.vlan.pc_id", Number;
    "pc_qos" => "network.vlan.pc_priority", Number;
    "lan_port_mode" => "network.lan_port_mode", Enum(PORT_MODES);
    "pc_port_mode" => "network.pc_port_mode", Enum(PORT_MODES);
    "sip_dscp" => "network.qos.sip_dscp", Number;
    "rtp_dscp" => "network.qos.rtp_dscp", Number;
    "sip_qos" => "network.qos.sip_priority", Number;
    "rtp_qos" => "network.qos.rtp_priority", Number;
    "sip_dscp_with_lldp_override" => "network.qos.sip_dscp_lldp", UnsetIfNegative;
    "rtp_dscp_with_lldp_override" => "network.qos.rtp_dscp_lldp", UnsetIfNegative;
    "8021x_passthrough" => "network.dot1x.passthrough", Bool;
    "8021x_eapol_on_disconnect" => "network.dot1x.eapol_on_disconnect", Bool;
    "time_zone" => "time.time_zone", Text;
    "time_source" => "time.source", Enum(&[
        ("ntp", "TIME_SOURCE_NTP"),
        ("manual", "TIME_SOURCE_MANUAL"),
    ]);
    "ntp_server" => "time.ntp_server", Text;
    "ntp_resync" => "time.ntp_resync_seconds", Number;
    "ntp_prefer_option42" => "time.ntp_prefer_option42", Bool;
    "transport_udp_enabled" => "sip.udp_enabled", Bool;
    "transport_udp_port" => "sip.udp_port", Number;
    "transport_tcp_enabled" => "sip.tcp_enabled", Bool;
    "transport_tcp_port" => "sip.tcp_port", Number;
    "transport_tls_allowed" => "sip.tls_enabled", Bool;
    "transport_tls_port" => "sip.tls_port", Number;
    "tls_allow_wildcard_certs" => "sip.tls_allow_wildcard_certs", Bool;
    "allow_insecure_ssl" => "sip.allow_insecure_tls", Bool;
    "accept_local_calls" => "sip.accept_local_calls", Enum(&[
        ("any", "ACCEPT_LOCAL_CALLS_ANY"),
        ("host", "ACCEPT_LOCAL_CALLS_HOST"),
        ("none", "ACCEPT_LOCAL_CALLS_NONE"),
    ]);
    "default_dial_plan" => "sip.default_dial_plan", Text;
    "udp_ka_interval" => "sip.udp_keepalive_seconds", Number;
    "enable_check_sync" => "sip.check_sync", Bool;
    "send_mac_with_useragent" => "sip.send_mac_in_user_agent", Bool;
    "retransmit_until_response" => "sip.retransmit_until_response", Bool;
    "in_switchvox_environment" => "sip.switchvox", Bool;
    "enable_logging" => "logging.enabled", Bool;
    "log_server" => "logging.server", Text;
    "log_port" => "logging.port", Number;
    "log_level" => "logging.level", Enum(&[
        ("error", "LOG_LEVEL_ERROR"),
        ("warning", "LOG_LEVEL_WARNING"),
        ("information", "LOG_LEVEL_INFORMATION"),
        ("debug", "LOG_LEVEL_DEBUG"),
    ]);
    "web_ui_enabled" => "access.web_ui_enabled", Bool;
    "login_password" => "access.admin_password", Text;
    "ringer_volume" => "audio.ringer_volume", Number;
    "handset_volume" => "audio.handset_volume", Number;
    "speaker_volume" => "audio.speaker_volume", Number;
    "headset_volume" => "audio.headset_volume", Number;
    "call_waiting_tone" => "audio.call_waiting_tone", Bool;
    "ehs" => "audio.ehs", Enum(&[
        ("auto", "EHS_AUTO"),
        ("plantronics", "EHS_PLANTRONICS"),
        ("jabra_iq", "EHS_JABRA_IQ"),
    ]);
    "active_ringtone" => "audio.ringtone", Text;
    "default_ringtone" => "audio.default_ringtone", Text;
    "brightness" => "display.brightness", Number;
    "contrast" => "display.contrast", Number;
    "backlight_timeout" => "display.backlight_timeout_seconds", Number;
    "dim_backlight" => "display.dim_backlight", Bool;
    "backlight_dim_level" => "display.backlight_dim_level", Number;
    "idle_cycle_seconds" => "display.idle_cycle_seconds", Number;
    "locale" => "display.locale", Text;
    "time_short_format" => "display.time_format", Text;
    "date_short_format" => "display.date_format", Text;
    "name_format" => "contacts.name_format", Enum(&[
        ("first_last", "NAME_FORMAT_FIRST_LAST"),
        ("last_first", "NAME_FORMAT_LAST_FIRST"),
    ]);
    "contacts_max_subscriptions" => "contacts.max_subscriptions", Number;
    "blf_contact_group" => "contacts.blf_contact_group", Text;
    "enable_blf_on_unused_line_keys" => "blf.unused_line_keys", Bool;
    "blf_page_return_timeout" => "blf.page_return_seconds", Number;
    "page_linekeys" => "blf.page_line_keys", Bool;
    "parking_lot_extension" => "parking.extension", Text;
    "parking_lot_enable_blind_transfer" => "parking.blind_transfer", Bool;
    "expansion_enable" => "expansion.enabled", Bool;
    "tone_country" => "region.tone_country", Text;
}

pub fn find(id: &str) -> Option<&'static StockSetting> {
    SETTINGS.iter().find(|s| s.id == id)
}

impl StockSetting {
    /// The path's value for a stock value; `None`: unset.
    pub fn from_stock(&self, value: &str) -> Result<Option<String>, StockError> {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let bool_of = |v: &str| match v.to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => Ok(true),
            "0" | "false" | "no" | "off" => Ok(false),
            _ => Err(StockError::BadValue),
        };
        let number = || trimmed.parse::<i64>().map_err(|_| StockError::BadValue);
        Ok(Some(match self.conversion {
            Text | StaticDns(_) => value.to_owned(),
            Number => number()?.to_string(),
            Bool => bool_of(trimmed)?.to_string(),
            InvertedBool => (!bool_of(trimmed)?).to_string(),
            Enum(spellings) => spellings
                .iter()
                .find(|(stock, _)| stock.eq_ignore_ascii_case(trimmed))
                .ok_or(StockError::BadValue)?
                .1
                .to_owned(),
            Netmask => {
                let mask: core::net::Ipv4Addr =
                    trimmed.parse().map_err(|_| StockError::BadValue)?;
                let mask = u32::from(mask);
                if mask.leading_ones() + mask.trailing_zeros() != 32 {
                    return Err(StockError::BadValue);
                }
                mask.leading_ones().to_string()
            }
            UnsetIfNegative => match number()? {
                n if n < 0 => return Ok(None),
                n => n.to_string(),
            },
        }))
    }

    /// The stock value for the path's value, in [`super::Fields`]' text
    /// form.
    pub fn to_stock(&self, value: &str) -> Result<String, StockError> {
        let bool_of = |v: &str| match v {
            "true" => Ok(true),
            "false" => Ok(false),
            _ => Err(StockError::BadValue),
        };
        let digit = |b: bool| if b { "1" } else { "0" }.to_owned();
        Ok(match self.conversion {
            Text | Number | UnsetIfNegative | StaticDns(_) => value.to_owned(),
            Bool => digit(bool_of(value)?),
            InvertedBool => digit(!bool_of(value)?),
            Enum(spellings) => spellings
                .iter()
                .find(|(_, name)| *name == value)
                .ok_or(StockError::BadValue)?
                .0
                .to_owned(),
            Netmask => {
                let bits: u32 = value
                    .parse()
                    .ok()
                    .filter(|b| *b <= 32)
                    .ok_or(StockError::BadValue)?;
                core::net::Ipv4Addr::from(u32::MAX.checked_shl(32 - bits).unwrap_or(0)).to_string()
            }
        })
    }
}

/// Sets `config` from one stock setting; an unset value clears the path.
pub fn apply(config: &mut Config, id: &str, value: &str) -> Result<(), StockError> {
    let setting = find(id).ok_or(StockError::UnknownId)?;
    let value = setting.from_stock(value)?;
    if let StaticDns(n) = setting.conversion {
        set_static_dns(config, n, value);
        return Ok(());
    }
    match value {
        Some(v) => config.set_path(setting.path, &v),
        None => config.clear_path(setting.path),
    }
    .map_err(|_| StockError::BadValue)
}

/// Sets or clears the address at `n`, padding the list with empty
/// addresses, and drops the empty addresses from its end.
fn set_static_dns(config: &mut Config, n: usize, address: Option<String>) {
    if address.is_none() && !config.network.static_ipv4.dns.is_set() {
        return;
    }
    let items = &mut config
        .network
        .get_or_insert_default()
        .static_ipv4
        .get_or_insert_default()
        .dns
        .get_or_insert_default()
        .items;
    if items.len() <= n {
        items.resize_with(n + 1, Default::default);
    }
    items[n] = address.unwrap_or_default();
    while items.last().is_some_and(String::is_empty) {
        items.pop();
    }
}

/// The stock settings that `config` sets, in table order.  A value the
/// stock firmware has no spelling for is left out.
pub fn render(config: &Config) -> Vec<(&'static str, String)> {
    SETTINGS
        .iter()
        .filter_map(|s| {
            let value = match s.conversion {
                StaticDns(n) => config
                    .network
                    .static_ipv4
                    .dns
                    .items
                    .get(n)
                    .filter(|a| !a.is_empty())?
                    .clone(),
                _ => config.get_path(s.path).ok()??,
            };
            Some((s.id, s.to_stock(&value).ok()?))
        })
        .collect()
}
