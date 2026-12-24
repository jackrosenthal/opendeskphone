#![cfg(feature = "std")]

//! Built ROMs through both readers: in memory, and streamed in small pieces.

use std::io::Read;

use opendeskphone_yealink_image::cypher::{Crypto, Cypher3};
use opendeskphone_yealink_image::reader::{Decoded, RomReader};
use opendeskphone_yealink_image::{
    BLOCK_ALIGN, Block, BlockCipher, Checksum, HEADER_LEN, Header, Kind, Rom, TRAILER_LEN, Text,
};

const VERSION: &str = "96.87.0.20";
const TOOL_VERSION: &str = "96.0.0.10";

/// The plain data of the nested ROM's blocks: the updater, the root file
/// system, and the bootloader.  The last is longer than a reader's chunk.
fn plain() -> Vec<Vec<u8>> {
    vec![
        (0..5000u32).map(|i| (i * 7 % 251) as u8).collect(),
        (0..200_001u32).map(|i| (i % 97) as u8).collect(),
        (0..0x6_0123usize).map(|i| (i * 31 % 256) as u8).collect(),
    ]
}

/// The ROM the stock `app` block holds, of the blocks [`plain`] gives.
fn app_rom() -> Rom {
    let p = plain();
    Rom {
        header: Header::t5x_app(VERSION).unwrap(),
        blocks: vec![
            Block::new(
                Kind::TOOL,
                0,
                "version",
                TOOL_VERSION,
                BlockCipher::None,
                p[0].clone(),
            )
            .unwrap(),
            Block::encoded(Kind::NAND_RAW, 8, "rfs", VERSION, BlockCipher::Lzma, &p[1]).unwrap(),
            Block::encoded(
                Kind::NAND_RAW,
                1,
                "bootloader",
                "96.1.1.11",
                BlockCipher::Cypher3,
                &p[2],
            )
            .unwrap(),
        ],
        trailer: Vec::new(),
    }
}

/// A file ROM: a `version` tool and the `app` block of [`app_rom`].
fn file_rom() -> Rom {
    let app = app_rom().encode().unwrap();
    Rom {
        header: Header::t5x(VERSION).unwrap(),
        blocks: vec![
            Block::new(
                Kind::TOOL,
                0,
                "version",
                TOOL_VERSION,
                BlockCipher::None,
                plain()[0].clone(),
            )
            .unwrap(),
            Block::new(Kind::NAND_OOB, 10, "app", VERSION, BlockCipher::None, app).unwrap(),
        ],
        trailer: vec![0; TRAILER_LEN],
    }
}

/// The bytes the blocks of `rom` take.
fn body_len(rom: &Rom) -> usize {
    rom.blocks.iter().map(|b| b.header.total as usize).sum()
}

/// Reads `r` to its end, `step` bytes at a time.
fn drain(mut r: impl Read, step: usize) -> std::io::Result<Vec<u8>> {
    let (mut out, mut buf) = (Vec::new(), vec![0u8; step]);
    loop {
        let n = r.read(&mut buf)?;
        if n == 0 {
            return Ok(out);
        }
        out.extend_from_slice(&buf[..n]);
    }
}

/// Hands out at most `n` bytes per read, as a socket would.
struct Trickle<'a>(&'a [u8], usize);

impl Read for Trickle<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = buf.len().min(self.1).min(self.0.len());
        buf[..n].copy_from_slice(&self.0[..n]);
        self.0 = &self.0[n..];
        Ok(n)
    }
}

/// What streaming a file showed of it.
struct Streamed {
    header: Header,
    /// Each block's type, its stored data, and its decoded data.
    blocks: Vec<(Kind, Vec<u8>, Vec<u8>)>,
    trailer: usize,
}

fn stream(file: &[u8], trick: usize, step: usize) -> Streamed {
    let mut reader = RomReader::new(Trickle(file, trick)).unwrap();
    let header = reader.header().clone();
    let mut blocks = Vec::new();
    while let Some(h) = reader.next_block().unwrap() {
        let stored = drain(&mut reader, step).unwrap();
        let decoded = drain(Decoded::new(&stored[..], &h).unwrap(), step).unwrap();
        blocks.push((h.kind, stored, decoded));
    }
    let trailer = reader.finish().unwrap();
    Streamed {
        header,
        blocks,
        trailer,
    }
}

