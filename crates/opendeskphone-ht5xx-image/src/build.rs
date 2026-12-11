//! Building odp-smol's images from the raw firmware image.

use crate::gs::{self, ImageHeader, Model};
use crate::{BASE_SIZE, GOLDEN_SIZE, PROG_SIZE, SLOT_SIZE, golden_identity, uimage};
use odp_smol_image::slot::{self, SlotHeader, Version};
use std::format;
use std::vec::Vec;

pub const FW_VER_MASK: u16 = 0x0003;
/// The golden uImage must leave room for the trailer at the partition end.
pub const GOLDEN_MAX: usize = GOLDEN_SIZE as usize - gs::HEADER_LEN;
/// The stock kernel's footprint, from its load address to the end of its
/// `.bss`: known to decompress safely under stock U-Boot.
pub const FOOTPRINT_MAX: u32 = 0x1C_C000;
/// The largest slot image: the slot partition.
pub const SLOT_MAX: usize = SLOT_SIZE as usize;
/// The `seq` of the slot that the bundle installs.
pub const BUNDLE_SEQ: u32 = 1;

/// The raw firmware image, as linked.
#[derive(Clone, Copy, Debug)]
pub struct Image<'a> {
    pub raw: &'a [u8],
    pub load: u32,
    pub entry: u32,
    /// Bytes from `load` to the end of `.bss`.
    pub footprint: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuildError {
    GoldenTooLarge { size: usize },
    SlotTooLarge { size: usize },
    Footprint { size: u32 },
}

impl core::fmt::Display for BuildError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            BuildError::GoldenTooLarge { size } => write!(
                f,
                "golden uImage is {size} bytes; the core partition holds {GOLDEN_MAX}"
            ),
            BuildError::SlotTooLarge { size } => {
                write!(f, "slot image is {size} bytes; a slot holds {SLOT_MAX}")
            }
            BuildError::Footprint { size } => write!(
                f,
                "image and .bss take {size:#x} bytes; stock U-Boot is known safe up to {FOOTPRINT_MAX:#x}"
            ),
        }
    }
}

/// The slot image of the application, its payload LZMA-compressed, as the
/// bundle installs it in slot A of a board with `key` with the golden image
/// `golden`.
fn app_slot(key: u16, img: &Image, version: u32, golden: &[u8]) -> Result<Vec<u8>, BuildError> {
    let (golden_crc32, golden_len) = golden_identity(golden);
    let header = SlotHeader {
        lzma: true,
        load: img.load,
        entry: img.entry,
        version,
        board: key.into(),
        seq: BUNDLE_SEQ,
        golden_crc32,
        golden_len,
        ..Default::default()
    };
    let file = slot::pack(header, &uimage::lzma(img.raw));
    if file.len() > SLOT_MAX {
        return Err(BuildError::SlotTooLarge { size: file.len() });
    }
    Ok(file)
}

/// The golden image: an LZMA uImage that stock U-Boot boots from core.
pub fn golden(img: &Image, version: u32, epoch: u64) -> Result<Vec<u8>, BuildError> {
    if img.footprint > FOOTPRINT_MAX {
        return Err(BuildError::Footprint {
            size: img.footprint,
        });
    }
    let image = uimage::wrap_lzma(
        img.raw,
        img.load & 0x1FFF_FFFF,
        img.entry,
        &format!("odp-smol {}", Version(version)),
        epoch as u32,
    );
    if image.len() > GOLDEN_MAX {
        return Err(BuildError::GoldenTooLarge { size: image.len() });
    }
    Ok(image)
}

/// `body` padded with 0xFF to a whole number of 16-bit words, as an update
/// file holds it.
fn padded(body: &[u8]) -> Vec<u8> {
    let mut body = body.to_vec();
    if !body.len().is_multiple_of(2) {
        body.push(0xFF);
    }
    body
}

/// An encrypted update file for the partition of image `id`, for the model
/// with `key`.
pub fn update_file(
    key: u16,
    id: u16,
    partition: u32,
    body: &[u8],
    version: u32,
    epoch: u64,
) -> Vec<u8> {
    let body = padded(body);
    let t = time::OffsetDateTime::from_unix_timestamp(epoch as i64).unwrap();
    let h = ImageHeader {
        signature: gs::SIGNATURE,
        version,
        size: partition,
        size_used: body.len() as u32,
        id,
        checksum: gs::checksum(&body),
        year: t.year() as u16,
        month: t.month() as u8,
        day: t.day(),
        hour: t.hour(),
        minute: t.minute(),
        model_key: key,
        fw_ver_mask: FW_VER_MASK,
        reserved: 0,
    };
    gs::encrypt_file(&h, &body)
}

