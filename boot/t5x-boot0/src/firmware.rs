//! The `.rom` file that the recovery installs, Open Desk Phone's or stock's,
//! in RAM, and the UBI image that the file makes in a bank.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::ToString;
use alloc::vec;
use alloc::vec::Vec;

use odp_boot_recovery::Error;
use odp_boot_ubi::{
    Image, Kind, LAYOUT_VOLUME, LEB, NewVolume, PAGE, PEB, be32, headers, lists, table,
};
use odp_boot0::uimage::HEADER_LEN;
use odp_t5x_boot::rootfs::{self, File};
use odp_t5x_boot::uimage::{self, Unfit};
use odp_t5x_boot::{BOARDS, ROM_DEVICE};
use opendeskphone_yealink_image::ubifs::{Decoder, MAGIC_NODES, MAGIC_SUPERBLOCK};
use opendeskphone_yealink_image::{BlockCipher, Error as RomError, Header, Part, lzma, open};

use crate::bank::KERNEL;
use crate::model::{Family, Version};
use crate::ubifs::has_entry;

const DATA: usize = PEB - LEB;

const ROOTFS: &[u8] = b"rootfs";
const ODP: &[u8] = b"odp";
/// The blocks that UBI keeps: the two copies of the volume table, and one
/// each for wear leveling and for atomic changes.
const UBI_BLOCKS: u32 = 4;
/// UBI keeps up to this many blocks of a bank for blocks that go bad.
const SPARE_BLOCKS: u32 = 40;
/// The copies of the volume table.
const TABLES: u32 = 2;
/// Stock's superblock is in the first blocks of the image.
const STOCK_HEAD: usize = 8;
/// More than stock's LZMA needs, and less than the heap has.
const LZMA_LIMIT_KB: u32 = 1536;

const ZIMAGE_MAGIC: [u8; 4] = 0x016f_2818u32.to_le_bytes();
const ZIMAGE_MAGIC_AT: usize = 0x24;

fn rom_error(error: RomError) -> Error {
    match error {
        RomError::Eof { .. } => Error::Truncated,
        RomError::HeaderCrc { .. } => Error::Checksum("header".into()),
        RomError::DataChecksum { name, .. } => Error::Checksum(name.to_string()),
        RomError::Lzma(_) | RomError::Ubifs { .. } => Error::Invalid("rfs".into()),
        _ => Error::Format,
    }
}

pub enum Firmware<'a> {
    OpenDeskPhone(OpenDeskPhone<'a>),
    Stock(Stock<'a>),
}

pub struct OpenDeskPhone<'a> {
    head: [u8; HEADER_LEN],
    /// The entry stub, the zImage, and the device tree.
    kernel: [&'a [u8]; 3],
    manifest: &'a [u8],
    root: &'a [u8],
}

pub struct Stock<'a> {
    data: &'a [u8],
    is_compressed: bool,
    /// The files' nodes are ciphered, which U-Boot 2.6.0.9 cannot read.
    is_ciphered: bool,
    blocks: u32,
}

/// Checks the start of a file, and returns the file's length without a
/// signature at the end.
pub fn check_start(start: &[u8], version: Version) -> Result<usize, Error> {
    let header = Header::parse(start, 0).map_err(rom_error)?;
    let model = version.model();
    if model.family == Family::Unknown {
        return Err(Error::UnknownModel(version.to_string()));
    }
    if !is_odp(&header) && !header.is_for(model.id) {
        return Err(Error::Model {
            expected: model.name.into(),
            got: header.device.to_string(),
        });
    }
    Ok(opendeskphone_yealink_image::HEADER_LEN.saturating_add(header.length as usize))
}

fn is_odp(header: &Header) -> bool {
    header.device.is(ROM_DEVICE)
}

impl<'a> Firmware<'a> {
    /// Checks the whole file, which changes to its plain form, and that
    /// nothing is missing.  Calls `tick` often.
    pub fn check(
        file: &'a mut [u8],
        version: Version,
        tick: &mut dyn FnMut(),
    ) -> Result<Firmware<'a>, Error> {
        check_start(file, version)?;
        let model = version.model().name;
        let (header, parts) = open(file, tick).map_err(rom_error)?;
        match is_odp(&header) {
            true => OpenDeskPhone::new(&header, parts, model).map(Firmware::OpenDeskPhone),
            false => Stock::new(parts, tick).map(Firmware::Stock),
        }
    }

    /// The blocks that a bank needs at least.
    pub fn blocks_needed(&self) -> u32 {
        match self {
            Firmware::OpenDeskPhone(f) => UBI_BLOCKS + rootfs::LEBS + f.root_blocks(),
            Firmware::Stock(f) => f.blocks,
        }
    }

    /// The UBI image for a bank of `good` blocks, each erase counter 0.
    pub fn image(&self, good: u32) -> Result<Box<dyn Image<Error = Error> + '_>, Error> {
        Ok(match self {
            Firmware::OpenDeskPhone(f) => Box::new(f.image(good)?),
            Firmware::Stock(f) => Box::new(f.image()?),
        })
    }
}

