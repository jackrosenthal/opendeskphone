//! The formula and public blocks of the DRAM download image
//! (`docs/src/content/docs/dev-guide/vinetic-tables.md`) that the download
//! must carry.  The chip serves page 0 of 0x5800 to 0x7FFF, which holds
//! the constant tables, from its data ROM ([`ROM`]), so no block there is
//! generated.
//!
//! The CRC trailer, a formula block too, covers the whole image; see
//! [`TRAILER`].

use std::ops::Range;

mod formula;
mod public;

/// The words of one table at a data address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    pub name: String,
    pub addr: u32,
    pub words: Vec<u16>,
}

impl Block {
    fn new(name: impl Into<String>, addr: u32, words: Vec<u16>) -> Block {
        Block {
            name: name.into(),
            addr,
            words,
        }
    }

    pub fn end(&self) -> u32 {
        self.addr + self.words.len() as u32
    }
}

/// The data addresses that the running EDSP reads from the chip's data
/// ROM, on page 0, whatever a download wrote there; an image leaves them
/// out.
pub const ROM: Range<u32> = 0x5800..0x8000;

/// The data address of the image's last word, the CRC of
/// `carmel::blob::dram_crc`.
pub const TRAILER: u32 = 0xB529;

/// Every generated block, by address.
pub fn blocks() -> Vec<Block> {
    let mut out = formula::blocks();
    out.extend(public::blocks());
    out.sort_by_key(|b| b.addr);
    out
}
