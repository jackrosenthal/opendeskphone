//! The phone's way to the installer, for the recovery program, which has no
//! DHCP client.

use core::net::Ipv4Addr;
use std::vec::Vec;

/// The kernel's IPv4 routes.
pub const ROUTES: &str = "/proc/net/route";

#[derive(Debug, PartialEq, Eq)]
pub struct Route {
    pub prefix_len: u8,
    /// `None` when the installer is on the phone's subnet.
    pub gateway: Option<Ipv4Addr>,
}

/// The route from the phone's address `phone` to `server`, from the text of
/// [`ROUTES`].
pub fn route(routes: &str, phone: Ipv4Addr, server: Ipv4Addr) -> Option<Route> {
    // The kernel prints addresses as native words of network-order bytes.
    let address = |field: &str| u32::from_str_radix(field, 16).ok().map(u32::swap_bytes);
    let routes: Vec<_> = routes
        .lines()
        .skip(1)
        .filter_map(|line| {
            let fields: Vec<&str> = line.split_ascii_whitespace().collect();
            let [to, gateway, mask] = [1, 2, 7].map(|i| fields.get(i).copied().and_then(address));
            Some((to?, gateway?, mask?))
        })
        .collect();
    let reaching = |to: Ipv4Addr| {
        let to = u32::from(to);
        let matching = routes
            .iter()
            .filter(move |(net, _, mask)| to & mask == *net);
        matching.max_by_key(|(_, _, mask)| mask.count_ones())
    };
    let (_, _, mask) = routes
        .iter()
        .filter(|(net, gateway, mask)| {
            *gateway == 0 && *mask != 0 && u32::from(phone) & mask == *net
        })
        .max_by_key(|(_, _, mask)| mask.count_ones())?;
    let (_, gateway, _) = reaching(server)?;
    Some(Route {
        prefix_len: mask.count_ones() as u8,
        gateway: (*gateway != 0).then(|| (*gateway).into()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_subnet_and_the_gateway() {
        let routes = "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\n\
                      eth0\t00000000\t0104000A\t0003\t0\t0\t0\t00000000\t0\n\
                      eth0\t0000FEA9\t00000000\t0001\t0\t0\t0\t0000FFFF\t0\n\
                      eth0\t0004000A\t00000000\t0001\t0\t0\t0\t00FCFFFF\t0\n";
        let phone = Ipv4Addr::new(10, 0, 4, 17);
        let to = |a, b, c, d| route(routes, phone, Ipv4Addr::new(a, b, c, d));
        let direct = Route {
            prefix_len: 22,
            gateway: None,
        };
        let routed = Route {
            prefix_len: 22,
            gateway: Some(Ipv4Addr::new(10, 0, 4, 1)),
        };
        assert_eq!(to(10, 0, 7, 2), Some(direct));
        assert_eq!(to(192, 0, 2, 1), Some(routed));
        assert_eq!(route(routes, Ipv4Addr::new(192, 0, 2, 9), phone), None);
        assert_eq!(route("", phone, phone), None);
    }
}
