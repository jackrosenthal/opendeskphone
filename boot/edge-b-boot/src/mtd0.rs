//! mtd0's boot headers: block 0's, and those of the loader's copies.
//!
//! A header is [`HEADER_LEN`] bytes of little-endian words, followed in
//! its block by the device's preloader.  The boot ROM checks the
//! CRC-32/JAMCRC of the header's first `size - 4` bytes and, with `flags`
//! bit 0 set, the preloader's.  The preloader's scan takes a header whose
//! last word is the CRC of the bytes before and whose `load_size` is not
//! 0, and loads `load_size` bytes from the header's step plus
//! `load_offset`, checking `load_crc` when `flags` bit 0 is set.

use core::fmt;
use crc::{CRC_32_JAMCRC, Crc};

use crate::layout::{BLOCK, PAGE, SCAN_STEP};

pub const HEADER_LEN: usize = 0x26c;
/// Where the preloader copies the loader and jumps: edge-b-boot0's link
/// address.
pub const LOAD_ADDR: u32 = 0xc840_0000;

/// `flags` bit 0: the boot ROM checks `pre_crc`, and the preloader
/// `load_crc`.
const FLAG_CRC32: u32 = 1;
const FLAGS: usize = 0x04;
const PRE: usize = 0x08;
const LOAD: usize = 0x14;
const CRC_AT: usize = HEADER_LEN - 4;
/// A loader's first word in this range would make the boot ROM, trying
/// the loader's block, take the word for a header's size.
const SIZE_WORDS: core::ops::RangeInclusive<u32> = 1..=0x400;
const CRC: Crc<u32> = Crc::<u32>::new(&CRC_32_JAMCRC);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub flags: u32,
    pub pre_offset: u32,
    pub pre_size: u32,
    pub pre_crc: u32,
    /// Added to the step at which the scan read the header, in 32 bits.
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
    /// The preloader lies outside the header's block or before the
    /// header's end, or `size` is not the header's length.
    Layout,
    /// The image does not fit its place: a header and preloader past the
    /// header block's first step, or a loader past a block.
    TooBig,
    EmptyLoader,
    /// The loader's first word is 1 to 0x400.
    LoaderWord,
    /// A step page of the loader passes the scan's header check.
    LoaderHeader,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::HeaderCrc => "the boot header's CRC does not match",
            Self::PreloaderCrc => "the preloader's CRC does not match",
            Self::LoaderCrc => "the loader's CRC does not match",
            Self::Layout => "the boot header's layout is not the one Open Desk Phone keeps",
            Self::TooBig => "the image does not fit its blocks",
            Self::EmptyLoader => "the loader is empty",
            Self::LoaderWord => {
                "the loader's first word is 1 to 0x400, which the boot ROM takes for a header's size"
            }
            Self::LoaderHeader => "the loader holds a boot header the preloader's scan would take",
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
    /// The fields of the header at the start of `b`, at least 0x24 bytes.
    pub fn parse(b: &[u8]) -> Header {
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

/// What block 0 holds, as recovery's beacon reports it.  Linux and the
/// installer use it; the loader doesn't.
#[cfg(any(feature = "std", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Block0 {
    /// H0, a header without a loader: the scan goes on to a copy.
    H0,
    /// Erased, as a power cut in a block 0 write or the flip's last resort
    /// leaves it: the boot ROM goes on to a copy's header block.
    Erased,
    /// A header with a loader: stock's, or a return to stock's.
    Stock,
    Other,
}

#[cfg(any(feature = "std", test))]
impl Block0 {
    pub fn as_str(self) -> &'static str {
        match self {
            Block0::H0 => "h0",
            Block0::Erased => "erased",
            Block0::Stock => "stock",
            Block0::Other => "other",
        }
    }

    pub fn parse(s: &str) -> Option<Block0> {
        match s {
            "h0" => Some(Block0::H0),
            "erased" => Some(Block0::Erased),
            "stock" => Some(Block0::Stock),
            "other" => Some(Block0::Other),
            _ => None,
        }
    }
}

/// Whether the preloader's scan takes the header at the start of `step`,
/// the bytes it reads at a step.
pub fn scan_takes(step: &[u8]) -> bool {
    step.len() >= HEADER_LEN
        && CRC.checksum(&step[..CRC_AT]) == word(step, CRC_AT)
        && Header::parse(step).load_size != 0
}

/// Checks the header and preloader at the start of `block`: block 0
/// before the flip, or the header block of the copy the scan takes after.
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

/// Checks all three of `block`'s CRCs and returns its header and loader,
/// for a header that loads from its own block.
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
/// `0xff` to a page.  Returns the image's length.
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

