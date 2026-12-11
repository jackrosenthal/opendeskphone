//! `<stem>fw.bin` (see the parent module).

use super::grandstream::{BundleReader, Error, Model, Part, BUNDLE_HEADER_LEN};
use super::{crc_update, le32, Image, ImageChecksum};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

const SLOT_MAGIC: &[u8; 4] = b"ODPS";
/// The slot header's fields and their CRC.
const SLOT_HEADER_LEN: usize = 0x40;

/// Reads a `<stem>fw.bin` as it arrives, a chunk at a time: an odp-smol
/// file up to the golden image and the slot's header, a stock one whole.
#[derive(Default)]
pub struct Reader {
    bundle: BundleReader,
    /// Bytes of the table received.
    tabled: usize,
    /// Only stock firmware fills the boot file.
    stock: bool,
    found: Found,
}

impl Reader {
    /// Takes the next bytes of the file; returns the image once they say
    /// what it is.
    pub fn feed(&mut self, mut input: &[u8]) -> Result<Option<Image>, String> {
        if self.tabled < BUNDLE_HEADER_LEN {
            let n = input.len().min(BUNDLE_HEADER_LEN - self.tabled);
            self.bundle.next(&mut &input[..n]).map_err(error)?;
            self.tabled += n;
            input = &input[n..];
            self.stock = self.bundle.has_file("boot");
        }
        while let Some(part) = self.bundle.next(&mut input).map_err(error)? {
            self.found.take(part);
            if !self.stock && self.found.done() {
                return core::mem::take(&mut self.found).image(false).map(Some);
            }
        }
        Ok(None)
    }

    /// The image, once the whole file has been fed.
    pub fn finish(mut self) -> Result<Image, String> {
        self.bundle.finish().map_err(error)?;
        self.found.image(self.stock)
    }
}

/// The CRC-32 and length of a file's body as it arrives.
struct Summed {
    crc: u32,
    len: u32,
}

impl Default for Summed {
    fn default() -> Self {
        Summed {
            crc: 0xffff_ffff,
            len: 0,
        }
    }
}

impl Summed {
    fn add(&mut self, b: &[u8]) {
        self.crc = crc_update(self.crc, b);
        self.len += b.len() as u32;
    }

    fn crc(&self) -> u32 {
        !self.crc
    }
}

/// What the reader has found so far.
#[derive(Default)]
struct Found {
    /// The `core` file's body, and how much of it its header says is used.
    core: Option<(Summed, u32)>,
    /// The `base` file's model key, its body, and the start of the body.
    base: Option<(u16, Summed, Vec<u8>)>,
    prog: Option<u32>,
    /// The body being read is core's (`Some(true)`) or base's
    /// (`Some(false)`).
    into: Option<bool>,
}

impl Found {
    fn take(&mut self, part: Part) {
        match part {
            Part::File { name, header } => {
                self.into = None;
                if self.core.is_none() && name.contains("core") {
                    self.core = Some((Summed::default(), header.size_used));
                    self.into = Some(true);
                } else if self.base.is_none() && name.contains("base") {
                    self.base = Some((header.model_key, Summed::default(), Vec::new()));
                    self.into = Some(false);
                } else if self.prog.is_none() && name.contains("prog") {
                    self.prog = Some(header.version);
                }
            }
            Part::Image(b) => match (self.into, &mut self.core, &mut self.base) {
                (Some(true), Some((core, _)), _) => core.add(b),
                (Some(false), _, Some((_, base, head))) => {
                    base.add(b);
                    let n = b.len().min(SLOT_HEADER_LEN - head.len());
                    head.extend_from_slice(&b[..n]);
                }
                _ => {}
            },
        }
    }

    /// An odp-smol file is known once its golden image is whole (its
    /// checksum checked out) and its slot header is in.
    fn done(&self) -> bool {
        matches!(&self.core, Some((core, used)) if core.len == *used)
            && matches!(&self.base, Some((_, _, head)) if head.len() == SLOT_HEADER_LEN)
    }

