//! boot0's boot sector image: the identification block at offset 0x10,
//! three little-endian words: `ODP0` ([`MAGIC`]), the odp-smol version
//! ([`VERSION`], `major << 24 | minor << 16 | patch << 8`), and the image
//! length ([`LEN`]).  boot0's banner prints the version from the block, so
//! the version word is the only part of the image that a release changes
//! without changing boot0's code.

use core::ops::Range;

/// The boot sector, which boot0 fills at most.
pub const SECTOR: usize = 0x1_0000;
/// The identification block.
pub const ID: Range<usize> = 0x10..0x1C;
pub const MAGIC: Range<usize> = word(0);
pub const VERSION: Range<usize> = word(1);
pub const LEN: Range<usize> = word(2);

const fn word(i: usize) -> Range<usize> {
    let start = ID.start + 4 * i;
    assert!(start + 4 <= ID.end);
    start..start + 4
}

fn le(image: &[u8], at: Range<usize>) -> u32 {
    u32::from_le_bytes(image[at].try_into().unwrap())
}

/// The version and length in the identification block of `image`, when
/// `image` starts with a boot0.
fn id(image: &[u8]) -> Option<(u32, usize)> {
    image.get(ID)?;
    let len = le(image, LEN) as usize;
    (image[MAGIC] == *b"ODP0" && len <= SECTOR).then(|| (le(image, VERSION), len))
}

/// How the boot sector relates to a boot0 image of version `to`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Plan {
    /// The boot sector holds no boot0, e.g., stock U-Boot.
    Install { to: u32 },
    /// The boot sector holds boot0 `from`, whose code differs from the
    /// image's.
    Replace { from: u32, to: u32 },
    /// The boot sector holds the image's code, as boot0 `from`.
    Current { from: u32 },
}

/// Compares the boot0 at the start of `installed`, the boot sector's first
/// bytes, with `image`, a whole boot sector image.  The comparison covers
/// the image's bytes except the [`VERSION`] word, so a release that
/// leaves boot0's code alone leaves the boot sector alone.  `installed`
/// shorter than `image` compares as different code.  `None` when `image`
/// is not a boot0 image.
pub fn plan(installed: &[u8], image: &[u8]) -> Option<Plan> {
    let (to, _) = id(image).filter(|&(_, len)| len == image.len())?;
    let Some((from, _)) = id(installed) else {
        return Some(Plan::Install { to });
    };
    let same = installed.get(..image.len()).is_some_and(|i| {
        i[..VERSION.start] == image[..VERSION.start] && i[VERSION.end..] == image[VERSION.end..]
    });
    Some(match same {
        true => Plan::Current { from },
        false => Plan::Replace { from, to },
    })
}

#[cfg(test)]
mod tests {
    use alloc::vec;
    use alloc::vec::Vec;

    use super::*;

    const V1: u32 = 0x0302_0000;
    const V2: u32 = 0x0303_0000;

    fn image(version: u32, len: usize) -> Vec<u8> {
        let mut v = vec![0xA5; len];
        v[MAGIC].copy_from_slice(b"ODP0");
        v[VERSION].copy_from_slice(&version.to_le_bytes());
        v[LEN].copy_from_slice(&(len as u32).to_le_bytes());
        v
    }

    #[test]
    fn differs_in_code() {
        let new = image(V2, 0x4000);
        let mut old = image(V1, 0x4000);
        old[0x100] ^= 0xFF;
        assert_eq!(plan(&old, &new), Some(Plan::Replace { from: V1, to: V2 }));
        let mut same_version = image(V2, 0x4000);
        same_version[ID.start - 1] ^= 0xFF;
        assert_eq!(
            plan(&same_version, &new),
            Some(Plan::Replace { from: V2, to: V2 })
        );
        assert_eq!(
            plan(&image(V1, 0x5000), &new),
            Some(Plan::Replace { from: V1, to: V2 })
        );
    }

    #[test]
    fn differs_only_in_version() {
        let new = image(V2, 0x4000);
        let mut sector = image(V1, 0x4000);
        sector.resize(SECTOR, 0xFF);
        assert_eq!(plan(&sector, &new), Some(Plan::Current { from: V1 }));
    }

    #[test]
    fn no_boot0_installed() {
        let new = image(V2, 0x4000);
        assert_eq!(plan(&[0xFF; 0x40], &new), Some(Plan::Install { to: V2 }));
    }

    #[test]
    fn image_not_boot0() {
        let mut new = image(V2, 0x4000);
        new.truncate(0x3000);
        assert_eq!(plan(&image(V2, 0x4000), &new), None);
    }
}
