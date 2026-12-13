//! The stock firmware's page layout, and the fix-up after a page read:
//! applying the error locations that the controller's BCH engine reports,
//! or checking a page as erased.
//!
//! The engine protects each 512-byte step together with the first `n1`
//! bytes of the step's 16 spare bytes, and corrects 4 bit errors per step
//! with 7 ECC bytes after those `n1` bytes.  A page written with ECC has 0
//! in its dirty marker byte; an erased page has no valid ECC, so pages
//! without the marker are checked for erased bytes instead.

use core::ops::Range;

pub const PAGE: usize = 2048;
pub const OOB: usize = 64;
pub const STEP: usize = 512;
pub const STEPS: usize = PAGE / STEP;
pub const STEP_OOB: usize = OOB / STEPS;
/// Correctable bit errors per step.
pub const STRENGTH: u32 = 4;
pub const ECC_BYTES: usize = 7;

/// Where a step's spare bytes go: `n1` ECC-protected bytes, the ECC bytes,
/// then free bytes.  `dirty` is the dirty marker's offset in the first
/// step's spare bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    pub n1: usize,
    pub n3: usize,
    pub dirty: usize,
}

impl Layout {
    /// For bootroms 1.0 and 2.0.
    pub const OLD_BOOTROM: Layout = Layout {
        n1: 4,
        n3: 2,
        dirty: 2,
    };
    /// For later bootroms.
    pub const NEW_BOOTROM: Layout = Layout {
        n1: 2,
        n3: 1,
        dirty: 1,
    };

    pub fn n2(&self) -> usize {
        STEP_OOB - self.n1
    }

    /// The controller's DCOUNT for a page with ECC.
    pub fn dcount(&self) -> u32 {
        (STEP | self.n3 << 13 | self.n2() << 16 | self.n1 << 24 | (STEPS - 1) << 28) as u32
    }

    /// The spare bytes of a step in words, for PULSETIME.
    pub fn spare_words(&self) -> u32 {
        (self.n1 + self.n2()).div_ceil(4) as u32
    }

    /// The offsets of step `step`'s ECC bytes in the spare area.
    pub fn ecc(&self, step: usize) -> Range<usize> {
        let start = step * STEP_OOB + self.n1;
        start..start + ECC_BYTES
    }

    /// The offsets of step `step`'s free spare bytes, which no ECC covers.
    pub fn free(&self, step: usize) -> Range<usize> {
        self.ecc(step).end..(step + 1) * STEP_OOB
    }

    /// The last bit of a step's codeword: an error code counts bits back
    /// from that bit.
    fn last_bit(&self) -> i32 {
        ((STEP + self.n1) * 8) as i32 + 13 * STRENGTH as i32 - 1
    }

    fn is_erased(&self, page: &[u8; PAGE + OOB]) -> bool {
        let oob = &page[PAGE..];
        match oob[self.dirty] {
            0x00 => false,
            0xFF => true,
            // A flipped marker: a written page has about half its ECC bits
            // clear, and an erased page has all of them set.
            _ => zero_bits(&oob[self.ecc(0)]) <= STRENGTH,
        }
    }
}

const CODE_UNCORRECTABLE: u32 = 1 << 31;
const MAX_CODES: usize = STEPS * STRENGTH as usize;

/// What the controller reported for one page read: error codes, each a step
/// (bits 16:13) and a bit position counted back from the end of the
/// step's codeword (bits 12:0), and whether a step was uncorrectable.
#[derive(Clone, Debug)]
pub struct Codes {
    codes: [u32; MAX_CODES],
    len: usize,
    uncorrectable: bool,
}

impl Codes {
    pub const fn new() -> Codes {
        Codes {
            codes: [0; MAX_CODES],
            len: 0,
            uncorrectable: false,
        }
    }

    /// More codes than steps can correct mean an uncorrectable step.
    pub fn push(&mut self, code: u32) {
        match self.codes.get_mut(self.len) {
            Some(c) => {
                *c = code;
                self.len += 1;
            }
            None => self.uncorrectable = true,
        }
    }

