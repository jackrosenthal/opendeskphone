//! The page layout of the BCMRING kernels and boot loaders, the BCH
//! engine's reports, and the bad block rule.
//!
//! Each 512-byte step has 16 spare bytes: byte 0 is the bad block marker
//! (in step 0), bytes 1 and 2 are free, and bytes 3 to 15 hold the 13 ECC
//! bytes of a BCH code over GF(2^13) that corrects 8 bit errors in the
//! step's data.  The ECC covers the data alone; the engine skips the 3
//! free bytes.  The bytes are what Linux's `lib/bch.c` computes with
//! `swap_bits` off.

use core::ops::Range;

pub const PAGE: usize = 2048;
pub const OOB: usize = 64;
pub const STEP: usize = 512;
pub const STEPS: usize = PAGE / STEP;
pub const STEP_OOB: usize = OOB / STEPS;
pub const ECC_OFFSET: usize = 3;
pub const ECC_BYTES: usize = 13;
/// Correctable bit errors per step.
pub const STRENGTH: u32 = 8;

/// The engine's codeword and message lengths in bits.
pub const BCH_N: u32 = ((STEP + ECC_BYTES) * 8) as u32;
pub const BCH_K: u32 = (STEP * 8) as u32;

/// The offsets of step `step`'s ECC bytes in the spare area.
pub fn ecc(step: usize) -> Range<usize> {
    let start = step * STEP_OOB + ECC_OFFSET;
    start..start + ECC_BYTES
}

/// The pages of a block whose first spare byte marks the block bad:
/// `BootL1`'s rule, which covers the stock kernel's and Linux's.
pub fn bbm_pages(pages_per_block: u32) -> [u32; 3] {
    [0, 1, pages_per_block - 1]
}

/// Whether the first spare bytes of the [`bbm_pages`] mark the block bad.
pub fn is_bad(markers: [u8; 3]) -> bool {
    markers.iter().any(|&m| m != 0xFF)
}

/// A step's ECC bytes from the engine's WR_ECC registers 0 to 3, which hold
/// the remainder's bits 31:0, 63:32, 95:64, and 103:96.
pub fn ecc_bytes(wr_ecc: [u32; 4]) -> [u8; ECC_BYTES] {
    let mut ecc = [0; ECC_BYTES];
    ecc[0] = wr_ecc[3] as u8;
    for i in 0..3 {
        ecc[1 + 4 * i..5 + 4 * i].copy_from_slice(&wr_ecc[2 - i].to_be_bytes());
    }
    ecc
}

pub const STATUS_ERRORS_SHIFT: u32 = 20;
pub const STATUS_UNCORRECTABLE: u32 = 1 << 19;
pub const STATUS_CORRECTABLE: u32 = 1 << 18;
const LOCATION_MASK: u32 = 0x1FFF;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Uncorrectable;

/// What the engine reported for one step: the status register and the 4
/// RD_ERR_LOC registers, which hold two locations each, the even one in
/// bits 12:0 and the odd one in bits 28:16.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub status: u32,
    pub locations: [u32; 4],
}

/// Corrects one step after a read; returns the bit errors found.  The
/// engine numbers a step's bits in 32-bit big-endian words: location
/// 32 w + k is bit k, counted from the least significant, of the word of
/// bytes 4 w to 4 w + 3.  Locations past the data are in the ECC bytes,
/// which need no fix.  An uncorrectable step is an erased one when its
/// data and ECC bytes have at most [`STRENGTH`] bits clear; the step then
/// reads as all ones.
pub fn correct(
    data: &mut [u8; STEP],
    ecc: &mut [u8; ECC_BYTES],
    report: &Report,
) -> Result<u32, Uncorrectable> {
    if report.status & STATUS_UNCORRECTABLE != 0 {
        return check_erased(data, ecc);
    }
    if report.status & STATUS_CORRECTABLE == 0 {
        return Ok(0);
    }
    let errors = report.status >> STATUS_ERRORS_SHIFT & 0xF;
    if errors > STRENGTH {
        return Err(Uncorrectable);
    }
    for i in 0..errors as usize {
        let loc = report.locations[i / 2] >> (i % 2 * 16) & LOCATION_MASK;
        let byte = (loc as usize >> 5) * 4 + 3 - (loc as usize >> 3 & 3);
        if byte < STEP {
            data[byte] ^= 1 << (loc & 7);
        }
    }
    Ok(errors)
}

