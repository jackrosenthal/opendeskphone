//! Stock's `/ffs0`: the UBIFS volume `UserFiles` of the UBI device in stock's
//! `ubi-nand`.  The application is the `Application` element's xz-compressed
//! tar file in `.phone.d`, the element's first bytes in `phone.app`, and
//! `phone.id2` and `phone.id3`, which tell stock that the application is in
//! place.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::mem;
use core::ops::Range;

use crc::{CRC_32_ISO_HDLC, Crc};
use lzma_rust2::{Action, Status, XzStream};
use odp_boot_recovery::Error;
use odp_boot_slots::nand::Nand;
use odp_boot_ubi::{self as ubi, Kind as VolumeKind, LAYOUT_VOLUME, LEB, NewVolume, PEB};
use odp_vvx_boot::layout::{BLOCK, NAND_128M};
use odp_vvx_boot::stock::Element;

use crate::restore::ffs0_blocks;
use crate::{Phone, Plan};
use odp_boot_ubifs::{self as ubifs, Entry, Files, Kind};

const VOLUME: &str = "UserFiles";
const DIR: &str = ".phone.d";
/// `phone.app`'s bytes of the element.
const HEAD: usize = 0x920;
/// `phone.id2`'s bytes of the file.
const ID2_LEN: usize = 0x200;
/// UBI's blocks besides the volume: the volume table, and a block each for
/// moves and for wear leveling.
const UBI_BLOCKS: u32 = 4;
const RECORD: usize = 512;
const PART: &str = "Application";
/// Stock's files need 8 MiB.
const XZ_MEMORY_KIB: u32 = 12 << 10;

/// zlib's `crc32(0xffffffff, ...)`.
const ID2_CRC: Crc<u32> = Crc::<u32>::new(&crc::Algorithm {
    init: 0,
    ..CRC_32_ISO_HDLC
});

/// The value of `phone.id2` for `file`.
pub fn id2(file: &[u8]) -> u32 {
    match ID2_CRC.checksum(&file[..file.len().min(ID2_LEN)]) {
        0xffff_ffff => 0,
        c => c,
    }
}

/// Unpacks the application of `file`, which [`crate::plan`] checked, and
/// checks that the files fit in `/ffs0`.  `tick` runs often.
pub fn check<N: Nand>(
    nand: &mut N,
    phone: &Phone,
    file: &[u8],
    plan: &Plan,
    tick: &mut dyn FnMut(),
) -> Result<(), Error> {
    let good = ffs0_blocks(nand, phone).map_err(|_| Error::FlashTimeout)?;
    let mut image = Image::new(file, plan.application.clone(), phone, good)?;
    let mut leb = alloc::vec![0; LEB];
    while image.files.next(&mut leb).map_err(error)?.is_some() {
        tick();
    }
    Ok(())
}

fn error(e: ubifs::Error<Error>) -> Error {
    match e {
        ubifs::Error::Files(e) => e,
        ubifs::Error::Full => Error::Other("Application too large".into()),
        ubifs::Error::Path(path) => Error::Invalid(path),
    }
}

/// Stock's `ubi-nand` with `/ffs0`.
pub(crate) struct Image<'a> {
    files: ubifs::Image<Application<'a>>,
    table: Vec<u8>,
    tables: u32,
    sequence: u64,
    /// For the progress.
    blocks: u32,
}

