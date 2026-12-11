//! Grandstream's stock firmware in `<stem>fw.bin`, which odp-smol
//! installs to go back to stock (see the crate documentation).

use alloc::vec::Vec;

use crate::gs::{self, BundleReader, ImageHeader};
use crate::uimage;

/// A stock partition, and the bundle entry that fills it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Partition {
    /// What the entry's name contains, as the stock installer matches it.
    pub name: &'static str,
    pub id: u16,
    pub offset: u32,
    pub size: u32,
}

/// The stock partitions in flash order; stock's NVRAM lies between boot
/// and core.
pub const PARTITIONS: [Partition; 5] = [
    part("boot", gs::ID_BOOT, 0x00_0000, 0x01_0000),
    part("core", gs::ID_CORE, 0x02_0000, 0x0A_0000),
    part("base", gs::ID_BASE, 0x0C_0000, 0x18_0000),
    part("prog", gs::ID_PROG, 0x24_0000, 0x18_0000),
    part("extra", gs::ID_EXTRA, 0x3C_0000, 0x04_0000),
];
pub const BOOT: usize = 0;
pub const CORE: usize = 1;
pub const BASE: usize = 2;
pub const PROG: usize = 3;
pub const EXTRA: usize = 4;

/// Where stage 1 hands over to U-Boot, a uImage, in the boot sector.
const UBOOT_AT: usize = 0x2800;
const SQUASHFS: &[u8; 4] = b"hsqs";

const fn part(name: &'static str, id: u16, offset: u32, size: u32) -> Partition {
    Partition {
        name,
        id,
        offset,
        size,
    }
}

