//! Yealink's `.rom` firmware files, as the stock updater of the T53, T53W,
//! T53C, T54, T54W, T57, and T57W takes them: the container and its blocks
//! ([`rom`]), the ciphers ([`cypher`]), the LZMA of blocks
//! ([`lzma`]), and the ciphered UBIFS of `rfs` ([`ubifs`]).
//! [`rom::Rom`] holds a file in memory, for the build host;
//! [`reader::RomReader`] streams one, for a phone; and [`rom::open`] reads
//! one in place, for a loader.
//!
//! # The file
//!
//! All integers are big-endian.  A file is a 0x80-byte ROM header, then
//! each block, then a trailer.  The crypto type at 0x0c of the ROM header
//! ciphers every block, header included, from its first byte; the ROM
//! header itself is plaintext.  Every stock file ROM has crypto type 3.
//!
//! ```text
//! ROM header
//! 0x00  magic         ad24ec0b
//! 0x04  header size   0x80
//! 0x08  header CRC32  of the header with this field zeroed
//! 0x0c  crypto type   3 CYPHER3; 0x83 the AES, in the nested ROM
//! 0x0d  signature     2 in the stock files, whose trailer is 0x200 bytes;
//!                     0 in the nested ROM, which has none
//! 0x0e  format        3
//! 0x10  flags         0x2a
//! 0x14  length        the bytes the blocks take
//! 0x18  verify        ffffffff
//! 0x1c  blocks        how many blocks follow
//! 0x20  device ID     the first number of the phone's hardware version;
//!                     0x60 for the T54W
//! 0x24  device name   16 bytes, NUL padded: T54W
//! 0x34  OEM name      16 bytes, NUL padded: NULL
//! 0x44  version       16 bytes, NUL padded, e.g., 96.87.0.20
//! 0x5c  hardware ID   2
//! 0x60  software ID   2
//! 0x64  device IDs    16 bytes: 61 5f 8e, then zeros
//!
//! Block
//! 0x00  header        0x80 bytes, below
//! 0x80  data          `length` bytes
//!       padding       zeros: most stock blocks are padded to a multiple of
//!                     32 bytes, header included
//!
//! Block header
//! 0x00  magic         eb9f56c9
//! 0x04  header size   0x80
//! 0x08  header CRC32  of the header with this field zeroed
//! 0x0e  format        1
//! 0x10  flags         0x100: byte 2, at 0x12, says what `verify` holds
//!                     (0 zero, 1 CRC-32, 2 the sum of the bytes)
//! 0x14  length        the data, without the padding
//! 0x18  total         the header, the data, and the padding
//! 0x1c  verify        the checksum of the data as stored, through its cipher
//! 0x20  type          2 tool, 3 file, 4 nand_raw, 5 nand_oob, 6 nor_raw,
//!                     7 script, 8 execute, 9 emmc_raw (1 bin: refused)
//! 0x24  id
//! 0x28  name          16 bytes, NUL padded
//! 0x38  version       16 bytes, NUL padded
//! 0x50  cipher        0 none, 1 LZMA, 3 CYPHER3: what the data went through
//!                     before the ROM's crypto type
//! ```
//!
//! # What the stock installer checks
//!
//! `libupgrade.so` of the stock firmware checks the size, the CRC, and the
//! magic of the ROM header; then that the device ID at 0x20, or any of the
//! 16 bytes at 0x64, is the phone's; that the OEM name is the phone's
//! (`NULL`); that the version differs from the installed one; and that the
//! hardware and software IDs are at least the phone's.  Each block then
//! needs the size, the CRC, and the magic of its header in order, a matching
//! `verify`, and a type the installer takes, which 1 and anything above 9
//! are not.  The installer does not read the trailer, the field at 0x18,
//! the block count, or the device name, and it does not compare versions in
//! order: a lower version installs.  A block whose version equals the
//! installed module of the same name is dropped, except the `tool` block,
//! which always runs with the file.
//!
//! # The stock file
//!
//! Yealink's 96.87.0.20 file holds two blocks:
//!
//! | Block | Type | ID | Version | Cipher | Holds |
//! |---|---|---|---|---|---|
//! | `version` | tool | 0 | 96.0.0.10 | none | An ARM ELF, which runs as root |
//! | `app` | nand_oob | 10 | 96.87.0.20 | none | A ROM of its own |
//!
//! The nested ROM has the same header, with crypto type 0x83 and no
//! trailer, and three blocks:
//!
//! | Block | Type | ID | Version | Cipher | Holds |
//! |---|---|---|---|---|---|
//! | `version` | tool | 0 | 96.0.0.10 | none | The second-stage updater, an ARM ELF |
//! | `rfs` | nand_raw | 8 | 96.87.0.20 | LZMA | A UBI image |
//! | `bootloader` | nand_raw | 1 | 96.1.1.11 | CYPHER3 | Rockchip's `LOADER` image |
//!
//! # Building a file
//!
//! A tool that installs the rest of the file, and the ROM it installs in an
//! `app` block:
//!
//! ```
//! use opendeskphone_yealink_image::{Block, BlockCipher, Header, Kind, Rom, TRAILER_LEN};
//!
//! # fn main() -> Result<(), opendeskphone_yealink_image::Error> {
//! let app = Rom {
//!     header: Header::t5x_app("96.87.0.21")?,
//!     blocks: vec![Block::encoded(
//!         Kind::NAND_RAW,
//!         8,
//!         "rfs",
//!         "96.87.0.21",
//!         BlockCipher::Lzma,
//!         b"a UBI image",
//!     )?],
//!     trailer: Vec::new(),
//! }
//! .encode()?;
//! let mut rom = Rom {
//!     header: Header::t5x("96.87.0.21")?,
//!     blocks: vec![
//!         Block::new(Kind::TOOL, 0, "version", "96.0.0.10", BlockCipher::None, b"ELF".to_vec())?,
//!         Block::new(Kind::NAND_OOB, 10, "app", "96.87.0.21", BlockCipher::None, app)?,
//!     ],
//!     trailer: vec![0; TRAILER_LEN],
//! };
//! let file = rom.encode()?;
//! assert_eq!(Rom::parse(&file)?, rom);
//! # Ok(())
//! # }
//! ```
//!
//! # Reading one on a phone
//!
//! The same file, streamed in the memory of a chunk:
//!
//! ```
//! use opendeskphone_yealink_image::reader::{Decoded, RomReader};
//!
//! # fn main() -> Result<(), opendeskphone_yealink_image::Error> {
//! # let file = {
//! #     use opendeskphone_yealink_image::{Block, BlockCipher, Header, Kind, Rom};
//! #     Rom {
//! #         header: Header::t5x("96.87.0.21")?,
//! #         blocks: vec![Block::new(
//! #             Kind::TOOL,
//! #             0,
//! #             "version",
//! #             "96.0.0.10",
//! #             BlockCipher::None,
//! #             b"ELF".to_vec(),
//! #         )?],
//! #         trailer: Vec::new(),
//! #     }
//! #     .encode()?
//! # };
//! let mut reader = RomReader::new(file.as_slice())?;
//! assert_eq!(reader.header().version.to_string(), "96.87.0.21");
//! while let Some(block) = reader.next_block()? {
//!     let mut plain = Decoded::new(&mut reader, &block)?;
//!     // Write `plain` where the block belongs, here to nowhere.
//!     std::io::copy(&mut plain, &mut std::io::sink())?;
//! }
//! assert_eq!(reader.finish()?, 0);
//! # Ok(())
//! # }
//! ```

#![no_std]

extern crate alloc;
#[cfg(any(test, feature = "std"))]
extern crate std;

pub mod cypher;
pub mod lzma;
#[cfg(feature = "std")]
pub mod reader;
pub mod rom;
pub mod ubifs;

pub use rom::{
    BLOCK_ALIGN, Block, BlockCipher, BlockHeader, Checksum, Digest, Error, HEADER_LEN, Header,
    Kind, Part, Rom, TRAILER_LEN, Text, open,
};