/// Builds in `out` a header block from `device`'s header and preloader,
/// with `load` as the header's load fields: the device's bytes to the
/// preloader's end, `flags` bit 0 set, padded with `0xff` to a page.
/// Returns the image's length.
fn build(device: &[u8], load: [u32; 4], out: &mut [u8]) -> Result<usize, Error> {
    let h = self::device(device)?;
    if word(device, 0) as usize != HEADER_LEN || (h.pre_offset as usize) < HEADER_LEN {
        return Err(Error::Layout);
    }
    let end = (h.pre_offset + h.pre_size) as usize;
    let len = end.next_multiple_of(PAGE as usize);
    if len > SCAN_STEP as usize || len > out.len() {
        return Err(Error::TooBig);
    }
    let out = &mut out[..len];
    out[..end].copy_from_slice(&device[..end]);
    out[end..].fill(0xff);
    put(out, FLAGS, h.flags | FLAG_CRC32);
    for (i, v) in load.into_iter().enumerate() {
        put(out, LOAD + 4 * i, v);
    }
    let crc = CRC.checksum(&out[..CRC_AT]);
    put(out, CRC_AT, crc);
    Ok(len)
}

/// H0, block 0's image after the flip: the header of `device`, a header
/// block, with its load fields 0, so that the scan skips it, then the
/// preloader.
pub fn boot_header(device: &[u8], out: &mut [u8]) -> Result<usize, Error> {
    build(device, [0; 4], out)
}

/// A header block that loads `loader` from `loader_at` when the scan meets
/// the header at step `at`, with `device`'s header and preloader.
pub fn copy_header(
    device: &[u8],
    at: u32,
    loader_at: u32,
    loader: &[u8],
    out: &mut [u8],
) -> Result<usize, Error> {
    if loader.is_empty() {
        return Err(Error::EmptyLoader);
    }
    let load = [
        loader_at.wrapping_sub(at),
        loader.len() as u32,
        LOAD_ADDR,
        CRC.checksum(loader),
    ];
    build(device, load, out)
}

/// Checks `loader` for a copy's loader block, from the block's start: at
/// most a block, a first word the boot ROM fails without a hang, and no
/// step page the scan takes.  Returns the bytes to write.
pub fn loader_image(loader: &[u8]) -> Result<&[u8], Error> {
    if loader.is_empty() {
        return Err(Error::EmptyLoader);
    }
    if loader.len() > BLOCK as usize {
        return Err(Error::TooBig);
    }
    let mut first = [0xff; 4];
    let n = loader.len().min(4);
    first[..n].copy_from_slice(&loader[..n]);
    if SIZE_WORDS.contains(&u32::from_le_bytes(first)) {
        return Err(Error::LoaderWord);
    }
    for step in (0..loader.len()).step_by(SCAN_STEP as usize) {
        let mut page = [0xff; HEADER_LEN];
        let bytes = &loader[step..loader.len().min(step + HEADER_LEN)];
        page[..bytes.len()].copy_from_slice(bytes);
        if scan_takes(&page) {
            return Err(Error::LoaderHeader);
        }
    }
    Ok(loader)
}

/// Images of a stock phone's mtd0, for tests.
#[cfg(any(feature = "testing", test))]
pub mod sample {
    use std::vec;
    use std::vec::Vec;

    use super::*;
    use crate::layout::{LOADER, Placement, STOCK_LOADER};
    use crate::scan::{self, Snapshot};

    pub const PRELOADER_LEN: usize = scan::PRELOADER_LEN;

    /// A block 0 of the device's shape: the header and `preloader`, with
    /// no loader.
    pub fn block0(preloader: &[u8]) -> Vec<u8> {
        let mut b = vec![0xff; BLOCK as usize];
        b[..HEADER_LEN].fill(0);
        let end = HEADER_LEN + preloader.len();
        b[HEADER_LEN..end].copy_from_slice(preloader);
        put(&mut b, 0, HEADER_LEN as u32);
        put(&mut b, FLAGS, FLAG_CRC32);
        put(&mut b, PRE, HEADER_LEN as u32);
        put(&mut b, PRE + 4, preloader.len() as u32);
        put(&mut b, PRE + 8, CRC.checksum(preloader));
        let crc = CRC.checksum(&b[..CRC_AT]);
        put(&mut b, CRC_AT, crc);
        b
    }

    /// A stand-in for the device's preloader, with its length and CRC.
    pub fn preloader() -> Vec<u8> {
        let mut p: Vec<u8> = (0..PRELOADER_LEN).map(|i| (i * 7 + 3) as u8).collect();
        forge(&mut p, scan::PRELOADER_CRC);
        p
    }

