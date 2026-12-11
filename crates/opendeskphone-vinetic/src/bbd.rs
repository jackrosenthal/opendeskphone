//! BBD (block based download) files: the line coefficients.
//!
//! A file is a run of blocks, each an 8-byte big-endian header (tag,
//! version, payload length) and the payload.  A master block opens the
//! section of one device family, and the end block closes the data.

use crate::Error;

const HEADER_LEN: usize = 8;
const MASTER_LEN: usize = 12;
const MASTER_MAGIC: u32 = 0x2162_6264;
/// The family of the VINETIC blocks, "2410".
const FAMILY_VINETIC: u32 = 0x3234_3130;

const TAG_END: u16 = 0x0000;
const TAG_MASTER: u16 = 0x000A;
pub const TAG_CRAM: u16 = 0x1001;
pub const TAG_SLIC: u16 = 0x1002;
pub const TAG_RING_CFG: u16 = 0x1003;
pub const TAG_DC_THRESHOLDS: u16 = 0x1004;
pub const TAG_AC: u16 = 0x1101;

pub const SLIC_TYPE_E: u16 = 0x0201;
const DEFAULT_RING_TRIP_DUP_TIME: u16 = 5;
const DEFAULT_OVT_DUP_TIME: u16 = 8;
/// The reference driver raises a lower ring amplitude to this value.
const MIN_RING_AMP: u16 = 0x6CD0;

#[derive(Clone, Copy, Debug)]
pub struct Block<'a> {
    pub tag: u16,
    pub version: u16,
    pub payload: &'a [u8],
}

impl Block<'_> {
    pub fn word(&self, index: usize) -> u16 {
        u16::from_be_bytes([self.payload[2 * index], self.payload[2 * index + 1]])
    }

    fn min_len(&self) -> usize {
        match self.tag {
            // Offset word, data words, and CRC word.
            TAG_CRAM | TAG_AC => 4,
            TAG_SLIC => 2,
            TAG_RING_CFG => 6 + 2 * (usize::from(self.version.clamp(1, 4)) - 1),
            TAG_DC_THRESHOLDS if self.version >= 2 => 6,
            TAG_DC_THRESHOLDS => 4,
            _ => 0,
        }
    }

    /// The table offset of a CRAM or AC block.
    pub fn offset(&self) -> u16 {
        self.word(0)
    }

    /// The coefficient words of a CRAM or AC block, without the offset
    /// and the trailing CRC word.
    pub fn coefficients(&self) -> impl Iterator<Item = u16> + '_ {
        (1..(self.payload.len() - 2) / 2).map(|i| self.word(i))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct RingCfg {
    pub freq: u16,
    pub amp: u16,
    pub hook_level: u16,
    pub fast_trip: bool,
    pub trip_dup_time: u16,
    pub dc_offset: u16,
}

/// 25 Hz, the reference driver's values without a ring block.
pub const DEFAULT_RING_CFG: RingCfg = RingCfg {
    freq: (25u32 * 32768 / 4000) as u16,
    amp: 0x7FFF,
    hook_level: 0x4AA0,
    fast_trip: false,
    trip_dup_time: DEFAULT_RING_TRIP_DUP_TIME,
    dc_offset: 0,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DcThresholds {
    pub hook_dup_time: u16,
    pub onhook_time: u16,
    pub ovt_dup_time: u16,
}

pub const DEFAULT_DC_THRESHOLDS: DcThresholds = DcThresholds {
    hook_dup_time: 11,
    onhook_time: 2,
    ovt_dup_time: DEFAULT_OVT_DUP_TIME,
};

/// The VINETIC section of a BBD file.
#[derive(Clone, Copy)]
pub struct Bbd<'a> {
    bytes: &'a [u8],
}

