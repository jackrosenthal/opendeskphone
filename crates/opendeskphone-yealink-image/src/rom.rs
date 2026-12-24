//! The ROM container: the header, the blocks, and a whole file in memory
//! ([`Rom`]).

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt;

use crate::cypher::{Crypto, Cypher3};
use crate::lzma;

/// The length of the ROM header and of every block header.
pub const HEADER_LEN: usize = 0x80;
pub const ROM_MAGIC: u32 = 0xad24_ec0b;
pub const BLOCK_MAGIC: u32 = 0xeb9f_56c9;
/// What a block built here is padded to, header included: a multiple of
/// this many bytes, as most stock blocks are.
pub const BLOCK_ALIGN: usize = 32;
/// The stock file ROMs end with this many bytes after the last block.
pub const TRAILER_LEN: usize = 0x200;
const TEXT_LEN: usize = 16;
/// Byte 2 of a block's flags (bits 8 thru 15), which names its checksum kind.
const CHECKSUM_BITS: u32 = 0x0000_ff00;

pub(crate) const CRC32: crc::Crc<u32> = crc::Crc::<u32>::new(&crc::CRC_32_ISO_HDLC);

/// What went wrong in a file, or in building one.  A header's errors say
/// where the header is and of what kind: a "ROM" header or a "block" header.
#[derive(Debug)]
pub enum Error {
    /// `what`, "The file ends" or "The ROM's blocks end", at `at`, inside
    /// `inside`.
    Eof {
        what: &'static str,
        at: usize,
        inside: &'static str,
    },
    /// A header says it is `found` bytes long.
    HeaderSize {
        at: usize,
        what: &'static str,
        found: u32,
    },
    /// A header's magic is `found`, not the one its kind has.
    Magic {
        at: usize,
        what: &'static str,
        found: u32,
        want: u32,
    },
    HeaderCrc {
        at: usize,
        what: &'static str,
        stored: u32,
        computed: u32,
    },
    /// A header's format is `found`.
    Format {
        at: usize,
        what: &'static str,
        found: u16,
        want: u16,
    },
    /// The crypto type of the ROM header is `found`.
    Crypto { at: usize, found: u8 },
    /// Byte 2 of a block header's flags, which names the checksum, is `found`.
    ChecksumKind { at: usize, found: u8 },
    /// The block says it holds `length` bytes of data in `total` bytes,
    /// header included.
    BlockLayout { name: Text, length: u32, total: u32 },
    /// Under the AES, a block has to take a multiple of 16 bytes, not `total`.
    Unaligned { name: Text, total: u32 },
    /// A cipher was asked for `len` bytes at `at` that are not whole AES
    /// blocks.
    AesBlocks { at: usize, len: usize },
    /// The ROM header's block count, and how many blocks there are.
    BlockCount { declared: u32, found: usize },
    /// A block's `verify`, and the checksum of its data.
    DataChecksum {
        name: Text,
        stored: u32,
        computed: u32,
    },
    /// A block's cipher, which this crate does not decode.
    Cipher { name: Text, cipher: BlockCipher },
    /// A name or a version, and how many bytes it is.
    Text { text: String, len: usize },
    /// A block's LZMA stream could not be decoded.
    Lzma(String),
    /// `what` is wrong at `at` in a logical erase block of UBIFS.
    Ubifs { at: usize, what: &'static str },
    #[cfg(feature = "std")]
    Io(std::io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Eof { what, at, inside } => {
                write!(f, "{what} at {at:#x}, inside {inside}")
            }
            Error::HeaderSize { at, what, found } => {
                write!(
                    f,
                    "{what} header at {at:#x}: size {found:#x}, not {HEADER_LEN:#x}"
                )
            }
            Error::Magic {
                at,
                what,
                found,
                want,
            } => write!(
                f,
                "{what} header at {at:#x}: magic {found:#010x}, not {want:#010x}"
            ),
            Error::HeaderCrc {
                at,
                what,
                stored,
                computed,
            } => write!(
                f,
                "{what} header at {at:#x}: CRC {stored:#010x}, computed {computed:#010x}"
            ),
            Error::Format {
                at,
                what,
                found,
                want,
            } => {
                write!(f, "{what} header at {at:#x}: format {found}, not {want}")
            }
            Error::Crypto { at, found } => {
                write!(f, "ROM header at {at:#x}: crypto type {found:#04x}")
            }
            Error::ChecksumKind { at, found } => write!(
                f,
                "block header at {at:#x}: flags name the checksum kind {found}"
            ),
            Error::BlockLayout {
                name,
                length,
                total,
            } => write!(
                f,
                "block {name}: {length:#x} bytes of data in {total:#x} bytes, header included"
            ),
            Error::Unaligned { name, total } => write!(
                f,
                "block {name} takes {total:#x} bytes; under the AES a block takes a multiple of 16"
            ),
            Error::AesBlocks { at, len } => {
                write!(
                    f,
                    "{len:#x} bytes at {at:#x} are not whole AES blocks of 16 bytes"
                )
            }
            Error::BlockCount { declared, found } => {
                write!(
                    f,
                    "the ROM header counts {declared} blocks; the file holds {found}"
                )
            }
            Error::DataChecksum {
                name,
                stored,
                computed,
            } => write!(
                f,
                "block {name}: checksum {stored:#010x}, computed {computed:#010x}"
            ),
            Error::Cipher { name, cipher } => write!(
                f,
                "block {name}: cipher {cipher}, which this crate does not decode"
            ),
            Error::Text { text, len } => write!(
                f,
                "{text:?} is {len} bytes; a name or a version takes at most {}",
                TEXT_LEN - 1
            ),
            Error::Lzma(why) => write!(f, "LZMA: {why}"),
            Error::Ubifs { at, what } => write!(f, "UBIFS at {at:#x}: {what}"),
            #[cfg(feature = "std")]
            Error::Io(e) => write!(f, "{e}"),
        }
    }
}

