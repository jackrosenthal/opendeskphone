//! Legacy U-Boot images.  The header is 64 bytes, big-endian, with CRCs of
//! the header and of the data.

use crc::{CRC_32_ISO_HDLC, Crc};

const CRC32: Crc<u32> = Crc::<u32>::new(&CRC_32_ISO_HDLC);

pub const MAGIC: u32 = 0x2705_1956;
pub const HEADER_LEN: usize = 64;
pub const NAME_LEN: usize = 32;

pub const OS_LINUX: u8 = 5;
pub const ARCH_ARM: u8 = 2;
pub const ARCH_MIPS: u8 = 5;
pub const TYPE_STANDALONE: u8 = 1;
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
        f.write_str(self.as_str())
    }
}

impl Error {
    pub fn as_str(self) -> &'static str {
        match self {
            Error::Short => "uImage is truncated",
            Error::Magic => "not a uImage",
            Error::HeaderCrc => "uImage header CRC mismatch",
            Error::DataCrc => "uImage data CRC mismatch",
        }
    }
}

impl Header {
    /// Parses the header at the start of `image` and checks the header CRC.
    pub fn parse(image: &[u8]) -> Result<Header, Error> {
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
        Ok(Header {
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
        })
    }

    /// Checks the data CRC of `data`, which must be `size` bytes long.
    pub fn check(&self, data: &[u8]) -> Result<(), Error> {
        if data.len() != self.size as usize {
            return Err(Error::Short);
        }
        if CRC32.checksum(data) != self.data_crc {
            return Err(Error::DataCrc);
        }
        Ok(())
    }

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

/// The data CRC of a header for `data`.
pub fn data_crc(data: &[u8]) -> u32 {
    CRC32.checksum(data)
}

/// Parses an image and checks both CRCs; returns the header and the data.
pub fn parse(image: &[u8]) -> Result<(Header, &[u8]), Error> {
    let h = Header::parse(image)?;
    let data = image
        .get(HEADER_LEN..HEADER_LEN + h.size as usize)
        .ok_or(Error::Short)?;
    h.check(data)?;
    Ok((h, data))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(data: &[u8]) -> std::vec::Vec<u8> {
        let h = Header {
            time: 1,
            size: data.len() as u32,
            load: 0xCC00_0040,
            entry: 0xCC00_0040,
            data_crc: CRC32.checksum(data),
            os: OS_LINUX,
            arch: ARCH_ARM,
            kind: TYPE_KERNEL,
            comp: COMP_NONE,
            name: [0; NAME_LEN],
        };
        let mut out = h.to_bytes().to_vec();
        out.extend_from_slice(data);
        out
    }

    #[test]
    fn checks_both_crcs() {
        let good = image(b"kernel");
        assert_eq!(parse(&good).unwrap().1, b"kernel");
        let mut bad_data = good.clone();
        *bad_data.last_mut().unwrap() ^= 1;
        assert_eq!(parse(&bad_data), Err(Error::DataCrc));
        let mut bad_header = good.clone();
        bad_header[HEADER_LEN - 1] ^= 1;
        assert_eq!(parse(&bad_header), Err(Error::HeaderCrc));
        assert_eq!(parse(&good[..good.len() - 1]), Err(Error::Short));
    }
}
