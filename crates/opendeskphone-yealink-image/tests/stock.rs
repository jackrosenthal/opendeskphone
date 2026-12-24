#![cfg(feature = "std")]

//! Yealink's stock ROMs from `$YEALINK_FIRMWARE_DIR`: every `.rom` below it,
//! in memory and streamed.  Each file is parsed, re-encoded byte for byte,
//! and, for the releases listed here, decoded to the blocks that a separate
//! Python implementation wrote from the same files.  The files are
//! proprietary and stay outside the repository; without the variable these
//! tests pass without checking.

use std::io::Read;
use std::path::PathBuf;

use opendeskphone_yealink_image::cypher::Crypto;
use opendeskphone_yealink_image::reader::{Decoded, RomReader};
use opendeskphone_yealink_image::{BlockCipher, HEADER_LEN, Kind, Rom, TRAILER_LEN};
use sha2::{Digest, Sha256};

/// The SHA-256 of each decoded block, by the release in the file's name:
/// the file's `version`, then the nested ROM's `version`, `rfs`, and
/// `bootloader`.
const DECODED: [(&str, [&str; 4]); 2] = [
    (
        "96.87.0.15",
        [
            "2747b898f578aac0cf0757302f785f2377d56251ab2abbb2d7101c0a75abcb47",
            "26c74e6414176a6997f6cfbad8cdc33d6a1bf562ad8e3702e97e3cd3c599399d",
            "eeaa6594d6b6ca54d6c45c631ececc2f4832584c4fbe9872c17fb76a9293f05f",
            "ac977ccd1f220039e7e501f2c61afb99f199a34eb86fa058b7eaf8c2ca26c05a",
        ],
    ),
    (
        "96.87.0.20",
        [
            "2747b898f578aac0cf0757302f785f2377d56251ab2abbb2d7101c0a75abcb47",
            "75374a6f55a62be406b3ab3d0c7efe188159665525bd489447e73128dd46a4ff",
            "c121705c0c345041c6b746bc14514f090308fe5b25dd3ab257e765cde5b207ad",
            "ac977ccd1f220039e7e501f2c61afb99f199a34eb86fa058b7eaf8c2ca26c05a",
        ],
    ),
];

fn roms() -> Vec<PathBuf> {
    let Some(dir) = std::env::var_os("YEALINK_FIRMWARE_DIR") else {
        eprintln!("YEALINK_FIRMWARE_DIR is not set; skipping");
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut dirs = vec![PathBuf::from(dir)];
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let e = e.unwrap();
            let p = e.path();
            if e.file_type().unwrap().is_dir() {
                dirs.push(p);
            } else if p.extension().is_some_and(|x| x == "rom") {
                out.push(p);
            }
        }
    }
    assert!(!out.is_empty(), "no .rom files under YEALINK_FIRMWARE_DIR");
    out.sort();
    out
}

