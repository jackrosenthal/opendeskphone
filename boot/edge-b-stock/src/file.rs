//! Stock firmware files: the checks that keep the phone bootable and the
//! file's bytes intact, made as the file arrives, and the parts'
//! payloads for the writes.  The file's signature is not checked.
//!
//! A file is a header of [`HEADER_LEN`] bytes, then three parts: boot, a
//! whole mtd0 image with stock U-Boot; obifs, a squashfs image; and the
//! root file system, a UBIFS image.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crc::{CRC_32_JAMCRC, Crc};
use md5::{Digest, Md5};
use miniz_oxide::inflate::stream::{InflateState, inflate};
use miniz_oxide::{DataFormat, MZError, MZFlush, MZStatus};
use odp_edge_b_boot::layout::{LOADER, PAGE, UBI_LEB};
use odp_edge_b_boot::mtd0;

use crate::error::{Error, Result};

pub const MAGIC: &[u8; 16] = b"MintJule_FW_PKG0";
pub const HEADER_LEN: usize = 0x400;

/// Precedes the bytes of each of the file's salted MD5s.
const SALT: &[u8] = b"Goodbye! Reboot Now";
const HEADER_MD5: usize = 0x28;
const VERSION: core::ops::Range<usize> = 0x40..0x80;
const COUNT: usize = 0x80;
const FILE_SIZE: usize = 0x84;
const ENTRIES: usize = 0xc0;
const ENTRY_LEN: usize = 0x40;
const ENTRY_MD5: usize = 0x10;
/// A part's sub-header, before its payload.
const SUB_LEN: usize = 0x40;
const SUB_MD5: usize = 0x10;
const SUB_PART_MD5: usize = 0x20;
const SUB_SIZE: usize = 0x3c;
/// The decompressed bytes kept of the root file system: its superblock.
const UBIFS_HEAD: usize = 4096;
const UBIFS_MAGIC: u32 = 0x0610_1831;
const UBIFS_SB_NODE: u8 = 6;
const UBIFS_FORMAT: u32 = 4;
const SQUASHFS_MAGIC: &[u8] = b"hsqs";
const JAMCRC: Crc<u32> = Crc::<u32>::new(&CRC_32_JAMCRC);

/// Whether `start`, a file's first bytes, begins as a stock firmware file.
pub fn is_stock(start: &[u8]) -> bool {
    start.starts_with(MAGIC)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Boot,
    Obifs,
    Rootfs,
}