impl<'a> Bbd<'a> {
    /// Checks `bytes` with the reference driver's rules: a master block per
    /// family, one VINETIC family with a block, an end block, and each
    /// known block long enough for its version.
    pub fn parse(bytes: &'a [u8]) -> Result<Bbd<'a>, Error> {
        let bbd = Bbd { bytes };
        let (mut masters, mut families, mut blocks, mut ended) = (0, 0, 0, false);
        let mut in_family = false;
        let mut off = 0;
        while off < bytes.len() {
            let (tag, version, payload) = header(bytes, &mut off)?;
            match tag {
                TAG_END => {
                    ended = true;
                    break;
                }
                TAG_MASTER => {
                    if payload.len() < MASTER_LEN || be32(payload, 0) != MASTER_MAGIC {
                        return Err(Error::Bbd);
                    }
                    masters += 1;
                    in_family = be32(payload, 4) == FAMILY_VINETIC;
                    families += usize::from(in_family);
                }
                _ if in_family => {
                    let block = Block {
                        tag,
                        version,
                        payload,
                    };
                    if payload.len() < block.min_len() {
                        return Err(Error::Bbd);
                    }
                    blocks += 1;
                }
                _ => {}
            }
        }
        if masters == 0 || families != 1 || !ended || blocks == 0 {
            return Err(Error::Bbd);
        }
        Ok(bbd)
    }

    /// The blocks of the VINETIC family, in file order.
    pub fn blocks(&self) -> impl Iterator<Item = Block<'a>> + 'a {
        let bytes = self.bytes;
        let mut off = 0;
        let mut in_family = false;
        core::iter::from_fn(move || {
            while off < bytes.len() {
                let (tag, version, payload) = header(bytes, &mut off).ok()?;
                match tag {
                    TAG_END => return None,
                    TAG_MASTER => in_family = be32(payload, 4) == FAMILY_VINETIC,
                    _ if in_family => {
                        return Some(Block {
                            tag,
                            version,
                            payload,
                        });
                    }
                    _ => {}
                }
            }
            None
        })
    }

    pub fn tagged(&self, tag: u16) -> impl Iterator<Item = Block<'a>> + 'a {
        self.blocks().filter(move |b| b.tag == tag)
    }

    pub fn slic(&self) -> Option<u16> {
        self.tagged(TAG_SLIC).next().map(|b| b.word(0))
    }

    pub fn ring_cfg(&self) -> Result<RingCfg, Error> {
        let Some(block) = self.tagged(TAG_RING_CFG).next() else {
            return Ok(DEFAULT_RING_CFG);
        };
        let fast_trip = match block.version {
            ..2 => false,
            _ => match block.word(3) {
                0 => false,
                1 => true,
                _ => return Err(Error::Bbd),
            },
        };
        Ok(RingCfg {
            freq: block.word(0),
            amp: block.word(1).max(MIN_RING_AMP),
            hook_level: block.word(2),
            fast_trip,
            trip_dup_time: match block.version {
                ..3 => DEFAULT_RING_TRIP_DUP_TIME,
                _ => block.word(4),
            },
            dc_offset: match block.version {
                ..4 => 0,
                _ => block.word(5),
            },
        })
    }

    pub fn dc_thresholds(&self) -> DcThresholds {
        let Some(block) = self.tagged(TAG_DC_THRESHOLDS).next() else {
            return DEFAULT_DC_THRESHOLDS;
        };
        DcThresholds {
            hook_dup_time: block.word(0),
            onhook_time: block.word(1),
            ovt_dup_time: match block.version {
                ..2 => DEFAULT_OVT_DUP_TIME,
                _ => block.word(2),
            },
        }
    }
}

fn header<'a>(bytes: &'a [u8], off: &mut usize) -> Result<(u16, u16, &'a [u8]), Error> {
    let h = bytes.get(*off..*off + HEADER_LEN).ok_or(Error::Bbd)?;
    let tag = u16::from_be_bytes([h[0], h[1]]);
    let version = u16::from_be_bytes([h[2], h[3]]);
    let len = be32(h, 4) as usize;
    *off += HEADER_LEN;
    let payload = bytes.get(*off..off.saturating_add(len)).ok_or(Error::Bbd)?;
    *off += len;
    Ok((tag, version, payload))
}

