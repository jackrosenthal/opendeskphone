//! The images the loader starts: legacy uImages, uncompressed, of an ARM
//! Linux kernel or an ARM standalone program, such as a loader RAM build.

use core::convert::Infallible;
use core::fmt;
use core::ops::Range;

pub use odp_boot0::uimage;
pub use odp_boot0::uimage::{HEADER_LEN, Header};

use crate::nand::{self, Nand};
use crate::partition::Partition;

/// The RAM a loader starts images in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ram {
    /// Where a kernel's data may lie.
    pub kernel: Range<u32>,
    /// Where the loader holds an image while checking the image.  A
    /// standalone program's data lies in the buffer too, and the loader
    /// moves the data into place there.
    pub buffer: Range<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Kernel,
    Standalone,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error<E> {
    Read(nand::Error<E>),
    Image(uimage::Error),
    /// The image is larger than the buffer or the partition.
    TooBig,
    /// The header's data size disagrees with the image's length.
    Length,
    /// The image is neither [`Kind`], or its data or entry point lies
    /// outside the RAM its kind allows.
    Unsupported,
}

impl<E: fmt::Debug> fmt::Display for Error<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read(e) => write!(f, "{e}"),
            Self::Image(e) => write!(f, "{e}"),
            Self::TooBig => f.write_str("image too big"),
            Self::Length => f.write_str("image length does not match its header"),
            Self::Unsupported => f.write_str("unsupported image"),
        }
    }
}

#[cfg(feature = "std")]
impl<E: fmt::Debug> std::error::Error for Error<E> {}

/// What `h` runs as, if a loader with `ram` starts the image.
pub fn kind(ram: &Ram, h: &Header) -> Option<Kind> {
    let (kind, ram) = match (h.os, h.kind) {
        (uimage::OS_LINUX, uimage::TYPE_KERNEL) => (Kind::Kernel, &ram.kernel),
        (_, uimage::TYPE_STANDALONE) => (Kind::Standalone, &ram.buffer),
        _ => return None,
    };
    let data = h.load..h.load.checked_add(h.size)?;
    let fits = ram.start <= data.start && data.end <= ram.end && data.contains(&h.entry);
    (h.arch == uimage::ARCH_ARM && h.comp == uimage::COMP_NONE && fits).then_some(kind)
}

/// Checks the header at the start of an image of `len` bytes, before the
/// image is written: the header's CRC, [`kind`], and that the header's data
/// size accounts for the rest of the image.
pub fn check_header(ram: &Ram, head: &[u8], len: u64) -> Result<(Header, Kind), Error<Infallible>> {
    let h = Header::parse(head).map_err(Error::Image)?;
    let kind = kind(ram, &h).ok_or(Error::Unsupported)?;
    if HEADER_LEN as u64 + u64::from(h.size) != len {
        return Err(Error::Length);
    }
    Ok((h, kind))
}

/// Reads the image at the start of `part` into `buf`, skipping bad blocks,
/// and checks the image's CRCs and [`kind`].  The image fills
/// `buf[..HEADER_LEN + size]`.
pub fn read<N: Nand>(
    ram: &Ram,
    nand: &mut N,
    part: &Partition,
    buf: &mut [u8],
) -> Result<(Header, Kind), Error<N::Error>> {
    let head = buf.get_mut(..HEADER_LEN).ok_or(Error::TooBig)?;
    nand::read(nand, part, head).map_err(Error::Read)?;
    let h = Header::parse(head).map_err(Error::Image)?;
    let kind = kind(ram, &h).ok_or(Error::Unsupported)?;
    let len = HEADER_LEN
        .checked_add(h.size as usize)
        .filter(|&n| n <= part.size as usize && n <= buf.len())
        .ok_or(Error::TooBig)?;
    nand::read(nand, part, &mut buf[..len]).map_err(Error::Read)?;
    h.check(&buf[HEADER_LEN..len]).map_err(Error::Image)?;
    Ok((h, kind))
}

#[cfg(test)]
mod tests {
    extern crate std;

    use crc::{CRC_32_ISO_HDLC, Crc};
    use std::vec;
    use std::vec::Vec;

    use super::*;
    use crate::nand::BLOCK;
    use crate::nand::testing::Chip;