impl Kind {
    fn from_type(t: u8) -> Option<Kind> {
        match t {
            2 => Some(Kind::Boot),
            3 => Some(Kind::Obifs),
            4 => Some(Kind::Rootfs),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Kind::Boot => "boot",
            Kind::Obifs => "obifs",
            Kind::Rootfs => "root file system",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    pub version: String,
    pub file_size: u32,
    pub md5: [u8; 16],
    /// In the file's order.
    pub parts: Vec<Entry>,
}

/// A part's place in the file, sub-header included.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    pub kind: Kind,
    pub compressed: bool,
    pub offset: u32,
    pub size: u32,
}

impl Entry {
    fn end(&self) -> u64 {
        u64::from(self.offset) + u64::from(self.size)
    }
}

fn word(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

/// An MD5 seeded with [`SALT`] and `data`, with `data`'s 16 bytes at `at`
/// zeroed.
fn salted(data: &[u8], at: usize) -> Md5 {
    let mut h = Md5::new();
    h.update(SALT);
    h.update(&data[..at]);
    h.update([0; 16]);
    h.update(&data[at + 16..]);
    h
}

fn refused(check: &str) -> Error {
    Error::Image(format!("the stock firmware file fails its {check} check"))
}

fn part_refused(kind: Kind, check: &str) -> Error {
    Error::Image(format!(
        "the stock firmware file's {} part fails its {check} check",
        kind.name()
    ))
}

impl Header {
    fn parse(b: &[u8]) -> Result<Header> {
        if !is_stock(b) {
            return Err(refused("magic"));
        }
        if salted(b, HEADER_MD5).finalize()[..] != b[HEADER_MD5..HEADER_MD5 + 16] {
            return Err(refused("header md5"));
        }
        let parts = match word(b, COUNT) {
            3 => (0..3)
                .map(|i| {
                    let e = &b[ENTRIES + i * ENTRY_LEN..];
                    Some(Entry {
                        kind: Kind::from_type(e[0])?,
                        compressed: e[1] == 1,
                        offset: word(e, 4),
                        size: word(e, 0xc),
                    })
                })
                .collect::<Option<Vec<_>>>(),
            _ => None,
        };
        let parts = parts
            .filter(|p| {
                [Kind::Boot, Kind::Obifs, Kind::Rootfs]
                    .iter()
                    .all(|k| p.iter().any(|e| e.kind == *k))
            })
            .ok_or_else(|| refused("parts"))?;
        let version = &b[VERSION];
        let len = version
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(version.len());
        Ok(Header {
            version: String::from_utf8_lossy(&version[..len]).into_owned(),
            file_size: word(b, FILE_SIZE),
            md5: b[HEADER_MD5..HEADER_MD5 + 16].try_into().unwrap(),
            parts,
        })
    }
}

/// What a stock firmware file's header says.  The header's MD5 covers each
/// part's MD5, so `md5` tells one file from another.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StockInfo {
    pub version: String,
    /// The file's bytes.
    pub size: u32,
    pub md5: [u8; 16],
}

pub fn info(start: &[u8]) -> Result<StockInfo> {
    let head = start.get(..HEADER_LEN).ok_or_else(|| {
        Error::Image(format!(
            "the stock firmware file ends after {} bytes",
            start.len()
        ))
    })?;
    let h = Header::parse(head)?;
    Ok(StockInfo {
        version: h.version,
        size: h.file_size,
        md5: h.md5,
    })
}

/// A part's decompressed bytes as they arrive: their count, and the first
/// `keep` of them.
struct Out {
    keep: usize,
    kept: Vec<u8>,
    len: u64,
}

impl Out {
    fn push(&mut self, data: &[u8]) {
        let n = self.keep.saturating_sub(self.kept.len()).min(data.len());
        self.kept.extend_from_slice(&data[..n]);
        self.len += data.len() as u64;
    }
}

/// A compressed payload's decompression: its 4-byte big-endian length,
/// then a zlib stream.
struct Inflate {
    prefix: Vec<u8>,
    z: Box<InflateState>,
    buf: Vec<u8>,
    end: bool,
    failed: bool,
}

impl Inflate {
    fn new() -> Inflate {
        Inflate {
            prefix: Vec::with_capacity(4),
            z: InflateState::new_boxed(DataFormat::Zlib),
            buf: vec![0; 0x8000],
            end: false,
            failed: false,
        }
    }

    fn len(&self) -> Option<u64> {
        let b: [u8; 4] = self.prefix[..].try_into().ok()?;
        Some(u32::from_be_bytes(b).into())
    }

    fn feed(&mut self, mut data: &[u8], out: &mut Out) {
        if self.prefix.len() < 4 {
            let n = (4 - self.prefix.len()).min(data.len());
            self.prefix.extend_from_slice(&data[..n]);
            data = &data[n..];
            match self.len() {
                // Keeps no more of the image than the length it claims.
                Some(len) => out.keep = out.keep.min(len as usize),
                None => return,
            }
        }
        while !self.end && !self.failed {
            let r = inflate(&mut self.z, data, &mut self.buf, MZFlush::None);
            out.push(&self.buf[..r.bytes_written]);
            data = &data[r.bytes_consumed..];
            match r.status {
                Ok(MZStatus::StreamEnd) => self.end = true,
                Ok(_) if r.bytes_consumed == 0 && r.bytes_written == 0 => return,
                Ok(_) => {}
                Err(MZError::Buf) => return,
                Err(_) => self.failed = true,
            }
        }
    }
}

/// The part being read.
struct Part {
    sub: Vec<u8>,
    md5: Md5,
    salted: Md5,
    inflate: Option<Inflate>,
    out: Out,
}

impl Part {
    /// The payload's length, decompressed, as `e`'s part claims it; `None`
    /// until a compressed payload's length arrives.
    fn claimed(&self, e: &Entry) -> Option<u64> {
        match &self.inflate {
            Some(z) => z.len(),
            None => Some(u64::from(e.size) - SUB_LEN as u64),
        }
    }

