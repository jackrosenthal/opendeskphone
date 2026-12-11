//! Download images: records of a big-endian `u32` word count, a big-endian
//! `u32` start address, and that many big-endian 16-bit words.

use crc::{CRC_16_XMODEM, Crc, Digest};

use crate::Error;

pub const CRC: Crc<u16> = Crc::<u16>::new(&CRC_16_XMODEM);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Ram {
    Pram,
    Dram,
}

#[derive(Clone, Copy)]
pub struct Record<'a> {
    pub addr: u32,
    bytes: &'a [u8],
}

impl<'a> Record<'a> {
    pub fn len(&self) -> usize {
        self.bytes.len() / 2
    }

    pub fn word(&self, i: usize) -> u16 {
        u16::from_be_bytes([self.bytes[2 * i], self.bytes[2 * i + 1]])
    }

    pub fn words(&self) -> impl Iterator<Item = u16> + 'a {
        let bytes = self.bytes;
        (0..bytes.len() / 2).map(move |i| u16::from_be_bytes([bytes[2 * i], bytes[2 * i + 1]]))
    }
}

/// The records of `image`, checked to tile the bytes exactly.
pub fn records(image: &[u8]) -> Result<Records<'_>, Error> {
    let mut rest = image;
    let mut count = 0;
    while !rest.is_empty() {
        let (record, tail) = split(rest).ok_or(Error::Image)?;
        if record.bytes.is_empty() {
            return Err(Error::Image);
        }
        rest = tail;
        count += 1;
    }
    if count == 0 {
        return Err(Error::Image);
    }
    Ok(Records { rest: image })
}

fn split(bytes: &[u8]) -> Option<(Record<'_>, &[u8])> {
    let count = u32::from_be_bytes(bytes.get(..4)?.try_into().ok()?) as usize;
    let addr = u32::from_be_bytes(bytes.get(4..8)?.try_into().ok()?);
    let end = 8usize.checked_add(count.checked_mul(2)?)?;
    let words = bytes.get(8..end)?;
    Some((Record { addr, bytes: words }, &bytes[end..]))
}

#[derive(Clone)]
pub struct Records<'a> {
    rest: &'a [u8],
}

impl<'a> Iterator for Records<'a> {
    type Item = Record<'a>;

    fn next(&mut self) -> Option<Record<'a>> {
        let (record, rest) = split(self.rest)?;
        self.rest = rest;
        Some(record)
    }
}

/// The number of words at the end of `record` that the chip's CRC leaves
/// out: the dummy words behind the last record, and the last two words of
/// the A-SP and B-SP areas of data memory.
pub fn crc_skip(ram: Ram, record: &Record, next: Option<&Record>) -> usize {
    let last = next.is_none();
    let mut skip = match (ram, last) {
        (Ram::Pram, true) => 3,
        (Ram::Dram, true) => 1,
        _ => 0,
    };
    if ram == Ram::Dram {
        let next = next.map_or(0, |r| r.addr);
        if (record.addr <= 0x3FFF && next >= 0x3FFF)
            || ((0xA000..=0xFFFF).contains(&record.addr) && last)
        {
            skip += 2;
        }
    }
    skip
}

/// The running CRC of a download, as the chip computes it.
pub struct HostCrc(Digest<'static, u16>);

impl HostCrc {
    pub fn new() -> HostCrc {
        HostCrc(CRC.digest())
    }

    pub fn update(&mut self, words: impl Iterator<Item = u16>) {
        for w in words {
            self.0.update(&w.to_be_bytes());
        }
    }

    pub fn value(&self) -> u16 {
        self.0.clone().finalize()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(records: &[(u32, &[u16])]) -> std::vec::Vec<u8> {
        let mut out = std::vec::Vec::new();
        for (addr, words) in records {
            out.extend((words.len() as u32).to_be_bytes());
            out.extend(addr.to_be_bytes());
            for w in *words {
                out.extend(w.to_be_bytes());
            }
        }
        out
    }

    #[test]
    fn rejects_truncated_and_empty() {
        let good = image(&[(0x10, &[1, 2, 3])]);
        assert_eq!(records(&good).unwrap().count(), 1);
        assert!(records(&good[..good.len() - 1]).is_err());
        assert!(records(&[]).is_err());
        assert!(records(&image(&[(0x10, &[])])).is_err());
    }

    #[test]
    fn dram_skips() {
        let bytes = image(&[(0x3000, &[0; 0x1000]), (0x4000, &[0; 4]), (0xA000, &[0; 8])]);
        let r: std::vec::Vec<_> = records(&bytes).unwrap().collect();
        assert_eq!(crc_skip(Ram::Dram, &r[0], Some(&r[1])), 2);
        assert_eq!(crc_skip(Ram::Dram, &r[1], Some(&r[2])), 0);
        assert_eq!(crc_skip(Ram::Dram, &r[2], None), 3);
        assert_eq!(crc_skip(Ram::Pram, &r[2], None), 3);
    }
}