    /// Stock U-Boot's bytes, with stock's CRC and with the words stock
    /// has at mtd0's block starts.
    pub fn stock_loader() -> Vec<u8> {
        let mut l: Vec<u8> = (0..STOCK_LOADER.size as usize)
            .map(|i| (i * 13 % 251 + 5) as u8)
            .collect();
        for (at, w) in [
            (0x2_0000, 0xe7d0_2002),
            (0x4_0000, 0x0a00_0039),
            (0x6_0000, 0),
        ] {
            put(&mut l, at - STOCK_LOADER.offset as usize, w);
        }
        forge(&mut l, STOCK_LOADER.crc);
        l
    }

    /// A stock mtd0 without bad blocks: stock's header, the preloader, and
    /// stock U-Boot, then erased bytes.
    pub fn stock() -> Vec<u8> {
        let mut m = block0(&preloader());
        m.resize(LOADER.size as usize, 0xff);
        let at = STOCK_LOADER.offset as usize;
        let loader = stock_loader();
        m[at..at + loader.len()].copy_from_slice(&loader);
        put(&mut m, LOAD, STOCK_LOADER.offset);
        put(&mut m, LOAD + 4, STOCK_LOADER.size);
        put(&mut m, LOAD + 8, LOAD_ADDR);
        put(&mut m, LOAD + 12, STOCK_LOADER.crc);
        let crc = CRC.checksum(&m[..CRC_AT]);
        put(&mut m, CRC_AT, crc);
        m
    }

    /// [`stock`] on a flash with the blocks in `bad` marked bad, which the
    /// factory's write skipped.
    pub fn stock_flash(bad: &[u32]) -> Snapshot {
        let mut s = Snapshot::erased();
        for &b in bad {
            s.mark_bad(b);
        }
        s.write_skipping(0, &stock());
        s
    }

    /// [`stock`] as stock's update writes mtd0 on a flash with the blocks
    /// in `bad` marked bad: block 0 and stock's tail whole, each page
    /// programmed, pages of `0xff` included, skipping bad blocks.
    pub fn updated(bad: &[u32]) -> Snapshot {
        let mut s = Snapshot::erased();
        for &b in bad {
            s.mark_bad(b);
        }
        let p = s.placement().expect("the good blocks");
        let image = stock();
        let blocks = core::iter::once(0).chain(p.tail);
        for (block, data) in blocks.zip(image.chunks(BLOCK as usize)) {
            for (i, page) in data.chunks(PAGE as usize).enumerate() {
                s.program(block * scan::PAGES_PER_BLOCK + i as u32, page);
            }
        }
        s
    }

    /// [`stock_flash`] after the flip's phase 1: the filler and the front
    /// copy of `loader`.
    pub fn spare(bad: &[u32], loader: &[u8]) -> (Snapshot, Placement) {
        let mut s = stock_flash(bad);
        let p = s.placement().expect("the good blocks");
        let device = s.read(0, BLOCK as usize).expect("block 0 reads");
        let mut out = vec![0; BLOCK as usize];
        s.write(p.filler(), &[0; PAGE as usize]);
        s.write(p.front_loader * BLOCK, loader);
        let at = p.meet(p.front_header);
        let n = copy_header(&device, at, p.front_loader * BLOCK, loader, &mut out).unwrap();
        s.write(p.front_header * BLOCK, &out[..n]);
        (s, p)
    }

    /// [`spare`] after the flip's phase 2: H0 in block 0.
    pub fn flipped(bad: &[u32], loader: &[u8]) -> (Snapshot, Placement) {
        let (mut s, p) = spare(bad, loader);
        let device = s.read(0, BLOCK as usize).expect("block 0 reads");
        let mut out = vec![0; BLOCK as usize];
        let n = boot_header(&device, &mut out).unwrap();
        s.erase(0);
        s.write(0, &out[..n]);
        (s, p)
    }

    /// [`flipped`] after a return to stock: stock U-Boot from the stock
    /// copy's block, and H0s, a header alone, at the scan's second step.
    pub fn returned(bad: &[u32], loader: &[u8]) -> (Snapshot, Placement) {
        let (mut s, p) = flipped(bad, loader);
        let stock = stock_loader();
        s.write_skipping(p.stock * BLOCK, &stock);
        let device = s.read(0, BLOCK as usize).expect("block 0 reads");
        let mut out = vec![0; BLOCK as usize];
        copy_header(&device, SCAN_STEP, p.stock * BLOCK, &stock, &mut out).unwrap();
        out[HEADER_LEN..PAGE as usize].fill(0xff);
        s.write(SCAN_STEP, &out[..PAGE as usize]);
        (s, p)
    }

    /// A loader of `len` bytes that passes [`loader_image`], distinct
    /// for each `seed`.
    pub fn loader(len: usize, seed: u8) -> Vec<u8> {
        let mut l: Vec<u8> = (0..len)
            .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
            .collect();
        l[..4.min(len)].copy_from_slice(&0xeaff_ffffu32.to_le_bytes()[..4.min(len)]);
        l
    }