    fn feed(&mut self, data: &[u8]) {
        self.md5.update(data);
        self.salted.update(data);
        match &mut self.inflate {
            Some(z) => z.feed(data, &mut self.out),
            None => self.out.push(data),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Header,
    /// Bytes before part `i`.
    Gap(usize),
    Sub(usize),
    Payload(usize),
    /// Bytes after the last part.
    Tail,
}

/// Checks a stock firmware file fed as its bytes arrive.
pub struct Reader {
    device: Vec<u8>,
    phone: &'static str,
    allow_other_model: bool,
    pos: u64,
    step: Step,
    head: Vec<u8>,
    header: Option<Header>,
    part: Option<Part>,
    boot: Option<Boot>,
    rootfs: Option<Ubifs>,
    obifs_len: u64,
    same_model: bool,
}

/// A file's checked contents.
#[derive(Debug)]
pub struct Checked {
    pub header: Header,
    pub boot: Boot,
    pub rootfs: Ubifs,
    /// The phone application's decompressed length.
    pub obifs_len: u64,
    /// Whether the boot part's preloader is the phone's.
    pub same_model: bool,
}

/// The boot part's image: a boot header, the preloader, and stock U-Boot.
#[derive(Debug)]
pub struct Boot {
    pub image: Vec<u8>,
    pub header: mtd0::Header,
}

impl Boot {
    pub fn uboot(&self) -> &[u8] {
        let at = self.header.load_offset as usize;
        &self.image[at..at + self.header.load_size as usize]
    }

    pub fn load(&self) -> mtd0::Load {
        mtd0::Load {
            size: self.header.load_size,
            addr: self.header.load_addr,
            crc: self.header.load_crc,
        }
    }
}

/// The root file system's superblock fields, and its decompressed length.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ubifs {
    pub len: u64,
    pub leb_size: u32,
    pub leb_cnt: u32,
}

impl Ubifs {
    fn parse(head: &[u8], len: u64) -> Option<Ubifs> {
        let word = |at: usize| Some(word(head.get(at..at + 4)?, 0));
        let ok = word(0)? == UBIFS_MAGIC
            && *head.get(20)? == UBIFS_SB_NODE
            && (word(32)?, word(36)?, word(80)?) == (PAGE, UBI_LEB, UBIFS_FORMAT);
        ok.then_some(Ubifs {
            len,
            leb_size: word(36)?,
            leb_cnt: word(40)?,
        })
    }

    /// The logical erase blocks that the volume needs.
    pub fn lebs(&self) -> u32 {
        self.leb_cnt
            .max(self.len.div_ceil(self.leb_size.into()) as u32)
    }
}

impl Reader {
    /// `device` is the phone's preloader, which the boot part's must
    /// match unless `allow_other_model`; `phone` names the phone's model.
    pub fn new(device: Vec<u8>, phone: &'static str, allow_other_model: bool) -> Reader {
        Reader {
            device,
            phone,
            allow_other_model,
            pos: 0,
            step: Step::Header,
            head: Vec::with_capacity(HEADER_LEN),
            header: None,
            part: None,
            boot: None,
            rootfs: None,
            obifs_len: 0,
            same_model: false,
        }
    }

    /// The header, once its checks pass.
    pub fn header(&self) -> Option<&Header> {
        self.header.as_ref()
    }

    /// Checks the file's next bytes, and refuses at the first check that
    /// fails.
    pub fn feed(&mut self, mut data: &[u8]) -> Result<()> {
        loop {
            self.advance()?;
            if data.is_empty() {
                return Ok(());
            }
            let n = match self.step {
                Step::Header => (HEADER_LEN - self.head.len()) as u64,
                Step::Gap(i) => u64::from(self.entry(i).offset) - self.pos,
                Step::Sub(_) => (SUB_LEN - self.part().sub.len()) as u64,
                Step::Payload(i) => self.entry(i).end() - self.pos,
                Step::Tail => u64::from(self.file_size()) - self.pos,
            };
            if n == 0 {
                return Err(Error::Image(format!(
                    "the stock firmware file runs past its {} bytes",
                    self.file_size()
                )));
            }
            let (now, rest) = data.split_at(n.min(data.len() as u64) as usize);
            match self.step {
                Step::Header => self.head.extend_from_slice(now),
                Step::Sub(_) => self.part_mut().sub.extend_from_slice(now),
                Step::Payload(_) => self.part_mut().feed(now),
                Step::Gap(_) | Step::Tail => {}
            }
            self.pos += now.len() as u64;
            data = rest;
        }
    }

    /// Refuses a file that ends before its header's size, and returns the
    /// checked contents.
    pub fn finish(self) -> Result<Checked> {
        let (Step::Tail, Some(header), Some(boot), Some(rootfs)) =
            (self.step, self.header, self.boot, self.rootfs)
        else {
            return Err(Error::Image(format!(
                "the stock firmware file ends after {} bytes",
                self.pos
            )));
        };
        if self.pos < u64::from(header.file_size) {
            return Err(Error::Image(format!(
                "the stock firmware file ends after {} of its {} bytes",
                self.pos, header.file_size
            )));
        }
        Ok(Checked {
            header,
            boot,
            rootfs,
            obifs_len: self.obifs_len,
            same_model: self.same_model,
        })
    }