    pub fn set_uncorrectable(&mut self) {
        self.uncorrectable = true;
    }
}

impl Default for Codes {
    fn default() -> Codes {
        Codes::new()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Uncorrectable;

fn zero_bits(bytes: &[u8]) -> u32 {
    bytes.iter().map(|b| b.count_zeros()).sum()
}

/// Corrects `page` (data, then spare bytes) after a read with ECC; returns
/// the most bit errors corrected in one step.  An erased page with up to 4
/// bits clear in its data and first spare bytes is set back to all ones.
pub fn correct(
    layout: &Layout,
    page: &mut [u8; PAGE + OOB],
    codes: &Codes,
) -> Result<u32, Uncorrectable> {
    if layout.is_erased(page) {
        let zeros = zero_bits(&page[..PAGE + layout.n1]);
        if zeros > STRENGTH {
            return Err(Uncorrectable);
        }
        if zeros > 0 {
            page.fill(0xFF);
        }
        return Ok(zeros);
    }
    if codes.uncorrectable {
        return Err(Uncorrectable);
    }
    let mut flips = [0; STEPS];
    for &code in &codes.codes[..codes.len] {
        let step = (code >> 13 & 0xF) as usize;
        let bit = layout.last_bit() - (code & 0x1FFF) as i32;
        if code & CODE_UNCORRECTABLE != 0 || bit < 0 || step >= STEPS {
            return Err(Uncorrectable);
        }
        let bit = bit as usize;
        let byte = if bit < STEP * 8 {
            step * STEP + bit / 8
        } else {
            PAGE + step * STEP_OOB + bit / 8 - STEP
        };
        page[byte] ^= 1 << (bit % 8);
        flips[step] += 1;
    }
    Ok(flips.into_iter().max().unwrap_or(0))
}

/// A chip's size, decoded from its ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Geometry {
    pub pages_per_block: u32,
    pub blocks: u32,
}

impl Geometry {
    pub fn pages(&self) -> u32 {
        self.pages_per_block * self.blocks
    }
}

/// Decodes the size from the device code and the page, spare, and block
/// sizes from the fourth ID byte, as for any non-ONFI large page chip.
/// Only 8-bit chips with 2 KiB pages and at least 64 spare bytes, which
/// the stock layout fits, decode.
pub fn geometry(id: &[u8; 5]) -> Option<Geometry> {
    let mib: u32 = match id[1] {
        0xF1 | 0xD1 | 0xA1 => 128,
        0xDA | 0xAA => 256,
        0xDC | 0xAC => 512,
        0xD3 | 0xA3 => 1024,
        _ => return None,
    };
    let ext = id[3] as u32;
    let page = 1024 << (ext & 3);
    let oob = (8 << (ext >> 2 & 1)) * (page / 512);
    let block = (64 * 1024) << (ext >> 4 & 3);
    if page as usize != PAGE || oob < OOB as u32 || ext & 0x40 != 0 {
        return None;
    }
    Some(Geometry {
        pages_per_block: block / page,
        blocks: (mib << 20) / block,
    })
}

#[cfg(test)]
mod tests {
    use std::vec::Vec;

    use super::super::CHIEN;
    use super::super::bch::Bch;
    use super::*;

    const LAYOUTS: [Layout; 2] = [Layout::OLD_BOOTROM, Layout::NEW_BOOTROM];

    /// A page written with ECC: pseudo-random data, spare bytes all ones
    /// but the dirty marker, and the ECC bytes the engine computes.
    fn written(bch: &Bch, layout: &Layout, seed: u32) -> [u8; PAGE + OOB] {
        let mut page = [0xFF; PAGE + OOB];
        let mut x = seed;
        for b in &mut page[..PAGE] {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            *b = x as u8;
        }
        page[PAGE + layout.dirty] = 0;
        for step in 0..STEPS {
            let ecc = bch.encode(&message(layout, &page, step));
            page[PAGE..][layout.ecc(step)].copy_from_slice(&ecc);
        }
        page
    }