/// Writes the CRC of the ROM header of `file` into it.
fn reseal(file: &mut [u8]) {
    let mut h = [0u8; HEADER_LEN];
    h.copy_from_slice(&file[..HEADER_LEN]);
    h[8..12].fill(0);
    file[8..12].copy_from_slice(&Checksum::Crc32.of(&h).to_be_bytes());
}

#[test]
fn nested_rom_round_trips() {
    let mut rom = app_rom();
    let file = rom.encode().unwrap();
    assert_eq!(Rom::parse(&file).unwrap(), rom);
    for (block, want) in rom.blocks.iter().zip(plain()) {
        assert_eq!(block.decode().unwrap(), want);
        assert_eq!(block.padding, vec![0; block.padding.len()]);
        assert_eq!(
            block.header.total as usize,
            HEADER_LEN + block.data.len() + block.padding.len()
        );
        assert_eq!(block.header.total as usize % BLOCK_ALIGN, 0);
        assert_eq!(block.header.verify, Checksum::Crc32.of(&block.data));
    }
    let rfs = &rom.blocks[1];
    assert!(rfs.data.len() < 4096, "{}", rfs.data.len());
    assert_eq!(&rfs.data[..5], &[0x5d, 0, 0, 4, 0]);
    assert_eq!(file.len(), HEADER_LEN + body_len(&rom));
    assert_eq!(&file[..4], &[0xad, 0x24, 0xec, 0x0b]);
    assert_eq!(file[0x0c], 0x83);
    assert!(Rom::is_rom(&file));
}

#[test]
fn file_rom_round_trips() {
    let mut rom = file_rom();
    let file = rom.encode().unwrap();
    assert_eq!(Rom::parse(&file).unwrap(), rom);
    let app = rom.block("app").unwrap().data.clone();
    assert_eq!(Rom::parse(&app).unwrap().blocks, app_rom().blocks);
    assert_eq!(rom.block("missing"), None);
    assert_eq!(file[0x0c], 3);
    assert_eq!(file.len(), HEADER_LEN + body_len(&rom) + TRAILER_LEN);
    assert_eq!(&file[file.len() - TRAILER_LEN..], &[0; TRAILER_LEN]);
}

#[test]
fn edits_encode() {
    let mut rom = file_rom();
    rom.block_mut("version")
        .unwrap()
        .set_plain(b"new tool")
        .unwrap();
    rom.blocks.pop();
    rom.header.version = Text::new("96.87.0.21").unwrap();
    let file = rom.encode().unwrap();
    let back = Rom::parse(&file).unwrap();
    assert_eq!(back, rom);
    assert_eq!(back.blocks.len(), 1);
    assert_eq!(
        back.block("version").unwrap().decode().unwrap(),
        b"new tool"
    );
    assert_eq!(back.header.version.to_string(), "96.87.0.21");
    assert_eq!(
        back.header.length as usize,
        file.len() - HEADER_LEN - TRAILER_LEN
    );

    // A CYPHER3 block from plain data, and back.
    let mut block = Block::new(
        Kind::NAND_RAW,
        1,
        "bootloader",
        VERSION,
        BlockCipher::Cypher3,
        Vec::new(),
    )
    .unwrap();
    block.set_plain(b"LOADER  ").unwrap();
    assert_ne!(block.data, b"LOADER  ");
    assert_eq!(block.decode().unwrap(), b"LOADER  ");
    assert_eq!(block.padding.len(), 24);

    // A block that the stock files leave short of 32 bytes: the `version`
    // block of the nested ROM of 96.87.0.15, whose data is 16 bytes short.
    let mut rom = app_rom();
    rom.blocks[0].set_data(vec![7; 0xa0df0]);
    rom.blocks[0].padding.clear();
    rom.blocks[0].header.length = 0;
    let file = rom.encode().unwrap();
    assert_eq!(rom.blocks[0].header.total, 0xa0e70);
    assert_eq!(Rom::parse(&file).unwrap().blocks[0].data, vec![7; 0xa0df0]);
    let s = stream(&file, 3, 999);
    assert_eq!(s.header, rom.header);
    assert_eq!(s.blocks[0].1, vec![7; 0xa0df0]);
}

