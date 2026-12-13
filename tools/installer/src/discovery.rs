//! Finding devices: the hosts to probe, and the scan that asks each
//! family about each host.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context, anyhow, bail};
use futures::StreamExt;
use ipnet::Ipv4Net;
use tokio::net::TcpStream;
use tokio_util::sync::CancellationToken;

use crate::family::{Device, Family, Net, Scheme, Target};
use crate::neighbors;

/// The longest prefix an interface's subnet is scanned with: a larger
/// subnet is scanned only around the interface's address.
pub const CAP: u8 = 22;
/// The shortest prefix `--subnet` takes.
pub const MAX_SUBNET: u8 = 16;

/// A subnet to scan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Subnet {
    pub net: Ipv4Net,
    /// The interface it was found on; `None` for one the user named.
    pub interface: Option<String>,
    /// The interface's subnet was larger and has been narrowed to `net`.
    pub capped: bool,
}

/// The IPv4 subnets of the local interfaces, other than loopback.
pub fn local_subnets() -> anyhow::Result<Vec<Subnet>> {
    let mut out: Vec<Subnet> = Vec::new();
    for iface in if_addrs::get_if_addrs().context("listing the network interfaces")? {
        let if_addrs::IfAddr::V4(v4) = &iface.addr else {
            continue;
        };
        if iface.is_loopback() || v4.ip.is_link_local() {
            continue;
        }
        let (net, capped) = narrow(v4.ip, v4.prefixlen, CAP);
        if !out.iter().any(|s| s.net == net) {
            out.push(Subnet {
                net,
                interface: Some(iface.name.clone()),
                capped,
            });
        }
    }
    Ok(out)
}

/// The subnet of `addr`/`prefix`, narrowed to the `cap`-bit subnet around
/// `addr` when it is larger; and whether it was narrowed.
pub fn narrow(addr: Ipv4Addr, prefix: u8, cap: u8) -> (Ipv4Net, bool) {
    let prefix = prefix.min(32);
    let capped = prefix < cap;
    let net = Ipv4Net::new(addr, prefix.max(cap)).expect("prefix of at most 32");
    (net.trunc(), capped)
}

/// Parses `--subnet`.
pub fn parse_subnet(s: &str) -> anyhow::Result<Subnet> {
    let net: Ipv4Net = s
        .parse()
        .or_else(|_| s.parse::<Ipv4Addr>().map(Ipv4Net::from))
        .map_err(|_| anyhow!("{s:?} is not an IPv4 subnet, e.g., 192.0.2.0/24"))?;
    if net.prefix_len() < MAX_SUBNET {
        bail!("{s} is larger than /{MAX_SUBNET}");
    }
    Ok(Subnet {
        net: net.trunc(),
        interface: None,
        capped: false,
    })
}

/// The hosts of `subnet`, but `skip` (the installer's own addresses): of
/// subnets of up to /30, without the network and broadcast addresses.
pub fn hosts(subnet: &Subnet, skip: &[IpAddr]) -> Vec<Target> {
    subnet
        .net
        .hosts()
        .filter(|a| !skip.contains(&IpAddr::V4(*a)))
        .map(|a| Target {
            host: IpAddr::V4(a),
            port: None,
            scheme: None,
        })
        .collect()
}

/// The installer's own addresses.
pub fn own_addresses() -> Vec<IpAddr> {
    if_addrs::get_if_addrs()
        .map(|v| v.into_iter().map(|i| i.ip()).collect())
        .unwrap_or_default()
}

/// Parses an address the user typed: `192.0.2.5`, `192.0.2.5:8080`,
/// `http://192.0.2.5:8080`, `https://phone.example`, or a host name.
pub async fn parse_target(s: &str) -> anyhow::Result<Target> {
    let s = s.trim();
    let (scheme, rest) = if let Some(r) = s.strip_prefix("http://") {
        (Some(Scheme::Http), r)
    } else if let Some(r) = s.strip_prefix("https://") {
        (Some(Scheme::Https), r)
    } else {
        (None, s)
    };
    let rest = rest.trim_end_matches('/');
    if rest.is_empty() || rest.contains('/') {
        bail!("{s:?} is not an address, e.g., 192.0.2.5 or 192.0.2.5:8080");
    }
    if let Ok(host) = rest.parse::<IpAddr>() {
        return Ok(Target {
            host,
            port: None,
            scheme,
        });
    }
    if let Ok(sa) = rest.parse::<SocketAddr>() {
        return Ok(Target {
            host: sa.ip(),
            port: Some(sa.port()),
            scheme,
        });
    }
    let (name, port) = match rest.rsplit_once(':') {
        Some((name, port)) => (
            name,
            Some(
                port.parse::<u16>()
                    .map_err(|_| anyhow!("{s:?}: bad port"))?,
            ),
        ),
        None => (rest, None),
    };
    let host = tokio::net::lookup_host((name, port.unwrap_or(0)))
        .await
        .with_context(|| format!("looking up {name}"))?
        .map(|sa| sa.ip())
        .min_by_key(|ip| ip.is_ipv6())
        .ok_or_else(|| anyhow!("{name} has no address"))?;
    Ok(Target { host, port, scheme })
}

#[derive(Debug)]
pub enum ScanEvent {
    Probed { done: usize, total: usize },
    Found(Device),
}