impl<'a> OpenDeskPhone<'a> {
    fn new(header: &Header, parts: Vec<Part<'a>>, model: &str) -> Result<Self, Error> {
        let board = BOARDS.iter().find(|b| b.model == model);
        let board = board.ok_or_else(|| Error::Missing(model.into()))?;
        let (mut stub, mut kernel, mut tree) = (None, None, None);
        let (mut manifest, mut root) = (None, None);
        for part in parts {
            let name = part.header.name;
            let name = name.as_bytes();
            let place = match name {
                b"stub" => &mut stub,
                b"kernel" => &mut kernel,
                b"manifest" => &mut manifest,
                b"rootfs" => &mut root,
                _ if name.strip_prefix(b"dtb-") == Some(board.dtb.as_bytes()) => &mut tree,
                _ => continue,
            };
            if part.header.cipher == BlockCipher::None && !part.data.is_empty() {
                *place = Some(&*part.data);
            }
        }
        // A file has a device tree for each of its models.
        let kernel = [
            stub.ok_or_else(|| missing("stub"))?,
            kernel.ok_or_else(|| missing("kernel"))?,
            tree.ok_or_else(|| Error::Missing(format!("dtb-{}", board.dtb)))?,
        ];
        if kernel[1].get(ZIMAGE_MAGIC_AT..ZIMAGE_MAGIC_AT + 4) != Some(&ZIMAGE_MAGIC) {
            return Err(Error::Invalid("kernel".into()));
        }
        // The fourth number is for stock.
        let version = header.version;
        let version = core::str::from_utf8(version.as_bytes()).unwrap_or_default();
        let version = version.strip_suffix(".0").unwrap_or(version);
        let head = uimage::header(kernel, version).map_err(|e| match e {
            Unfit::Unaligned => Error::Invalid("kernel".into()),
            Unfit::TooLarge(got) => Error::TooLarge {
                limit: uimage::MAX_LEN - HEADER_LEN,
                got,
            },
        })?;
        let firmware = OpenDeskPhone {
            head: head.to_bytes(),
            kernel,
            manifest: manifest.ok_or_else(|| missing("manifest"))?,
            root: root.ok_or_else(|| missing("rootfs"))?,
        };
        firmware.with_files(|files| rootfs::Volume::new(files).map(|_| ()))?;
        Ok(firmware)
    }

    fn with_files<T>(&self, f: impl FnOnce(&[File<'_>]) -> Option<T>) -> Result<T, Error> {
        let [stub, kernel, tree] = self.kernel;
        let files = [
            File {
                name: "uImage",
                parts: &[&self.head, stub, kernel, tree],
            },
            File {
                name: "manifest.binpb",
                parts: &[self.manifest],
            },
        ];
        f(&files).ok_or_else(|| Error::TooLarge {
            limit: rootfs::KERNEL_MAX as usize,
            got: self.kernel.iter().map(|p| p.len()).sum(),
        })
    }

    fn root_blocks(&self) -> u32 {
        self.root.len().div_ceil(LEB) as u32
    }

    fn image(&self, good: u32) -> Result<OdpImage<'_>, Error> {
        let free = good.saturating_sub(UBI_BLOCKS + rootfs::LEBS);
        let spare = free.saturating_sub(self.root_blocks()).min(SPARE_BLOCKS);
        let volumes = [rootfs::LEBS, free - spare];
        let boot = self.with_files(|files| {
            rootfs::Volume::new(files).map(|v| (0..v.len()).filter(|&i| v.is_used(i)).collect())
        })?;
        Ok(OdpImage {
            firmware: self,
            volumes,
            boot,
            next: 0,
        })
    }
}

fn missing(part: &str) -> Error {
    Error::Missing(part.into())
}

/// First the volume `odp`, then `rootfs`, and then the volume table.
struct OdpImage<'a> {
    firmware: &'a OpenDeskPhone<'a>,
    /// The blocks of the volumes.
    volumes: [u32; 2],
    /// The blocks of `rootfs` that are not empty.
    boot: Vec<u32>,
    next: u32,
}

impl Image for OdpImage<'_> {
    type Error = Error;

    fn blocks(&self) -> u32 {
        self.firmware.root_blocks() + self.boot.len() as u32 + 2
    }

    fn next(&mut self, block: &mut [u8]) -> Result<bool, Error> {
        if self.next == self.blocks() {
            return Ok(false);
        }
        let roots = self.firmware.root_blocks();
        let boots = self.boot.len() as u32;
        let i = self.next;
        block.fill(0xff);
        let (head, data) = block.split_at_mut(DATA);
        let (volume, leb) = match i {
            _ if i < roots => {
                let root = self.firmware.root.chunks(LEB).nth(i as usize);
                let root = root.unwrap_or_default();
                data[..root.len()].copy_from_slice(root);
                (1, i)
            }
            _ if i < roots + boots => {
                let leb = self.boot[(i - roots) as usize];
                let content = self
                    .firmware
                    .with_files(|files| rootfs::Volume::new(files).map(|v| v.block(leb)))?;
                data[..content.len()].copy_from_slice(&content);
                (0, leb)
            }
            _ => {
                let volume = |name, blocks| NewVolume {
                    name,
                    blocks,
                    kind: Kind::Dynamic,
                };
                let [boot, root] = self.volumes;
                let table = table(&[volume(ROOTFS, boot), volume(ODP, root)]);
                data[..table.len()].copy_from_slice(&table);
                (LAYOUT_VOLUME, i - roots - boots)
            }
        };
        headers(head, volume, leb, i.into(), 0);
        self.next += 1;
        Ok(true)
    }
}