#[test]
fn reader_streams_what_parse_holds() {
    for mut rom in [app_rom(), file_rom()] {
        let file = rom.encode().unwrap();
        let owned = Rom::parse(&file).unwrap();
        for (trick, step) in [(usize::MAX, 1 << 20), (3, 1), (70_000, 333)] {
            let s = stream(&file, trick, step);
            assert_eq!(s.header, owned.header);
            assert_eq!(s.trailer, owned.trailer.len());
            for ((kind, stored, decoded), block) in s.blocks.iter().zip(&owned.blocks) {
                assert_eq!(*kind, block.header.kind);
                assert_eq!(stored, &block.data);
                assert_eq!(decoded, &block.decode().unwrap());
            }
        }
    }
}

#[test]
fn reader_nests() {
    let mut rom = file_rom();
    let file = rom.encode().unwrap();
    let mut reader = RomReader::new(&file[..]).unwrap();
    assert!(reader.nested().unwrap().is_none(), "no block yet");

    let version = reader.next_block().unwrap().unwrap();
    assert_eq!(version.name.to_string(), "version");
    assert!(reader.nested().unwrap().is_none(), "an ELF is no ROM");

    let app = reader.next_block().unwrap().unwrap();
    assert_eq!(app.name.to_string(), "app");
    assert_eq!(reader.peek().unwrap().len(), HEADER_LEN);
    let mut nested = reader.nested().unwrap().unwrap();
    let names: Vec<String> = std::iter::from_fn(|| nested.next_block().unwrap())
        .map(|h| h.name.to_string())
        .collect();
    assert_eq!(names, ["version", "rfs", "bootloader"]);
    drop(nested);
    assert!(reader.next_block().unwrap().is_none());
    assert_eq!(reader.finish().unwrap(), TRAILER_LEN);

    // Each nested block decodes to what the block built in memory holds.
    let mut app = app_rom();
    let app_file = app.encode().unwrap();
    let mut reader = RomReader::new(&app_file[..]).unwrap();
    while let Some(h) = reader.next_block().unwrap() {
        let decoded = drain(Decoded::new(&mut reader, &h).unwrap(), 4096).unwrap();
        assert_eq!(
            decoded,
            app.block(&h.name.to_string()).unwrap().decode().unwrap()
        );
    }
    assert_eq!(reader.finish().unwrap(), 0);
}