/// Whether a bundle whose table `reader` has read is stock firmware: only
/// stock fills the `boot` entry.
pub fn is_stock(reader: &BundleReader) -> bool {
    reader.has_file(PARTITIONS[BOOT].name)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// A second entry for the partition.
    Duplicate(&'static str),
    Missing(&'static str),
    /// The entry's ID or size is not the partition's.
    Header(&'static str),
    /// The entries are for the model with this key, not the board's.
    Model(u16),
    /// The body is not what stock boots from the partition.
    Content(&'static str),
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Error::Duplicate(p) => write!(f, "two {p} entries"),
            Error::Missing(p) => write!(f, "the {p} entry is missing"),
            Error::Header(p) => write!(f, "the {p} entry is not for the {p} partition"),
            Error::Model(key) => match crate::Model::from_key(*key) {
                Some(m) => write!(f, "the file is for the {}", m.name),
                None => write!(f, "the file is for model key {key:#06x}"),
            },
            Error::Content(p) => write!(f, "the {p} entry does not hold a bootable {p} image"),
        }
    }
}

/// An entry's header and the used part of its body.
pub struct Image {
    pub header: ImageHeader,
    pub body: Vec<u8>,
}

/// Collects a stock bundle's entries as [`BundleReader`] yields them.
pub struct Collector {
    /// The board's model key.
    key: u16,
    images: [Option<Image>; 5],
    /// The partition of the entry being read; `None` for an entry stock
    /// ignores.
    current: Option<usize>,
}

impl Collector {
    /// For a board whose model key is `key`.
    pub fn new(key: u16) -> Self {
        Collector {
            key,
            images: Default::default(),
            current: None,
        }
    }

    /// Starts an entry.
    pub fn file(&mut self, name: &str, header: ImageHeader) -> Result<(), Error> {
        self.current = PARTITIONS.iter().position(|p| name.contains(p.name));
        let Some(i) = self.current else {
            return Ok(());
        };
        let p = &PARTITIONS[i];
        if self.images[i].is_some() {
            return Err(Error::Duplicate(p.name));
        }
        if header.id != p.id
            || header.size != p.size
            || header.size_used > p.size - gs::HEADER_LEN as u32
        {
            return Err(Error::Header(p.name));
        }
        if header.model_key != self.key {
            return Err(Error::Model(header.model_key));
        }
        self.images[i] = Some(Image {
            header,
            body: Vec::with_capacity(header.size_used as usize),
        });
        Ok(())
    }

    /// Takes the next bytes of the entry's body.
    pub fn push(&mut self, bytes: &[u8]) {
        if let Some(image) = self.current.and_then(|i| self.images[i].as_mut()) {
            image.body.extend_from_slice(bytes);
        }
    }

    /// Checks that every partition has an entry that stock boots, once the
    /// reader has checked the whole bundle.
    pub fn finish(self) -> Result<Stock, Error> {
        let mut images = Vec::with_capacity(PARTITIONS.len());
        for (i, (image, p)) in self.images.into_iter().zip(&PARTITIONS).enumerate() {
            let image = image.ok_or(Error::Missing(p.name))?;
            let body = &image.body[..];
            let bootable = match i {
                // Stage 1, then U-Boot, filling the sector up to the trailer.
                BOOT => {
                    body.len() == (p.size as usize - gs::HEADER_LEN)
                        && uimage::parse(&body[UBOOT_AT..]).is_ok()
                }
                CORE => uimage::parse(body).is_ok(),
                _ => body.starts_with(SQUASHFS),
            };
            if !bootable {
                return Err(Error::Content(p.name));
            }
            images.push(image);
        }
        Ok(Stock { images })
    }
}

/// A checked stock bundle: an image for each of [`PARTITIONS`].
pub struct Stock {
    images: Vec<Image>,
}

impl Stock {
    /// The image of `PARTITIONS[i]`.
    pub fn image(&self, i: usize) -> &Image {
        &self.images[i]
    }

    /// The release, as Grandstream numbers it: the `prog` entry's version.
    pub fn version(&self) -> StockVersion {
        StockVersion(self.images[PROG].header.version)
    }
}

/// Displays a stock version as Grandstream does, e.g., `1.0.16.2`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StockVersion(pub u32);

impl core::fmt::Display for StockVersion {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let [a, b, c, d] = self.0.to_be_bytes();
        write!(f, "{a}.{b}.{c}.{d}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::{self, update_file};
    use crate::gs::Part;
    use crate::{MODELS, Model};
    use alloc::string::ToString;
    use alloc::vec;
    use std::string::String;

    /// An entry's ID, partition size, and body.
    type Entry = (u16, u32, Vec<u8>);
    type Edit = fn(&mut Entry);

    const HT502: &Model = &MODELS[0];

    /// A stock-shaped bundle for `model`, with `edit` applied to the entry
    /// of `PARTITIONS[i]` before the entry is packed.
    fn bundle(model: &Model, i: usize, edit: Edit) -> Vec<u8> {
        let mut boot = vec![0xA5; 0x1_0000 - gs::HEADER_LEN];
        let uboot = uimage::wrap_lzma(&[0x11; 5000], 0x8010_0000, 0x8010_0000, "u-boot", 1);
        boot[UBOOT_AT..UBOOT_AT + uboot.len()].copy_from_slice(&uboot);
        let kernel = uimage::wrap_lzma(&[0x22; 9000], 0x8000_2000, 0x8000_2000, "kernel", 1);
        let fs = |seed: u8| [&SQUASHFS[..], &[seed; 700]].concat();
        let bodies = [boot, kernel, fs(1), fs(2), fs(3)];
        let files: Vec<(String, Vec<u8>)> = PARTITIONS
            .iter()
            .zip(bodies)
            .enumerate()
            .map(|(j, (p, body))| {
                let mut e = (p.id, p.size, body);
                if j == i {
                    edit(&mut e);
                }
                let version = 0x0100_1000 | j as u32;
                (
                    std::format!("{}{}a.bin", model.stem, p.name),
                    update_file(model.key, e.0, e.1, &e.2, version, 0),
                )
            })
            .collect();
        let table: Vec<_> = files
            .iter()
            .enumerate()
            .map(|(j, (n, d))| (j, n.as_str(), d.as_slice()))
            .collect();
        gs::pack_bundle(&table).unwrap()
    }

    fn intact(model: &Model) -> Vec<u8> {
        bundle(model, 0, |_| {})
    }

    /// Reads a bundle as the installer of a board with `key` does.
    fn read(b: &[u8], key: u16) -> Result<Stock, Error> {
        let mut reader = BundleReader::default();
        let mut input = b;
        let mut collector = Collector::new(key);
        while let Some(part) = reader.next(&mut input).unwrap() {
            match part {
                Part::File { name, header } => collector.file(name, header)?,
                Part::Image(bytes) => collector.push(bytes),
            }
        }
        reader.finish().unwrap();
        assert!(is_stock(&reader));
        collector.finish()
    }

    #[test]
    fn reads_stock() {
        let stock = read(&intact(HT502), HT502.key).unwrap();
        assert_eq!(stock.version().to_string(), "1.0.16.3");
        assert!(stock.image(BASE).body.starts_with(SQUASHFS));
    }

    #[test]
    fn reads_stock_only_for_the_boards_model() {
        for model in &MODELS {
            let b = intact(model);
            for board in &MODELS {
                let want = if board == model {
                    None
                } else {
                    Some(Error::Model(model.key))
                };
                assert_eq!(
                    read(&b, board.key).err(),
                    want,
                    "{} on {}",
                    model.name,
                    board.name
                );
            }
        }
    }

    #[test]
    fn odp_smol_is_not_stock() {
        let elf = |raw| build::Image {
            raw,
            load: 0x8000_2000,
            entry: 0x8000_2000,
            footprint: 0x10_0000,
        };
        let b = build::bundle(HT502, &elf(&[1; 3000]), &elf(&[2; 3000]), 0x0302_0000, 0).unwrap();
        let mut reader = BundleReader::default();
        assert!(reader.next(&mut &b[..]).unwrap().is_some());
        assert!(!is_stock(&reader));
    }

    #[test]
    fn refuses_what_stock_would_not_boot() {
        let cases: [(usize, Edit, Error); 4] = [
            (CORE, |e| e.0 = gs::ID_BASE, Error::Header("core")),
            (PROG, |e| e.1 = 0x10_0000, Error::Header("prog")),
            (BOOT, |e| e.2[UBOOT_AT] ^= 1, Error::Content("boot")),
            (EXTRA, |e| e.2[0] = b'x', Error::Content("extra")),
        ];
        for (i, edit, want) in cases {
            assert_eq!(read(&bundle(HT502, i, edit), HT502.key).err(), Some(want));
        }
    }

    #[test]
    fn refuses_a_missing_entry() {
        let b = intact(HT502);
        let entries = gs::unpack_bundle(&b).unwrap();
        let without: Vec<_> = entries
            .iter()
            .filter(|e| !e.name.contains("extra"))
            .map(|e| (e.index, e.name.as_str(), e.data))
            .collect();
        let b = gs::pack_bundle(&without).unwrap();
        assert_eq!(read(&b, HT502.key).err(), Some(Error::Missing("extra")));
    }
}