    fn entry(&self, i: usize) -> Entry {
        self.header.as_ref().expect("a checked header").parts[i]
    }

    fn file_size(&self) -> u32 {
        self.header.as_ref().expect("a checked header").file_size
    }

    fn part(&self) -> &Part {
        self.part.as_ref().expect("a part in reading")
    }

    fn part_mut(&mut self) -> &mut Part {
        self.part.as_mut().expect("a part in reading")
    }

    /// Takes the steps the bytes so far complete.  Each check gives the
    /// same answer when repeated, so a refusal repeats at the next feed.
    fn advance(&mut self) -> Result<()> {
        loop {
            match self.step {
                Step::Header if self.head.len() == HEADER_LEN => {
                    self.header = Some(Header::parse(&self.head)?);
                    self.step = Step::Gap(0);
                }
                Step::Gap(i) => {
                    let e = self.entry(i);
                    let start = match i {
                        0 => HEADER_LEN as u64,
                        _ => self.entry(i - 1).end(),
                    };
                    if u64::from(e.offset) < start
                        || (e.size as usize) < SUB_LEN
                        || e.end() > u64::from(self.file_size())
                    {
                        return Err(part_refused(e.kind, "bounds"));
                    }
                    if self.pos < u64::from(e.offset) {
                        return Ok(());
                    }
                    self.part = Some(Part {
                        sub: Vec::with_capacity(SUB_LEN),
                        md5: Md5::new(),
                        salted: Md5::new(),
                        inflate: e.compressed.then(Inflate::new),
                        out: Out {
                            keep: match e.kind {
                                Kind::Boot => LOADER.size as usize,
                                Kind::Rootfs => UBIFS_HEAD,
                                Kind::Obifs => SQUASHFS_MAGIC.len(),
                            },
                            kept: Vec::new(),
                            len: 0,
                        },
                    });
                    self.step = Step::Sub(i);
                }
                Step::Sub(i) if self.part().sub.len() == SUB_LEN => {
                    let e = self.entry(i);
                    let part = self.part_mut();
                    if word(&part.sub, SUB_SIZE) != e.size {
                        return Err(part_refused(e.kind, "size"));
                    }
                    part.salted = salted(&part.sub, SUB_PART_MD5);
                    self.step = Step::Payload(i);
                }
                // Stock's update writes the boot part over mtd0 alone.
                Step::Payload(i)
                    if self.entry(i).kind == Kind::Boot
                        && self
                            .part()
                            .claimed(&self.entry(i))
                            .is_some_and(|len| len > u64::from(LOADER.size)) =>
                {
                    return Err(part_refused(Kind::Boot, "length"));
                }
                Step::Payload(i) if self.pos == self.entry(i).end() => {
                    self.end_part(i)?;
                    self.part = None;
                    let parts = self.header.as_ref().map_or(0, |h| h.parts.len());
                    self.step = match i + 1 {
                        next if next == parts => Step::Tail,
                        next => Step::Gap(next),
                    };
                }
                _ => return Ok(()),
            }
        }
    }

    fn end_part(&mut self, i: usize) -> Result<()> {
        let e = self.entry(i);
        let refused = |check| Err(part_refused(e.kind, check));
        let at = ENTRIES + i * ENTRY_LEN + ENTRY_MD5;
        let entry_md5 = &self.head[at..at + 16];
        let part = self.part.as_mut().expect("a part in reading");
        let md5 = part.md5.clone().finalize();
        if md5[..] != part.sub[SUB_MD5..SUB_MD5 + 16] || md5[..] != *entry_md5 {
            return refused("payload md5");
        }
        if part.salted.clone().finalize()[..] != part.sub[SUB_PART_MD5..SUB_PART_MD5 + 16] {
            return refused("part md5");
        }
        if let Some(z) = &part.inflate {
            if z.failed || !z.end {
                return refused("zlib");
            }
            if z.len() != Some(part.out.len) {
                return refused("length");
            }
        }
        match e.kind {
            Kind::Boot => {
                let image = core::mem::take(&mut part.out.kept);
                self.boot = Some(self.check_boot(image)?);
            }
            Kind::Rootfs => {
                self.rootfs = Some(
                    Ubifs::parse(&part.out.kept, part.out.len)
                        .ok_or_else(|| part_refused(e.kind, "ubifs"))?,
                );
            }
            // Stock without its phone application takes no other file
            // without the UART.
            Kind::Obifs => {
                if !part.out.kept.starts_with(SQUASHFS_MAGIC) {
                    return refused("squashfs");
                }
                self.obifs_len = part.out.len;
            }
        }
        Ok(())
    }