impl<'a> Image<'a> {
    /// `application` is the element's range in `file`, if the file has one.
    /// `good` is the number of good blocks in `ubi-nand`.
    pub fn new(
        file: &'a [u8],
        application: Option<Range<usize>>,
        phone: &Phone,
        good: u32,
    ) -> Result<Image<'a>, Error> {
        let blocks = phone.stock.ubi().size / BLOCK;
        let usable = good.min(blocks - phone.flash.ubi_reserve());
        let lebs = usable.saturating_sub(UBI_BLOCKS);
        let table = ubi::table(&[NewVolume {
            name: VOLUME.as_bytes(),
            blocks: lebs,
            kind: VolumeKind::Dynamic,
        }]);
        let element = application.map(|range| &file[range]);
        // The files of stock's VVX 201 fit in the small flash with a
        // compression only, and every stock kernel has LZO.
        let is_lzo = phone.flash.blocks == NAND_128M.blocks;
        let packed = element.map_or(0, <[u8]>::len) as u32 / LEB as u32;
        Ok(Image {
            files: ubifs::Image::new(Application::new(file, element), lebs, is_lzo)
                .map_err(error)?,
            table,
            tables: 0,
            sequence: 0,
            // As stock's applications unpack.
            blocks: (packed * if is_lzo { 2 } else { 4 }).max(1),
        })
    }
}

impl ubi::Image for Image<'_> {
    type Error = Error;

    fn blocks(&self) -> u32 {
        self.blocks
    }

    fn next(&mut self, block: &mut [u8]) -> Result<bool, Error> {
        let (head, data) = block.split_at_mut(PEB - LEB);
        head.fill(0xff);
        if self.tables < 2 {
            data.fill(0xff);
            data[..self.table.len()].copy_from_slice(&self.table);
            ubi::headers(head, LAYOUT_VOLUME, self.tables, self.tables.into(), 0);
            self.tables += 1;
            return Ok(true);
        }
        let Some(leb) = self.files.next(data).map_err(error)? else {
            return Ok(false);
        };
        self.sequence += 1;
        ubi::headers(head, 0, leb, self.sequence + 1, 0);
        Ok(true)
    }
}

/// The files of `/ffs0`.
struct Application<'a> {
    tar: Option<Tar<'a>>,
    /// The files after the tar file's, the next one last.
    rest: Vec<(&'static str, Vec<u8>)>,
    /// What is left of the file that is read, unless the tar file has it.
    data: Vec<u8>,
    at: usize,
}

impl<'a> Application<'a> {
    fn new(file: &'a [u8], element: Option<&'a [u8]>) -> Application<'a> {
        let mut rest = Vec::new();
        let mut tar = None;
        if let Some(element) = element {
            let payload = Element::parse(element).ok().and_then(|e| e.payload());
            tar = Some(Tar::new(payload.unwrap_or_default()));
            rest = alloc::vec![
                ("phone.id3", u32::MAX.to_le_bytes().to_vec()),
                ("phone.id2", id2(file).to_le_bytes().to_vec()),
                ("phone.app", element[..element.len().min(HEAD)].to_vec()),
            ];
        }
        Application {
            tar,
            rest,
            data: Vec::new(),
            at: 0,
        }
    }
}

impl Files for Application<'_> {
    type Error = Error;

    fn next(&mut self) -> Result<Option<Entry>, Error> {
        if let Some(tar) = &mut self.tar {
            if let Some(mut entry) = tar.next()? {
                entry.path = match entry.path.as_str() {
                    "" => DIR.into(),
                    path => format!("{DIR}/{path}"),
                };
                return Ok(Some(entry));
            }
            self.tar = None;
        }
        let Some((path, data)) = self.rest.pop() else {
            return Ok(None);
        };
        let size = data.len() as u32;
        (self.data, self.at) = (data, 0);
        Ok(Some(Entry {
            path: path.into(),
            kind: Kind::File(size),
            mode: 0o644,
            mtime: 0,
        }))
    }

    fn read(&mut self, buf: &mut [u8]) -> Result<(), Error> {
        if let Some(tar) = &mut self.tar {
            return tar.read(buf);
        }
        buf.copy_from_slice(&self.data[self.at..][..buf.len()]);
        self.at += buf.len();
        Ok(())
    }
}

/// Reads an xz-compressed tar file as GNU tar writes one.
struct Tar<'a> {
    packed: &'a [u8],
    xz: XzStream,
    /// The bytes up to the next header.
    left: u64,
}