    fn image(self, stock: bool) -> Result<Image, String> {
        if stock {
            let (Some((core, _)), Some((model_key, base, _)), Some(prog)) =
                (self.core, self.base, self.prog)
            else {
                return Err("the stock firmware image lacks its core, base, or prog file".into());
            };
            let [a, b, c, d] = prog.to_be_bytes();
            return Ok(Image {
                model: model(model_key)?.name.into(),
                version: format!("{a}.{b}.{c}.{d}"),
                checksum: ImageChecksum {
                    kernel_crc: core.crc(),
                    kernel_size: core.len,
                    rootfs_crc: base.crc(),
                    rootfs_size: base.len,
                },
            });
        }
        let (model_key, _, slot) = self.base.ok_or("the firmware image holds no application")?;
        let crc_at = SLOT_HEADER_LEN - 4;
        if slot.len() < SLOT_HEADER_LEN
            || &slot[..4] != SLOT_MAGIC
            || !crc_update(0xffff_ffff, &slot[..crc_at]) != le32(&slot[crc_at..])
        {
            return Err("not an odp-smol image".into());
        }
        let model = model(model_key)?;
        let (golden_crc, golden_size) = self.core.map_or((0, 0), |(g, _)| (g.crc(), g.len));
        let [a, b, c, _] = le32(&slot[0x18..]).to_be_bytes();
        Ok(Image {
            model: model.name.into(),
            version: format!("{a}.{b}.{c}"),
            checksum: ImageChecksum {
                kernel_crc: golden_crc,
                kernel_size: golden_size,
                rootfs_crc: le32(&slot[0x0C..]),
                rootfs_size: le32(&slot[0x08..]),
            },
        })
    }
}

fn error(e: Error) -> String {
    match e {
        Error::Short => "firmware image is cut short",
        Error::Checksum { .. } => "the firmware image is damaged",
        _ => "not a firmware image",
    }
    .into()
}

fn model(key: u16) -> Result<&'static Model, String> {
    Model::from_key(key)
        .ok_or_else(|| format!("the firmware image is for an unknown model key {key:#06x}"))
}