fn check_erased(data: &mut [u8; STEP], ecc: &mut [u8; ECC_BYTES]) -> Result<u32, Uncorrectable> {
    let zeros = |b: &[u8]| b.iter().map(|b| b.count_zeros()).sum::<u32>();
    let flips = zeros(data) + zeros(ecc);
    if flips > STRENGTH {
        return Err(Uncorrectable);
    }
    data.fill(0xFF);
    ecc.fill(0xFF);
    Ok(flips)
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
/// the layout needs, decode.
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

    use super::super::bch::Bch;
    use super::*;

    /// Known answers from Linux 7.3's `lib/bch.c`, `bch_init(13, 8, 0x201b,
    /// false)`.
    const RAMP_ECC: [u8; 13] = [
        0xA9, 0xBC, 0xEB, 0xB1, 0xE1, 0x4D, 0x24, 0x2B, 0xBE, 0x41, 0x46, 0xB3, 0xD4,
    ];
    const ONES_ECC: [u8; 13] = [
        0x10, 0xAE, 0xD1, 0xF6, 0x12, 0x6C, 0x65, 0x3D, 0x68, 0x86, 0x1A, 0xDB, 0x4A,
    ];
    const FIRST_BIT_ECC: [u8; 13] = [
        0x98, 0xF9, 0xB9, 0x0D, 0x1B, 0x5A, 0x57, 0xA3, 0xDC, 0xC5, 0x17, 0xB6, 0xEF,
    ];
    const LAST_BIT_ECC: [u8; 13] = [
        0x15, 0xF9, 0x14, 0xE0, 0x7B, 0x0C, 0x13, 0x87, 0x41, 0xC5, 0xC4, 0xFB, 0x23,
    ];

    fn ramp() -> [u8; STEP] {
        core::array::from_fn(|i| i as u8)
    }

    fn one_bit(byte: usize, bit: u32) -> [u8; STEP] {
        let mut data = [0; STEP];
        data[byte] = 1 << bit;
        data
    }

    #[test]
    fn model_matches_lib_bch() {
        let bch = Bch::new();
        assert_eq!(bch.generator() >> 104, 1);
        assert_eq!(bch.encode(&ramp()), RAMP_ECC);
        assert_eq!(bch.encode(&[0xFF; STEP]), ONES_ECC);
        assert_eq!(bch.encode(&one_bit(0, 7)), FIRST_BIT_ECC);
        assert_eq!(bch.encode(&one_bit(511, 0)), LAST_BIT_ECC);

        // lib/bch.c's locations for these flips: byte 8 + bit, ECC after
        // the data.
        let mut data = ramp();
        let mut ecc = RAMP_ECC;
        for (byte, bit) in [
            (0, 7),
            (0, 0),
            (100, 3),
            (255, 5),
            (511, 0),
            (511, 7),
            (300, 1),
        ] {
            data[byte] ^= 1 << bit;
        }
        ecc[12] ^= 1;
        let mut locations = bch.decode(&data, &ecc).unwrap();
        locations.sort();
        assert_eq!(locations, [0, 7, 803, 2045, 2401, 4088, 4095, 4192]);
        data[9] ^= 4;
        assert_eq!(bch.decode(&data, &ecc), None);
    }

    /// The engine's registers for a step, by its numbering of locations.
    fn engine(bch: &Bch, data: &[u8; STEP], ecc: &[u8; ECC_BYTES]) -> Report {
        let Some(locations) = bch.decode(data, ecc) else {
            return Report {
                status: STATUS_UNCORRECTABLE,
                locations: [0; 4],
            };
        };
        let mut report = Report::default();
        for (i, &loc) in locations.iter().enumerate() {
            let (byte, bit) = (loc / 8, loc % 8);
            let engine = byte / 4 * 32 + (3 - byte % 4) * 8 + bit;
            report.locations[i / 2] |= engine << (i % 2 * 16);
        }
        if !locations.is_empty() {
            report.status = STATUS_CORRECTABLE | (locations.len() as u32) << STATUS_ERRORS_SHIFT;
        }
        report
    }

    #[test]
    fn assembles_lib_bch_bytes_from_the_registers() {
        let bch = Bch::new();
        for data in [ramp(), [0xFF; STEP], one_bit(0, 7), one_bit(511, 0)] {
            let r = bch.remainder(&data);
            let regs = [
                r as u32,
                (r >> 32) as u32,
                (r >> 64) as u32,
                (r >> 96) as u32,
            ];
            assert_eq!(ecc_bytes(regs), bch.encode(&data));
        }
    }

    #[test]
    fn corrects_eight_errors() {
        let bch = Bch::new();
        let good = ramp();
        let mut data = good;
        let mut ecc = bch.encode(&good);
        let good_ecc = ecc;
        for (byte, bit) in [(0, 7), (1, 0), (2, 3), (3, 6), (200, 1), (509, 4), (511, 0)] {
            data[byte] ^= 1 << bit;
        }
        ecc[6] ^= 0x10;
        let report = engine(&bch, &data, &ecc);
        assert_eq!(correct(&mut data, &mut ecc, &report), Ok(8));
        assert_eq!(data, good);
        // ECC bytes stay as read.
        assert_ne!(ecc, good_ecc);
    }

    #[test]
    fn passes_a_clean_step() {
        let bch = Bch::new();
        let mut data = ramp();
        let mut ecc = bch.encode(&data);
        let report = engine(&bch, &data, &ecc);
        assert_eq!(correct(&mut data, &mut ecc, &report), Ok(0));
        assert_eq!(data, ramp());
    }

    #[test]
    fn rejects_uncorrectable_steps() {
        let bch = Bch::new();
        let mut data = ramp();
        let mut ecc = bch.encode(&data);
        for byte in 0..9 {
            data[byte * 10] ^= 1;
        }
        let report = engine(&bch, &data, &ecc);
        assert_eq!(correct(&mut data, &mut ecc, &report), Err(Uncorrectable));

        let report = Report {
            status: STATUS_CORRECTABLE | 9 << STATUS_ERRORS_SHIFT,
            locations: [0; 4],
        };
        assert_eq!(correct(&mut data, &mut ecc, &report), Err(Uncorrectable));
    }

    #[test]
    fn reads_nearly_erased_steps_as_erased() {
        let uncorrectable = Report {
            status: STATUS_UNCORRECTABLE,
            locations: [0; 4],
        };
        let mut data = [0xFF; STEP];
        let mut ecc = [0xFF; ECC_BYTES];
        data[3] = 0xFE;
        data[400] = 0x7E;
        ecc[12] = 0xF0;
        assert_eq!(correct(&mut data, &mut ecc, &uncorrectable), Ok(7));
        assert_eq!((data, ecc), ([0xFF; STEP], [0xFF; ECC_BYTES]));

        data[3] = 0xFE;
        ecc[0] = 0x00;
        assert_eq!(
            correct(&mut data, &mut ecc, &uncorrectable),
            Err(Uncorrectable)
        );
        assert_eq!(data[3], 0xFE);
    }

    #[test]
    fn marks_blocks_by_any_of_three_pages() {
        assert_eq!(bbm_pages(64), [0, 1, 63]);
        assert!(!is_bad([0xFF; 3]));
        for i in 0..3 {
            let mut markers = [0xFF; 3];
            markers[i] = 0xFE;
            assert!(is_bad(markers));
        }
    }

    #[test]
    fn layout_matches_the_kernel() {
        let ecc: Vec<_> = (0..STEPS).map(ecc).collect();
        assert_eq!(ecc, [3..16, 19..32, 35..48, 51..64]);
    }

    #[test]
    fn decodes_ids() {
        let hynix = [0xAD, 0xDA, 0x10, 0x95, 0x44];
        assert_eq!(
            geometry(&hynix),
            Some(Geometry {
                pages_per_block: 64,
                blocks: 2048
            })
        );
        // 4 KiB pages, a 16-bit bus, and an unknown device code.
        for id in [
            [0xAD, 0xDA, 0x10, 0x96, 0x44],
            [0xAD, 0xDA, 0x10, 0xD5, 0x44],
            [0xAD, 0x12, 0, 0x95, 0],
        ] {
            assert_eq!(geometry(&id), None);
        }
    }
}
