//! Stock's `.rom`, for the return to stock: the block `rfs`, a UBI image of
//! a whole bank, in the file or in the ROM of the block `app`.  Every other
//! block is left out, above all `bootloader`: a newer U-Boot starts only
//! signed banks.

use std::io::Read;

use odp_boot_slots::Slot;
use opendeskphone_hal::{Mtd, MtdPartition};
use opendeskphone_state::{Bank, UpdatePhase};
use opendeskphone_yealink_image::reader::{Decoded, RomReader};
use opendeskphone_yealink_image::{BlockCipher, BlockHeader, lzma, ubifs};
use sha2::{Digest, Sha256};

use super::image_error;
use crate::error::{Result, UpdateError};
use crate::flash::{self, OnBlockFailure, Programmer};
use crate::slots;

const RFS: &str = "rfs";
const APP: &str = "app";
const VOLUME: &[u8] = b"rootfs";

const PEB: usize = 128 * 1024;
const VID_HDR_OFFSET: usize = 2048;
const DATA_OFFSET: usize = 4096;
const EC_MAGIC: &[u8] = b"UBI#";
const VID_MAGIC: &[u8] = b"UBI!";
/// The volume that holds the volume table.
const LAYOUT_VOLUME: u32 = 0x7fff_efff;
const VTBL_RECORD: usize = 172;
const VTBL_NAME_LEN: usize = 14;
const VTBL_NAME: usize = 16;
/// Stock's images begin with the two copies of the volume table, then the
/// superblock.
const HEAD_BLOCKS: usize = 8;

/// A stock bank in flash, read back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StockFile {
    pub(super) slot: Slot,
    pub(super) len: u64,
    pub(super) sha256: [u8; 32],
}

impl StockFile {
    pub fn slot(&self) -> Bank {
        slots::bank(self.slot)
    }
}

/// How to write a stock image for U-Boot 2.6.0.9.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scheme {
    AsShipped,
    /// To plain UBIFS.
    Decode,
}

/// The scheme for an image whose superblock begins with `magic`; `None` for
/// an image the updater cannot read.
pub fn scheme(magic: [u8; 4]) -> Option<Scheme> {
    match magic {
        ubifs::MAGIC_SUPERBLOCK => Some(Scheme::AsShipped),
        ubifs::MAGIC_NODES => Some(Scheme::Decode),
        _ => None,
    }
}

/// Finds a UBI image's superblock among its blocks.
#[derive(Default)]
struct Finder {
    volume: Option<u32>,
}

impl Finder {
    /// The magic of the superblock of the volume `rootfs`, if `peb`, the
    /// start of a block, holds it.  The volume table comes first.
    fn magic(&mut self, peb: &[u8]) -> Option<[u8; 4]> {
        let word = |at: usize| u32::from_be_bytes(peb[at..at + 4].try_into().unwrap());
        if !peb.starts_with(EC_MAGIC) || !peb[VID_HDR_OFFSET..].starts_with(VID_MAGIC) {
            return None;
        }
        let data = &peb[DATA_OFFSET..];
        let volume = word(VID_HDR_OFFSET + 8);
        if volume == LAYOUT_VOLUME {
            let named = |r: &[u8; VTBL_RECORD]| {
                let len = u16::from_be_bytes([r[VTBL_NAME_LEN], r[VTBL_NAME_LEN + 1]]);
                len as usize == VOLUME.len() && r[VTBL_NAME..].starts_with(VOLUME)
            };
            let id = data.as_chunks::<VTBL_RECORD>().0.iter().position(named);
            self.volume = id.map(|i| i as u32).or(self.volume);
        }
        (Some(volume) == self.volume && word(VID_HDR_OFFSET + 12) == 0)
            .then(|| data[..4].try_into().unwrap())
    }
}

/// Whether the bank in `part` holds stock's firmware.
pub(super) fn is_stock_bank(part: &mut dyn MtdPartition) -> Result<bool> {
    Ok(superblock(part)?.is_some())
}