impl<'a> Tar<'a> {
    fn new(packed: &'a [u8]) -> Tar<'a> {
        Tar {
            packed,
            xz: XzStream::new_mem_limit(true, XZ_MEMORY_KIB),
            left: 0,
        }
    }

    /// Returns the bytes unpacked, fewer than `buf` takes at the end only.
    fn unpack(&mut self, buf: &mut [u8]) -> Result<usize, Error> {
        let damaged = || Error::Checksum(PART.into());
        let mut done = 0;
        while done < buf.len() {
            let result = self
                .xz
                .process(self.packed, &mut buf[done..], Action::Finish)
                .map_err(|_| damaged())?;
            self.packed = &self.packed[result.bytes_consumed..];
            done += result.bytes_produced;
            if result.status == Status::StreamEnd {
                break;
            }
            if result.bytes_consumed == 0 && result.bytes_produced == 0 {
                return Err(damaged());
            }
        }
        Ok(done)
    }

    fn fill(&mut self, buf: &mut [u8]) -> Result<(), Error> {
        match self.unpack(buf)? == buf.len() {
            true => Ok(()),
            false => Err(bad()),
        }
    }

    fn read(&mut self, buf: &mut [u8]) -> Result<(), Error> {
        self.fill(buf)?;
        self.left -= buf.len() as u64;
        Ok(())
    }

    fn next(&mut self) -> Result<Option<Entry>, Error> {
        let mut long: [Option<String>; 2] = [None, None];
        loop {
            let mut record = [0; RECORD];
            while self.left > 0 {
                let len = self.left.min(RECORD as u64);
                self.read(&mut record[..len as usize])?;
            }
            self.fill(&mut record)?;
            if record.iter().all(|&b| b == 0) {
                // The rest, for the checksum.
                while self.unpack(&mut record)? > 0 {}
                return Ok(None);
            }
            let sum: u32 = (0..RECORD)
                .map(|i| match i {
                    148..156 => 32,
                    _ => u32::from(record[i]),
                })
                .sum();
            let size = octal(&record[124..136])?;
            if octal(&record[148..156])? != sum.into() {
                return Err(bad());
            }
            self.left = size.next_multiple_of(RECORD as u64);
            let kind = record[156];
            if let b'L' | b'K' = kind {
                let mut text = alloc::vec![0; size.min(4096) as usize];
                self.read(&mut text)?;
                long[usize::from(kind == b'K')] = Some(string(&text)?);
                continue;
            }
            let [name, target] = &mut long;
            let field = |long: &mut Option<String>, at: Range<usize>| match mem::take(long) {
                Some(text) => Ok(text),
                None => string(&record[at]),
            };
            let name = field(name, 0..100)?;
            let target = field(target, 157..257)?;
            let kind = match kind {
                b'0' | 0 => Kind::File(size.try_into().map_err(|_| bad())?),
                b'2' => Kind::Link(target),
                b'5' => Kind::Dir,
                _ => return Err(bad()),
            };
            let path = name.trim_start_matches("./").trim_end_matches('/');
            let path = if path == "." { "" } else { path };
            if path.split('/').any(|part| part == "..") || path.starts_with('/') {
                return Err(bad());
            }
            return Ok(Some(Entry {
                path: path.into(),
                kind,
                mode: octal(&record[100..108])? as u16 & 0o7777,
                mtime: octal(&record[136..148])? as u32,
            }));
        }
    }
}

fn bad() -> Error {
    Error::Invalid(PART.into())
}

fn octal(field: &[u8]) -> Result<u64, Error> {
    let text = string(field)?;
    u64::from_str_radix(text.trim(), 8).map_err(|_| bad())
}

/// The text up to the first zero byte.
fn string(field: &[u8]) -> Result<String, Error> {
    let text = field.split(|&b| b == 0).next().unwrap_or_default();
    core::str::from_utf8(text)
        .map(Into::into)
        .map_err(|_| bad())
}
