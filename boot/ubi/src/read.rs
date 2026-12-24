//! A volume of a UBI device, read only.

use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt;
use core::ops::Range;

use crc::{CRC_32_JAMCRC, Crc};

use crate::chip::{BLOCK_PAGES, Flash, NoAnswer, PAGE};

/// The pages of the two headers come first in each block.
pub(crate) const HEADER_PAGES: u32 = 2;
/// Bytes of a logical erase block (LEB).
pub const LEB: usize = PAGE * (BLOCK_PAGES - HEADER_PAGES) as usize;

pub(crate) const HEADER: usize = 64;
/// The volume table's.
pub const LAYOUT_VOLUME: u32 = 0x7fff_efff;
/// The place in a record of the mark of an update that did not end.
pub(crate) const UPDATE_MARKER: usize = 13;
pub(crate) const RECORD: usize = 172;
pub(crate) const RECORDS: usize = 128;
const ATTEMPTS: u32 = 3;

pub static CRC: Crc<u32> = Crc::<u32>::new(&CRC_32_JAMCRC);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Flash,
    /// No volume of that name, or no UBI device.
    NoVolume,
    /// An update of the volume did not end.
    Unfinished,
    NoBlock,
}

impl From<NoAnswer> for Error {
    fn from(_: NoAnswer) -> Error {
        Error::Flash
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Error::Flash => "the flash does not answer",
            Error::NoVolume => "no such UBI volume",
            Error::Unfinished => "the UBI volume is incomplete",
            Error::NoBlock => "a UBI block is missing",
        })
    }
}

pub fn be32(bytes: &[u8], at: usize) -> u32 {
    let mut word = [0; 4];
    word.copy_from_slice(&bytes[at..at + 4]);
    u32::from_be_bytes(word)
}

fn be64(bytes: &[u8], at: usize) -> u64 {
    u64::from(be32(bytes, at)) << 32 | u64::from(be32(bytes, at + 4))
}

/// One copy of a LEB.
struct Copy {
    block: u32,
    sequence: u64,
    /// Of the first bytes: the length and the CRC, when UBI moved the LEB.
    moved: Option<(usize, u32)>,
}

/// What a volume holds: data that a file system changes, or data of a fixed
/// length with checksums.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Dynamic = 1,
    Static,
}

/// A volume, as the volume table has it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VolumeInfo {
    pub id: u32,
    pub name: Vec<u8>,
    pub blocks: u32,
    pub kind: Kind,
}

/// The volumes of the device in `blocks`, in the order of their IDs.
pub fn volumes(flash: &mut impl Flash, blocks: Range<u32>) -> Result<Vec<VolumeInfo>, Error> {
    let mut found = scan(flash, blocks)?;
    let layout = Volume::choose(flash, &mut found, LAYOUT_VOLUME)?;
    let mut table = vec![0; RECORD * RECORDS];
    layout.table(flash, &mut table)?;
    Ok(records(&table)
        .map(|(record, name)| VolumeInfo {
            id: record.id,
            name: name.into(),
            blocks: record.blocks,
            kind: record.kind,
        })
        .collect())
}

/// The records in use, with their names.
fn records(table: &[u8]) -> impl Iterator<Item = (Record, &[u8])> {
    table.chunks(RECORD).zip(0..).filter_map(|(r, id)| {
        let len = usize::from(u16::from_be_bytes([r[14], r[15]]));
        let record = Record {
            id,
            blocks: be32(r, 0),
            kind: match r[12] == Kind::Static as u8 {
                true => Kind::Static,
                false => Kind::Dynamic,
            },
            is_updating: r[UPDATE_MARKER] != 0,
        };
        let name = r[16..].get(..len)?;
        (record.blocks != 0).then_some((record, name))
    })
}

fn is_table(data: &[u8]) -> bool {
    let mut records = data.chunks(RECORD);
    records.all(|r| CRC.checksum(&r[..RECORD - 4]) == be32(r, RECORD - 4))
}

/// Whether `leb`, a block of [`LAYOUT_VOLUME`], is a good volume table with
/// the volume `name`.
pub fn lists(leb: &[u8], name: &[u8]) -> bool {
    let table = &leb[..RECORD * RECORDS];
    is_table(table) && records(table).any(|(_, n)| n == name)
}

/// A record of the volume table.
pub(crate) struct Record {
    pub id: u32,
    pub blocks: u32,
    pub kind: Kind,
    pub is_updating: bool,
}

pub struct Volume {
    /// Physical block by LEB.
    blocks: BTreeMap<u32, u32>,
}

impl Volume {
    /// Finds the volume `name` in `blocks` of the flash.
    pub fn attach(
        flash: &mut impl Flash,
        blocks: Range<u32>,
        name: &[u8],
    ) -> Result<Volume, Error> {
        let mut found = scan(flash, blocks)?;
        let layout = Volume::choose(flash, &mut found, LAYOUT_VOLUME)?;
        let record = layout.find(flash, name)?;
        if record.is_updating {
            return Err(Error::Unfinished);
        }
        Volume::choose(flash, &mut found, record.id)
    }

    /// The volume table, and the record of the volume `name`.
    pub(crate) fn record(
        flash: &mut impl Flash,
        blocks: Range<u32>,
        name: &[u8],
    ) -> Result<(Volume, Record), Error> {
        let mut found = scan(flash, blocks)?;
        let layout = Volume::choose(flash, &mut found, LAYOUT_VOLUME)?;
        let record = layout.find(flash, name)?;
        Ok((layout, record))
    }