    /// A step's codeword bits before the ECC: its data, then `n1` spare
    /// bytes.
    fn message(layout: &Layout, page: &[u8; PAGE + OOB], step: usize) -> Vec<u8> {
        let spare = PAGE + step * STEP_OOB;
        let mut m = page[step * STEP..(step + 1) * STEP].to_vec();
        m.extend_from_slice(&page[spare..spare + layout.n1]);
        m
    }

    /// The codes the controller reports for `page`.
    fn read(bch: &Bch, layout: &Layout, page: &[u8; PAGE + OOB]) -> Codes {
        let mut codes = Codes::new();
        for step in 0..STEPS {
            let ecc: [u8; ECC_BYTES] = page[PAGE..][layout.ecc(step)].try_into().unwrap();
            match bch.decode(&message(layout, page, step), &ecc) {
                Some(bits) => bits
                    .into_iter()
                    .for_each(|b| codes.push(b | (step as u32) << 13)),
                None => codes.set_uncorrectable(),
            }
        }
        codes
    }

    /// Flips one bit of `step`'s codeword, counted from its first data bit.
    fn flip(layout: &Layout, page: &mut [u8; PAGE + OOB], step: usize, bit: usize) {
        let byte = if bit < STEP * 8 {
            step * STEP + bit / 8
        } else if bit < (STEP + layout.n1) * 8 {
            PAGE + step * STEP_OOB + bit / 8 - STEP
        } else {
            PAGE + layout.ecc(step).start + (bit - (STEP + layout.n1) * 8) / 8
        };
        page[byte] ^= 1 << (bit % 8);
    }

    #[test]
    fn chien_table_is_powers_of_the_field() {
        let bch = Bch::new();
        // The first half holds a^(0xE6C i), 0xE6C being CTL's Chien start.
        for (i, &c) in CHIEN[..16].iter().enumerate() {
            assert_eq!(c, bch.alpha_pow(0xE6C * (i + 1)), "entry {i}");
        }
        for (i, &c) in CHIEN[16..].iter().enumerate() {
            assert_eq!(c, bch.pow(CHIEN[16], i + 1), "entry {}", i + 16);
        }
    }

    #[test]
    fn generator_known_answer() {
        assert_eq!(Bch::new().generator(), 0x14_5230_43AB_86AB);
    }

    #[test]
    fn encoder_known_answers() {
        let bch = Bch::new();
        let ramp: Vec<u8> = (0..STEP).map(|i| i as u8).collect();
        let msg = [&ramp[..], &[0xFF, 0xFF, 0x00, 0xFF]].concat();
        assert_eq!(bch.encode(&msg), [0x6A, 0x34, 0x3B, 0x02, 0x27, 0x44, 0x00]);
        let msg = [&ramp[..], &[0xFF, 0x00]].concat();
        assert_eq!(bch.encode(&msg), [0xE9, 0x3E, 0xF5, 0x4F, 0xF5, 0x84, 0x0F]);
        let mut msg = [0; STEP + 4];
        msg[0] = 1;
        assert_eq!(bch.encode(&msg), [0x64, 0x8C, 0x21, 0x34, 0x49, 0x5D, 0x0D]);
    }

    #[test]
    fn layout_matches_stock_registers() {
        let old = Layout::OLD_BOOTROM;
        assert_eq!(old.dcount(), 0x340C_4200);
        assert_eq!(old.spare_words(), 4);
        let ecc: Vec<_> = (0..STEPS).map(|s| old.ecc(s)).collect();
        assert_eq!(ecc, [4..11, 20..27, 36..43, 52..59]);
        assert_eq!(old.free(3), 59..64);
        assert_eq!(Layout::NEW_BOOTROM.ecc(1), 18..25);
    }

    #[test]
    fn corrects_four_errors_per_step() {
        let bch = Bch::new();
        for layout in &LAYOUTS {
            let good = written(&bch, layout, 1);
            let mut page = good;
            let ecc_start = (STEP + layout.n1) * 8;
            for step in 0..STEPS {
                // Data, a protected spare bit, and ECC bits.
                for bit in [step * 97, 4095, 4096 + step, ecc_start + 3 * step + 1] {
                    flip(layout, &mut page, step, bit);
                }
            }
            let codes = read(&bch, layout, &page);
            assert_eq!(correct(layout, &mut page, &codes), Ok(4));
            assert_eq!(page, good);
        }
    }

