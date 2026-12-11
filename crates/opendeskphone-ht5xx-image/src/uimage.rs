//! Legacy U-Boot images, the format stock U-Boot 1.1.3 boots from the core
//! partition.  The header is 64 bytes, big-endian.

use crate::CRC32;

pub const MAGIC: u32 = 0x2705_1956;
pub const HEADER_LEN: usize = 64;
const NAME_LEN: usize = 32;

pub const OS_LINUX: u8 = 5;
pub const ARCH_MIPS: u8 = 5;
pub const TYPE_KERNEL: u8 = 2;
pub const COMP_NONE: u8 = 0;
pub const COMP_LZMA: u8 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub time: u32,
    pub size: u32,
    pub load: u32,
    pub entry: u32,
    pub data_crc: u32,
    pub os: u8,
    pub arch: u8,
    pub kind: u8,
    pub comp: u8,
    pub name: [u8; NAME_LEN],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Short,
    Magic,
    HeaderCrc,
    DataCrc,
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Error::Short => "uImage is truncated",
            Error::Magic => "not a uImage",
            Error::HeaderCrc => "uImage header CRC mismatch",
            Error::DataCrc => "uImage data CRC mismatch",
        })
    }
}

impl Header {
    pub fn to_bytes(&self) -> [u8; HEADER_LEN] {
        let mut b = [0; HEADER_LEN];
        let words = [
            MAGIC,
            0,
            self.time,
            self.size,
            self.load,
            self.entry,
            self.data_crc,
        ];
        for (i, w) in words.into_iter().enumerate() {
            b[4 * i..4 * i + 4].copy_from_slice(&w.to_be_bytes());
        }
        b[28..32].copy_from_slice(&[self.os, self.arch, self.kind, self.comp]);
        b[32..].copy_from_slice(&self.name);
        let crc = CRC32.checksum(&b);
        b[4..8].copy_from_slice(&crc.to_be_bytes());
        b
    }

    /// The name, up to its first NUL.
    pub fn name(&self) -> &[u8] {
        let n = self.name.iter().position(|&c| c == 0).unwrap_or(NAME_LEN);
        &self.name[..n]
    }
}

/// Parses an image and checks both CRCs; returns the header and the data.
pub fn parse(image: &[u8]) -> Result<(Header, &[u8]), Error> {
    let head = image.get(..HEADER_LEN).ok_or(Error::Short)?;
    let w = |i: usize| u32::from_be_bytes(head[4 * i..4 * i + 4].try_into().unwrap());
    if w(0) != MAGIC {
        return Err(Error::Magic);
    }
    let mut zeroed = [0; HEADER_LEN];
    zeroed.copy_from_slice(head);
    zeroed[4..8].fill(0);
    if CRC32.checksum(&zeroed) != w(1) {
        return Err(Error::HeaderCrc);
    }
    let h = Header {
        time: w(2),
        size: w(3),
        load: w(4),
        entry: w(5),
        data_crc: w(6),
        os: head[28],
        arch: head[29],
        kind: head[30],
        comp: head[31],
        name: head[32..].try_into().unwrap(),
    };
    let data = image
        .get(HEADER_LEN..HEADER_LEN + h.size as usize)
        .ok_or(Error::Short)?;
    if CRC32.checksum(data) != h.data_crc {
        return Err(Error::DataCrc);
    }
    Ok((h, data))
}

/// An LZMA "alone" stream as the stock kernel's: lc 1, lp 2, pb 2
/// (properties byte 0x6D), an 8 MiB dictionary, and the uncompressed size
/// in the header.  The stream also ends with an end marker; a decoder
/// that knows the size stops before reading the marker.
#[cfg(feature = "std")]
pub fn lzma(raw: &[u8]) -> std::vec::Vec<u8> {
    use liblzma::stream::{Action, LzmaOptions, Status, Stream};
    let mut opts = LzmaOptions::new_preset(9 | liblzma::stream::PRESET_EXTREME).unwrap();
    opts.dict_size(0x80_0000)
        .literal_context_bits(1)
        .literal_position_bits(2)
        .position_bits(2);
    let mut s = Stream::new_lzma_encoder(&opts).unwrap();
    let mut out = std::vec::Vec::with_capacity(raw.len() + 1024);
    let mut input = raw;
    loop {
        if out.capacity() - out.len() < 4096 {
            out.reserve(64 * 1024);
        }
        let before = s.total_in();
        let status = s.process_vec(input, &mut out, Action::Finish).unwrap();
        input = &input[(s.total_in() - before) as usize..];
        if status == Status::StreamEnd {
            break;
        }
    }
    out[5..13].copy_from_slice(&(raw.len() as u64).to_le_bytes());
    out
}

/// A kernel uImage of `raw`, LZMA-compressed, with the stock kernel's
/// header fields.  `time` is the image's timestamp (`SOURCE_DATE_EPOCH`).
#[cfg(feature = "std")]
pub fn wrap_lzma(raw: &[u8], load: u32, entry: u32, name: &str, time: u32) -> std::vec::Vec<u8> {
    let data = lzma(raw);
    let mut n = [0; NAME_LEN];
    let len = name.len().min(NAME_LEN - 1);
    n[..len].copy_from_slice(&name.as_bytes()[..len]);
    let h = Header {
        time,
        size: data.len() as u32,
        load,
        entry,
        data_crc: CRC32.checksum(&data),
        os: OS_LINUX,
        arch: ARCH_MIPS,
        kind: TYPE_KERNEL,
        comp: COMP_LZMA,
        name: n,
    };
    let mut out = h.to_bytes().to_vec();
    out.extend_from_slice(&data);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lzma_round_trip_with_stock_properties() {
        let raw: std::vec::Vec<u8> = (0..100_000u32).map(|i| (i * 7 / 13) as u8).collect();
        let image = wrap_lzma(&raw, 0x2000, 0x8000_2000, "odp-smol 1.0.99.1", 1);
        let (h, data) = parse(&image).unwrap();
        assert_eq!((h.load, h.entry, h.comp), (0x2000, 0x8000_2000, COMP_LZMA));
        assert_eq!(h.name(), b"odp-smol 1.0.99.1");
        assert_eq!(data[0], 0x6D);
        assert_eq!(&data[1..5], &0x80_0000u32.to_le_bytes());
        assert_eq!(&data[5..13], &(raw.len() as u64).to_le_bytes());

        let mut d = liblzma::stream::Stream::new_lzma_decoder(u64::MAX).unwrap();
        let mut out = std::vec::Vec::with_capacity(raw.len() + 16);
        d.process_vec(data, &mut out, liblzma::stream::Action::Finish)
            .unwrap();
        assert_eq!(out, raw);

        let mut bad = image.clone();
        *bad.last_mut().unwrap() ^= 1;
        assert_eq!(parse(&bad), Err(Error::DataCrc));
    }
}