#[cfg(feature = "std")]
impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(e) => Some(e),
            _ => None,
        }
    }
}

#[cfg(feature = "std")]
impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

/// A name or a version: 16 bytes, NUL terminated and NUL padded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Text([u8; TEXT_LEN]);

impl Text {
    /// `s`, which takes at most 15 bytes, so that a NUL ends it.
    pub fn new(s: &str) -> Result<Text, Error> {
        let len = s.len();
        if len > TEXT_LEN - 1 {
            return Err(Error::Text {
                text: s.into(),
                len,
            });
        }
        let mut t = [0; TEXT_LEN];
        t[..len].copy_from_slice(s.as_bytes());
        Ok(Text(t))
    }

    /// The bytes up to the first NUL.
    pub fn as_bytes(&self) -> &[u8] {
        let end = self.0.iter().position(|&b| b == 0).unwrap_or(TEXT_LEN);
        &self.0[..end]
    }

    /// Whether the text is `s`.
    pub fn is(&self, s: &str) -> bool {
        self.as_bytes() == s.as_bytes()
    }
}

impl fmt::Display for Text {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&String::from_utf8_lossy(self.as_bytes()))
    }
}

/// A block's type: what the stock installer does with the block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Kind(u32);

impl Kind {
    pub const NONE: Kind = Kind(0);
    /// The stock installer refuses a block of this type.
    pub const BIN: Kind = Kind(1);
    /// The program that installs the rest of the file; it always runs.
    pub const TOOL: Kind = Kind(2);
    pub const FILE: Kind = Kind(3);
    pub const NAND_RAW: Kind = Kind(4);
    pub const NAND_OOB: Kind = Kind(5);
    pub const NOR_RAW: Kind = Kind(6);
    pub const SCRIPT: Kind = Kind(7);
    pub const EXECUTE: Kind = Kind(8);
    pub const EMMC_RAW: Kind = Kind(9);
    const ALL: [Kind; 10] = [
        Kind::NONE,
        Kind::BIN,
        Kind::TOOL,
        Kind::FILE,
        Kind::NAND_RAW,
        Kind::NAND_OOB,
        Kind::NOR_RAW,
        Kind::SCRIPT,
        Kind::EXECUTE,
        Kind::EMMC_RAW,
    ];

    pub fn name(self) -> Option<&'static str> {
        Some(match self {
            Kind::NONE => "none",
            Kind::BIN => "bin",
            Kind::TOOL => "tool",
            Kind::FILE => "file",
            Kind::NAND_RAW => "nand_raw",
            Kind::NAND_OOB => "nand_oob",
            Kind::NOR_RAW => "nor_raw",
            Kind::SCRIPT => "script",
            Kind::EXECUTE => "execute",
            Kind::EMMC_RAW => "emmc_raw",
            _ => return None,
        })
    }

    pub fn from_name(name: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.name() == Some(name))
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.name() {
            Some(name) => f.write_str(name),
            None => write!(f, "type {:#x}", self.0),
        }
    }
}

/// A block's cipher: what its data went through before the ROM's crypto
/// type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockCipher {
    None,
    /// An LZMA stream.
    Lzma,
    Cypher3,
    /// A value no stock file of these models has.
    Other(u32),
}

impl BlockCipher {
    pub fn from_u32(found: u32) -> BlockCipher {
        match found {
            0 => BlockCipher::None,
            1 => BlockCipher::Lzma,
            3 => BlockCipher::Cypher3,
            other => BlockCipher::Other(other),
        }
    }

    pub fn name(self) -> Option<&'static str> {
        Some(match self {
            BlockCipher::None => "none",
            BlockCipher::Lzma => "lzma",
            BlockCipher::Cypher3 => "cypher3",
            BlockCipher::Other(_) => return None,
        })
    }

    fn to_u32(self) -> u32 {
        match self {
            BlockCipher::None => 0,
            BlockCipher::Lzma => 1,
            BlockCipher::Cypher3 => 3,
            BlockCipher::Other(n) => n,
        }
    }
}