#[test]
fn corrupt_roms_are_refused() {
    let file = file_rom().encode().unwrap();
    let error = |file: &[u8]| Rom::parse(file).unwrap_err().to_string();

    let mut bad = file.clone();
    bad[0x20] = 0x61;
    assert!(
        error(&bad).starts_with("ROM header at 0x0: CRC "),
        "{}",
        error(&bad)
    );

    let mut bad = file.clone();
    bad[0x0c] = 4;
    reseal(&mut bad);
    assert_eq!(error(&bad), "ROM header at 0x0: crypto type 0x04");

    // A byte of the first block's data.
    let mut bad = file.clone();
    bad[HEADER_LEN + HEADER_LEN] ^= 0xff;
    assert!(
        error(&bad).starts_with("block version: checksum "),
        "{}",
        error(&bad)
    );
    let mut reader = RomReader::new(&bad[..]).unwrap();
    reader.next_block().unwrap().unwrap();
    let e = drain(&mut reader, 512).unwrap_err().to_string();
    assert!(e.starts_with("block version: checksum "), "{e}");

    // The first block says it holds more data than its padding leaves room
    // for.
    let h = file_rom().blocks[0].header.clone();
    let too_big = h.total - HEADER_LEN as u32 + 1;
    let mut first = [0u8; HEADER_LEN];
    first.copy_from_slice(&file[HEADER_LEN..HEADER_LEN + HEADER_LEN]);
    Cypher3::decrypt(&mut first, 0);
    first[0x14..0x18].copy_from_slice(&too_big.to_be_bytes());
    first[8..12].fill(0);
    let crc = Checksum::Crc32.of(&first);
    first[8..12].copy_from_slice(&crc.to_be_bytes());
    Cypher3::encrypt(&mut first, 0);
    let mut bad = file.clone();
    bad[HEADER_LEN..HEADER_LEN + HEADER_LEN].copy_from_slice(&first);
    let want = format!(
        "block version: {too_big:#x} bytes of data in {:#x} bytes, header included",
        h.total
    );
    assert_eq!(error(&bad), want);
    let mut reader = RomReader::new(&bad[..]).unwrap();
    assert_eq!(reader.next_block().unwrap_err().to_string(), want);

    // The ROM's blocks end inside a block header.
    let first = file_rom().blocks[0].header.total as usize;
    let mut bad = file.clone();
    bad[0x14..0x18].copy_from_slice(&((first + 0x10) as u32).to_be_bytes());
    reseal(&mut bad);
    assert_eq!(
        error(&bad),
        format!(
            "The ROM's blocks end at {:#x}, inside a block header",
            HEADER_LEN + first + 0x10
        )
    );
    let mut reader = RomReader::new(&bad[..]).unwrap();
    reader.next_block().unwrap().unwrap();
    assert_eq!(
        reader.next_block().unwrap_err().to_string(),
        format!(
            "The ROM's blocks end at {:#x}, inside a block header",
            HEADER_LEN + first + 0x10
        )
    );

    // The file ends inside the blocks.
    let short = &file[..file.len() - TRAILER_LEN - 1];
    assert_eq!(
        error(short),
        format!(
            "The file ends at {:#x}, inside the ROM's blocks",
            file.len() - TRAILER_LEN - 1
        )
    );
    let mut reader = RomReader::new(short).unwrap();
    reader.next_block().unwrap().unwrap();
    reader.next_block().unwrap().unwrap();
    let e = drain(&mut reader, 512).unwrap_err().to_string();
    assert_eq!(
        e,
        format!(
            "The file ends at {:#x}, inside a block",
            file.len() - TRAILER_LEN - 1
        )
    );
    assert!(
        RomReader::new(&file[..0x40]).unwrap_err().to_string()
            == "The file ends at 0x40, inside the ROM header"
    );
}

#[test]
fn checksum_kinds_round_trip() {
    let mut rom = app_rom();
    rom.blocks[0].header.checksum = Checksum::None;
    rom.blocks[0].set_data(vec![0x5a; 33]);
    rom.blocks[1].header.checksum = Checksum::Sum;
    rom.blocks[1].header.flags = 0x0100_0001;
    let file = rom.encode().unwrap();
    assert_eq!(rom.blocks[0].header.verify, 0);
    let sum = rom.blocks[1]
        .data
        .iter()
        .fold(0u32, |s, b| s.wrapping_add(u32::from(*b)));
    assert_eq!(rom.blocks[1].header.verify, sum);
    assert_eq!(Rom::parse(&file).unwrap(), rom);
    let s = stream(&file, 5, 7);
    assert_eq!(s.blocks[0].1, vec![0x5a; 33]);
    assert_eq!(s.blocks[1].1, rom.blocks[1].data);
}

#[test]
fn other_ciphers_are_kept_and_refused() {
    let mut rom = app_rom();
    rom.blocks[0].header.cipher = BlockCipher::from_u32(0x81);
    let file = rom.encode().unwrap();
    let back = Rom::parse(&file).unwrap();
    assert_eq!(back.blocks[0].header.cipher, BlockCipher::Other(0x81));
    let want = "block version: cipher 0x81, which this crate does not decode";
    assert_eq!(back.blocks[0].decode().unwrap_err().to_string(), want);
    assert_eq!(back.header.crypto, Crypto::Aes);
    let mut reader = RomReader::new(&file[..]).unwrap();
    let h = reader.next_block().unwrap().unwrap();
    assert_eq!(
        Decoded::new(&mut reader, &h).err().map(|e| e.to_string()),
        Some(want.to_string())
    );
}
