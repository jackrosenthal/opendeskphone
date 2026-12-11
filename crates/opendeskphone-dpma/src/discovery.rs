//! Where the client looks for a provisioning server, for every device.
//!
//! The integrator obtains DHCP option 66 and browses [`MDNS_SERVICE`] on
//! its network stack, and passes both to [`crate::DpmaHandle::network`]
//! as they are.  The client turns them into [`candidates`] and starts over
//! when the candidates change while it has no server.  A device with a
//! server menu ([`crate::DpmaConfig::server_menu`]) waits for the user's
//! choice among them; one without uses the first.

use alloc::string::ToString;
use alloc::vec::Vec;
use core::time::Duration;

use dpma_proto::client::sip_uri;
use opendeskphone_state::{DiscoveredServer, DiscoverySource, ProvisionPhase, Provisioning};

/// The mDNS-SD service type of DPMA provisioning servers.
pub const MDNS_SERVICE: &str = "_digiumproxy._udp.local";

/// How long one mDNS browse listens.
pub const BROWSE_WINDOW: Duration = Duration::from_secs(3);

/// How often to browse again while [`browse_again`] holds.  Browse also
/// when the device's address changes, and forget what an earlier network
/// announced.
pub const BROWSE_EVERY: Duration = Duration::from_secs(30);

/// Whether the integrator keeps browsing every [`BROWSE_EVERY`]: while the
/// client waits for a server.
pub fn browse_again(p: &Provisioning) -> bool {
    p.phase == ProvisionPhase::AwaitingServer
}

/// A `_digiumproxy._udp` announcement as a server: the TXT record's
/// `sipUrl` when it has one, else `host` (an address or a name) and
/// `port`.
pub fn announced(
    instance: &str,
    sip_url: Option<&str>,
    host: &str,
    port: u16,
) -> Option<DiscoveredServer> {
    let address = match sip_url.map(str::trim).filter(|u| is_sip(u)) {
        Some(url) => url.to_string(),
        None if host.is_empty() => return None,
        None => alloc::format!("{host}:{port}"),
    };
    Some(DiscoveredServer {
        source: DiscoverySource::Mdns,
        name: if instance.is_empty() {
            address.clone()
        } else {
            instance.to_string()
        },
        address,
    })
}

/// The servers discovery offers, in order: DHCP option 66 when it has the
/// `sip:` form (otherwise it names some other kind of provisioning
/// server), then the mDNS answers by name and address, each server once.
/// The order does not depend on the order of the answers.
pub fn candidates(option66: Option<&str>, mdns: &[DiscoveredServer]) -> Vec<DiscoveredServer> {
    let mut found = Vec::new();
    if let Some(o) = option66.map(str::trim).filter(|o| is_sip(o)) {
        found.push(DiscoveredServer {
            source: DiscoverySource::DhcpOption66,
            name: o.to_string(),
            address: o.to_string(),
        });
    }
    let mut mdns = mdns.to_vec();
    mdns.sort_by(|a, b| (&a.name, &a.address).cmp(&(&b.name, &b.address)));
    for m in mdns {
        if !found.iter().any(|f| same(&f.address, &m.address)) {
            found.push(m);
        }
    }
    found
}

/// Whether two servers' addresses, each a SIP URI or `host:port`, are the
/// same server.
pub fn same(a: &str, b: &str) -> bool {
    sip_uri(a) == sip_uri(b)
}

fn is_sip(s: &str) -> bool {
    s.starts_with("sip:") || s.starts_with("sips:")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mdns(name: &str, address: &str) -> DiscoveredServer {
        DiscoveredServer {
            source: DiscoverySource::Mdns,
            name: name.into(),
            address: address.into(),
        }
    }

    #[test]
    fn announcements() {
        assert_eq!(
            announced("PBX", None, "10.0.0.5", 5060).unwrap().address,
            "10.0.0.5:5060"
        );
        let d = announced(
            "PBX",
            Some("sip:proxy@10.0.0.5:5062;transport=tcp"),
            "10.0.0.5",
            5060,
        )
        .unwrap();
        assert_eq!(d.address, "sip:proxy@10.0.0.5:5062;transport=tcp");
        assert_eq!(
            announced("", Some("http://x"), "pbx.local", 5060)
                .unwrap()
                .name,
            "pbx.local:5060"
        );
        assert!(announced("PBX", None, "", 5060).is_none());
    }

    #[test]
    fn order() {
        let a = mdns("A", "sip:proxy@10.0.0.9:5060");
        let b = mdns("B", "10.0.0.5:5060");
        let dup = mdns("C", "sip:proxy@10.0.0.1");
        let found = candidates(Some(" sip:proxy@10.0.0.1 "), &[b.clone(), dup, a.clone()]);
        let addresses: Vec<&str> = found.iter().map(|f| f.address.as_str()).collect();
        assert_eq!(
            addresses,
            [
                "sip:proxy@10.0.0.1",
                "sip:proxy@10.0.0.9:5060",
                "10.0.0.5:5060"
            ]
        );
        assert_eq!(found[0].source, DiscoverySource::DhcpOption66);
        assert_eq!(
            candidates(None, &[b.clone(), a.clone()]),
            candidates(None, &[a, b])
        );
        assert!(candidates(Some("tftp.example"), &[]).is_empty());
    }
}