impl fmt::Display for BlockCipher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.name(), self) {
            (Some(name), _) => f.write_str(name),
            (None, BlockCipher::Other(n)) => write!(f, "{n:#x}"),
            _ => unreachable!(),
        }
    }
}

/// What a block's `verify` holds, as byte 2 of its flags says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Checksum {
    /// Zero.
    None,
    Crc32,
    /// The sum of the bytes, as a 32-bit integer.
    Sum,
}

impl Checksum {
    fn from_u8(found: u8) -> Option<Checksum> {
        match found {
            0 => Some(Checksum::None),
            1 => Some(Checksum::Crc32),
            2 => Some(Checksum::Sum),
            _ => None,
        }
    }

    fn to_u8(self) -> u8 {
        match self {
            Checksum::None => 0,
            Checksum::Crc32 => 1,
            Checksum::Sum => 2,
        }
    }

    pub fn of(self, data: &[u8]) -> u32 {
        let mut digest = self.digest();
        digest.update(data);
        digest.finalize()
    }

    /// An accumulator, for data that arrives in parts.
    pub fn digest(self) -> Digest {
        match self {
            Checksum::None => Digest::Zero,
            Checksum::Crc32 => Digest::Crc(CRC32.digest()),
            Checksum::Sum => Digest::Sum(0),
        }
    }
}

/// A [`Checksum`] in the making.
pub enum Digest {
    Zero,
    Crc(crc::Digest<'static, u32>),
    Sum(u32),
}

impl Digest {
    pub fn update(&mut self, data: &[u8]) {
        match self {
            Digest::Zero => {}
            Digest::Crc(d) => d.update(data),
            Digest::Sum(sum) => *sum = data.iter().fold(*sum, |s, b| s.wrapping_add(u32::from(*b))),
        }
    }

    pub fn finalize(self) -> u32 {
        match self {
            Digest::Zero => 0,
            Digest::Crc(d) => d.finalize(),
            Digest::Sum(sum) => sum,
        }
    }
}

/// The ROM header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    /// The cipher of everything after the header.
    pub crypto: Crypto,
    /// Byte 0x0d: 2 in the stock files, whose trailer is 0x200 bytes; 0 in
    /// the nested ROM, which has no trailer.
    pub signature: u8,
    /// Bytes 0x0e..0x10: 3, or 2 in the plain copy that the stock updater
    /// hands to the file's `tool` block.
    pub format: u16,
    /// Bytes 0x10..0x14: 0x2a in the stock files.  The stock installer
    /// skips its OEM check with bit 16 set, and its version check with bit 17.
    pub flags: u32,
    /// The bytes the blocks take: as read, and recomputed by [`Rom::encode`].
    pub length: u32,
    /// Byte 0x18: 0xffffffff in the stock files.  The stock installer does
    /// not read it.
    pub verify: u32,
    /// How many blocks there are: as read, and recomputed by [`Rom::encode`].
    pub blocks: u32,
    /// Byte 0x20: the first number of the phone's hardware version.
    pub device_id: u32,
    pub device: Text,
    /// The stock installer refuses a file whose OEM differs from the phone's.
    pub oem: Text,
    /// The stock installer refuses a file whose version equals the installed one.
    pub version: Text,
    reserved_a: [u8; 8],
    /// Bytes 0x5c and 0x60: the stock installer refuses a file whose IDs
    /// are lower than the phone's.
    pub hardware_id: u32,
    pub software_id: u32,
    /// Bytes 0x64..0x74: the device IDs of other phones the stock installer
    /// accepts the file for.
    pub cids: [u8; TEXT_LEN],
    reserved_b: [u8; 12],
}

impl Header {
    /// The header of Yealink's 96.87.0.20 file, with `version`.  The device
    /// is the T54W (ID 0x60); the header also lists the ID of the T57W
    /// (0x61), of the T53 and the T53W (0x5f), and 0x8e.
    pub fn t5x(version: &str) -> Result<Header, Error> {
        let mut cids = [0; TEXT_LEN];
        cids[..3].copy_from_slice(&[0x61, 0x5f, 0x8e]);
        Ok(Header {
            crypto: Crypto::Cypher3,
            signature: 2,
            format: 3,
            flags: 0x2a,
            length: 0,
            verify: u32::MAX,
            blocks: 0,
            device_id: 0x60,
            device: Text::new("T54W")?,
            oem: Text::new("NULL")?,
            version: Text::new(version)?,
            reserved_a: [0; 8],
            hardware_id: 2,
            software_id: 2,
            cids,
            reserved_b: [0; 12],
        })
    }

    /// [`Header::t5x`] for the ROM that goes in an `app` block: under the
    /// AES, without a trailer.
    pub fn t5x_app(version: &str) -> Result<Header, Error> {
        let mut h = Header::t5x(version)?;
        h.crypto = Crypto::Aes;
        h.signature = 0;
        Ok(h)
    }