    const RAM: Ram = Ram {
        kernel: 0xcc00_0000..0xcd00_0000,
        buffer: 0xcd00_0000..0xcda0_0000,
    };
    const KERNEL_B: Partition = Partition {
        name: "kernel_b",
        offset: 0x740_0000,
        size: 6 << 20,
    };

    fn header(kind: u8, load: u32, data: &[u8]) -> Header {
        Header {
            time: 0,
            size: data.len() as u32,
            load,
            entry: load,
            data_crc: Crc::<u32>::new(&CRC_32_ISO_HDLC).checksum(data),
            os: uimage::OS_LINUX,
            arch: uimage::ARCH_ARM,
            kind,
            comp: uimage::COMP_NONE,
            name: [0; uimage::NAME_LEN],
        }
    }

    #[test]
    fn kinds() {
        let kernel = header(uimage::TYPE_KERNEL, 0xcc00_0040, &[0; 64]);
        let standalone = header(uimage::TYPE_STANDALONE, 0xcd00_0000, &[0; 64]);
        assert_eq!(kind(&RAM, &kernel), Some(Kind::Kernel));
        assert_eq!(kind(&RAM, &standalone), Some(Kind::Standalone));
        for h in [
            Header {
                load: 0xc840_0000,
                entry: 0xc840_0000,
                ..kernel
            },
            Header {
                size: 0x100_0000,
                ..kernel
            },
            Header {
                entry: 0xcc00_0080,
                ..kernel
            },
            Header { os: 0, ..kernel },
            Header {
                comp: uimage::COMP_LZMA,
                ..kernel
            },
            Header {
                arch: uimage::ARCH_MIPS,
                ..standalone
            },
            Header {
                load: 0xc840_0000,
                entry: 0xc840_0000,
                ..standalone
            },
            Header {
                load: 0xcd9f_fff0,
                entry: 0xcd9f_fff0,
                ..standalone
            },
            Header {
                load: 0xcc00_0040,
                entry: 0xcc00_0040,
                ..standalone
            },
            Header {
                size: u32::MAX,
                ..standalone
            },
            Header {
                kind: 3,
                ..standalone
            },
        ] {
            assert_eq!(kind(&RAM, &h), None, "{h:?}");
        }
    }

    #[test]
    fn reads_and_checks() {
        let data: Vec<u8> = (0..2 * BLOCK).map(|i| (i % 253) as u8).collect();
        let h = header(uimage::TYPE_KERNEL, 0xcc00_0040, &data);
        let mut image = h.to_bytes().to_vec();
        image.extend_from_slice(&data);
        let mut chip = Chip {
            bad: vec![KERNEL_B.offset / BLOCK + 1],
            ..Chip::default()
        };
        chip.put(&KERNEL_B, &image);

        let mut buf = vec![0; image.len() + 5];
        assert_eq!(
            read(&RAM, &mut chip, &KERNEL_B, &mut buf),
            Ok((h, Kind::Kernel))
        );
        assert_eq!(buf[..image.len()], image);

        assert_eq!(
            read(&RAM, &mut chip, &KERNEL_B, &mut buf[..image.len() - 1]),
            Err(Error::TooBig)
        );

        let last = *chip.pages.keys().last().unwrap();
        chip.pages.get_mut(&last).unwrap()[0] ^= 1;
        assert_eq!(
            read(&RAM, &mut chip, &KERNEL_B, &mut buf),
            Err(Error::Image(uimage::Error::DataCrc))
        );
    }

    #[test]
    fn checks_a_header_before_the_write() {
        let data = [7u8; 100];
        let h = header(uimage::TYPE_KERNEL, 0xcc00_0040, &data);
        let head = h.to_bytes();
        assert_eq!(check_header(&RAM, &head, 164), Ok((h, Kind::Kernel)));
        assert_eq!(check_header(&RAM, &head, 165), Err(Error::Length));
        assert_eq!(
            check_header(&RAM, &head[..10], 164),
            Err(Error::Image(uimage::Error::Short))
        );
        let other = Header { os: 0, ..h }.to_bytes();
        assert_eq!(check_header(&RAM, &other, 164), Err(Error::Unsupported));
    }
}