/// Reads the rest of an `<stem>fw.bin` that starts with `head`.
#[cfg(feature = "std")]
pub(super) fn read(head: &[u8], mut file: impl std::io::Read) -> Result<Image, String> {
    let mut reader = Reader::default();
    if let Some(image) = reader.feed(head)? {
        return Ok(image);
    }
    let mut buf = [0u8; 4096];
    loop {
        let n = file.read(&mut buf).map_err(super::cut_short)?;
        if n == 0 {
            return reader.finish();
        }
        if let Some(image) = reader.feed(&buf[..n])? {
            return Ok(image);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::firmware::crc;
    use crate::firmware::grandstream::{
        self as gs, HEADER_LEN, ID_BASE, ID_BOOT, ID_CORE, ID_PROG,
    };
    // The image crate's, which is another build of this crate.
    use odp_smol_image::slot::{self, SlotHeader};
    use opendeskphone_ht5xx_image::build::{self, update_file};
    use opendeskphone_ht5xx_image::{Model, MODELS};

    const HT502: &Model = &MODELS[0];

    fn bundle(model: &Model) -> Vec<u8> {
        let elf = |raw| build::Image {
            raw,
            load: 0x8000_2000,
            entry: 0x8000_2000,
            footprint: 0x10_0000,
        };
        let golden: Vec<u8> = (0..20_001u32).map(|i| (i * 7) as u8).collect();
        let app: Vec<u8> = (0..30_000u32).map(|i| (i * 13) as u8).collect();
        let version = slot::parse_version("3.2.0").unwrap();
        build::bundle(model, &elf(&golden), &elf(&app), version, 0).unwrap()
    }

    /// The slot header of a bundle's application entry.
    fn slot_header(bundle: &[u8]) -> SlotHeader {
        let entries = gs::unpack_bundle(bundle).unwrap();
        let (_, body) = gs::decrypt_file(entries[2].data).unwrap();
        SlotHeader::decode(body[..slot::COMMIT_LEN].try_into().unwrap()).unwrap()
    }

    #[test]
    fn reads_what_the_slot_records() {
        for model in &MODELS {
            let b = bundle(model);
            let h = slot_header(&b);
            assert_eq!(
                Image::read(&b[..]).unwrap(),
                Image {
                    model: model.name.into(),
                    version: "3.2.0".into(),
                    checksum: ImageChecksum {
                        kernel_crc: h.golden_crc32,
                        kernel_size: h.golden_len,
                        rootfs_crc: h.crc32,
                        rootfs_size: h.len,
                    },
                }
            );
        }
    }

    #[test]
    fn reads_a_chunk_at_a_time() {
        let b = bundle(HT502);
        let mut reader = Reader::default();
        let image = b.chunks(7).find_map(|c| reader.feed(c).unwrap());
        assert_eq!(image, Some(Image::read(&b[..]).unwrap()));
    }

    #[test]
    fn a_bundle_without_a_golden_image() {
        let b = bundle(HT502);
        let entries = gs::unpack_bundle(&b).unwrap();
        let without = gs::pack_bundle(&[
            (0, "ht502boota.bin", &[]),
            (2, "ht502basea.bin", entries[2].data),
            (3, "ht502proga.bin", entries[3].data),
        ])
        .unwrap();
        let h = slot_header(&b);
        assert_eq!(
            Image::read(&without[..]).unwrap().checksum,
            ImageChecksum {
                kernel_crc: 0,
                kernel_size: 0,
                rootfs_crc: h.crc32,
                rootfs_size: h.len,
            }
        );
    }

    #[test]
    fn refuses_what_is_not_odp_smol() {
        let b = bundle(HT502);
        let core_len = gs::unpack_bundle(&b).unwrap()[1].data.len();
        let read = BUNDLE_HEADER_LEN + core_len + HEADER_LEN + SLOT_HEADER_LEN;
        assert!(Image::read(&b[..read]).is_ok(), "the rest is not read");
        assert!(Image::read(&b[..BUNDLE_HEADER_LEN + 100]).is_err(), "short");
        assert!(Image::read(&[0x55; 4096][..]).is_err());
        let mut damaged = b.clone();
        damaged[BUNDLE_HEADER_LEN + HEADER_LEN + 10] ^= 1;
        assert!(Image::read(&damaged[..]).is_err(), "damaged golden image");
        let key = HT502.key;
        // Stock firmware's base is a file system, not a slot.
        let stock = gs::pack_bundle(&[
            (0, "ht502boota.bin", &[]),
            (
                1,
                "ht502corea.bin",
                &update_file(key, ID_CORE, 0xA_0000, b"core", 1, 0),
            ),
            (
                2,
                "ht502basea.bin",
                &update_file(key, ID_BASE, 0x18_0000, &[b'h'; 300], 1, 0),
            ),
            (
                3,
                "ht502proga.bin",
                &update_file(key, ID_PROG, 0x18_0000, &[0xFF; 32], 1, 0),
            ),
        ])
        .unwrap();
        assert_eq!(Image::read(&stock[..]), Err("not an odp-smol image".into()));
    }

    #[test]
    fn refuses_an_unknown_model() {
        let b = bundle(HT502);
        let entries = gs::unpack_bundle(&b).unwrap();
        let (mut h, body) = gs::decrypt_file(entries[2].data).unwrap();
        h.model_key = 0xFF42;
        let base = gs::encrypt_file(&h, &body);
        let other = gs::pack_bundle(&[
            (0, "ht502boota.bin", &[]),
            (2, "ht502basea.bin", &base),
            (3, "ht502proga.bin", entries[3].data),
        ])
        .unwrap();
        assert_eq!(
            Image::read(&other[..]),
            Err("the firmware image is for an unknown model key 0xff42".into())
        );
    }

    #[test]
    fn reads_stock_firmware() {
        let core = [0x27; 1000];
        let base = [b'h'; 3000];
        for model in &MODELS {
            let file =
                |id, size, body: &[u8], version| update_file(model.key, id, size, body, version, 0);
            let name = |p| format!("{}{p}a.bin", model.stem);
            let stock = gs::pack_bundle(&[
                (
                    0,
                    &name("boot"),
                    &file(ID_BOOT, 0x1_0000, &[0xFF; 64], 0x0100_0012),
                ),
                (
                    1,
                    &name("core"),
                    &file(ID_CORE, 0xA_0000, &core, 0x0100_1001),
                ),
                (
                    2,
                    &name("base"),
                    &file(ID_BASE, 0x18_0000, &base, 0x0100_1002),
                ),
                (
                    3,
                    &name("prog"),
                    &file(ID_PROG, 0x18_0000, &[1; 32], 0x0100_1002),
                ),
            ])
            .unwrap();
            assert_eq!(
                Image::read(&stock[..]).unwrap(),
                Image {
                    model: model.name.into(),
                    version: "1.0.16.2".into(),
                    checksum: ImageChecksum {
                        kernel_crc: !crc(&core),
                        kernel_size: 1000,
                        rootfs_crc: !crc(&base),
                        rootfs_size: 3000,
                    },
                }
            );
            assert!(Image::read(&stock[..stock.len() - 1]).is_err(), "short");
        }
    }
}