/// `<stem>fw.bin`: the golden image and the application, for `model` (see
/// the crate documentation for the entries).
pub fn bundle(
    model: &Model,
    golden_img: &Image,
    app: &Image,
    version: u32,
    epoch: u64,
) -> Result<Vec<u8>, BuildError> {
    let golden = padded(&golden(golden_img, version, epoch)?);
    let key = model.key;
    let core = update_file(key, gs::ID_CORE, GOLDEN_SIZE, &golden, version, epoch);
    let slot = app_slot(key, app, version, &golden)?;
    let base = update_file(key, gs::ID_BASE, BASE_SIZE, &slot, version, epoch);
    let prog = update_file(key, gs::ID_PROG, PROG_SIZE, &[0xFF; 32], version, epoch);
    let name = |p| format!("{}{p}a.bin", model.stem);
    Ok(gs::pack_bundle(&[
        (0, &name("boot"), &[]),
        (1, &name("core"), &core),
        (2, &name("base"), &base),
        (3, &name("prog"), &prog),
    ])
    .expect("valid bundle"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gs::{ID_BASE, ID_CORE, ID_PROG};

    fn image(raw: &[u8]) -> Image<'_> {
        Image {
            raw,
            load: 0x8000_2000,
            entry: 0x8000_2000,
            footprint: 0x10_0000,
        }
    }

    fn unlzma(data: &[u8]) -> Vec<u8> {
        let mut d = liblzma::stream::Stream::new_lzma_decoder(u64::MAX).unwrap();
        let mut out = Vec::with_capacity(4 << 20);
        d.process_vec(data, &mut out, liblzma::stream::Action::Finish)
            .unwrap();
        out
    }

    #[test]
    fn bundle_round_trip() {
        let raw: Vec<u8> = (0..200_001u32).map(|i| (i % 251) as u8).collect();
        let img = image(&raw);
        let app: Vec<u8> = (0..300_001u32).map(|i| (i % 241) as u8).collect();
        let release = env!("CARGO_PKG_VERSION");
        let version = slot::parse_version(release).unwrap();
        for model in &crate::MODELS {
            round_trip(model, &img, &app, version);
        }
    }

    fn round_trip(model: &Model, img: &Image, app: &[u8], version: u32) {
        let raw = img.raw;
        let release = env!("CARGO_PKG_VERSION");
        let b = bundle(model, img, &image(app), version, 1_800_000_000).unwrap();
        let entries = gs::unpack_bundle(&b).unwrap();
        let names: Vec<_> = entries.iter().map(|e| (e.index, e.name.clone())).collect();
        let name = |p| format!("{}{p}a.bin", model.stem);
        assert_eq!(
            names,
            [
                (0, name("boot")),
                (1, name("core")),
                (2, name("base")),
                (3, name("prog"))
            ]
        );
        assert!(entries[0].data.is_empty());

        let (h, body) = gs::decrypt_file(entries[1].data).unwrap();
        assert_eq!((h.id, h.size, h.version), (ID_CORE, GOLDEN_SIZE, version));
        assert_eq!(
            (h.year, h.month, h.day, h.hour, h.minute),
            (2027, 1, 15, 8, 0)
        );
        assert_eq!(entries[1].actual_size, h.size_used);
        let (u, data) = uimage::parse(&body).unwrap();
        assert_eq!((u.load, u.entry), (0x2000, 0x8000_2000));
        assert_eq!(u.name(), format!("odp-smol {release}").as_bytes());
        assert_eq!(unlzma(data), raw);

        // Slot A: the application, installed, clear of guard-a.
        let (h, body) = gs::decrypt_file(entries[2].data).unwrap();
        assert_eq!((h.id, h.size), (ID_BASE, BASE_SIZE));
        assert!(h.size_used as usize <= SLOT_MAX);
        let body = &body[..h.size_used as usize];
        let header = SlotHeader::decode(body[..slot::COMMIT_LEN].try_into().unwrap()).unwrap();
        assert_eq!(
            (header.seq, header.board, header.version),
            (BUNDLE_SEQ, u32::from(model.key), version)
        );
        assert!(
            body[slot::COMMIT_LEN..slot::HEADER_LEN]
                .iter()
                .all(|&b| b == 0xFF)
        );
        assert_eq!(
            unlzma(&body[slot::HEADER_LEN..][..header.len as usize]),
            app
        );

        // Slot B: erased, so no slot.
        let (h, body) = gs::decrypt_file(entries[3].data).unwrap();
        assert_eq!((h.id, h.size), (ID_PROG, PROG_SIZE));
        assert!(body.iter().all(|&b| b == 0xFF));

        for e in &entries[1..] {
            let (h, body) = gs::decrypt_file(e.data).unwrap();
            assert_eq!((h.model_key, h.fw_ver_mask), (model.key, FW_VER_MASK));
            assert_ne!(&body[..4], b"hsqs");
        }
    }

    #[test]
    fn limits() {
        let raw = [0u8; 16];
        let img = Image {
            raw: &raw,
            load: 0x8000_2000,
            entry: 0x8000_2000,
            footprint: FOOTPRINT_MAX + 1,
        };
        assert!(matches!(
            golden(&img, 0, 0),
            Err(BuildError::Footprint { .. })
        ));
        let mut x = 1u32;
        let noise: Vec<u8> = (0..GOLDEN_MAX)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                x as u8
            })
            .collect();
        let img = Image {
            raw: &noise,
            footprint: 0x10_0000,
            ..img
        };
        assert!(matches!(
            golden(&img, 0, 0),
            Err(BuildError::GoldenTooLarge { .. })
        ));
    }
}
