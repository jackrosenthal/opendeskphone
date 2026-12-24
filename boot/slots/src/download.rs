//! The firmware package that a migration has the loader's recovery fetch:
//! the boot state's `odp_tftp`, such as
//! `10.0.4.17/24 10.0.4.1 10.0.7.2:41234 42715136 <SHA-256 in hex>`, for
//! the phone's address, the gateway or `-`, the TFTP server, and the
//! package's size and hash.

#[cfg(feature = "std")]
pub mod route;

use core::fmt;
use core::net::{Ipv4Addr, SocketAddrV4};
use core::str::FromStr;

pub const VARIABLE: &str = "odp_tftp";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Download {
    pub phone: Ipv4Addr,
    pub prefix_len: u8,
    pub gateway: Option<Ipv4Addr>,
    pub server: SocketAddrV4,
    pub size: u32,
    pub sha256: [u8; 32],
}

impl Download {
    /// `None` for a value of any other form.
    pub fn parse(value: &[u8]) -> Option<Download> {
        let mut words = core::str::from_utf8(value).ok()?.split(' ');
        let (phone, prefix_len) = words.next()?.split_once('/')?;
        let gateway = words.next()?;
        let download = Download {
            phone: phone.parse().ok()?,
            prefix_len: prefix_len.parse().ok().filter(|&n| n <= 32)?,
            gateway: match gateway {
                "-" => None,
                _ => Some(gateway.parse().ok()?),
            },
            server: words.next()?.parse().ok()?,
            size: words.next()?.parse().ok()?,
            sha256: hash(words.next()?)?,
        };
        words.next().is_none().then_some(download)
    }
}

/// The part of a [`Download`] that the installer knows, as the argument of a
/// migration program: `<server>:<port>/<size>/<SHA-256>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Package {
    pub server: SocketAddrV4,
    pub size: u32,
    pub sha256: [u8; 32],
}

impl fmt::Display for Package {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}/", self.server, self.size)?;
        self.sha256.iter().try_for_each(|b| write!(f, "{b:02x}"))
    }
}

impl FromStr for Package {
    type Err = &'static str;

    fn from_str(text: &str) -> Result<Package, &'static str> {
        let parse = || {
            let mut words = text.split('/');
            let package = Package {
                server: words.next()?.parse().ok()?,
                size: words.next()?.parse().ok()?,
                sha256: hash(words.next()?)?,
            };
            words.next().is_none().then_some(package)
        };
        parse().ok_or("not <server>:<port>/<size>/<SHA-256>")
    }
}

pub(crate) fn hash(hex: &str) -> Option<[u8; 32]> {
    let mut hash = [0; 32];
    let digits = hex.as_bytes();
    if digits.len() != 2 * hash.len() {
        return None;
    }
    let digit = |d: u8| (d as char).to_digit(16);
    for (byte, pair) in hash.iter_mut().zip(digits.as_chunks::<2>().0) {
        *byte = (digit(pair[0])? << 4 | digit(pair[1])?) as u8;
    }
    Some(hash)
}

impl fmt::Display for Download {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{} ", self.phone, self.prefix_len)?;
        match self.gateway {
            Some(gateway) => write!(f, "{gateway}")?,
            None => f.write_str("-")?,
        }
        write!(f, " {} {} ", self.server, self.size)?;
        self.sha256.iter().try_for_each(|b| write!(f, "{b:02x}"))
    }
}

#[cfg(test)]
mod tests {
    use std::string::ToString;

    use super::*;

    #[test]
    fn reads_what_it_writes() {
        let routed = Download {
            phone: Ipv4Addr::new(10, 0, 4, 17),
            prefix_len: 24,
            gateway: Some(Ipv4Addr::new(10, 0, 4, 1)),
            server: SocketAddrV4::new(Ipv4Addr::new(10, 0, 7, 2), 41234),
            size: 42_715_136,
            sha256: core::array::from_fn(|i| i as u8 * 7),
        };
        let direct = Download {
            gateway: None,
            ..routed
        };
        for download in [routed, direct] {
            let text = download.to_string();
            assert_eq!(Download::parse(text.as_bytes()), Some(download), "{text}");
        }
        assert!(
            routed
                .to_string()
                .starts_with("10.0.4.17/24 10.0.4.1 10.0.7.2:41234 42715136 00070e")
        );
    }

    #[test]
    fn reads_a_package() {
        let package = Package {
            server: SocketAddrV4::new(Ipv4Addr::new(10, 0, 7, 2), 41234),
            size: 42_715_136,
            sha256: core::array::from_fn(|i| i as u8 * 7),
        };
        let text = package.to_string();
        assert!(text.starts_with("10.0.7.2:41234/42715136/00070e"), "{text}");
        assert_eq!(text.parse(), Ok(package));
        for bad in ["", &text[1..text.len() - 1], &(text.clone() + "/")] {
            assert!(bad.parse::<Package>().is_err(), "{bad}");
        }
    }

    #[test]
    fn refuses_other_forms() {
        let hash = "0".repeat(64);
        let good = std::format!("10.0.4.17/24 - 10.0.7.2:69 1 {hash}");
        assert!(Download::parse(good.as_bytes()).is_some());
        for bad in [
            "".to_string(),
            std::format!("{good} more"),
            good.replace("/24", "/33"),
            good.replace(" - ", " "),
            good.replace(":69", ""),
            good.replace(&hash, &hash[1..]),
            good.replace(&hash, &std::format!("g{}", &hash[1..])),
        ] {
            assert_eq!(Download::parse(bad.as_bytes()), None, "{bad}");
        }
    }
}
