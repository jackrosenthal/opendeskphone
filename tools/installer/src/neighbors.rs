//! The neighbor (ARP) table: the MAC addresses of the hosts on the local
//! links that answered the scan, its TCP ports open or not.

use std::net::IpAddr;

pub use macaddr::MacAddr6 as Mac;

/// The table's complete entries; empty where the installer cannot read
/// the table.
pub fn table() -> Vec<(IpAddr, Mac)> {
    #[cfg(target_os = "linux")]
    {
        use procfs::net::ARPFlags;
        match procfs::net::arp() {
            Ok(entries) => entries
                .into_iter()
                .filter(|e| e.flags.contains(ARPFlags::COM))
                .filter_map(|e| Some((IpAddr::V4(e.ip_address), Mac::from(e.hw_address?))))
                .collect(),
            Err(e) => {
                log::debug!("reading the neighbor table: {e}");
                Vec::new()
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    Vec::new()
}

pub fn mac_of(host: IpAddr) -> Option<Mac> {
    table()
        .into_iter()
        .find(|(a, _)| *a == host)
        .map(|(_, m)| m)
}

/// The MAC `delta` addresses from `mac`, e.g., -1 for the one before.
pub fn offset(mac: Mac, delta: i64) -> Mac {
    let mut n = [0; 8];
    n[2..].copy_from_slice(mac.as_bytes());
    let n = u64::from_be_bytes(n).wrapping_add_signed(delta) & 0xFFFF_FFFF_FFFF;
    let b = n.to_be_bytes();
    Mac::new(b[2], b[3], b[4], b[5], b[6], b[7])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offsets_carry() {
        let mac: Mac = "00:0B:82:00:00:FF".parse().unwrap();
        assert_eq!(offset(mac, 1), "00:0B:82:00:01:00".parse().unwrap());
        assert_eq!(offset(offset(mac, 1), -1), mac);
    }
}
