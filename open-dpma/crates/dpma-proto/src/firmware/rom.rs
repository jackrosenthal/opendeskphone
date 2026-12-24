//! `.rom` files (see the parent module).

use super::{cut_short, Image, ImageChecksum};
use buffa::Message as _;
use sha2::{Digest, Sha256};
use std::io::Read;

#[allow(clippy::all, dead_code, missing_docs, unused_imports)]
mod v1 {
    include!(concat!(env!("OUT_DIR"), "/opendeskphone.ota.v1.rs"));
}

const MAGIC: [u8; 4] = [0xad, 0x24, 0xec, 0x0b];
const BLOCK_MAGIC: [u8; 4] = [0xeb, 0x9f, 0x56, 0xc9];
/// The bytes of the file's header, and of a block's.
const HEADER_LEN: usize = 0x80;
const ODP_DEVICE: &str = "ODP T5x";
/// The crypto type at 0x0c of the file's header that ciphers every block, the
/// block's header included.
const CYPHER3: u8 = 3;
/// The kind of the block with the program that stock's updater runs.
const TOOL: u32 = 2;
/// CYPHER3's key.
const XOR: [u8; 32] = [
    0x75, 0xa4, 0x67, 0xaf, 0xd1, 0x95, 0xcf, 0x5a, 0x7b, 0x87, 0x1b, 0x33, 0xc1, 0x47, 0xeb, 0xd6,
    0xbe, 0xa7, 0x3a, 0x03, 0xce, 0xbc, 0xf0, 0x2a, 0x74, 0x90, 0x66, 0xb3, 0x6b, 0x3e, 0x09, 0xcc,
];
const ADD: [u8; 32] = [
    0x82, 0x18, 0x0d, 0x32, 0x6a, 0x92, 0x12, 0x4e, 0x80, 0x17, 0x2c, 0xe9, 0xa2, 0xf2, 0x22, 0x25,
    0x77, 0xab, 0x49, 0xdf, 0xd5, 0xc7, 0x06, 0x93, 0x69, 0x9b, 0xf6, 0x41, 0x5f, 0x61, 0x59, 0x35,
];
/// More than a manifest has.
const MANIFEST_MAX: u32 = 64 * 1024;