fn sha256(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn names(rom: &Rom) -> Vec<String> {
    rom.blocks
        .iter()
        .map(|b| b.header.name.to_string())
        .collect()
}

/// Reads the current block of `reader` through its cipher.
fn decoded<R: Read>(reader: &mut R) -> Vec<u8> {
    let mut out = Vec::new();
    reader.read_to_end(&mut out).unwrap();
    out
}

#[test]
fn stock_roms() {
    for path in roms() {
        let file = std::fs::read(&path).unwrap();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        eprintln!("checking {name}");
        let release = DECODED.iter().find(|(v, _)| name.contains(*v));

        let mut rom = Rom::parse(&file).unwrap();
        let h = rom.header.clone();
        assert_eq!(h.crypto, Crypto::Cypher3);
        assert_eq!((h.signature, h.format, h.flags), (2, 3, 0x2a));
        assert_eq!(h.device.to_string(), "T54W");
        assert_eq!(h.device_id, 0x60);
        assert_eq!(&h.cids[..4], &[0x61, 0x5f, 0x8e, 0]);
        assert_eq!(h.oem.to_string(), "NULL");
        assert_eq!((h.hardware_id, h.software_id), (2, 2));
        assert_eq!(h.length as usize, file.len() - HEADER_LEN - TRAILER_LEN);
        assert_eq!(rom.trailer.len(), TRAILER_LEN);
        assert_eq!(names(&rom), ["version", "app"]);
        assert_eq!(rom.encode().unwrap(), file, "{name}: re-encoded differs");
        let (tool, app) = (&rom.blocks[0], &rom.blocks[1]);
        assert_eq!(
            (tool.header.kind, tool.header.id, tool.header.cipher),
            (Kind::TOOL, 0, BlockCipher::None)
        );
        assert_eq!(
            (app.header.kind, app.header.id, app.header.cipher),
            (Kind::NAND_OOB, 10, BlockCipher::None)
        );
        assert_eq!(app.header.version.to_string(), h.version.to_string());
        assert_eq!(
            file.len(),
            HEADER_LEN
                + rom
                    .blocks
                    .iter()
                    .map(|b| b.header.total as usize)
                    .sum::<usize>()
                + TRAILER_LEN
        );

        let mut nested = Rom::parse(&app.data).unwrap();
        assert_eq!(nested.header.crypto, Crypto::Aes);
        assert_eq!((nested.header.signature, nested.header.blocks), (0, 3));
        assert!(nested.trailer.is_empty());
        assert_eq!(names(&nested), ["version", "rfs", "bootloader"]);
        assert_eq!(
            nested.encode().unwrap(),
            app.data,
            "{name}: the nested ROM re-encodes differently"
        );
        let [tool, rfs, loader] = &nested.blocks[..] else {
            unreachable!()
        };
        assert_eq!(
            (tool.header.kind, tool.header.cipher),
            (Kind::TOOL, BlockCipher::None)
        );
        assert_eq!(
            (rfs.header.kind, rfs.header.id, rfs.header.cipher),
            (Kind::NAND_RAW, 8, BlockCipher::Lzma)
        );
        assert_eq!(
            (loader.header.kind, loader.header.id, loader.header.cipher),
            (Kind::NAND_RAW, 1, BlockCipher::Cypher3)
        );
        assert_eq!(loader.header.version.to_string(), "96.1.1.11");

        // In memory.
        let blocks = [
            rom.blocks[0].decode().unwrap(),
            tool.decode().unwrap(),
            rfs.decode().unwrap(),
            loader.decode().unwrap(),
        ];
        assert_eq!(&blocks[0][..4], b"\x7fELF");
        assert_eq!(&blocks[1][..4], b"\x7fELF");
        assert_eq!(&blocks[2][..4], b"UBI#");
        assert_eq!(&blocks[3][..8], b"LOADER  ");
        assert_eq!(blocks[3].len(), 0x6_0000);
        if let Some((_, want)) = release {
            for (got, want) in blocks.iter().zip(want) {
                assert_eq!(sha256(got), *want, "{name}");
            }
        }

        // Streamed, as a phone with little memory reads the file.
        let mut reader = RomReader::new(&file[..]).unwrap();
        assert_eq!(reader.header(), &h);
        let h = reader.next_block().unwrap().unwrap();
        assert_eq!(
            decoded(&mut Decoded::new(&mut reader, &h).unwrap()),
            blocks[0]
        );
        reader.next_block().unwrap().unwrap();
        let mut inner = reader.nested().unwrap().unwrap();
        for want in &blocks[1..] {
            let h = inner.next_block().unwrap().unwrap();
            assert_eq!(
                decoded(&mut Decoded::new(&mut inner, &h).unwrap()),
                *want,
                "{name}: {} streamed",
                h.name
            );
        }
        assert!(inner.next_block().unwrap().is_none());
        assert_eq!(inner.finish().unwrap(), 0);
        drop(inner);
        assert!(reader.next_block().unwrap().is_none());
        assert_eq!(reader.finish().unwrap(), TRAILER_LEN);
    }
}