    /// Whether the file is for a phone with this device ID, as stock's
    /// updater checks.  0 stands for no device.
    pub fn is_for(&self, device_id: u8) -> bool {
        device_id != 0 && (self.device_id == u32::from(device_id) || self.cids.contains(&device_id))
    }

    /// Checks and parses the header at `at`.
    pub fn parse(b: &[u8], at: usize) -> Result<Header, Error> {
        let h: [u8; HEADER_LEN] = b
            .get(..HEADER_LEN)
            .ok_or(Error::Eof {
                what: "The file ends",
                at: at + b.len(),
                inside: "the ROM header",
            })?
            .try_into()
            .unwrap();
        check_common(&h, ROM_MAGIC, at, "ROM")?;
        let format = u16::from_be_bytes([h[0x0e], h[0x0f]]);
        if !matches!(format, 2 | 3) {
            return Err(Error::Format {
                at,
                what: "ROM",
                found: format,
                want: 3,
            });
        }
        Ok(Header {
            crypto: Crypto::from_u8(h[0x0c]).ok_or(Error::Crypto { at, found: h[0x0c] })?,
            signature: h[0x0d],
            format,
            flags: be(&h, 0x10),
            length: be(&h, 0x14),
            verify: be(&h, 0x18),
            blocks: be(&h, 0x1c),
            device_id: be(&h, 0x20),
            device: Text(h[0x24..0x34].try_into().unwrap()),
            oem: Text(h[0x34..0x44].try_into().unwrap()),
            version: Text(h[0x44..0x54].try_into().unwrap()),
            reserved_a: h[0x54..0x5c].try_into().unwrap(),
            hardware_id: be(&h, 0x5c),
            software_id: be(&h, 0x60),
            cids: h[0x64..0x74].try_into().unwrap(),
            reserved_b: h[0x74..0x80].try_into().unwrap(),
        })
    }

    fn to_bytes(&self) -> [u8; HEADER_LEN] {
        let mut h = [0u8; HEADER_LEN];
        h[..4].copy_from_slice(&ROM_MAGIC.to_be_bytes());
        h[4..8].copy_from_slice(&(HEADER_LEN as u32).to_be_bytes());
        h[0x0c] = self.crypto.to_u8();
        h[0x0d] = self.signature;
        h[0x0e..0x10].copy_from_slice(&self.format.to_be_bytes());
        for (at, v) in [
            (0x10, self.flags),
            (0x14, self.length),
            (0x18, self.verify),
            (0x1c, self.blocks),
            (0x20, self.device_id),
            (0x5c, self.hardware_id),
            (0x60, self.software_id),
        ] {
            h[at..at + 4].copy_from_slice(&v.to_be_bytes());
        }
        h[0x24..0x34].copy_from_slice(&self.device.0);
        h[0x34..0x44].copy_from_slice(&self.oem.0);
        h[0x44..0x54].copy_from_slice(&self.version.0);
        h[0x54..0x5c].copy_from_slice(&self.reserved_a);
        h[0x64..0x74].copy_from_slice(&self.cids);
        h[0x74..0x80].copy_from_slice(&self.reserved_b);
        seal(&mut h);
        h
    }
}

/// A block's header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockHeader {
    /// Bytes 0x0c and 0x0d: zero in every stock block.
    reserved_a: [u8; 2],
    /// Bytes 0x0e..0x10: 1.
    pub format: u16,
    /// Bytes 0x10, 0x11, and 0x13 of the flags, with byte 2 zeroed: zero in
    /// every stock block.  Byte 2 is [`Self::checksum`].
    pub flags: u32,
    pub checksum: Checksum,
    /// As read: the data's length, the bytes the block takes with its header
    /// and padding, and the stored checksum.  A [`Block`] computes all three
    /// of its own when it changes.
    pub length: u32,
    pub total: u32,
    pub verify: u32,
    pub kind: Kind,
    pub id: u32,
    pub name: Text,
    pub version: Text,
    /// Bytes 0x48..0x50: the stock blocks with a cipher hold its value in
    /// the last byte.
    reserved_b: [u8; 8],
    pub cipher: BlockCipher,
    /// Byte 0x54: zero in every stock block.
    pub raw_or_file: u32,
    reserved_c: [u8; 40],
}

impl BlockHeader {
    /// A block header for a block with a CRC-32 of its data, as every stock
    /// block has.
    pub fn new(
        kind: Kind,
        id: u32,
        name: &str,
        version: &str,
        cipher: BlockCipher,
    ) -> Result<BlockHeader, Error> {
        Ok(BlockHeader {
            reserved_a: [0; 2],
            format: 1,
            flags: 0,
            checksum: Checksum::Crc32,
            length: 0,
            total: 0,
            verify: 0,
            kind,
            id,
            name: Text::new(name)?,
            version: Text::new(version)?,
            reserved_b: [0; 8],
            cipher,
            raw_or_file: 0,
            reserved_c: [0; 40],
        })
    }