impl<'a> Stock<'a> {
    fn new(parts: Vec<Part<'a>>, tick: &mut dyn FnMut()) -> Result<Self, Error> {
        let rfs = |parts: Vec<Part<'a>>| parts.into_iter().find(|p| p.header.name.is("rfs"));
        let is_app = |p: &Part<'_>| p.header.name.is("app");
        let part = match parts.iter().position(is_app) {
            // Newer files have a file in the file.
            Some(i) => {
                let app = parts.into_iter().nth(i).ok_or_else(|| missing("app"))?;
                let (_, parts) = open(app.data, tick).map_err(rom_error)?;
                rfs(parts)
            }
            None => rfs(parts),
        };
        let part = part.ok_or_else(|| missing("rfs"))?;
        let mut stock = Stock {
            is_compressed: match part.header.cipher {
                BlockCipher::Lzma => true,
                BlockCipher::None => false,
                _ => return Err(Error::Invalid("rfs".into())),
            },
            data: &*part.data,
            is_ciphered: false,
            blocks: 0,
        };
        stock.is_ciphered = match stock.magic()? {
            Some(MAGIC_SUPERBLOCK) => false,
            Some(MAGIC_NODES) => true,
            _ => return Err(Error::Invalid("rfs".into())),
        };
        let mut image = stock.image()?;
        let mut block = vec![0; PEB];
        let (mut tables, mut has_volume, mut has_kernel) = (0, false, false);
        while image.next(&mut block)? {
            tick();
            if !block.starts_with(b"UBI#") {
                return Err(Error::Invalid("rfs".into()));
            }
            let (head, data) = block.split_at(DATA);
            if head[PAGE..].starts_with(b"UBI!") && be32(head, PAGE + 8) == LAYOUT_VOLUME {
                tables += 1;
                has_volume |= lists(data, ROOTFS);
            } else {
                has_kernel |= has_entry(data, KERNEL);
            }
        }
        if !has_volume || tables > TABLES {
            return Err(Error::Invalid("rfs".into()));
        }
        if !has_kernel {
            return Err(missing("uImage"));
        }
        let blocks = image.done;
        stock.blocks = blocks;
        Ok(stock)
    }

    /// The first bytes of the file system.
    fn magic(&self) -> Result<Option<[u8; 4]>, Error> {
        let mut head = vec![0; STOCK_HEAD * PEB];
        let len = self.stream()?.read(&mut head)?;
        let first = head[..len].as_chunks::<PEB>().0.iter().find(|block| {
            let id = &block[PAGE..];
            id.starts_with(b"UBI!") && be32(id, 8) != LAYOUT_VOLUME && be32(id, 12) == 0
        });
        Ok(first.and_then(|block| block[DATA..].first_chunk().copied()))
    }

    fn stream(&self) -> Result<Stream<'a>, Error> {
        Ok(match self.is_compressed {
            true => Stream::Compressed(Box::new(
                lzma::Reader::new(self.data, LZMA_LIMIT_KB).map_err(rom_error)?,
            )),
            false => Stream::Plain(self.data),
        })
    }

    fn image(&self) -> Result<StockImage<'a>, Error> {
        Ok(StockImage {
            stream: self.stream()?,
            decoder: self.is_ciphered.then(Decoder::new),
            blocks: self.blocks,
            done: 0,
        })
    }
}

enum Stream<'a> {
    Compressed(Box<lzma::Reader<'a>>),
    Plain(&'a [u8]),
}

impl Stream<'_> {
    fn read(&mut self, out: &mut [u8]) -> Result<usize, Error> {
        match self {
            Stream::Compressed(reader) => reader.read(out).map_err(rom_error),
            Stream::Plain(data) => {
                let (now, rest) = data.split_at(out.len().min(data.len()));
                out[..now.len()].copy_from_slice(now);
                *data = rest;
                Ok(now.len())
            }
        }
    }
}

struct StockImage<'a> {
    stream: Stream<'a>,
    decoder: Option<Decoder>,
    blocks: u32,
    done: u32,
}

impl Image for StockImage<'_> {
    type Error = Error;

    fn blocks(&self) -> u32 {
        self.blocks
    }

    fn next(&mut self, block: &mut [u8]) -> Result<bool, Error> {
        // Newer images end with a signature in a part of a block, which is no
        // part of the UBI device.
        if self.stream.read(block)? < PEB {
            return Ok(false);
        }
        if let Some(decoder) = &mut self.decoder {
            decoder.leb(&mut block[DATA..]).map_err(rom_error)?;
        }
        self.done += 1;
        Ok(true)
    }
}