    fn check_boot(&mut self, image: Vec<u8>) -> Result<Boot> {
        let refused = |check| Err(part_refused(Kind::Boot, check));
        // The return writes the header's load fields and the loader alone,
        // so the part's preloader matters only to the model check.
        if image.len() < mtd0::HEADER_LEN
            || matches!(mtd0::device(&image), Err(mtd0::Error::HeaderCrc))
        {
            return refused("boot header");
        }
        let header = mtd0::Header::parse(&image);
        let at = header.load_offset as usize;
        let loader = at
            .checked_add(header.load_size as usize)
            .and_then(|end| image.get(at..end));
        if header.load_size == 0 || loader.is_none_or(|l| JAMCRC.checksum(l) != header.load_crc) {
            return refused("boot loader");
        }
        let at = header.pre_offset as usize;
        let preloader = at
            .checked_add(header.pre_size as usize)
            .and_then(|end| image.get(at..end));
        self.same_model = preloader == Some(&self.device[..]);
        if !self.same_model && !self.allow_other_model {
            return Err(Error::WrongModel {
                phone: self.phone.into(),
            });
        }
        Ok(Boot { image, header })
    }
}

/// A checked file in memory, for the writes.
pub struct File<'a> {
    data: &'a [u8],
    parts: Vec<Entry>,
}

impl<'a> File<'a> {
    /// `data` is the whole file, which `header` describes.
    pub fn new(data: &'a [u8], header: &Header) -> File<'a> {
        File {
            data,
            parts: header.parts.clone(),
        }
    }

    pub fn payload(&self, kind: Kind) -> Payload<'a> {
        let e = self
            .parts
            .iter()
            .find(|e| e.kind == kind)
            .expect("a checked file holds every kind of part");
        let data = &self.data[e.offset as usize + SUB_LEN..e.end() as usize];
        match e.compressed {
            true => {
                let (len, data) = data.split_at(4);
                let len = u32::from_be_bytes(len.try_into().unwrap()) as usize;
                let inflate = Some(InflateState::new_boxed(DataFormat::Zlib));
                Payload {
                    data,
                    inflate,
                    len,
                    left: len,
                }
            }
            false => Payload {
                data,
                inflate: None,
                len: data.len(),
                left: data.len(),
            },
        }
    }
}

/// A part's payload, decompressed when the part is compressed.
pub struct Payload<'a> {
    data: &'a [u8],
    inflate: Option<Box<InflateState>>,
    len: usize,
    left: usize,
}

impl Payload<'_> {
    #[allow(clippy::len_without_is_empty)]
    pub fn len(&self) -> usize {
        self.len
    }

    /// The bytes that no read has given yet.
    pub fn left(&self) -> usize {
        self.left
    }

    /// Fills `out` with the next bytes.
    pub fn read(&mut self, mut out: &mut [u8]) -> Result<()> {
        let short = || Error::Image("the stock firmware file ends early".into());
        self.left = self.left.checked_sub(out.len()).ok_or_else(short)?;
        let Some(z) = &mut self.inflate else {
            let (now, rest) = self.data.split_at(out.len());
            out.copy_from_slice(now);
            self.data = rest;
            return Ok(());
        };
        while !out.is_empty() {
            let r = inflate(z, self.data, out, MZFlush::None);
            if r.bytes_written == 0 && (r.bytes_consumed == 0 || r.status.is_err()) {
                return Err(short());
            }
            self.data = &self.data[r.bytes_consumed..];
            out = &mut out[r.bytes_written..];
        }
        Ok(())
    }
}

/// Stock firmware files for tests.
#[cfg(any(test, feature = "testing"))]
pub mod sample {
    use odp_edge_b_boot::layout::STOCK_LOADER;

    use super::*;

    fn put(b: &mut [u8], at: usize, v: usize) {
        b[at..at + 4].copy_from_slice(&(v as u32).to_le_bytes());
    }

    /// A file of `boot`, the boot part's image; `ubifs`, the root file
    /// system; and `obifs`, in stock's order and compression.
    pub fn file(boot: &[u8], ubifs: &[u8], obifs: &[u8]) -> Vec<u8> {
        build(&[
            (Kind::Obifs, false, obifs.to_vec()),
            (Kind::Rootfs, true, zlib(ubifs)),
            (Kind::Boot, true, zlib(boot)),
        ])
    }

