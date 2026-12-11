//! `NetworkService`'s settings.

use alloc::borrow::ToOwned;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::net::Ipv4Addr;

use opendeskphone_config::nvstore::ConfigStore;
use opendeskphone_config::view::StaticIpv4;
use opendeskphone_config::{Config, SettingSource};
use opendeskphone_state::Model;

use super::config::clean;
use super::status::network_status;
use super::{config_error, view};
use crate::{Error, Host, convert, pb};

/// The static address in effect, when it is the provisioning server's.
fn served_static(cfg: &Config) -> Option<StaticIpv4> {
    cfg.static_ipv4()
        .filter(|s| s.source == SettingSource::Provisioned)
}

/// The settings that say how the device gets its address.
fn addressing(path: &str) -> bool {
    path == "network.dhcp" || path.starts_with("network.static_ipv4.")
}

/// The view's spelling of the VLAN discovery mode.
#[cfg(feature = "phone")]
fn vlan_discovery_mode(stored: &str) -> pb::VlanDiscoveryMode {
    match stored.to_ascii_uppercase().as_str() {
        "MANUAL" => pb::VlanDiscoveryMode::Manual,
        "LLDP" => pb::VlanDiscoveryMode::Lldp,
        _ => pb::VlanDiscoveryMode::None,
    }
}

/// The setting value for a port mode as the view spells it.
#[cfg(feature = "phone")]
fn port_mode_name(mode: &str) -> Option<&'static str> {
    Some(match mode {
        "auto" => "PORT_MODE_AUTO",
        "10hd" => "PORT_MODE_10_HALF",
        "10fd" => "PORT_MODE_10_FULL",
        "100hd" => "PORT_MODE_100_HALF",
        "100fd" => "PORT_MODE_100_FULL",
        "1000fd" => "PORT_MODE_1000_FULL",
        "off" => "PORT_MODE_OFF",
        _ => return None,
    })
}

pub fn network_settings<H: Host>(h: &H) -> pb::NetworkSettings {
    let cfg = view(h);
    let n = cfg.network();
    let t = cfg.time();
    let ip = |a: Option<Ipv4Addr>| a.map(|a| a.to_string()).unwrap_or_default();
    // The server's static address, when in effect, is what the form shows.
    let served = served_static(&cfg);
    let (dhcp, static_ip, subnet_mask, gateway, dns) = match &served {
        Some(s) => (
            false,
            Some(s.address),
            Some(convert::subnet_mask(s.prefix_len)),
            s.gateway,
            s.dns.clone(),
        ),
        None => (n.dhcp, n.static_ip, n.subnet_mask, n.gateway, n.dns.clone()),
    };
    pb::NetworkSettings {
        addressing_provisioned: served.is_some(),
        dhcp,
        static_ip: ip(static_ip),
        subnet_mask: ip(subnet_mask),
        gateway: ip(gateway),
        primary_dns: ip(dns.first().copied()),
        secondary_dns: ip(dns.get(1).copied()),
        domain: n.domain.unwrap_or_default(),
        #[cfg(feature = "phone")]
        vlan_discovery_mode: vlan_discovery_mode(&n.vlan_discovery_mode).into(),
        #[cfg(feature = "phone")]
        vlan_id: n.vlan_id.map(u32::from),
        #[cfg(feature = "phone")]
        pc_vlan_id: n.pc_vlan_id.map(u32::from),
        #[cfg(feature = "phone")]
        pc_qos: n.pc_qos as u32,
        #[cfg(feature = "phone")]
        pc_port_mode: n.pc_port_mode,
        #[cfg(feature = "phone")]
        lan_port_mode: n.lan_port_mode,
        #[cfg(feature = "phone")]
        sip_dscp: n.sip_dscp as u32,
        #[cfg(feature = "phone")]
        rtp_dscp: n.rtp_dscp as u32,
        #[cfg(feature = "phone")]
        sip_qos: n.sip_qos as u32,
        #[cfg(feature = "phone")]
        rtp_qos: n.rtp_qos as u32,
        #[cfg(feature = "phone")]
        dot1x_passthrough: n.dot1x_passthrough,
        ntp_server: t.ntp_server,
        time_zone: t.time_zone,
        #[cfg(feature = "phone")]
        ipv6_enabled: n.ipv6_enabled,
        ..Default::default()
    }
}

