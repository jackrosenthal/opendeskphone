//! VINETIC EDSP download images: records of `<u32 words><u32 address>` and
//! the 16-bit words, all big endian.

use thiserror::Error;

pub const RECORD_WORDS: usize = 126;
const DRAM_ASP_STOP: u32 = 0x3FFF;
const DRAM_BSP_START: u32 = 0xA000;

/// Words at consecutive addresses: a record of an image, or several
/// records merged.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Segment {
    pub addr: u32,
    pub words: Vec<u16>,
}

#[derive(Debug, Error, PartialEq, Eq)]
#[error("image ends inside the record at byte {0}")]
pub struct Truncated(pub usize);

/// The address distance that a number of words covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Memory {
    /// Program memory: three words for two addresses.
    Pram,
    /// Data memory: one word for one address.
    Dram,
}

impl Memory {
    pub fn step(self, words: usize) -> u32 {
        match self {
            Memory::Pram => (words * 2 / 3) as u32,
            Memory::Dram => words as u32,
        }
    }
}

/// CRC-16/CCITT over 16-bit words, high byte first, as the chip computes it.
pub fn crc(words: impl IntoIterator<Item = u16>) -> u16 {
    crc_from(0, words)
}

/// [`crc`] continued from the CRC of the words before.
pub fn crc_from(start: u16, words: impl IntoIterator<Item = u16>) -> u16 {
    let mut c = start;
    for w in words {
        for byte in w.to_be_bytes() {
            c ^= u16::from(byte) << 8;
            for _ in 0..8 {
                c = if c & 0x8000 != 0 {
                    (c << 1) ^ 0x1021
                } else {
                    c << 1
                };
            }
        }
    }
    c
}

/// The records of an image in file order.
pub fn read_records(data: &[u8]) -> Result<Vec<Segment>, Truncated> {
    let mut records = Vec::new();
    let mut pos = 0;
    while pos < data.len() {
        let header = data.get(pos..pos + 8).ok_or(Truncated(pos))?;
        let count = u32::from_be_bytes(header[..4].try_into().unwrap()) as usize;
        let addr = u32::from_be_bytes(header[4..].try_into().unwrap());
        let body = data
            .get(pos + 8..pos + 8 + 2 * count)
            .ok_or(Truncated(pos))?;
        let words = body
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| u16::from_be_bytes(*b))
            .collect();
        records.push(Segment { addr, words });
        pos += 8 + 2 * count;
    }
    Ok(records)
}

pub fn write_records(records: &[Segment]) -> Vec<u8> {
    let mut out = Vec::new();
    for r in records {
        out.extend((r.words.len() as u32).to_be_bytes());
        out.extend(r.addr.to_be_bytes());
        out.extend(r.words.iter().flat_map(|w| w.to_be_bytes()));
    }
    out
}

/// Merge records into segments.  A segment ends at an address gap or after
/// a record shorter than `RECORD_WORDS`.
pub fn segments(records: &[Segment], memory: Memory) -> Vec<Segment> {
    let mut segs: Vec<Segment> = Vec::new();
    let mut closed = true;
    for r in records {
        match segs.last_mut() {
            Some(last) if !closed && last.addr + memory.step(last.words.len()) == r.addr => {
                last.words.extend(&r.words);
            }
            _ => segs.push(r.clone()),
        }
        closed = r.words.len() < RECORD_WORDS;
    }
    segs
}

pub fn split_records(segs: &[Segment], memory: Memory) -> Vec<Segment> {
    let mut records = Vec::new();
    for seg in segs {
        for (i, words) in seg.words.chunks(RECORD_WORDS).enumerate() {
            records.push(Segment {
                addr: seg.addr + memory.step(i * RECORD_WORDS),
                words: words.to_vec(),
            });
        }
    }
    records
}

/// CRC over every word except the three trailer words.
pub fn pram_crc(records: &[Segment]) -> u16 {
    let total: usize = records.iter().map(|r| r.words.len()).sum();
    crc(records
        .iter()
        .flat_map(|r| r.words.iter().copied())
        .take(total.saturating_sub(3)))
}