    /// A file of `parts`: their kinds, compressed flags, and payloads as
    /// the file holds them.
    pub fn build(parts: &[(Kind, bool, Vec<u8>)]) -> Vec<u8> {
        let mut f = vec![0; HEADER_LEN];
        f[..MAGIC.len()].copy_from_slice(MAGIC);
        let version = b"1.1.0 (Build: 6823)";
        f[VERSION.start..VERSION.start + version.len()].copy_from_slice(version);
        put(&mut f, COUNT, parts.len());
        for (i, (kind, compressed, payload)) in parts.iter().enumerate() {
            let (offset, size) = (f.len(), SUB_LEN + payload.len());
            let e = ENTRIES + i * ENTRY_LEN;
            f[e] = match kind {
                Kind::Boot => 2,
                Kind::Obifs => 3,
                Kind::Rootfs => 4,
            };
            f[e + 1] = *compressed as u8;
            f[e + 2] = (*kind == Kind::Rootfs) as u8;
            put(&mut f, e + 4, offset);
            put(&mut f, e + 0xc, size);
            let mut sub = vec![0; SUB_LEN];
            sub[..4].copy_from_slice(&[0, 0, 1, 0xba]);
            sub[0x30..0x3c].copy_from_slice(&f[e..e + 12]);
            put(&mut sub, SUB_SIZE, size);
            f.extend_from_slice(&sub);
            f.extend_from_slice(payload);
        }
        let len = f.len();
        put(&mut f, FILE_SIZE, len);
        seal(&mut f);
        f
    }

    /// A compressed payload of `data`.
    pub fn zlib(data: &[u8]) -> Vec<u8> {
        let len = (data.len() as u32).to_be_bytes();
        let compressed = miniz_oxide::deflate::compress_to_vec_zlib(data, 6);
        [&len[..], &compressed].concat()
    }

    /// Sets every MD5 of `f` from its bytes: each part's, by the header's
    /// entries, then the header's.
    pub fn seal(f: &mut [u8]) {
        for i in 0..word(f, COUNT) as usize {
            let e = ENTRIES + i * ENTRY_LEN;
            let (offset, size) = (word(f, e + 4) as usize, word(f, e + 0xc) as usize);
            let part = &mut f[offset..offset + size];
            let md5 = Md5::digest(&part[SUB_LEN..]);
            part[SUB_MD5..SUB_MD5 + 16].copy_from_slice(&md5);
            let salted = salted(part, SUB_PART_MD5).finalize();
            part[SUB_PART_MD5..SUB_PART_MD5 + 16].copy_from_slice(&salted);
            f[e + ENTRY_MD5..e + ENTRY_MD5 + 16].copy_from_slice(&md5);
        }
        seal_header(f);
    }

    pub fn seal_header(f: &mut [u8]) {
        let md5 = salted(&f[..HEADER_LEN], HEADER_MD5).finalize();
        f[HEADER_MD5..HEADER_MD5 + 16].copy_from_slice(&md5);
    }

    /// A root file system of `leb_cnt` logical erase blocks, a superblock
    /// and zeros.
    pub fn ubifs(leb_cnt: u32) -> Vec<u8> {
        let mut u = vec![0; (leb_cnt * UBI_LEB) as usize];
        put(&mut u, 0, UBIFS_MAGIC as usize);
        u[20] = UBIFS_SB_NODE;
        put(&mut u, 32, PAGE as usize);
        put(&mut u, 36, UBI_LEB as usize);
        put(&mut u, 40, leb_cnt as usize);
        put(&mut u, 80, UBIFS_FORMAT as usize);
        u
    }

    pub fn obifs() -> Vec<u8> {
        let mut o = SQUASHFS_MAGIC.to_vec();
        o.extend((0..5000u32).map(|i| (i * 7) as u8));
        o
    }

    /// The boot part's image of a stock phone with
    /// [`odp_edge_b_boot::mtd0::sample::preloader`].
    pub fn boot() -> Vec<u8> {
        let mut m = mtd0::sample::stock();
        m.truncate((STOCK_LOADER.offset + STOCK_LOADER.size) as usize);
        m
    }
}

#[cfg(test)]
mod tests {
    use odp_edge_b_boot::layout::STOCK_LOADER;
    use odp_edge_b_boot::mtd0::sample::{preloader, stock_loader};

    use super::sample::*;
    use super::*;

    fn good() -> Vec<u8> {
        file(&boot(), &ubifs(3), &obifs())
    }

    fn read(f: &[u8], chunk: usize, device: Vec<u8>, allow: bool) -> Result<Checked> {
        let mut r = Reader::new(device, "B20", allow);
        for c in f.chunks(chunk) {
            r.feed(c)?;
        }
        r.finish()
    }