pub async fn get_network<H: Host>(
    h: &H,
    _req: pb::GetNetworkRequest,
) -> Result<pb::GetNetworkResponse, Error> {
    let settings = network_settings(h);
    Ok(pb::GetNetworkResponse {
        status: Some(network_status(h)).into(),
        settings: Some(settings).into(),
    })
}

/// The settings to change for the form; `None` unsets one.
fn changes(s: &pb::NetworkSettings) -> Result<Vec<(&'static str, Option<String>)>, Error> {
    let ip = |what: &str, v: &str| -> Result<(), Error> {
        if v.is_empty() || v.parse::<Ipv4Addr>().is_ok() {
            Ok(())
        } else {
            Err(Error::invalid(format!(
                "{what} is not a valid IPv4 address."
            )))
        }
    };
    ip("The address", &s.static_ip)?;
    ip("The subnet mask", &s.subnet_mask)?;
    ip("The gateway", &s.gateway)?;
    ip("The primary DNS server", &s.primary_dns)?;
    ip("The secondary DNS server", &s.secondary_dns)?;
    if !s.dhcp {
        if s.static_ip.is_empty() || s.subnet_mask.is_empty() {
            return Err(Error::invalid(
                "A static IP address and subnet mask are required.",
            ));
        }
        let mask = u32::from(s.subnet_mask.parse::<Ipv4Addr>().expect("checked"));
        if mask == 0 || mask.leading_ones() + mask.trailing_zeros() != 32 {
            return Err(Error::invalid("Invalid subnet mask."));
        }
    }
    #[cfg(feature = "phone")]
    let phone = phone_changes(s)?;
    for (what, v) in [
        ("The domain", &s.domain),
        ("The NTP server", &s.ntp_server),
        ("The time zone", &s.time_zone),
    ] {
        clean(what, v, 255)?;
    }
    let text = |v: &str| (!v.is_empty()).then(|| v.to_owned());
    let prefix = (!s.subnet_mask.is_empty()).then(|| {
        u32::from(s.subnet_mask.parse::<Ipv4Addr>().expect("checked"))
            .leading_ones()
            .to_string()
    });
    let dns: Vec<String> = [&s.primary_dns, &s.secondary_dns]
        .into_iter()
        .filter_map(|d| text(d))
        .collect();
    let mut changes: Vec<(&'static str, Option<String>)> = vec![
        ("network.dhcp", Some(s.dhcp.to_string())),
        ("network.static_ipv4.address", text(&s.static_ip)),
        ("network.static_ipv4.prefix_length", prefix),
        ("network.static_ipv4.gateway", text(&s.gateway)),
        (
            "network.static_ipv4.dns",
            (!dns.is_empty()).then(|| opendeskphone_config::pb::list_text(&dns)),
        ),
        ("network.static_ipv4.domain", text(&s.domain)),
    ];
    #[cfg(feature = "phone")]
    changes.extend(phone);
    // Left alone when the form sends them empty.
    for (path, v) in [
        ("time.ntp_server", text(&s.ntp_server)),
        ("time.time_zone", text(&s.time_zone)),
    ] {
        if v.is_some() {
            changes.push((path, v));
        }
    }
    Ok(changes)
}

