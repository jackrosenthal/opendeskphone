//! The Wi-Fi parts of `NetworkService`.  The state goes out in
//! `NetworkStatus.wifi`.

use super::command;
use crate::http::Ctx;
use crate::pb;
use crate::rpc::{Code, ConnectError};
use opendeskphone_state::{self as st, Command};
use std::net::Ipv4Addr;

/// Refuses on a model without Wi-Fi, where no subsystem would answer.
fn wifi_model(ctx: &Ctx) -> Result<(), ConnectError> {
    if ctx.app.store.model().any_wifi() {
        Ok(())
    } else {
        Err(ConnectError::new(
            Code::Unimplemented,
            "Wi-Fi is not supported on this model.",
        ))
    }
}

fn ssid(text: &str) -> Result<String, ConnectError> {
    if (1..=32).contains(&text.len()) {
        Ok(text.to_owned())
    } else {
        Err(ConnectError::invalid_argument(
            "The network name must be 1 to 32 bytes.",
        ))
    }
}

fn passphrase(p: &str) -> Result<(), ConnectError> {
    let ok = if p.len() == 64 {
        p.bytes().all(|b| b.is_ascii_hexdigit())
    } else {
        (8..=63).contains(&p.len()) && p.bytes().all(|b| (0x20..0x7f).contains(&b))
    };
    if ok {
        Ok(())
    } else {
        Err(ConnectError::invalid_argument(
            "The passphrase must be 8 to 63 characters, or 64 hexadecimal digits.",
        ))
    }
}

fn ipv4(a: Option<&pb::WifiIpv4>) -> Result<st::WifiIpv4, ConnectError> {
    let Some(a) = a.filter(|a| !a.dhcp) else {
        return Ok(st::WifiIpv4::Dhcp);
    };
    let ip = |what: &str, v: &str| -> Result<Option<Ipv4Addr>, ConnectError> {
        if v.is_empty() {
            return Ok(None);
        }
        v.parse().map(Some).map_err(|_| {
            ConnectError::invalid_argument(format!("{what} is not a valid IPv4 address."))
        })
    };
    let address = ip("The address", &a.static_ip)?;
    let mask = ip("The subnet mask", &a.subnet_mask)?;
    let gateway = ip("The gateway", &a.gateway)?;
    let dns = [
        ip("The primary DNS server", &a.primary_dns)?,
        ip("The secondary DNS server", &a.secondary_dns)?,
    ];
    let (Some(address), Some(mask)) = (address, mask) else {
        return Err(ConnectError::invalid_argument(
            "A static IP address and subnet mask are required.",
        ));
    };
    let mask = u32::from(mask);
    if mask == 0 || mask.leading_ones() + mask.trailing_zeros() != 32 {
        return Err(ConnectError::invalid_argument("Invalid subnet mask."));
    }
    Ok(st::WifiIpv4::Static {
        address,
        prefix_len: mask.leading_ones() as u8,
        gateway,
        dns: dns.into_iter().flatten().collect(),
    })
}

pub async fn scan_wifi(
    ctx: Ctx,
    _req: pb::ScanWifiRequest,
) -> Result<pb::ScanWifiResponse, ConnectError> {
    wifi_model(&ctx)?;
    command(&ctx.app.store, Command::WifiScan).await?;
    Ok(pb::ScanWifiResponse {})
}

pub async fn save_wifi_network(
    ctx: Ctx,
    req: pb::SaveWifiNetworkRequest,
) -> Result<pb::SaveWifiNetworkResponse, ConnectError> {
    wifi_model(&ctx)?;
    let ssid = ssid(&req.ssid)?;
    let (security, passphrase) = match req.security.as_known() {
        Some(pb::WifiSecurity::Open) => (st::WifiSecurity::Open, None),
        Some(pb::WifiSecurity::Wpa2Personal) => {
            match &req.passphrase {
                Some(p) => passphrase(p)?,
                None => {
                    let saved = ctx
                        .app
                        .store
                        .get::<st::Network>()
                        .wifi
                        .saved
                        .iter()
                        .any(|n| {
                            n.ssid == ssid
                                && n.security == st::WifiSecurity::Wpa2Personal
                                && n.source == st::WifiSource::Local
                        });
                    if !saved {
                        return Err(ConnectError::invalid_argument("Enter the passphrase."));
                    }
                }
            }
            (st::WifiSecurity::Wpa2Personal, req.passphrase)
        }
        _ => {
            return Err(ConnectError::invalid_argument(
                "The phone can join only open and WPA2-Personal networks.",
            ));
        }
    };
    let ipv4 = ipv4(req.ipv4.as_option())?;
    command(
        &ctx.app.store,
        Command::WifiSave {
            ssid,
            security,
            passphrase,
            hidden: req.hidden,
            ipv4,
        },
    )
    .await?;
    Ok(pb::SaveWifiNetworkResponse {})
}

pub async fn forget_wifi_network(
    ctx: Ctx,
    req: pb::ForgetWifiNetworkRequest,
) -> Result<pb::ForgetWifiNetworkResponse, ConnectError> {
    wifi_model(&ctx)?;
    command(
        &ctx.app.store,
        Command::WifiForget {
            ssid: ssid(&req.ssid)?,
        },
    )
    .await?;
    Ok(pb::ForgetWifiNetworkResponse {})
}

pub async fn connect_wifi_network(
    ctx: Ctx,
    req: pb::ConnectWifiNetworkRequest,
) -> Result<pb::ConnectWifiNetworkResponse, ConnectError> {
    wifi_model(&ctx)?;
    command(
        &ctx.app.store,
        Command::WifiConnect {
            ssid: ssid(&req.ssid)?,
        },
    )
    .await?;
    Ok(pb::ConnectWifiNetworkResponse {})
}
