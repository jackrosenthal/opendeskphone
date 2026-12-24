//! The two copies of the environment in `bootenv`
//! ([`odp_boot_slots::store`]), and the Edge B's variables for mtd0's
//! writers.

pub use odp_boot_slots::store::*;

#[cfg(any(feature = "alloc", test))]
use crate::env::Env;

/// The variable that names an mtd0 write sequence under way, which a power
/// cut could leave with weak cells in pages the boot reads.  The next Open
/// Desk Phone boot that finds the record redoes the sequence.
pub const RECORD: &str = "odp_mtd0";

/// Linux reads and writes the record; the loader leaves the record alone.
/// `n` counts the passes over the sequence's pages made after the
/// sequence's first, which the part allows 3 of between erases.
#[cfg(any(feature = "alloc", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Record {
    /// The flip's phase 2 writes H0 to block 0.
    Flip { n: u8 },
    /// A loader update erases the front header, to choose the back copy.
    Back,
    /// A loader update programs the front header, to choose a front copy
    /// whose loader has `size` bytes and CRC-32/JAMCRC `crc`.
    Front { size: u32, crc: u32, n: u8 },
    /// The return to stock programs H0s into block 0's page at the scan's
    /// second step: a header that loads stock U-Boot of `size` bytes and
    /// CRC-32/JAMCRC `crc` to `addr`.
    Return {
        size: u32,
        addr: u32,
        crc: u32,
        n: u8,
    },
}

#[cfg(any(feature = "alloc", test))]
impl Record {
    /// Parses [`RECORD`]'s value; `None` for a value this version does not
    /// know.
    pub fn parse(value: &[u8]) -> Option<Record> {
        let mut words = core::str::from_utf8(value).ok()?.split(' ');
        let record = match words.next()? {
            "flip" => Record::Flip {
                n: words.next()?.parse().ok()?,
            },
            "back" => Record::Back,
            "return" => Record::Return {
                size: words.next()?.parse().ok()?,
                addr: u32::from_str_radix(words.next()?, 16).ok()?,
                crc: u32::from_str_radix(words.next()?, 16).ok()?,
                n: words.next()?.parse().ok()?,
            },
            "front" => Record::Front {
                size: words.next()?.parse().ok()?,
                crc: u32::from_str_radix(words.next()?, 16).ok()?,
                n: words.next()?.parse().ok()?,
            },
            _ => return None,
        };
        words.next().is_none().then_some(record)
    }

    /// The record in `env`: `None` without one, and `Some(None)` for one
    /// this version does not know.
    pub fn get(env: &Env) -> Option<Option<Record>> {
        env.get(RECORD).map(Record::parse)
    }

    pub fn set(self, env: &mut Env) -> Result<(), crate::Full> {
        let value = match self {
            Record::Flip { n } => alloc::format!("flip {n}"),
            Record::Back => "back".into(),
            Record::Return { size, addr, crc, n } => {
                alloc::format!("return {size} {addr:08x} {crc:08x} {n}")
            }
            Record::Front { size, crc, n } => alloc::format!("front {size} {crc:08x} {n}"),
        };
        env.set(RECORD, value.as_bytes())
    }

    pub fn clear(env: &mut Env) {
        env.remove(RECORD);
    }
}

/// The variable that holds the bad blocks among mtd0's blocks 0 to 15 that
/// the migration placed the loader's copies from, as the bits of
/// [`Placement::bad`](crate::layout::Placement::bad) in hex.  mtd0's
/// writers refuse to write when the marks differ.
pub const BAD: &str = "odp_bad";

/// [`BAD`]'s bits in `env`; `None` without the variable, or for a value
/// that does not parse.
#[cfg(any(feature = "alloc", test))]
pub fn bad(env: &Env) -> Option<u32> {
    u32::from_str_radix(core::str::from_utf8(env.get(BAD)?).ok()?, 16).ok()
}

#[cfg(any(feature = "alloc", test))]
pub fn set_bad(env: &mut Env, bad: u32) -> Result<(), crate::Full> {
    env.set(BAD, alloc::format!("{bad:04x}").as_bytes())
}

/// The variable that a return to stock sets when an erase of block 0 left
/// the scan's second step programmed.  Later returns refuse without
/// erasing block 0 again.
pub const PAGE32: &str = "odp_page32";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_read_back() {
        let mut env = Env::new();
        for r in [
            Record::Flip { n: 0 },
            Record::Back,
            Record::Front {
                size: 131_072,
                crc: 0x0029_a5dd,
                n: 2,
            },
            Record::Return {
                size: 0x6_bd28,
                addr: 0xc840_0000,
                crc: 0x1c81_3376,
                n: 2,
            },
        ] {
            r.set(&mut env).unwrap();
            assert_eq!(Record::get(&env), Some(Some(r)));
        }
        for old in [
            &b"front 12 0029a5dd"[..],
            b"flip",
            b"return",
            b"return 3",
            b"return 441640 c8400000 1c813376",
        ] {
            env.set(RECORD, old).unwrap();
            assert_eq!(Record::get(&env), Some(None));
        }
        Record::clear(&mut env);
        assert_eq!(Record::get(&env), None);
    }
}