/// The changes for the fields only a phone's form shows: the VLANs, QoS,
/// the port modes, 802.1X, and IPv6.
#[cfg(feature = "phone")]
fn phone_changes(s: &pb::NetworkSettings) -> Result<Vec<(&'static str, Option<String>)>, Error> {
    let vlan = |what: &str, v: Option<u32>| match v {
        Some(id) if !(1..=4094).contains(&id) => {
            Err(Error::invalid(format!("{what} must be 1 to 4094.")))
        }
        _ => Ok(()),
    };
    vlan("The VLAN ID", s.vlan_id)?;
    vlan("The PC port VLAN ID", s.pc_vlan_id)?;
    if s.sip_dscp > 63 || s.rtp_dscp > 63 {
        return Err(Error::invalid("DSCP must be 0 to 63."));
    }
    if s.sip_qos > 7 || s.rtp_qos > 7 || s.pc_qos > 7 {
        return Err(Error::invalid("802.1p priority must be 0 to 7."));
    }
    let mode = match s.vlan_discovery_mode.as_known() {
        Some(pb::VlanDiscoveryMode::None) => "VLAN_DISCOVERY_NONE",
        Some(pb::VlanDiscoveryMode::Manual) => "VLAN_DISCOVERY_MANUAL",
        Some(pb::VlanDiscoveryMode::Lldp) => "VLAN_DISCOVERY_LLDP",
        Some(pb::VlanDiscoveryMode::Unspecified) | None => {
            return Err(Error::invalid("no VLAN discovery mode"));
        }
    };
    if mode == "VLAN_DISCOVERY_MANUAL" && s.vlan_id.is_none() {
        return Err(Error::invalid("Enter a voice VLAN ID."));
    }
    let port_mode = |what: &str, v: &str| -> Result<Option<String>, Error> {
        if v.is_empty() {
            return Ok(None);
        }
        port_mode_name(v)
            .map(|m| Some(m.to_owned()))
            .ok_or_else(|| Error::invalid(format!("{what} is not a port mode.")))
    };
    let num = |v: Option<u32>| v.map(|v| v.to_string());
    let mut changes: Vec<(&'static str, Option<String>)> = vec![
        ("network.vlan.discovery", Some(mode.to_owned())),
        ("network.vlan.id", num(s.vlan_id)),
        ("network.vlan.pc_id", num(s.pc_vlan_id)),
        ("network.vlan.pc_priority", num(Some(s.pc_qos))),
        ("network.qos.sip_dscp", num(Some(s.sip_dscp))),
        ("network.qos.rtp_dscp", num(Some(s.rtp_dscp))),
        ("network.qos.sip_priority", num(Some(s.sip_qos))),
        ("network.qos.rtp_priority", num(Some(s.rtp_qos))),
        (
            "network.dot1x.passthrough",
            Some(s.dot1x_passthrough.to_string()),
        ),
        ("network.ipv6.enabled", Some(s.ipv6_enabled.to_string())),
    ];
    // Left alone when the form sends them empty.
    for (path, v) in [
        (
            "network.pc_port_mode",
            port_mode("The PC port mode", &s.pc_port_mode)?,
        ),
        (
            "network.lan_port_mode",
            port_mode("The LAN port mode", &s.lan_port_mode)?,
        ),
    ] {
        if v.is_some() {
            changes.push((path, v));
        }
    }
    Ok(changes)
}

/// Writes the changes that differ from the settings in effect.
fn apply(
    changes: Vec<(&'static str, Option<String>)>,
    model: Model,
) -> impl FnOnce(&mut ConfigStore) -> Result<(), Error> + Send + 'static {
    move |c| {
        let cfg = Config::from_store(c, 0, model);
        // Write only what differs, so untouched settings stay provisioned
        // (and locked ones do not fail the whole save).  While the server's
        // static address is in effect the form shows it, not the device's
        // address settings, which stay as they are.
        let served = served_static(&cfg).is_some();
        let diff: Vec<(&str, Option<String>)> = changes
            .into_iter()
            .filter(|(path, _)| !(served && addressing(path)))
            .filter(|(path, v)| cfg.get(path) != *v)
            .collect();
        let set: Vec<(&str, &str)> = diff
            .iter()
            .filter_map(|(path, v)| Some((*path, v.as_deref()?)))
            .collect();
        if !set.is_empty() {
            c.set_many(&set).map_err(config_error)?;
        }
        for (path, _) in diff.iter().filter(|(_, v)| v.is_none()) {
            c.unset(path).map_err(config_error)?;
        }
        Ok(())
    }
}

pub async fn set_network_settings<H: Host>(
    h: &H,
    req: pb::SetNetworkSettingsRequest,
) -> Result<pb::SetNetworkSettingsResponse, Error> {
    let settings = req
        .settings
        .as_option()
        .ok_or_else(|| Error::invalid("no settings"))?;
    let changes = changes(settings)?;
    h.change(true, apply(changes, h.store().model())).await?;
    if req.apply {
        h.reconfigure_network();
    }
    Ok(pb::SetNetworkSettingsResponse {})
}