/// Erases the bank in `part`, first the superblock of stock's firmware, so
/// that a bank which is only partly erased no longer passes for stock's.
pub(super) fn erase(part: &mut dyn MtdPartition, progress: impl FnMut(u64, u64)) -> Result<()> {
    if let Some(off) = superblock(part)?
        && part.erase(off).is_err()
    {
        part.mark_bad(off)?;
    }
    flash::erase_all(part, OnBlockFailure::MarkBad, progress)?;
    Ok(())
}

/// The block with the superblock of stock's firmware.
fn superblock(part: &mut dyn MtdPartition) -> Result<Option<u64>> {
    // Wear leveling moves blocks, so the volume table can come last.
    let mut finder = Finder::default();
    let mut head = vec![0; DATA_OFFSET + 128 * VTBL_RECORD];
    let info = part.info().clone();
    for _ in 0..2 {
        for off in (0..info.size).step_by(info.erase_size as usize) {
            if part.is_bad(off)? || part.read(off, &mut head[..DATA_OFFSET]).is_err() {
                continue;
            }
            // The rest holds only what the two kinds of blocks need.
            let volume = head[VID_HDR_OFFSET + 8..][..4].try_into().unwrap();
            let volume = u32::from_be_bytes(volume);
            if volume != LAYOUT_VOLUME && Some(volume) != finder.volume
                || part.read(off, &mut head).is_err()
            {
                continue;
            }
            if let Some(magic) = finder.magic(&head) {
                return Ok(scheme(magic).map(|_| off));
            }
        }
    }
    Ok(None)
}

/// Reads `rom` to its end, and, with `to`, writes the image into that
/// partition and reads the partition back.  Returns the image's length and
/// SHA-256 as written.
pub(super) fn read<R: Read>(
    mtd: &mut dyn Mtd,
    mut rom: RomReader<R>,
    to: Option<&str>,
    phase: &mut dyn FnMut(UpdatePhase),
) -> Result<(u64, [u8; 32])> {
    let mut done = None;
    while let Some(block) = rom.next_block().map_err(image_error)? {
        if block.name.is(RFS) {
            done = Some(image(mtd, &mut rom, &block, to, phase)?);
        } else if block.name.is(APP) {
            let nested = rom.nested_boxed().map_err(image_error)?;
            let mut nested = nested
                .ok_or_else(|| UpdateError::Image(format!("the block {APP} holds no ROM")))?;
            while let Some(block) = nested.next_block().map_err(image_error)? {
                if block.name.is(RFS) {
                    done = Some(image(mtd, &mut nested, &block, to, phase)?);
                } else {
                    skipped(&block);
                }
            }
        } else {
            skipped(&block);
        }
    }
    rom.finish().map_err(image_error)?;
    let (len, sha) =
        done.ok_or_else(|| UpdateError::Image(format!("the file has no block {RFS}")))?;
    if let Some(part) = to {
        phase(UpdatePhase::Verifying { percent: 0 });
        verify(mtd, part, len, sha)?;
    }
    Ok((len, sha))
}

fn skipped(block: &BlockHeader) {
    log::info!("leaving out the block {}", block.name);
}

/// Compares the image in `part` with its hash.  Erases an image that does not
/// match, since [`is_stock_bank`] would accept the image.
pub(super) fn verify(mtd: &mut dyn Mtd, part: &str, len: u64, sha256: [u8; 32]) -> Result<()> {
    let mut sha = Sha256::new();
    let mut part = mtd.open(part)?;
    flash::read_back(part.as_mut(), len, true, |_, _| {}, |data| sha.update(data))?;
    if <[u8; 32]>::from(sha.finalize()) == sha256 {
        return Ok(());
    }
    erase(part.as_mut(), |_, _| {})?;
    Err(UpdateError::Verify(format!(
        "{}: stock's image does not read back as written",
        part.info().name
    )))
}