fn be(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

/// The NUL-padded text of a header's field.
fn text(field: &[u8]) -> String {
    let text = field.split(|&b| b == 0).next().unwrap_or_default();
    String::from_utf8_lossy(text).into_owned()
}

/// Deciphers `buf`, which starts at a multiple of 32 bytes into a block.
fn decipher(crypto: u8, buf: &mut [u8]) -> Result<(), String> {
    match crypto {
        0 => {}
        CYPHER3 => {
            for (i, b) in buf.iter_mut().enumerate() {
                *b = b.wrapping_sub(ADD[i % 32]) ^ XOR[i % 32];
            }
        }
        _ => return Err(format!("the .rom file has the crypto type {crypto:#04x}")),
    }
    Ok(())
}

fn block_header(crypto: u8, file: &mut impl Read) -> Result<[u8; HEADER_LEN], String> {
    let mut block = [0; HEADER_LEN];
    file.read_exact(&mut block).map_err(cut_short)?;
    decipher(crypto, &mut block)?;
    Ok(block)
}

pub(super) fn is_rom(head: &[u8]) -> bool {
    head.starts_with(&MAGIC)
}

/// Reads the rest of the start of a `.rom` file that starts with `head`.
pub(super) fn read(head: &[u8], mut file: impl Read) -> Result<Image, String> {
    let mut header = [0; HEADER_LEN];
    header[..head.len()].copy_from_slice(head);
    file.read_exact(&mut header[head.len()..])
        .map_err(cut_short)?;
    let device = text(&header[0x24..0x34]);
    if device != ODP_DEVICE {
        let sha256 = Sha256::digest(header);
        let size = be(&header[0x14..]);
        return Ok(Image {
            model: device,
            version: text(&header[0x44..0x54]),
            checksum: ImageChecksum {
                kernel_crc: be(&sha256),
                kernel_size: size,
                rootfs_crc: be(&sha256[4..]),
                rootfs_size: size,
            },
        });
    }

    let crypto = header[0x0c];
    let mut block = block_header(crypto, &mut file)?;
    if be(&block[0x20..]) == TOOL {
        let rest = u64::from(be(&block[0x18..])).saturating_sub(HEADER_LEN as u64);
        std::io::copy(&mut (&mut file).take(rest), &mut std::io::sink()).map_err(cut_short)?;
        block = block_header(crypto, &mut file)?;
    }
    let len = be(&block[0x14..]);
    if !block.starts_with(&BLOCK_MAGIC)
        || text(&block[0x28..0x38]) != "manifest"
        || len > MANIFEST_MAX
    {
        return Err("the .rom file does not start with a manifest".into());
    }
    let mut data = vec![0; len as usize];
    file.read_exact(&mut data).map_err(cut_short)?;
    decipher(crypto, &mut data)?;
    let manifest = v1::Manifest::decode_from_slice(&data)
        .map_err(|e| format!("the .rom file's manifest: {e}"))?;

    let image = |entry: &str| {
        let image = manifest.images.iter().find(|i| i.entry == entry);
        let image = image.ok_or_else(|| format!("the .rom file has no {entry}"))?;
        match (image.sha256.len(), u32::try_from(image.size)) {
            (32, Ok(size)) => Ok((be(&image.sha256), size)),
            _ => Err(format!("the .rom file's manifest is wrong about {entry}")),
        }
    };
    let (kernel_crc, kernel_size) = image("kernel")?;
    let (rootfs_crc, rootfs_size) = image("rootfs")?;
    let models: Vec<&str> = manifest.models.iter().map(|m| m.name.as_str()).collect();
    let version = &manifest.version;
    Ok(Image {
        model: models.join(", "),
        version: format!("{}.{}.{}", version.major, version.minor, version.patch),
        checksum: ImageChecksum {
            kernel_crc,
            kernel_size,
            rootfs_crc,
            rootfs_size,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use opendeskphone_yealink_image::{
        cypher::Crypto, Block, BlockCipher, Header, Kind, Rom, Text,
    };

    fn header(device: &str, version: &str) -> Vec<u8> {
        let mut h = vec![0; HEADER_LEN];
        h[..4].copy_from_slice(&MAGIC);
        h[0x14..0x18].copy_from_slice(&5000u32.to_be_bytes());
        h[0x24..][..device.len()].copy_from_slice(device.as_bytes());
        h[0x44..][..version.len()].copy_from_slice(version.as_bytes());
        h
    }

    #[test]
    fn reads_the_manifest() {
        let image = |entry: &str, size, sha: u8| v1::Image {
            entry: entry.into(),
            size,
            sha256: vec![sha; 32],
            ..Default::default()
        };
        let model = |name: &str| v1::Model {
            name: name.into(),
            ..Default::default()
        };
        let manifest = v1::Manifest {
            models: vec![model("T54W"), model("T57W")],
            version: buffa::MessageField::some(v1::Version {
                major: 3,
                minor: 5,
                ..Default::default()
            }),
            images: vec![
                image("kernel", 5_000_000, 0xab),
                image("rootfs", 30_000_000, 0x01),
            ],
            ..Default::default()
        }
        .encode_to_vec();
        let name = "manifest";
        let block = Block::new(
            Kind::NAND_RAW,
            0xff,
            name,
            "3.5.0.0",
            BlockCipher::None,
            manifest,
        );
        let mut header = Header::t5x("3.5.0.0").unwrap();
        header.device = Text::new(ODP_DEVICE).unwrap();
        let tool = vec![7; 1001];
        let tool = Block::new(Kind::TOOL, 0, "version", "3.5.0.0", BlockCipher::None, tool);
        let (block, tool) = (block.unwrap(), tool.unwrap());
        let mut rom = Rom {
            header,
            blocks: Vec::new(),
            trailer: Vec::new(),
        };
        for (crypto, blocks) in [
            (Crypto::Cypher3, vec![block.clone()]),
            (Crypto::Cypher3, vec![tool.clone(), block.clone()]),
            (Crypto::None, vec![tool, block]),
        ] {
            rom.header.crypto = crypto;
            rom.blocks = blocks;
            let file = rom.encode().unwrap();
            assert_eq!(
                Image::read(&file[..]).unwrap(),
                Image {
                    model: "T54W, T57W".into(),
                    version: "3.5.0".into(),
                    checksum: ImageChecksum {
                        kernel_crc: 0xabab_abab,
                        kernel_size: 5_000_000,
                        rootfs_crc: 0x0101_0101,
                        rootfs_size: 30_000_000,
                    },
                }
            );
            assert!(Image::read(&file[..2 * HEADER_LEN + 8]).is_err());
        }
    }

    #[test]
    fn reads_a_stock_header() {
        let read = |version| Image::read(&header("T54W", version)[..]).unwrap();
        let (old, new) = (read("96.86.0.5"), read("96.87.0.20"));
        assert_eq!(
            (new.model.as_str(), new.version.as_str()),
            ("T54W", "96.87.0.20")
        );
        assert_eq!(new.checksum.kernel_size, 5000);
        assert_ne!(old.checksum, new.checksum);
    }
}