    /// Sets `data`'s last four bytes so that its CRC-32/JAMCRC is
    /// `target`.
    fn forge(data: &mut [u8], target: u32) {
        let table: Vec<u32> = (0..256u32)
            .map(|i| (0..8).fold(i, |c, _| (c >> 1) ^ (0xedb8_8320 & (c & 1).wrapping_neg())))
            .collect();
        let index_of_top = |top: u32| table.iter().position(|t| t >> 24 == top).unwrap();
        // After four bytes the register holds only the table entries the
        // four indices chose, each shifted by its distance from the end.
        let mut idx = [0; 4];
        let mut rest = target;
        for k in (0..4).rev() {
            let shift = 8 * (3 - k);
            let i = index_of_top((rest << shift) >> 24);
            idx[k] = i;
            rest ^= table[i] >> shift;
        }
        let n = data.len() - 4;
        let mut reg = CRC.checksum(&data[..n]);
        for (k, i) in idx.into_iter().enumerate() {
            data[n + k] = (reg as u8) ^ i as u8;
            reg = (reg >> 8) ^ table[i];
        }
        debug_assert_eq!(CRC.checksum(data), target);
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use crate::scan::{self, ScanEnd, Snapshot};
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
    fn refuses_a_damaged_device_block() {
        let dev = device_block(&[1; 100]);
        let mut out = vec![0; BLOCK as usize];
        for (at, want) in [
            (0x30, Error::HeaderCrc),
            (HEADER_LEN + 5, Error::PreloaderCrc),
        ] {
            let mut bad = dev.clone();
            bad[at] ^= 1;
            assert_eq!(device(&bad).map(|_| ()), Err(want));
            assert_eq!(boot_header(&bad, &mut out), Err(want));
        }
        let mut longer = dev.clone();
        put(&mut longer, 0, HEADER_LEN as u32 + 4);
        let crc = jamcrc(&longer[..CRC_AT]);
        put(&mut longer, CRC_AT, crc);
        assert_eq!(boot_header(&longer, &mut out), Err(Error::Layout));
    }

    #[test]
    fn copy_headers_load_their_loaders_from_either_side() {
        let dev = sample::block0(&sample::preloader());
        let loader = sample::loader(70_001, 9);
        let mut out = vec![0; BLOCK as usize];
        for (h, l) in [(4, 7), (6, 5)] {
            let mut s = Snapshot::erased();
            let n = copy_header(&dev, h * BLOCK, l * BLOCK, &loader, &mut out).unwrap();
            s.write(h * BLOCK, &out[..n]);
            s.write(l * BLOCK, &loader);
            match scan::scan(&s).end {
                ScanEnd::Loaded {
                    step,
                    from,
                    loader: got,
                    ..
                } => assert_eq!((step, from, got), (h * BLOCK, l * BLOCK, loader.clone())),
                end => panic!("{end:?}"),
            }
        }
    }

    #[test]
    fn the_boot_rom_passes_h0_and_the_scan_skips_it() {
        let mut out = vec![0; BLOCK as usize];
        let n = boot_header(&sample::block0(&sample::preloader()), &mut out).unwrap();
        let mut s = Snapshot::erased();
        s.write(0, &out[..n]);
        let boot = scan::boot(&s);
        assert_eq!(boot.bootrom.passed(), Some(0));
        let scan = boot.scan.unwrap();
        assert!(scan.steps.len() > 1);
        assert!(!matches!(scan.end, ScanEnd::Loaded { .. }));
    }

    #[test]
    fn loader_image_refuses_what_the_boot_code_would_misread() {
        let room = vec![0xea; BLOCK as usize];
        assert!(loader_image(&room).is_ok());
        assert_eq!(
            loader_image(&vec![0xea; BLOCK as usize + 1]),
            Err(Error::TooBig)
        );
        assert_eq!(loader_image(&[]), Err(Error::EmptyLoader));
        for first in [1u32, 0x26e, 0x400] {
            let mut l = vec![0xea; 1000];
            put(&mut l, 0, first);
            assert_eq!(loader_image(&l), Err(Error::LoaderWord));
        }
        let dev = device_block(&[1; 100]);
        for step in [0, SCAN_STEP as usize] {
            let mut l = vec![0xea; 0x2_0000];
            l[step..step + HEADER_LEN].copy_from_slice(&dev[..HEADER_LEN]);
            put(&mut l, 0, 0xeaff_ffff);
            if step == 0 {
                let crc = jamcrc(&l[..CRC_AT]);
                put(&mut l, CRC_AT, crc);
            }
            assert_eq!(loader_image(&l), Err(Error::LoaderHeader));
        }
    }
}