    /// Checks and parses the header at `at`.
    pub fn parse(b: &[u8], at: usize) -> Result<BlockHeader, Error> {
        let h: [u8; HEADER_LEN] = b
            .get(..HEADER_LEN)
            .ok_or(Error::Eof {
                what: "The file ends",
                at: at + b.len(),
                inside: "a block header",
            })?
            .try_into()
            .unwrap();
        check_common(&h, BLOCK_MAGIC, at, "block")?;
        let format = u16::from_be_bytes([h[0x0e], h[0x0f]]);
        if format != 1 {
            return Err(Error::Format {
                at,
                what: "block",
                found: format,
                want: 1,
            });
        }
        Ok(BlockHeader {
            reserved_a: [h[0x0c], h[0x0d]],
            format,
            flags: be(&h, 0x10) & !CHECKSUM_BITS,
            checksum: Checksum::from_u8(h[0x12])
                .ok_or(Error::ChecksumKind { at, found: h[0x12] })?,
            length: be(&h, 0x14),
            total: be(&h, 0x18),
            verify: be(&h, 0x1c),
            kind: Kind(be(&h, 0x20)),
            id: be(&h, 0x24),
            name: Text(h[0x28..0x38].try_into().unwrap()),
            version: Text(h[0x38..0x48].try_into().unwrap()),
            reserved_b: h[0x48..0x50].try_into().unwrap(),
            cipher: BlockCipher::from_u32(be(&h, 0x50)),
            raw_or_file: be(&h, 0x54),
            reserved_c: h[0x58..0x80].try_into().unwrap(),
        })
    }

    fn to_bytes(&self) -> [u8; HEADER_LEN] {
        let mut h = [0u8; HEADER_LEN];
        h[..4].copy_from_slice(&BLOCK_MAGIC.to_be_bytes());
        h[4..8].copy_from_slice(&(HEADER_LEN as u32).to_be_bytes());
        h[0x0c..0x0e].copy_from_slice(&self.reserved_a);
        h[0x0e..0x10].copy_from_slice(&self.format.to_be_bytes());
        let checksum = u32::from(self.checksum.to_u8());
        for (at, v) in [
            (0x10, self.flags | (checksum << 8)),
            (0x14, self.length),
            (0x18, self.total),
            (0x1c, self.verify),
            (0x20, self.kind.0),
            (0x24, self.id),
        ] {
            h[at..at + 4].copy_from_slice(&v.to_be_bytes());
        }
        h[0x28..0x38].copy_from_slice(&self.name.0);
        h[0x38..0x48].copy_from_slice(&self.version.0);
        h[0x48..0x50].copy_from_slice(&self.reserved_b);
        h[0x50..0x54].copy_from_slice(&self.cipher.to_u32().to_be_bytes());
        h[0x54..0x58].copy_from_slice(&self.raw_or_file.to_be_bytes());
        h[0x58..0x80].copy_from_slice(&self.reserved_c);
        seal(&mut h);
        h
    }
}

/// A block: its header, its data, and its padding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    pub header: BlockHeader,
    /// The data as the block stores it: through its cipher.
    pub data: Vec<u8>,
    /// What follows the data: zeros in the stock files, which pad most
    /// blocks to a multiple of [`BLOCK_ALIGN`] bytes, header included.
    pub padding: Vec<u8>,
}

impl Block {
    /// A block that stores `data` as it is, padded with zeros to a multiple
    /// of [`BLOCK_ALIGN`] bytes.
    pub fn new(
        kind: Kind,
        id: u32,
        name: &str,
        version: &str,
        cipher: BlockCipher,
        data: Vec<u8>,
    ) -> Result<Block, Error> {
        let padding = vec![0; pad_len(data.len())];
        let mut block = Block {
            header: BlockHeader::new(kind, id, name, version, cipher)?,
            data,
            padding,
        };
        block.refresh();
        Ok(block)
    }

    /// A block that stores `plain` through `cipher`.
    #[cfg(feature = "std")]
    pub fn encoded(
        kind: Kind,
        id: u32,
        name: &str,
        version: &str,
        cipher: BlockCipher,
        plain: &[u8],
    ) -> Result<Block, Error> {
        let mut block = Block::new(kind, id, name, version, cipher, Vec::new())?;
        block.set_plain(plain)?;
        Ok(block)
    }

    /// The data through its cipher: LZMA-decompressed or CYPHER3-decoded.
    pub fn decode(&self) -> Result<Vec<u8>, Error> {
        match self.header.cipher {
            BlockCipher::None => Ok(self.data.clone()),
            BlockCipher::Cypher3 => {
                let mut data = self.data.clone();
                Cypher3::decrypt(&mut data, 0);
                Ok(data)
            }
            BlockCipher::Lzma => lzma::decompress(&self.data),
            cipher => Err(Error::Cipher {
                name: self.header.name,
                cipher,
            }),
        }
    }

    /// Stores `data` as it is, padded with zeros to a multiple of
    /// [`BLOCK_ALIGN`] bytes.
    pub fn set_data(&mut self, data: Vec<u8>) {
        self.padding = vec![0; pad_len(data.len())];
        self.data = data;
        self.refresh();
    }

