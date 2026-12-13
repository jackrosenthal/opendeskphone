//! NAND block 0: the boot header, the preloader, and the loader.
//!
//! The header is [`HEADER_LEN`] bytes of little-endian words; the preloader
//! follows the header, and the loader follows the preloader.  The boot ROM
//! and the preloader check three CRC-32/JAMCRC values: the header's first
//! [`HEADER_LEN`]` - 4` bytes, the preloader, and the loader.  [`pack`]
//! keeps the device's header and preloader and replaces the loader.

use core::fmt;
use crc::{CRC_32_JAMCRC, Crc};

use crate::layout::{BLOCK, PAGE};

pub const HEADER_LEN: usize = 0x26c;
/// Where the preloader copies the loader and jumps: edge-b-boot0's link
/// address.
pub const LOAD_ADDR: u32 = 0xc840_0000;

/// `flags` bit 0: the preloader checks `load_crc`.
const FLAG_CRC32: u32 = 1;
const FLAGS: usize = 0x04;
const PRE: usize = 0x08;
const LOAD: usize = 0x14;
const CRC_AT: usize = HEADER_LEN - 4;
const CRC: Crc<u32> = Crc::<u32>::new(&CRC_32_JAMCRC);

/// The header's fields that [`pack`] reads or writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub flags: u32,
    pub pre_offset: u32,
    pub pre_size: u32,
    pub pre_crc: u32,
    pub load_offset: u32,
    pub load_size: u32,
    pub load_addr: u32,
    pub load_crc: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    HeaderCrc,
    PreloaderCrc,
    LoaderCrc,
    /// The preloader or loader lies outside block 0, or the preloader does
    /// not follow the header.
    Layout,
    /// The image does not fit block 0 or the output buffer.
    TooBig,
    EmptyLoader,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::HeaderCrc => "the boot header's CRC does not match",
            Self::PreloaderCrc => "the preloader's CRC does not match",
            Self::LoaderCrc => "the loader's CRC does not match",
            Self::Layout => "the boot header's layout is not the one this packer keeps",
            Self::TooBig => "the image does not fit block 0",
            Self::EmptyLoader => "the loader is empty",
        })
    }
}

#[cfg(feature = "std")]
impl std::error::Error for Error {}

