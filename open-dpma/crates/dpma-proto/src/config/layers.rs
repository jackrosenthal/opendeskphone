//! A device's effective configuration: its defaults, overlaid with what the
//! server provisions for every network, the network profile that holds the
//! device's address, and what is set on the device, except where the server
//! locks a setting.

use super::*;
use crate::prelude::*;
use core::net::Ipv4Addr;

/// The layer a setting's effective value comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Default,
    Provisioned,
    Local,
}

/// The layers of a device, resolved.
#[derive(Clone, Debug, Default)]
pub struct Resolved {
    /// The effective configuration.
    pub config: Config,
    /// The id of the network profile in effect.
    pub profile: Option<String>,
    provisioned: Config,
    local: Config,
    /// [`Fields::canonical`] of each locked path.
    locked: Vec<Vec<String>>,
}

/// Resolves the layers.  `defaults` is everything below what the server
/// provisions (the board's defaults and facts); `address` is the device's
/// IPv4 address, `None` before the device has one.  A locked path that this
/// schema does not know (a newer server's) locks no setting.
pub fn resolve(
    defaults: &Config,
    phone: &PhoneConfig,
    address: Option<Ipv4Addr>,
    local: &Config,
) -> Resolved {
    let profile = select_profile(phone, address);
    let mut provisioned = (*phone.config).clone();
    let mut locked: Vec<Vec<String>> = Vec::new();
    let locks = phone
        .locked
        .iter()
        .chain(profile.into_iter().flat_map(|p| p.locked.iter()));
    for lock in locks {
        if let Ok(path) = Config::canonical(&lock.path) {
            if !locked.contains(&path) {
                locked.push(path);
            }
        }
    }
    let mut local = local.clone();
    for path in &locked {
        let _ = local.clear_path(&join(path));
    }
    // One layer at a time, so that an item a layer removes is removed from
    // every layer below.
    let mut config = defaults.clone();
    config.overlay(&phone.config);
    if let Some(p) = profile {
        config.overlay(&p.config);
        provisioned.overlay(&p.config);
    }
    config.overlay(&local);
    Resolved {
        config,
        profile: profile.map(|p| p.id.clone()),
        provisioned,
        local,
        locked,
    }
}

impl Resolved {
    /// What the server provisions, with the network profile in effect.
    pub fn provisioned(&self) -> &Config {
        &self.provisioned
    }

    /// What is set on the device, but what the server locks.
    pub fn local(&self) -> &Config {
        &self.local
    }

    /// Whether the server locks the setting, or a message or list item
    /// that holds it.  A device refuses a local write to a locked path.
    pub fn is_locked(&self, path: &str) -> bool {
        Config::canonical(path).is_ok_and(|path| self.locked.iter().any(|l| path.starts_with(l)))
    }

    /// The first locked path under which `new` differs from `old`: a
    /// local change the server's locks refuse.
    pub fn locked_change(&self, old: &Config, new: &Config) -> Option<String> {
        self.locked.iter().find_map(|lock| {
            let segments: Vec<&str> = lock.iter().map(String::as_str).collect();
            (!super::fields::same(old, new, &segments)).then(|| join(lock))
        })
    }

    /// The layer a setting, message, or list comes from.
    pub fn source(&self, path: &str) -> Result<Source, PathError> {
        Ok(if sets(&self.local, path)? {
            Source::Local
        } else if sets(&self.provisioned, path)? {
            Source::Provisioned
        } else {
            Source::Default
        })
    }
}

/// Canonical segments as a path.
fn join(segments: &[String]) -> String {
    segments
        .iter()
        .map(|s| path_key(s))
        .collect::<Vec<_>>()
        .join(".")
}

/// Whether `layer` sets the setting at `path`, or anything of the message
/// or list there.
fn sets(layer: &Config, path: &str) -> Result<bool, PathError> {
    let path = Config::canonical(path)?;
    let segments: Vec<&str> = path.iter().map(String::as_str).collect();
    Ok(!super::fields::same(layer, &Config::default(), &segments))
}

/// Of the profiles whose network holds `address`, the one with the longest
/// prefix; of equal prefixes, the first.  Without an address, the first /0
/// profile.  A profile whose `cidr` does not parse is skipped.
pub fn select_profile(phone: &PhoneConfig, address: Option<Ipv4Addr>) -> Option<&NetworkProfile> {
    let mut best: Option<(&NetworkProfile, u32)> = None;
    for p in &phone.networks {
        let Some((net, mask)) = parse_cidr(&p.cidr) else {
            continue;
        };
        let holds = match address {
            Some(a) => u32::from(a) & mask == net,
            None => mask == 0,
        };
        if holds && best.is_none_or(|(_, m)| mask.count_ones() > m) {
            best = Some((p, mask.count_ones()));
        }
    }
    best.map(|(p, _)| p)
}

/// `a.b.c.d/n` as a network and mask, as stock reads it: missing trailing
/// octets are zero, a missing length is /32, and the length is read like
/// `strtol` (leading blanks skipped, digits up to the first other
/// character, none being 0).
pub fn parse_cidr(text: &str) -> Option<(u32, u32)> {
    let (address, bits) = match text.split_once('/') {
        Some((a, b)) => (a, Some(b)),
        None => (text, None),
    };
    let mut addr: u32 = 0;
    let mut n = 0;
    for part in address.split('.') {
        if n == 4 || part.is_empty() || !part.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        let v: u32 = part.parse().ok().filter(|v| *v <= 255)?;
        addr = (addr << 8) | v;
        n += 1;
    }
    addr <<= (4 - n) * 8;
    let bits = match bits {
        None => 32,
        Some(b) => {
            let b = b.trim_start();
            let digits = &b[..b.bytes().take_while(u8::is_ascii_digit).count()];
            let v: u32 = if digits.is_empty() {
                0
            } else {
                digits.parse().ok()?
            };
            if v > 32 {
                return None;
            }
            v
        }
    };
    let mask = u32::MAX.checked_shl(32 - bits).unwrap_or(0);
    Some((addr & mask, mask))
}