    /// Stores `plain` through the block's cipher, as [`Block::encoded`] does.
    #[cfg(feature = "std")]
    pub fn set_plain(&mut self, plain: &[u8]) -> Result<(), Error> {
        let data = match self.header.cipher {
            BlockCipher::None => plain.to_vec(),
            BlockCipher::Cypher3 => {
                let mut data = plain.to_vec();
                Cypher3::encrypt(&mut data, 0);
                data
            }
            BlockCipher::Lzma => lzma::compress(plain)?,
            cipher => {
                return Err(Error::Cipher {
                    name: self.header.name,
                    cipher,
                });
            }
        };
        self.set_data(data);
        Ok(())
    }

    /// Brings the header's `length`, `total`, and `verify` up to date.
    fn refresh(&mut self) {
        (self.header.length, self.header.total, self.header.verify) = self.derived();
    }

    fn derived(&self) -> (u32, u32, u32) {
        (
            self.data.len() as u32,
            (HEADER_LEN + self.data.len() + self.padding.len()) as u32,
            self.header.checksum.of(&self.data),
        )
    }
}

/// The padding that aligns `len` bytes to [`BLOCK_ALIGN`].
fn pad_len(len: usize) -> usize {
    (BLOCK_ALIGN - len % BLOCK_ALIGN) % BLOCK_ALIGN
}

/// A ROM: the header, the blocks, and what follows them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rom {
    pub header: Header,
    pub blocks: Vec<Block>,
    /// What follows the last block: a signature of 0x200 bytes in the stock
    /// files, which the stock installer does not read, and nothing in the
    /// nested ROM.
    pub trailer: Vec<u8>,
}

impl Rom {
    /// Whether `data` begins with the magic of a ROM.
    pub fn is_rom(data: &[u8]) -> bool {
        data.get(..4) == Some(&ROM_MAGIC.to_be_bytes())
    }

    /// Checks and parses the whole of `file`.
    pub fn parse(file: &[u8]) -> Result<Rom, Error> {
        let mut file = file.to_vec();
        let (header, parts) = open(&mut file, &mut || {})?;
        let blocks = parts
            .into_iter()
            .map(|p| Block {
                header: p.header,
                data: p.data.to_vec(),
                padding: p.padding.to_vec(),
            })
            .collect();
        let trailer = file[HEADER_LEN + header.length as usize..].to_vec();
        Ok(Rom {
            header,
            blocks,
            trailer,
        })
    }

    /// The file, with every length and CRC computed from the blocks: the
    /// headers of the blocks and of the ROM end up saying what the file
    /// holds.
    pub fn encode(&mut self) -> Result<Vec<u8>, Error> {
        let crypto = self.header.crypto;
        let mut body = Vec::new();
        for block in &mut self.blocks {
            block.refresh();
            let start = body.len();
            body.extend_from_slice(&block.header.to_bytes());
            crypto.encrypt(&mut body[start..], 0)?;
            body.extend_from_slice(&block.data);
            body.extend_from_slice(&block.padding);
            crypto.encrypt(&mut body[start + HEADER_LEN..], HEADER_LEN)?;
        }
        self.header.length = body.len() as u32;
        self.header.blocks = self.blocks.len() as u32;
        let mut file = self.header.to_bytes().to_vec();
        file.extend_from_slice(&body);
        file.extend_from_slice(&self.trailer);
        Ok(file)
    }

    pub fn block(&self, name: &str) -> Option<&Block> {
        self.blocks.iter().find(|b| b.header.name.is(name))
    }

    pub fn block_mut(&mut self, name: &str) -> Option<&mut Block> {
        self.blocks.iter_mut().find(|b| b.header.name.is(name))
    }
}

/// A block of a ROM in memory, decrypted, and still through its cipher.
pub struct Part<'a> {
    pub header: BlockHeader,
    pub data: &'a mut [u8],
    pub padding: &'a [u8],
}

/// The bytes that [`open`] handles between two ticks: whole blocks of every
/// cipher.
const TICK: usize = 1 << 16;