fn word(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn put(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

fn range(offset: u32, size: u32, len: usize) -> Result<core::ops::Range<usize>, Error> {
    let start = offset as usize;
    let end = start.checked_add(size as usize).ok_or(Error::Layout)?;
    (end <= len.min(BLOCK as usize))
        .then_some(start..end)
        .ok_or(Error::Layout)
}

impl Header {
    fn parse(b: &[u8]) -> Header {
        Header {
            flags: word(b, FLAGS),
            pre_offset: word(b, PRE),
            pre_size: word(b, PRE + 4),
            pre_crc: word(b, PRE + 8),
            load_offset: word(b, LOAD),
            load_size: word(b, LOAD + 4),
            load_addr: word(b, LOAD + 8),
            load_crc: word(b, LOAD + 12),
        }
    }
}

/// Checks `block`'s header CRC and preloader CRC.
pub fn device(block: &[u8]) -> Result<Header, Error> {
    let head = block.get(..HEADER_LEN).ok_or(Error::Layout)?;
    if CRC.checksum(&head[..CRC_AT]) != word(head, CRC_AT) {
        return Err(Error::HeaderCrc);
    }
    let h = Header::parse(head);
    let pre = range(h.pre_offset, h.pre_size, block.len())?;
    if CRC.checksum(&block[pre]) != h.pre_crc {
        return Err(Error::PreloaderCrc);
    }
    Ok(h)
}

/// Checks all three of `block`'s CRCs and returns its header and loader.
pub fn check(block: &[u8]) -> Result<(Header, &[u8]), Error> {
    let h = device(block)?;
    let load = range(h.load_offset, h.load_size, block.len())?;
    if CRC.checksum(&block[load.clone()]) != h.load_crc {
        return Err(Error::LoaderCrc);
    }
    Ok((h, &block[load]))
}

/// Builds block 0 in `out` from `device`, the device's block 0, and
/// `loader`: the device's header and preloader, then `loader`, padded with
/// `0xff` to a page.  Sets the header's flags to check the loader's CRC,
/// its load fields to `loader` at [`LOAD_ADDR`], and its CRC, then checks
/// the result's three CRCs.  Returns the image's length.
pub fn pack(device: &[u8], loader: &[u8], out: &mut [u8]) -> Result<usize, Error> {
    if loader.is_empty() {
        return Err(Error::EmptyLoader);
    }
    let h = self::device(device)?;
    if h.pre_offset as usize != HEADER_LEN {
        return Err(Error::Layout);
    }
    let pre_end = HEADER_LEN + h.pre_size as usize;
    let end = pre_end + loader.len();
    let len = end.next_multiple_of(PAGE as usize);
    if len > BLOCK as usize || len > out.len() {
        return Err(Error::TooBig);
    }
    let out = &mut out[..len];
    out[..pre_end].copy_from_slice(&device[..pre_end]);
    out[pre_end..end].copy_from_slice(loader);
    out[end..].fill(0xff);
    put(out, FLAGS, FLAG_CRC32);
    put(out, LOAD, pre_end as u32);
    put(out, LOAD + 4, loader.len() as u32);
    put(out, LOAD + 8, LOAD_ADDR);
    put(out, LOAD + 12, CRC.checksum(loader));
    let crc = CRC.checksum(&out[..CRC_AT]);
    put(out, CRC_AT, crc);
    check(out)?;
    Ok(len)
}

/// A block 0 of the device's shape for tests: the header and `preloader`,
/// with no loader.
#[cfg(feature = "testing")]
pub fn sample(preloader: &[u8]) -> std::vec::Vec<u8> {
    let mut b = std::vec![0xff; BLOCK as usize];
    b[..HEADER_LEN].fill(0);
    let end = HEADER_LEN + preloader.len();
    b[HEADER_LEN..end].copy_from_slice(preloader);
    put(&mut b, PRE, HEADER_LEN as u32);
    put(&mut b, PRE + 4, preloader.len() as u32);
    put(&mut b, PRE + 8, CRC.checksum(preloader));
    let crc = CRC.checksum(&b[..CRC_AT]);
    put(&mut b, CRC_AT, crc);
    b
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use std::vec;
    use std::vec::Vec;

    const PRE_LEN: usize = 0x1e80;

    /// A block 0 of the device's shape, with `old` as its loader.
    fn device_block(old: &[u8]) -> Vec<u8> {
        let mut b = vec![0xff; BLOCK as usize];
        b[..HEADER_LEN].fill(0);
        for (i, x) in b[HEADER_LEN..HEADER_LEN + PRE_LEN].iter_mut().enumerate() {
            *x = (i * 7) as u8;
        }
        let load = HEADER_LEN + PRE_LEN;
        b[load..load + old.len()].copy_from_slice(old);
        let pre = jamcrc(&b[HEADER_LEN..load]);
        for (at, v) in [
            (0, HEADER_LEN as u32),
            (FLAGS, 1),
            (PRE, HEADER_LEN as u32),
            (PRE + 4, PRE_LEN as u32),
            (PRE + 8, pre),
            (LOAD, load as u32),
            (LOAD + 4, old.len() as u32),
            (LOAD + 8, LOAD_ADDR),
            (LOAD + 12, jamcrc(old)),
        ] {
            put(&mut b, at, v);
        }
        let crc = jamcrc(&b[..CRC_AT]);
        put(&mut b, CRC_AT, crc);
        b
    }

    /// JAMCRC as the boot ROM computes it: CRC-32 without the final XOR.
    fn jamcrc(data: &[u8]) -> u32 {
        !Crc::<u32>::new(&crc::CRC_32_ISO_HDLC).checksum(data)
    }

    #[test]
    fn packs_and_checks() {
        let device = device_block(&[0x55; 5000]);
        let loader: Vec<u8> = (0..70_001u32).map(|i| (i % 251) as u8).collect();
        let mut out = vec![0; BLOCK as usize];
        let n = pack(&device, &loader, &mut out).unwrap();
        let out = &out[..n];
        assert_eq!(n % PAGE as usize, 0);
        let pre_end = HEADER_LEN + PRE_LEN;
        assert_eq!(out[..LOAD], device[..LOAD]);
        assert_eq!(out[LOAD + 16..CRC_AT], device[LOAD + 16..CRC_AT]);
        assert_eq!(out[HEADER_LEN..pre_end], device[HEADER_LEN..pre_end]);
        assert_eq!(&out[pre_end..pre_end + loader.len()], &loader[..]);
        assert!(out[pre_end + loader.len()..].iter().all(|&b| b == 0xff));
        assert_eq!(word(out, CRC_AT), jamcrc(&out[..CRC_AT]));
        assert_eq!(word(out, LOAD + 12), jamcrc(&loader));
        let (h, l) = check(out).unwrap();
        assert_eq!(l, &loader[..]);
        assert_eq!(
            (h.flags, h.load_offset, h.load_size, h.load_addr),
            (1, pre_end as u32, loader.len() as u32, LOAD_ADDR)
        );
    }

    #[test]
    fn refuses_a_damaged_device_block() {
        let device = device_block(&[1; 100]);
        let mut out = vec![0; BLOCK as usize];
        for (at, want) in [
            (0x30, Error::HeaderCrc),
            (HEADER_LEN + 5, Error::PreloaderCrc),
        ] {
            let mut bad = device.clone();
            bad[at] ^= 1;
            assert_eq!(pack(&bad, &[2; 100], &mut out), Err(want));
            assert_eq!(check(&bad).map(|_| ()), Err(want));
        }
        let mut bad = device.clone();
        bad[HEADER_LEN + PRE_LEN + 5] ^= 1;
        assert_eq!(check(&bad).map(|_| ()), Err(Error::LoaderCrc));
        assert!(pack(&bad, &[2; 100], &mut out).is_ok());
    }

    #[test]
    fn refuses_what_does_not_fit() {
        let device = device_block(&[1; 100]);
        let room = BLOCK as usize - HEADER_LEN - PRE_LEN;
        let mut out = vec![0; BLOCK as usize];
        assert!(pack(&device, &vec![3; room], &mut out).is_ok());
        assert_eq!(
            pack(&device, &vec![3; room + 1], &mut out),
            Err(Error::TooBig)
        );
        assert_eq!(
            pack(&device, &[3; 100], &mut out[..HEADER_LEN + PRE_LEN]),
            Err(Error::TooBig)
        );
        assert_eq!(pack(&device, &[], &mut out), Err(Error::EmptyLoader));
        let mut moved = device.clone();
        put(&mut moved, PRE, HEADER_LEN as u32 + 4);
        let pre = jamcrc(&moved[HEADER_LEN + 4..HEADER_LEN + 4 + PRE_LEN]);
        put(&mut moved, PRE + 8, pre);
        let crc = jamcrc(&moved[..CRC_AT]);
        put(&mut moved, CRC_AT, crc);
        assert_eq!(pack(&moved, &[3; 100], &mut out), Err(Error::Layout));
    }
}