    /// The newest good copy of each LEB of the volume `id`.
    fn choose(flash: &mut impl Flash, found: &mut Found, id: u32) -> Result<Volume, Error> {
        let mut blocks = BTreeMap::new();
        for (&(_, leb), copies) in found.range_mut((id, 0)..=(id, u32::MAX)) {
            copies.sort_by_key(|c| core::cmp::Reverse(c.sequence));
            for copy in copies {
                if copy.moved.is_none_or(|m| is_whole(flash, copy.block, m)) {
                    blocks.insert(leb, copy.block);
                    break;
                }
            }
        }
        Ok(Volume { blocks })
    }

    /// The record of the volume `name`.
    fn find(&self, flash: &mut impl Flash, name: &[u8]) -> Result<Record, Error> {
        let mut table = vec![0; RECORD * RECORDS];
        self.table(flash, &mut table)?;
        records(&table)
            .find_map(|(record, n)| (n == name).then_some(record))
            .ok_or(Error::NoVolume)
    }

    /// Reads the first good copy of the volume table.
    pub(crate) fn table(&self, flash: &mut impl Flash, table: &mut [u8]) -> Result<(), Error> {
        for leb in 0..2 {
            for _ in 0..ATTEMPTS {
                if self.read(flash, leb, 0, table).is_err() {
                    break;
                }
                if is_table(table) {
                    return Ok(());
                }
            }
        }
        Err(Error::NoVolume)
    }

    /// Reads from the byte `offset` of `leb`.  The data can be corrupt.
    pub fn read(
        &self,
        flash: &mut impl Flash,
        leb: u32,
        offset: usize,
        buf: &mut [u8],
    ) -> Result<(), Error> {
        let block = *self.blocks.get(&leb).ok_or(Error::NoBlock)?;
        if offset + buf.len() > LEB {
            return Err(Error::NoBlock);
        }
        Ok(read_block(flash, block, offset, buf)?)
    }
}

fn read_block(
    flash: &mut impl Flash,
    block: u32,
    mut offset: usize,
    mut buf: &mut [u8],
) -> Result<(), NoAnswer> {
    while !buf.is_empty() {
        let column = offset % PAGE;
        let (now, rest) = buf.split_at_mut(buf.len().min(PAGE - column));
        let page = block * BLOCK_PAGES + HEADER_PAGES + (offset / PAGE) as u32;
        flash.read(page, column, now)?;
        offset += now.len();
        buf = rest;
    }
    Ok(())
}

fn is_whole(flash: &mut impl Flash, block: u32, (len, crc): (usize, u32)) -> bool {
    let mut data = vec![0; len];
    (0..ATTEMPTS)
        .any(|_| read_block(flash, block, 0, &mut data).is_ok() && CRC.checksum(&data) == crc)
}

type Found = BTreeMap<(u32, u32), Vec<Copy>>;

fn scan(flash: &mut impl Flash, blocks: Range<u32>) -> Result<Found, Error> {
    let mut found = Found::new();
    for block in blocks {
        if flash.is_bad(block)? {
            continue;
        }
        if let Some((volume, leb, copy)) = headers(flash, block)? {
            found.entry((volume, leb)).or_default().push(copy);
        }
    }
    Ok(found)
}

/// What a writer needs to know of a good block.
#[derive(Default)]
pub(crate) struct State {
    pub count: Option<u64>,
    /// The number of the device.
    pub device: Option<u32>,
    pub volume: Option<u32>,
    pub sequence: u64,
    /// The block belongs to no volume.
    pub is_free: bool,
}

pub(crate) fn state(flash: &mut impl Flash, block: u32) -> Result<State, NoAnswer> {
    let page = block * BLOCK_PAGES;
    let count = header(flash, page, b"UBI#")?;
    let id = header(flash, page + 1, b"UBI!")?;
    let mut start = [0; HEADER];
    flash.read(page + 1, 0, &mut start)?;
    Ok(State {
        count: count.map(|h| be64(&h, 8)),
        device: count.map(|h| be32(&h, 24)),
        volume: id.map(|h| be32(&h, 8)),
        sequence: id.map_or(0, |h| be64(&h, 40)),
        is_free: start == [0xff; HEADER],
    })
}

/// The erase counter of `block`.
pub fn counter(flash: &mut impl Flash, block: u32) -> Result<Option<u64>, NoAnswer> {
    Ok(state(flash, block)?.count)
}

/// The volume, the LEB, and the copy in `block`; `None` for a free or
/// unreadable block.
fn headers(flash: &mut impl Flash, block: u32) -> Result<Option<(u32, u32, Copy)>, NoAnswer> {
    let page = block * BLOCK_PAGES;
    let Some(ec) = header(flash, page, b"UBI#")? else {
        return Ok(None);
    };
    if (be32(&ec, 16), be32(&ec, 20)) != (PAGE as u32, HEADER_PAGES * PAGE as u32) {
        return Ok(None);
    }
    let Some(vid) = header(flash, page + 1, b"UBI!")? else {
        return Ok(None);
    };
    let len = be32(&vid, 20) as usize;
    let moved = (vid[6] != 0).then(|| (len.min(LEB), be32(&vid, 32)));
    Ok(Some((
        be32(&vid, 8),
        be32(&vid, 12),
        Copy {
            block,
            sequence: be64(&vid, 40),
            moved,
        },
    )))
}

fn header(
    flash: &mut impl Flash,
    page: u32,
    magic: &[u8; 4],
) -> Result<Option<[u8; HEADER]>, NoAnswer> {
    let mut header = [0; HEADER];
    for _ in 0..ATTEMPTS {
        flash.read(page, 0, &mut header)?;
        if header.starts_with(magic) && CRC.checksum(&header[..60]) == be32(&header, 60) {
            return Ok(Some(header));
        }
        if header == [0xff; HEADER] {
            break;
        }
    }
    Ok(None)
}