/// A UBI image's whole blocks.  Newer images end with a signature in a part
/// of a block, which is no part of the UBI device.
struct Blocks<R> {
    data: R,
    decoder: Option<ubifs::Decoder>,
}

impl<R: Read> Blocks<R> {
    /// Fills `peb` with the next block, still ciphered.
    fn next(&mut self, peb: &mut [u8]) -> Result<bool> {
        Ok(flash::read_full(&mut self.data, peb)? == peb.len())
    }

    fn decode(&mut self, peb: &mut [u8]) -> Result<()> {
        match &mut self.decoder {
            Some(d) => d.leb(&mut peb[DATA_OFFSET..]).map_err(image_error),
            None => Ok(()),
        }
    }
}

fn image<R: Read>(
    mtd: &mut dyn Mtd,
    rom: &mut RomReader<R>,
    block: &BlockHeader,
    to: Option<&str>,
    phase: &mut dyn FnMut(UpdatePhase),
) -> Result<(u64, [u8; 32])> {
    let len = match block.cipher {
        BlockCipher::Lzma => {
            lzma::unpack_size(rom.peek().map_err(image_error)?).map_err(image_error)?
        }
        BlockCipher::None => Some(block.length as u64),
        _ => None,
    }
    .map(|n| n - n % PEB as u64);
    let mut blocks = Blocks {
        data: Decoded::new(rom, block).map_err(image_error)?,
        decoder: None,
    };

    // The superblock tells whether the image is one to write.
    let mut head = Vec::new();
    let mut finder = Finder::default();
    let magic = loop {
        let mut peb = vec![0; PEB];
        if head.len() == HEAD_BLOCKS || !blocks.next(&mut peb)? {
            break None;
        }
        let magic = finder.magic(&peb);
        head.push(peb);
        if magic.is_some() {
            break magic;
        }
    };
    match magic.and_then(scheme) {
        Some(Scheme::AsShipped) => log::info!("writing {RFS} as shipped"),
        Some(Scheme::Decode) => {
            log::info!("decoding {RFS} to plain UBIFS");
            blocks.decoder = Some(ubifs::Decoder::new());
        }
        None => {
            return Err(UpdateError::Image(format!(
                "{RFS} holds a file system this updater cannot read"
            )));
        }
    }

    let mut part = match to {
        Some(name) => {
            mtd.ubi_detach(name)?;
            Some(mtd.open(name)?)
        }
        None => None,
    };
    let mut out = match &mut part {
        Some(part) => {
            let (room, bad) = flash::capacity(part.as_mut())?;
            if part.info().erase_size as usize != PEB || len.is_some_and(|n| n > room) {
                return Err(UpdateError::Layout(format!(
                    "{}: stock's image does not fit, with {bad} bad blocks",
                    part.info().name
                )));
            }
            erase(part.as_mut(), |d, t| {
                phase(UpdatePhase::Erasing {
                    percent: flash::percent(d, t),
                })
            })?;
            Some(Programmer::new(part.as_mut(), OnBlockFailure::MarkBad)?)
        }
        None => None,
    };
    let mut sha = Sha256::new();
    let mut done = 0;
    let mut write = |peb: &[u8]| -> Result<()> {
        if let Some(out) = &mut out {
            out.block(peb)?;
        }
        sha.update(peb);
        done += PEB as u64;
        phase(UpdatePhase::WritingRootfs {
            percent: flash::percent(done, len.unwrap_or(0).max(done)),
        });
        Ok(())
    };
    // The superblock goes last, for a bank that has one is complete.  UBI
    // finds a block at any place.
    for peb in &mut head {
        blocks.decode(peb)?;
    }
    let mut peb = vec![0; PEB];
    while blocks.next(&mut peb)? {
        blocks.decode(&mut peb)?;
        write(&peb)?;
    }
    for peb in &head {
        write(peb)?;
    }
    Ok((done, sha.finalize().into()))
}