    #[test]
    fn reports_the_worst_step() {
        let bch = Bch::new();
        let layout = &Layout::OLD_BOOTROM;
        let good = written(&bch, layout, 2);
        let mut page = good;
        flip(layout, &mut page, 0, 10);
        for bit in [0, 2000, 4100] {
            flip(layout, &mut page, 2, bit);
        }
        let codes = read(&bch, layout, &page);
        assert_eq!(correct(layout, &mut page, &codes), Ok(3));
        assert_eq!(page, good);
    }

    #[test]
    fn corrects_a_flipped_dirty_marker() {
        let bch = Bch::new();
        let layout = &Layout::OLD_BOOTROM;
        let good = written(&bch, layout, 3);
        assert!(zero_bits(&good[PAGE..][layout.ecc(0)]) > STRENGTH);
        let mut page = good;
        flip(layout, &mut page, 0, (STEP + layout.dirty) * 8 + 2);
        let codes = read(&bch, layout, &page);
        assert_eq!(correct(layout, &mut page, &codes), Ok(1));
        assert_eq!(page, good);
    }

    #[test]
    fn rejects_uncorrectable_reads() {
        let bch = Bch::new();
        let layout = &Layout::OLD_BOOTROM;
        let good = written(&bch, layout, 4);

        let mut codes = Codes::new();
        codes.set_uncorrectable();
        assert_eq!(
            correct(layout, &mut good.clone(), &codes),
            Err(Uncorrectable)
        );

        for code in [CODE_UNCORRECTABLE, 4180, 4 << 13] {
            let mut codes = Codes::new();
            codes.push(code);
            assert_eq!(
                correct(layout, &mut good.clone(), &codes),
                Err(Uncorrectable)
            );
        }

        let mut codes = Codes::new();
        (0..=MAX_CODES as u32).for_each(|i| codes.push(i));
        assert_eq!(
            correct(layout, &mut good.clone(), &codes),
            Err(Uncorrectable)
        );
    }

    #[test]
    fn checks_erased_pages() {
        let layout = &Layout::OLD_BOOTROM;
        let mut garbage = Codes::new();
        garbage.push(CODE_UNCORRECTABLE);
        garbage.set_uncorrectable();

        let mut page = [0xFF; PAGE + OOB];
        assert_eq!(correct(layout, &mut page, &garbage), Ok(0));
        assert_eq!(page, [0xFF; PAGE + OOB]);

        page[7] = 0xFE;
        page[1500] = 0x7F;
        page[PAGE + 3] = 0xEF;
        assert_eq!(correct(layout, &mut page, &garbage), Ok(3));
        assert_eq!(page, [0xFF; PAGE + OOB]);

        // A flipped marker on a page whose ECC bytes are erased.
        page[PAGE + layout.dirty] = 0xFB;
        assert_eq!(correct(layout, &mut page, &garbage), Ok(1));
        assert_eq!(page, [0xFF; PAGE + OOB]);

        page[0] = 0xF0;
        page[100] = 0xFE;
        assert_eq!(correct(layout, &mut page, &garbage), Err(Uncorrectable));
    }

    #[test]
    fn decodes_ids() {
        let toshiba = [0x98, 0xF1, 0x80, 0x15, 0x72];
        assert_eq!(
            geometry(&toshiba),
            Some(Geometry {
                pages_per_block: 64,
                blocks: 1024
            })
        );
        assert_eq!(
            geometry(&[0xEC, 0xDC, 0x10, 0x95, 0x54]).unwrap().blocks,
            4096
        );
        // 4 KiB pages, a 16-bit bus, and an unknown device code.
        for id in [
            [0x98, 0xF1, 0x80, 0x16, 0x72],
            [0x98, 0xF1, 0x80, 0x55, 0x72],
            [0x98, 0x12, 0, 0x15, 0],
        ] {
            assert_eq!(geometry(&id), None);
        }
    }
}
