//! The two copies of the environment in the `bootenv` partition.
//!
//! Copy 1 is the first page of the first good block among blocks 0 to 3 of
//! `bootenv`, and copy 2 the same among blocks 4 to 7.  [`save`] writes the
//! copy that is not current, so a power cut during a save leaves the current
//! copy for [`load`] to pick.

use crate::env::{COPY_LEN, Env};
use core::fmt;
use opendeskphone_ctrl::Flash;

/// Blocks in each copy's range.
pub const RANGE: u64 = 4;

/// What [`load`] found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Loaded {
    /// The current copy's environment; `None` when neither copy is valid.
    pub env: Option<Env>,
    /// The current copy (0 or 1) and its flags.
    current: Option<(u8, u8)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveError<E> {
    /// Every block in the target copy's range is bad.
    NoGoodBlock,
    Flash(E),
    /// The copy read back differs from the copy written.
    Mismatch,
}

impl<E: fmt::Display> fmt::Display for SaveError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoGoodBlock => f.write_str("no good block for the environment copy"),
            Self::Flash(e) => write!(f, "flash: {e}"),
            Self::Mismatch => f.write_str("the environment copy did not read back"),
        }
    }
}

#[cfg(feature = "std")]
impl<E: fmt::Debug + fmt::Display> std::error::Error for SaveError<E> {}

/// Reads both copies from `flash`, the `bootenv` partition, and picks the
/// current one: the valid copy with the higher flags, except that 0 follows
/// 255, and copy 1 on a tie.  A copy is invalid when its CRC does not
/// match, its range has no good block, or a flash operation fails.
pub fn load<F: Flash>(flash: &mut F) -> Loaded {
    let (n, (env, flags)) = match (read(flash, 0), read(flash, 1)) {
        (Some(one), Some(two)) if newer(two.1, one.1) => (1, two),
        (Some(one), _) => (0, one),
        (None, Some(two)) => (1, two),
        (None, None) => {
            return Loaded {
                env: None,
                current: None,
            };
        }
    };
    Loaded {
        env: Some(env),
        current: Some((n, flags)),
    }
}

/// Writes `env` to the copy that is not current (copy 1 when neither is
/// valid) with the current flags plus one (1 when neither is valid): erases
/// the first good block of that copy's range, writes the copy, and reads the
/// copy back.  On success, `env` becomes current in `loaded`.
pub fn save<F: Flash>(
    flash: &mut F,
    loaded: &mut Loaded,
    env: &Env,
) -> Result<(), SaveError<F::Error>> {
    let (n, flags) = target(loaded);
    let off = block(flash, n)
        .map_err(SaveError::Flash)?
        .ok_or(SaveError::NoGoodBlock)?;
    let copy = env.encode(flags);
    let mut back = [0; COPY_LEN];
    program(flash, off, &copy, &mut back).map_err(SaveError::Flash)?;
    if back != copy {
        return Err(SaveError::Mismatch);
    }
    *loaded = Loaded {
        env: Some(env.clone()),
        current: Some((n, flags)),
    };
    Ok(())
}

/// The offset of the block that the next [`save`] writes; `None` when that
/// copy's range has no good block.
pub fn next_block<F: Flash>(flash: &mut F, loaded: &Loaded) -> Result<Option<u64>, F::Error> {
    block(flash, target(loaded).0)
}

/// The copy the next save writes, and its flags.
fn target(loaded: &Loaded) -> (u8, u8) {
    match loaded.current {
        Some((n, flags)) => (1 - n, flags.wrapping_add(1)),
        None => (0, 1),
    }
}

fn newer(flags: u8, than: u8) -> bool {
    match (flags, than) {
        (0, 255) => true,
        (255, 0) => false,
        _ => flags > than,
    }
}

/// The offset of the first good block in copy `n`'s range.
fn block<F: Flash>(flash: &mut F, n: u8) -> Result<Option<u64>, F::Error> {
    let g = flash.geometry();
    let size = u64::from(g.erase_size);
    for b in u64::from(n) * RANGE..u64::from(n + 1) * RANGE {
        let off = b * size;
        if off + size > g.size {
            break;
        }
        if !flash.is_bad(off)? {
            return Ok(Some(off));
        }
    }
    Ok(None)
}

fn read<F: Flash>(flash: &mut F, n: u8) -> Option<(Env, u8)> {
    let off = block(flash, n).ok()??;
    let mut copy = [0; COPY_LEN];
    flash.read(off, &mut copy).ok()?;
    Env::decode(&copy)
}

fn program<F: Flash>(
    flash: &mut F,
    off: u64,
    copy: &[u8],
    back: &mut [u8],
) -> Result<(), F::Error> {
    flash.erase(off)?;
    flash.write(off, copy)?;
    flash.read(off, back)
}