    fn entry(f: &[u8], kind: Kind) -> usize {
        (0..3)
            .map(|i| ENTRIES + i * ENTRY_LEN)
            .find(|&e| Kind::from_type(f[e]) == Some(kind))
            .unwrap()
    }

    /// The offset of `kind`'s part.
    fn part(f: &[u8], kind: Kind) -> usize {
        word(f, entry(f, kind) + 4) as usize
    }

    #[test]
    fn a_good_file_passes_in_any_chunks() {
        let f = good();
        assert!(is_stock(&f));
        for chunk in [f.len(), 1, 7, 4093] {
            let c = read(&f, chunk, preloader(), false).unwrap();
            assert_eq!(c.header.version, "1.1.0 (Build: 6823)");
            assert!(c.same_model);
            assert_eq!(c.boot.uboot(), stock_loader());
            assert_eq!(
                c.boot.load(),
                mtd0::Load {
                    size: STOCK_LOADER.size,
                    addr: mtd0::LOAD_ADDR,
                    crc: STOCK_LOADER.crc,
                }
            );
            assert_eq!(
                c.rootfs,
                Ubifs {
                    len: u64::from(3 * UBI_LEB),
                    leb_size: UBI_LEB,
                    leb_cnt: 3,
                }
            );
        }
        let mut r = Reader::new(preloader(), "B20", false);
        r.feed(&f[..HEADER_LEN - 1]).unwrap();
        assert!(r.header().is_none());
        r.feed(&f[HEADER_LEN - 1..HEADER_LEN]).unwrap();
        assert_eq!(r.header().unwrap().file_size as usize, f.len());
        let header = read(&f, f.len(), preloader(), false).unwrap().header;
        let file = File::new(&f, &header);
        for (kind, want) in [
            (Kind::Boot, boot()),
            (Kind::Rootfs, ubifs(3)),
            (Kind::Obifs, obifs()),
        ] {
            let mut payload = file.payload(kind);
            let mut got = vec![0; payload.len()];
            for part in got.chunks_mut(5000) {
                payload.read(part).unwrap();
            }
            assert_eq!(got, want, "{kind:?}");
        }
    }