/// Checks the whole of `file` and decrypts the blocks in place, for a phone
/// without the RAM for a copy.  Calls `tick` often.
pub fn open<'a>(
    file: &'a mut [u8],
    tick: &mut dyn FnMut(),
) -> Result<(Header, Vec<Part<'a>>), Error> {
    let header = Header::parse(file, 0)?;
    let len = file.len();
    let end = HEADER_LEN.checked_add(header.length as usize);
    let mut body = end
        .and_then(|end| file.get_mut(HEADER_LEN..end))
        .ok_or(Error::Eof {
            what: "The file ends",
            at: len,
            inside: "the ROM's blocks",
        })?;
    let mut parts = Vec::new();
    let mut at = HEADER_LEN;
    while !body.is_empty() {
        if body.len() < HEADER_LEN {
            return Err(Error::Eof {
                what: "The ROM's blocks end",
                at: HEADER_LEN + header.length as usize,
                inside: "a block header",
            });
        }
        header.crypto.decrypt(&mut body[..HEADER_LEN], 0)?;
        let h = BlockHeader::parse(body, at)?;
        let total = h.total as usize;
        if total < HEADER_LEN || total > body.len() || h.length as usize > total - HEADER_LEN {
            return Err(Error::BlockLayout {
                name: h.name,
                length: h.length,
                total: h.total,
            });
        }
        if header.crypto == Crypto::Aes && !total.is_multiple_of(16) {
            return Err(Error::Unaligned {
                name: h.name,
                total: h.total,
            });
        }
        let (block, rest) = body.split_at_mut(total);
        let block = &mut block[HEADER_LEN..];
        let len = h.length as usize;
        let mut digest = h.checksum.digest();
        for (i, chunk) in block.chunks_mut(TICK).enumerate() {
            let at = i * TICK;
            header.crypto.decrypt(chunk, HEADER_LEN + at)?;
            digest.update(&chunk[..len.saturating_sub(at).min(chunk.len())]);
            tick();
        }
        let (data, padding) = block.split_at_mut(len);
        let computed = digest.finalize();
        if computed != h.verify {
            return Err(Error::DataChecksum {
                name: h.name,
                stored: h.verify,
                computed,
            });
        }
        parts.push(Part {
            header: h,
            data,
            padding,
        });
        at += total;
        body = rest;
    }
    if header.blocks as usize != parts.len() {
        return Err(Error::BlockCount {
            declared: header.blocks,
            found: parts.len(),
        });
    }
    Ok((header, parts))
}

/// Whether the block header at `at` ends a ROM that stock's updater passes
/// through a FIFO.  Such a header lacks the format of the others, and holds
/// arbitrary bytes from 0x58 on.
#[cfg_attr(not(feature = "std"), allow(dead_code))]
pub(crate) fn is_end_record(b: &[u8], at: usize) -> Result<bool, Error> {
    let h = b[..HEADER_LEN].try_into().unwrap();
    check_common(h, BLOCK_MAGIC, at, "block")?;
    Ok(be(h, 0x18) == 0)
}

/// The fields the ROM header and the block headers share: the size, the
/// magic, and the CRC.
fn check_common(
    h: &[u8; HEADER_LEN],
    magic: u32,
    at: usize,
    what: &'static str,
) -> Result<(), Error> {
    let size = be(h, 4);
    if size != HEADER_LEN as u32 {
        return Err(Error::HeaderSize {
            at,
            what,
            found: size,
        });
    }
    let found = be(h, 0);
    if found != magic {
        return Err(Error::Magic {
            at,
            what,
            found,
            want: magic,
        });
    }
    let mut zeroed = *h;
    zeroed[8..12].fill(0);
    let computed = CRC32.checksum(&zeroed);
    if computed != be(h, 8) {
        return Err(Error::HeaderCrc {
            at,
            what,
            stored: be(h, 8),
            computed,
        });
    }
    Ok(())
}

/// Writes the CRC of the header into it.
fn seal(h: &mut [u8; HEADER_LEN]) {
    h[8..12].fill(0);
    let crc = CRC32.checksum(h);
    h[8..12].copy_from_slice(&crc.to_be_bytes());
}