/// Asks the families about each target, `concurrency` targets at a time.
/// A target without a port is asked about only when a port of the family
/// answers a TCP connection; the first family to recognize it wins.  Then
/// the families are asked about each target that answered on no port by
/// its MAC address, when the neighbor table holds one.
pub async fn scan(
    net: &Net,
    families: &[Arc<dyn Family>],
    targets: Vec<Target>,
    concurrency: usize,
    cancel: &CancellationToken,
    on_event: &(dyn Fn(ScanEvent) + Sync),
) {
    let total = targets.len();
    let done = AtomicUsize::new(0);
    let silent = Mutex::new(targets.clone());
    let work = futures::stream::iter(targets).for_each_concurrent(concurrency.max(1), |target| {
        let (done, silent) = (&done, &silent);
        async move {
            let (found, answered) = tokio::select! {
                r = probe(net, families, &target) => r,
                _ = cancel.cancelled() => (None, false),
            };
            if found.is_some() || answered {
                silent.lock().unwrap().retain(|t| *t != target);
            }
            if let Some(device) = found {
                log::info!(
                    "{target}: {} {} {:?}",
                    device.family,
                    device.model,
                    device.version
                );
                on_event(ScanEvent::Found(device));
            }
            let done = done.fetch_add(1, Ordering::Relaxed) + 1;
            on_event(ScanEvent::Probed { done, total });
        }
    });
    tokio::select! {
        () = work => {}
        () = cancel.cancelled() => return,
    }
    let table = neighbors::table();
    for target in silent.into_inner().unwrap() {
        let Some(&(_, mac)) = table.iter().find(|(a, _)| *a == target.host) else {
            continue;
        };
        if let Some(device) = families.iter().find_map(|f| f.detect_mac(&target, mac)) {
            log::info!("{target}: {} by MAC {mac}", device.family);
            on_event(ScanEvent::Found(device));
        }
    }
}

/// The device a family recognized, and whether a port answered a TCP
/// connection, as asked only of a target without a port.
async fn probe(net: &Net, families: &[Arc<dyn Family>], target: &Target) -> (Option<Device>, bool) {
    let open: Vec<u16> = match target.port {
        Some(p) => vec![p],
        None => {
            let mut ports: Vec<u16> = families.iter().flat_map(|f| f.ports()).copied().collect();
            ports.sort_unstable();
            ports.dedup();
            let checks = ports.iter().map(|&p| async move {
                let connect = TcpStream::connect((target.host, p));
                matches!(
                    tokio::time::timeout(net.probe_timeout, connect).await,
                    Ok(Ok(_))
                )
                .then_some(p)
            });
            futures::future::join_all(checks)
                .await
                .into_iter()
                .flatten()
                .collect()
        }
    };
    if open.is_empty() {
        return (None, false);
    }
    let answered = target.port.is_none();
    for family in families {
        let theirs: Vec<u16> = match target.port {
            Some(_) => open.clone(),
            None => open
                .iter()
                .copied()
                .filter(|p| family.ports().contains(p))
                .collect(),
        };
        if theirs.is_empty() {
            continue;
        }
        if let Some(d) = family.detect(net, target, &theirs).await {
            return (Some(d), answered);
        }
    }
    (None, answered)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn narrows_large_subnets() {
        let a = Ipv4Addr::new(10, 1, 7, 9);
        assert_eq!(narrow(a, 24, CAP), ("10.1.7.0/24".parse().unwrap(), false));
        assert_eq!(narrow(a, 22, CAP), ("10.1.4.0/22".parse().unwrap(), false));
        assert_eq!(narrow(a, 8, CAP), ("10.1.4.0/22".parse().unwrap(), true));
    }

    #[test]
    fn enumerates_hosts() {
        let s = parse_subnet("192.0.2.0/30").unwrap();
        let own = [IpAddr::from([192, 0, 2, 2])];
        let found: Vec<_> = hosts(&s, &own).into_iter().map(|t| t.host).collect();
        assert_eq!(found, [IpAddr::from([192, 0, 2, 1])]);

        let one = parse_subnet("127.0.0.1/32").unwrap();
        assert_eq!(hosts(&one, &[]).len(), 1);
        assert_eq!(
            hosts(&parse_subnet("10.0.0.0/22").unwrap(), &[]).len(),
            1022
        );
    }

    #[test]
    fn subnet_limits() {
        assert!(parse_subnet("10.0.0.0/15").is_err());
        assert_eq!(
            parse_subnet("192.0.2.77/24").unwrap().net,
            "192.0.2.0/24".parse::<Ipv4Net>().unwrap()
        );
        assert_eq!(parse_subnet("192.0.2.7").unwrap().net.prefix_len(), 32);
        assert!(parse_subnet("not a subnet").is_err());
    }

    #[tokio::test]
    async fn parses_targets() {
        let t = parse_target("192.0.2.5").await.unwrap();
        assert_eq!(
            (t.host, t.port, t.scheme),
            ([192, 0, 2, 5].into(), None, None)
        );
        let t = parse_target("192.0.2.5:8480").await.unwrap();
        assert_eq!(t.port, Some(8480));
        let t = parse_target("https://[2001:db8::1]:8443/").await.unwrap();
        assert_eq!(
            (t.host, t.port, t.scheme),
            (
                "2001:db8::1".parse().unwrap(),
                Some(8443),
                Some(Scheme::Https)
            )
        );
        assert!(parse_target("http://192.0.2.5/path").await.is_err());
        assert!(parse_target("192.0.2.5:port").await.is_err());
    }
}