    #[test]
    fn each_check_refuses_its_damage() {
        let boot_with = |at: usize| {
            let mut b = boot();
            b[at] ^= 1;
            file(&b, &ubifs(3), &obifs())
        };
        let cases: Vec<(Vec<u8>, Option<Kind>, &str)> = vec![
            (
                {
                    let mut f = good();
                    f[0] ^= 1;
                    f
                },
                None,
                "magic",
            ),
            (
                {
                    let mut f = good();
                    f[VERSION.start] ^= 1;
                    f
                },
                None,
                "header md5",
            ),
            (
                {
                    let mut f = good();
                    f[COUNT] = 2;
                    seal_header(&mut f);
                    f
                },
                None,
                "parts",
            ),
            (
                {
                    let mut f = good();
                    let e = entry(&f, Kind::Boot);
                    f[e] = 3;
                    seal_header(&mut f);
                    f
                },
                None,
                "parts",
            ),
            (
                {
                    let mut f = good();
                    let e = entry(&f, Kind::Obifs);
                    f[e + 4..e + 8].copy_from_slice(&0x3ffu32.to_le_bytes());
                    seal_header(&mut f);
                    f
                },
                Some(Kind::Obifs),
                "bounds",
            ),
            (
                {
                    let mut f = good();
                    let e = entry(&f, Kind::Obifs);
                    f[e + 0xc..e + 0x10].copy_from_slice(&0x3fu32.to_le_bytes());
                    seal_header(&mut f);
                    f
                },
                Some(Kind::Obifs),
                "bounds",
            ),
            (
                {
                    let mut f = good();
                    let e = entry(&f, Kind::Rootfs);
                    let at = part(&f, Kind::Obifs) as u32 + 0x40;
                    f[e + 4..e + 8].copy_from_slice(&at.to_le_bytes());
                    seal_header(&mut f);
                    f
                },
                Some(Kind::Rootfs),
                "bounds",
            ),
            (
                {
                    let mut f = good();
                    let e = entry(&f, Kind::Boot);
                    let size = word(&f, e + 0xc);
                    f[e + 0xc..e + 0x10].copy_from_slice(&(size + 1).to_le_bytes());
                    seal_header(&mut f);
                    f
                },
                Some(Kind::Boot),
                "bounds",
            ),
            (
                {
                    let mut f = good();
                    let at = part(&f, Kind::Rootfs) + SUB_SIZE;
                    f[at] ^= 1;
                    seal(&mut f);
                    f
                },
                Some(Kind::Rootfs),
                "size",
            ),
            (
                {
                    let mut f = good();
                    let at = part(&f, Kind::Obifs) + SUB_LEN + 100;
                    f[at] ^= 1;
                    f
                },
                Some(Kind::Obifs),
                "payload md5",
            ),
            (
                {
                    let mut f = good();
                    let e = entry(&f, Kind::Obifs);
                    f[e + ENTRY_MD5] ^= 1;
                    seal_header(&mut f);
                    f
                },
                Some(Kind::Obifs),
                "payload md5",
            ),
            (
                {
                    let mut f = good();
                    let at = part(&f, Kind::Boot) + 0x30;
                    f[at] ^= 1;
                    f
                },
                Some(Kind::Boot),
                "part md5",
            ),
            (
                {
                    let mut f = good();
                    let at = part(&f, Kind::Boot) - 1;
                    f[at] ^= 1;
                    seal(&mut f);
                    f
                },
                Some(Kind::Rootfs),
                "zlib",
            ),
            // A broken stream is reported once the part's MD5s pass.
            (
                {
                    let mut f = good();
                    let at = part(&f, Kind::Boot) - 1;
                    f[at] ^= 1;
                    f
                },
                Some(Kind::Rootfs),
                "payload md5",
            ),
            (
                {
                    let mut f = good();
                    let at = part(&f, Kind::Rootfs) + SUB_LEN + 3;
                    f[at] ^= 1;
                    seal(&mut f);
                    f
                },
                Some(Kind::Rootfs),
                "length",
            ),
            (boot_with(0x30), Some(Kind::Boot), "boot header"),
            (
                boot_with(STOCK_LOADER.offset as usize + 100),
                Some(Kind::Boot),
                "boot loader",
            ),
            (
                {
                    let mut u = ubifs(3);
                    u[80] = 5;
                    file(&boot(), &u, &obifs())
                },
                Some(Kind::Rootfs),
                "ubifs",
            ),
            (
                {
                    let mut o = obifs();
                    o[3] = b't';
                    file(&boot(), &ubifs(3), &o)
                },
                Some(Kind::Obifs),
                "squashfs",
            ),
        ];
        for (f, kind, check) in cases {
            let want = match kind {
                Some(kind) => part_refused(kind, check),
                None => refused(check),
            }
            .to_string();
            for chunk in [f.len(), 1, 4093] {
                let e = read(&f, chunk, preloader(), false).unwrap_err();
                assert!(matches!(e, Error::Image(_)), "{e}");
                assert_eq!(e.to_string(), want, "in chunks of {chunk}");
            }
        }
    }

    #[test]
    fn another_preloader_refuses_unless_allowed() {
        let f = good();
        let mut other = preloader();
        other[9] ^= 1;
        let e = read(&f, f.len(), other.clone(), false).unwrap_err();
        assert!(matches!(e, Error::WrongModel { .. }), "{e}");
        assert!(!read(&f, f.len(), other, true).unwrap().same_model);
    }

    #[test]
    fn a_boot_part_longer_than_mtd0_refuses_at_its_length() {
        let with_boot = |len: usize, compressed: bool| {
            let mut b = boot();
            b.resize(len, 0xff);
            let payload = match compressed {
                true => zlib(&b),
                false => b,
            };
            build(&[
                (Kind::Obifs, false, obifs()),
                (Kind::Rootfs, true, zlib(&ubifs(3))),
                (Kind::Boot, compressed, payload),
            ])
        };
        let mtd0 = LOADER.size as usize;
        for compressed in [true, false] {
            let f = with_boot(mtd0, compressed);
            read(&f, f.len(), preloader(), false).unwrap();
            let f = with_boot(mtd0 + 1, compressed);
            let claim = part(&f, Kind::Boot) + SUB_LEN + if compressed { 4 } else { 0 };
            let e = Reader::new(preloader(), "B20", false)
                .feed(&f[..claim])
                .unwrap_err();
            assert_eq!(
                e.to_string(),
                part_refused(Kind::Boot, "length").to_string(),
                "compressed: {compressed}"
            );
        }
    }

    #[test]
    fn a_short_or_long_stream_refuses() {
        let f = good();
        let e = read(&f[..f.len() - 1], f.len(), preloader(), false).unwrap_err();
        assert!(matches!(e, Error::Image(_)), "{e}");
        let mut long = f.clone();
        long.push(0);
        for chunk in [long.len(), 1] {
            let e = read(&long, chunk, preloader(), false).unwrap_err();
            assert!(e.to_string().contains("runs past"), "{e}");
        }
    }
}