/// CRC that skips the trailer word and the last two words of each stack area.
pub fn dram_crc(records: &[Segment]) -> u16 {
    let mut total = Vec::new();
    for (i, r) in records.iter().enumerate() {
        let last = i == records.len() - 1;
        let next = records.get(i + 1).map_or(0, |n| n.addr);
        let mut skip = usize::from(last);
        if r.addr <= DRAM_ASP_STOP && next >= DRAM_ASP_STOP {
            skip += 2;
        }
        if r.addr >= DRAM_BSP_START && last {
            skip += 2;
        }
        total.extend(&r.words[..r.words.len().saturating_sub(skip)]);
    }
    crc(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seg(addr: u32, len: usize) -> Segment {
        Segment {
            addr,
            words: (0..len).map(|i| i as u16).collect(),
        }
    }

    #[test]
    fn crc_is_ccitt_with_zero_seed() {
        // CRC-16/XMODEM of "12345678".
        let bytes = b"12345678";
        let words = bytes.chunks(2).map(|b| u16::from_be_bytes([b[0], b[1]]));
        assert_eq!(crc(words), 0x9015);
        assert_eq!(crc([]), 0);
    }

    #[test]
    fn records_round_trip() {
        let records = vec![seg(0x10, 3), seg(0xE8_0000, 2)];
        let data = write_records(&records);
        assert_eq!(&data[..14], [0, 0, 0, 3, 0, 0, 0, 0x10, 0, 0, 0, 1, 0, 2]);
        assert_eq!(read_records(&data).unwrap(), records);
        assert_eq!(read_records(&data[..data.len() - 1]), Err(Truncated(14)));
    }

    #[test]
    fn split_steps_by_memory() {
        let records = split_records(&[seg(0x100, 300)], Memory::Pram);
        let shape: Vec<_> = records.iter().map(|r| (r.addr, r.words.len())).collect();
        assert_eq!(shape, [(0x100, 126), (0x100 + 84, 126), (0x100 + 168, 48)]);
        let records = split_records(&[seg(0x100, 127)], Memory::Dram);
        let shape: Vec<_> = records.iter().map(|r| (r.addr, r.words.len())).collect();
        assert_eq!(shape, [(0x100, 126), (0x100 + 126, 1)]);
    }

    #[test]
    fn segments_end_at_gaps_and_short_records() {
        let full = |addr| seg(addr, RECORD_WORDS);
        // Contiguous full records merge, and splitting gives the records back.
        let whole = seg(0, 258);
        let records = split_records(std::slice::from_ref(&whole), Memory::Pram);
        assert_eq!(records.len(), 3);
        assert_eq!(segments(&records, Memory::Pram), [whole]);
        // A gap starts a segment.
        assert_eq!(segments(&[full(0), full(90)], Memory::Pram).len(), 2);
        // A short record ends a segment even when the next address follows.
        assert_eq!(segments(&[seg(0, 6), seg(4, 6)], Memory::Pram).len(), 2);
    }

    #[test]
    fn dram_crc_skips_stack_tails_and_trailer() {
        // One record below the ASP stop followed by one above the BSP start.
        let a = Segment {
            addr: 0x100,
            words: vec![1, 2, 3, 0xAAAA, 0xBBBB],
        };
        let b = Segment {
            addr: 0xA000,
            words: vec![4, 5, 0xCCCC, 0xDDDD, 0xEEEE],
        };
        assert_eq!(dram_crc(&[a, b]), crc([1, 2, 3, 4, 5]));
        // A record that the next record follows below the ASP stop keeps every word.
        let a = Segment {
            addr: 0x100,
            words: vec![1, 2],
        };
        let b = Segment {
            addr: 0x200,
            words: vec![3, 4, 5, 6, 0xEEEE],
        };
        assert_eq!(dram_crc(&[a, b]), crc([1, 2, 3, 4, 5, 6]));
    }

    #[test]
    fn pram_crc_skips_trailer() {
        let a = Segment {
            addr: 0,
            words: vec![1, 2, 3],
        };
        let b = Segment {
            addr: 2,
            words: vec![4, 0xAAAA, 0xBBBB, 0xCCCC],
        };
        assert_eq!(pram_crc(&[a, b]), crc([1, 2, 3, 4]));
    }
}