/// The variable that names an mtd0 write sequence under way, which a power
/// cut could leave with weak cells in pages the boot reads.  The next Open
/// Desk Phone boot that finds the record redoes the sequence.
pub const RECORD: &str = "odp_mtd0";

/// Linux reads and writes the record; the loader leaves the record alone.
/// `n` counts the passes over the sequence's pages made after the
/// sequence's first, which the part allows 3 of between erases.
#[cfg(any(feature = "std", test))]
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

#[cfg(any(feature = "std", test))]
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
            Record::Flip { n } => std::format!("flip {n}"),
            Record::Back => "back".into(),
            Record::Return { size, addr, crc, n } => {
                std::format!("return {size} {addr:08x} {crc:08x} {n}")
            }
            Record::Front { size, crc, n } => std::format!("front {size} {crc:08x} {n}"),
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
#[cfg(any(feature = "std", test))]
pub fn bad(env: &Env) -> Option<u32> {
    u32::from_str_radix(core::str::from_utf8(env.get(BAD)?).ok()?, 16).ok()
}

#[cfg(any(feature = "std", test))]
pub fn set_bad(env: &mut Env, bad: u32) -> Result<(), crate::Full> {
    env.set(BAD, std::format!("{bad:04x}").as_bytes())
}

/// The variable that a return to stock sets when an erase of block 0 left
/// the scan's second step programmed.  Later returns refuse without
/// erasing block 0 again.
pub const PAGE32: &str = "odp_page32";

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use crate::layout::{BLOCK, BOOTENV, PAGE};
    use opendeskphone_ctrl::Geometry;
    use std::format;
    use std::vec;
    use std::vec::Vec;

    /// The `bootenv` partition: erase sets every bit, and write clears bits.
    struct Nand {
        blocks: Vec<Vec<u8>>,
        bad: Vec<u64>,
        /// Blocks erased, in order.
        erased: Vec<u64>,
        /// Programs only this many bytes of the next write and fails, as a
        /// power cut does.
        cut: Option<usize>,
        /// Leaves byte 10 of every write unprogrammed.
        weak: bool,
        bad_fails: Option<u64>,
        read_fails: Option<u64>,
    }

    impl Nand {
        fn new() -> Self {
            Nand {
                blocks: vec![vec![0xff; BLOCK as usize]; (BOOTENV.size / BLOCK) as usize],
                bad: Vec::new(),
                erased: Vec::new(),
                cut: None,
                weak: false,
                bad_fails: None,
                read_fails: None,
            }
        }

        /// Stores a copy in block `b`.
        fn put(&mut self, b: usize, env: &Env, flags: u8) {
            self.blocks[b][..COPY_LEN].copy_from_slice(&env.encode(flags));
        }

        /// Leaves only the first 100 bytes of block `b`'s copy programmed.
        fn tear(&mut self, b: usize) {
            self.blocks[b][100..COPY_LEN].fill(0xff);
        }

        fn flags(&self, b: usize) -> u8 {
            self.blocks[b][4]
        }

        fn at(off: u64) -> (usize, usize) {
            let b = u64::from(BLOCK);
            ((off / b) as usize, (off % b) as usize)
        }
    }

    impl Flash for Nand {
        type Error = &'static str;

        fn geometry(&self) -> Geometry {
            Geometry {
                size: u64::from(BOOTENV.size),
                erase_size: BLOCK,
                write_size: PAGE,
            }
        }

        fn is_bad(&mut self, off: u64) -> Result<bool, Self::Error> {
            let b = off / u64::from(BLOCK);
            if self.bad_fails == Some(b) {
                return Err("is_bad");
            }
            Ok(self.bad.contains(&b))
        }

        fn read(&mut self, off: u64, buf: &mut [u8]) -> Result<(), Self::Error> {
            let (b, o) = Self::at(off);
            if self.read_fails == Some(b as u64) {
                return Err("read");
            }
            buf.copy_from_slice(&self.blocks[b][o..o + buf.len()]);
            Ok(())
        }

        fn erase(&mut self, off: u64) -> Result<(), Self::Error> {
            let (b, _) = Self::at(off);
            self.erased.push(b as u64);
            self.blocks[b].fill(0xff);
            Ok(())
        }

        fn write(&mut self, off: u64, data: &[u8]) -> Result<(), Self::Error> {
            let (b, o) = Self::at(off);
            let n = self.cut.take().unwrap_or(data.len()).min(data.len());
            for (i, (d, s)) in self.blocks[b][o..].iter_mut().zip(&data[..n]).enumerate() {
                if !(self.weak && i == 10) {
                    *d &= s;
                }
            }
            if n < data.len() {
                return Err("power cut");
            }
            Ok(())
        }
    }

    fn v(n: u32) -> Env {
        let mut env = Env::new();
        env.set("odp_a", format!("{n}").as_bytes()).unwrap();
        env
    }

    #[test]
    fn power_cut_during_a_save() {
        for cut in [0, 100] {
            let mut nand = Nand::new();
            let mut loaded = load(&mut nand);
            save(&mut nand, &mut loaded, &v(1)).unwrap();
            save(&mut nand, &mut loaded, &v(2)).unwrap();
            nand.cut = Some(cut);
            assert_eq!(
                save(&mut nand, &mut loaded, &v(3)),
                Err(SaveError::Flash("power cut"))
            );
            let mut loaded = load(&mut nand);
            assert_eq!(loaded.env, Some(v(2)), "cut after {cut} bytes");
            save(&mut nand, &mut loaded, &v(4)).unwrap();
            assert_eq!(load(&mut nand).env, Some(v(4)), "cut after {cut} bytes");
        }
    }

    #[test]
    fn stale_copies() {
        for (one, two, want) in [(5, 6, 2), (6, 5, 1), (255, 0, 2), (0, 255, 1), (7, 7, 1)] {
            let mut nand = Nand::new();
            nand.put(0, &v(1), one);
            nand.put(4, &v(2), two);
            assert_eq!(load(&mut nand).env, Some(v(want)), "flags {one} and {two}");
        }
    }

    #[test]
    fn torn_copies() {
        for (newer, other) in [(0, 4), (4, 0)] {
            let mut nand = Nand::new();
            nand.put(newer, &v(2), 2);
            nand.put(other, &v(1), 1);
            nand.tear(newer);
            assert_eq!(load(&mut nand).env, Some(v(1)), "block {newer} torn");
            nand.tear(other);
            assert_eq!(load(&mut nand).env, None);
        }
    }

    #[test]
    fn skips_a_bad_first_block() {
        let mut nand = Nand::new();
        nand.bad = vec![0];
        let mut loaded = load(&mut nand);
        save(&mut nand, &mut loaded, &v(1)).unwrap();
        save(&mut nand, &mut loaded, &v(2)).unwrap();
        save(&mut nand, &mut loaded, &v(3)).unwrap();
        assert_eq!(nand.erased, [1, 4, 1]);
        assert_eq!(load(&mut nand), loaded);
    }

    #[test]
    fn no_good_block() {
        let mut nand = Nand::new();
        nand.bad = vec![0, 1, 2, 3];
        nand.put(4, &v(1), 9);
        let mut loaded = load(&mut nand);
        assert_eq!(loaded.env, Some(v(1)));
        assert_eq!(
            save(&mut nand, &mut loaded, &v(2)),
            Err(SaveError::NoGoodBlock)
        );
        assert!(nand.erased.is_empty());
        assert_eq!(load(&mut nand).env, Some(v(1)));
    }

    #[test]
    fn flash_errors_invalidate_a_copy() {
        let mut nand = Nand::new();
        nand.put(0, &v(2), 2);
        nand.put(4, &v(1), 1);
        nand.read_fails = Some(0);
        assert_eq!(load(&mut nand).env, Some(v(1)));
        nand.read_fails = None;
        nand.bad_fails = Some(0);
        let mut loaded = load(&mut nand);
        assert_eq!(loaded.env, Some(v(1)));
        assert_eq!(
            save(&mut nand, &mut loaded, &v(3)),
            Err(SaveError::Flash("is_bad"))
        );
        assert!(nand.erased.is_empty());
    }

    #[test]
    fn read_back_mismatch() {
        let mut nand = Nand::new();
        nand.put(0, &v(1), 1);
        let mut loaded = load(&mut nand);
        nand.weak = true;
        assert_eq!(
            save(&mut nand, &mut loaded, &v(2)),
            Err(SaveError::Mismatch)
        );
        nand.weak = false;
        save(&mut nand, &mut loaded, &v(2)).unwrap();
        assert_eq!(nand.erased, [4, 4]);
        assert_eq!(load(&mut nand).env, Some(v(2)));
    }

    #[test]
    fn saves_alternate() {
        let mut nand = Nand::new();
        let mut loaded = load(&mut nand);
        for i in 1..=300u32 {
            save(&mut nand, &mut loaded, &v(i)).unwrap();
            let b = if i % 2 == 1 { 0 } else { 4 };
            assert_eq!(nand.erased.last(), Some(&b));
            assert_eq!(nand.flags(b as usize), i as u8);
            assert_eq!(load(&mut nand), loaded);
            assert_eq!(loaded.env, Some(v(i)));
        }
    }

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