fn be(h: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(h[at..at + 4].try_into().unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;

    fn resealed(mut h: [u8; HEADER_LEN], at: usize, bytes: &[u8]) -> [u8; HEADER_LEN] {
        h[at..at + bytes.len()].copy_from_slice(bytes);
        seal(&mut h);
        h
    }

    #[test]
    fn text_fits_fifteen_bytes() {
        let t = Text::new("T54W").unwrap();
        assert_eq!(t.as_bytes(), b"T54W");
        assert_eq!(t.to_string(), "T54W");
        assert!(t.is("T54W") && !t.is("T53W"));
        assert_eq!(
            Text::new("0123456789abcdef").unwrap_err().to_string(),
            r#""0123456789abcdef" is 16 bytes; a name or a version takes at most 15"#
        );
        Text::new("0123456789abcde").unwrap();
        // As read: anything, up to the first NUL.
        let mut raw = [0u8; TEXT_LEN];
        raw[..5].copy_from_slice(b"ab\0cd");
        assert_eq!(Text(raw).as_bytes(), b"ab");
        assert_eq!(Text([b'x'; 16]).as_bytes().len(), 16);
    }

    #[test]
    fn kinds_and_ciphers_by_name() {
        assert_eq!(Kind::from_name("nand_oob"), Some(Kind::NAND_OOB));
        assert_eq!(Kind::from_name("tool"), Some(Kind::TOOL));
        assert_eq!(Kind::from_name("firmware"), None);
        assert_eq!(Kind(10).to_string(), "type 0xa");
        assert_eq!(Kind(5).to_string(), "nand_oob");
        for n in [0, 1, 3] {
            assert!(BlockCipher::from_u32(n).name().is_some());
        }
        assert_eq!(BlockCipher::from_u32(0x80).to_string(), "0x80");
        assert_eq!(BlockCipher::from_u32(0x80).name(), None);
    }

    #[test]
    fn checksums() {
        let data = b"The quick brown fox jumps over the lazy dog";
        assert_eq!(Checksum::Crc32.of(data), 0x414f_a339);
        assert_eq!(Checksum::Sum.of(data), 0x0000_0fd9);
        assert_eq!(Checksum::None.of(data), 0);
        // In parts, as a reader sees it.
        let mut d = Checksum::Crc32.digest();
        d.update(&data[..10]);
        d.update(&data[10..]);
        assert_eq!(d.finalize(), 0x414f_a339);
        let mut d = Checksum::Sum.digest();
        d.update(&data[..5]);
        d.update(&data[5..]);
        assert_eq!(d.finalize(), 0x0fd9);
        let mut d = Checksum::None.digest();
        d.update(data);
        assert_eq!(d.finalize(), 0);
    }

    #[test]
    fn header_round_trips() {
        let h = Header::t5x("96.87.0.20").unwrap();
        assert_eq!(
            (h.device_id, h.device.to_string()),
            (0x60, "T54W".to_string())
        );
        assert_eq!(&h.cids[..3], &[0x61, 0x5f, 0x8e]);
        let bytes = h.to_bytes();
        assert_eq!(&bytes[..8], &[0xad, 0x24, 0xec, 0x0b, 0, 0, 0, 0x80]);
        assert_eq!(&bytes[0x0c..0x10], &[3, 2, 0, 3]);
        assert_eq!(Header::parse(&bytes, 0).unwrap(), h);

        let app = Header::t5x_app("96.87.0.20").unwrap();
        assert_eq!((app.crypto, app.signature), (Crypto::Aes, 0));
        assert_eq!(Header::parse(&app.to_bytes(), 0).unwrap(), app);
    }

    #[test]
    fn header_checks() {
        let good = Header::t5x("96.87.0.20").unwrap().to_bytes();
        let error = |h: &[u8], at| Header::parse(h, at).unwrap_err().to_string();
        assert_eq!(
            error(&resealed(good, 4, &0x90u32.to_be_bytes()), 0),
            "ROM header at 0x0: size 0x90, not 0x80"
        );
        let mut bad = good;
        bad[0] ^= 1;
        assert_eq!(
            error(&bad, 0x40),
            "ROM header at 0x40: magic 0xac24ec0b, not 0xad24ec0b"
        );
        let mut bad = good;
        bad[0x20] = 0x61;
        assert!(error(&bad, 0).starts_with("ROM header at 0x0: CRC "));
        assert_eq!(
            error(&resealed(good, 0x0c, &[4]), 0),
            "ROM header at 0x0: crypto type 0x04"
        );
        assert_eq!(
            error(&resealed(good, 0x0e, &[0, 4]), 0),
            "ROM header at 0x0: format 4, not 3"
        );
        assert_eq!(
            error(&good[..0x7f], 0),
            "The file ends at 0x7f, inside the ROM header"
        );
    }

    #[test]
    fn block_header_round_trips() {
        let h =
            BlockHeader::new(Kind::NAND_OOB, 10, "app", "96.87.0.20", BlockCipher::None).unwrap();
        let bytes = h.to_bytes();
        assert_eq!(&bytes[..8], &[0xeb, 0x9f, 0x56, 0xc9, 0, 0, 0, 0x80]);
        assert_eq!(&bytes[0x0c..0x14], &[0, 0, 0, 1, 0, 0, 1, 0]);
        assert_eq!(BlockHeader::parse(&bytes, 0).unwrap(), h);

        let mut sum = h.clone();
        sum.checksum = Checksum::Sum;
        assert_eq!(&sum.to_bytes()[0x10..0x14], &[0, 0, 2, 0]);
        assert_eq!(BlockHeader::parse(&sum.to_bytes(), 0).unwrap(), sum);
        let mut other = h.clone();
        other.flags = 0x0100_0001;
        assert_eq!(other.to_bytes()[0x13], 1);
        assert_eq!(BlockHeader::parse(&other.to_bytes(), 0).unwrap(), other);
    }

    #[test]
    fn block_header_checks() {
        let good = BlockHeader::new(Kind::NAND_OOB, 10, "app", "96.87.0.20", BlockCipher::None)
            .unwrap()
            .to_bytes();
        let error = |h: &[u8]| BlockHeader::parse(h, 0x797d40).unwrap_err().to_string();
        assert_eq!(
            error(&resealed(good, 0x12, &[7])),
            "block header at 0x797d40: flags name the checksum kind 7"
        );
        assert_eq!(
            error(&resealed(good, 0x0e, &[0, 2])),
            "block header at 0x797d40: format 2, not 1"
        );
        let mut bad = good;
        bad[3] ^= 1;
        assert_eq!(
            error(&bad),
            "block header at 0x797d40: magic 0xeb9f56c8, not 0xeb9f56c9"
        );
    }
}