fn be32(bytes: &[u8], at: usize) -> u32 {
    bytes
        .get(at..at + 4)
        .map_or(0, |b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

/// SOP_BASIC_CONFIG with the SLIC select of `slic`.
pub fn basic_config_slic(word: u16, slic: u16) -> u16 {
    let select = u16::from(slic != SLIC_TYPE_E);
    word & !0x0F00 | select << 8
}

/// SOP_BASIC_CONFIG with the hook thresholds of `dc`.
pub fn basic_config_thresholds(word: u16, dc: &DcThresholds) -> u16 {
    word & 0x0F00
        | (dc.hook_dup_time & 0xF) << 12
        | (dc.onhook_time & 0xF) << 4
        | dc.ovt_dup_time & 0xF
}

/// SOP_RING_CONFIG with the fields of `ring`; nine words lack the DC
/// offset.
pub fn ring_config(words: &mut [u16], ring: &RingCfg) {
    words[0] = ring.freq;
    words[1] = ring.amp;
    words[2] = ring.hook_level;
    words[3] =
        words[3] & 0x07FF | (ring.trip_dup_time & 0xF) << 12 | u16::from(ring.fast_trip) << 11;
    if let Some(dc_offset) = words.get_mut(9) {
        *dc_offset = ring.dc_offset;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    fn block(tag: u16, version: u16, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend(tag.to_be_bytes());
        out.extend(version.to_be_bytes());
        out.extend((payload.len() as u32).to_be_bytes());
        out.extend(payload);
        out
    }

    fn master(family: u32) -> Vec<u8> {
        let mut payload = MASTER_MAGIC.to_be_bytes().to_vec();
        payload.extend(family.to_be_bytes());
        payload.extend([0; 4]);
        block(TAG_MASTER, 1, &payload)
    }

    fn file(blocks: &[Vec<u8>]) -> Vec<u8> {
        let mut out = master(FAMILY_VINETIC);
        out.extend(blocks.concat());
        out.extend(block(TAG_END, 0, &[]));
        out
    }

    #[test]
    fn coefficients_drop_offset_and_crc() {
        let bytes = file(&[block(
            TAG_CRAM,
            1,
            &[0, 0x10, 0x12, 0x34, 0x56, 0x78, 0xAA, 0xBB],
        )]);
        let bbd = Bbd::parse(&bytes).unwrap();
        let cram = bbd.tagged(TAG_CRAM).next().unwrap();
        assert_eq!(cram.offset(), 0x10);
        assert_eq!(cram.coefficients().collect::<Vec<_>>(), [0x1234, 0x5678]);
    }

    #[test]
    fn ring_cfg_versions() {
        let fields = [0, 0xCC, 0x7F, 0xFF, 0x4A, 0xA0, 0, 1, 0, 7, 0x12, 0x34];
        let v1 = file(&[block(TAG_RING_CFG, 1, &fields[..6])]);
        let cfg = Bbd::parse(&v1).unwrap().ring_cfg().unwrap();
        assert_eq!((cfg.freq, cfg.amp, cfg.fast_trip), (0xCC, 0x7FFF, false));
        let v4 = file(&[block(TAG_RING_CFG, 4, &fields)]);
        let cfg = Bbd::parse(&v4).unwrap().ring_cfg().unwrap();
        assert!(cfg.fast_trip);
        assert_eq!((cfg.trip_dup_time, cfg.dc_offset), (7, 0x1234));
        // A version 3 block needs the trip dup time.
        assert!(Bbd::parse(&file(&[block(TAG_RING_CFG, 3, &fields[..8])])).is_err());
        let low = file(&[block(TAG_RING_CFG, 1, &[0, 0xCC, 0x10, 0, 0, 0])]);
        assert_eq!(
            Bbd::parse(&low).unwrap().ring_cfg().unwrap().amp,
            MIN_RING_AMP
        );
    }

    #[test]
    fn integrity() {
        let slic = block(TAG_SLIC, 1, &[1, 1]);
        assert!(Bbd::parse(&file(core::slice::from_ref(&slic))).is_ok());
        let mut open = master(FAMILY_VINETIC);
        open.extend(&slic);
        assert!(Bbd::parse(&open).is_err());
        let mut other = master(0x1111_1111);
        other.extend(&slic);
        other.extend(block(TAG_END, 0, &[]));
        assert!(Bbd::parse(&other).is_err());
        let mut cut = file(&[slic]);
        cut.truncate(cut.len() - 9);
        assert!(Bbd::parse(&cut).is_err());
        assert!(Bbd::parse(&file(&[])).is_err());
    }

    #[test]
    fn shipped_files_parse() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../dsp/vinetic/bbd");
        for entry in std::fs::read_dir(dir).unwrap() {
            let bytes = std::fs::read(entry.unwrap().path()).unwrap();
            let bbd = Bbd::parse(&bytes).unwrap();
            assert!(bbd.tagged(TAG_CRAM).next().is_some());
            bbd.ring_cfg().unwrap();
        }
    }

    #[test]
    fn config_words() {
        assert_eq!(basic_config_slic(0xB028, 0x0101), 0xB128);
        assert_eq!(basic_config_slic(0xB128, SLIC_TYPE_E), 0xB028);
        let dc = DcThresholds {
            hook_dup_time: 0xB,
            onhook_time: 2,
            ovt_dup_time: 8,
        };
        assert_eq!(basic_config_thresholds(0x0100, &dc), 0xB128);
        let mut words = [1, 2, 3, 0x0755, 0x1122, 5, 6, 7, 8, 9];
        let ring = RingCfg {
            freq: 0xCC,
            amp: 0x7FFF,
            hook_level: 0x4AA0,
            fast_trip: true,
            trip_dup_time: 5,
            dc_offset: 0x1234,
        };
        ring_config(&mut words, &ring);
        assert_eq!(
            words,
            [0xCC, 0x7FFF, 0x4AA0, 0x5F55, 0x1122, 5, 6, 7, 8, 0x1234]
        );
    }
}
