//! Writes blocks, with the erase counters, around blocks that fail.

use alloc::boxed::Box;
use alloc::vec;
use alloc::vec::Vec;
use core::ops::Range;

use crate::chip::{BLOCK_PAGES, NoAnswer, PAGE, Program};
use crate::read::{
    self, CRC, HEADER, HEADER_PAGES, Kind, LAYOUT_VOLUME, LEB, RECORD, RECORDS, State,
    UPDATE_MARKER, Volume, be32, state,
};

/// Bytes of a physical erase block (PEB).
pub const PEB: usize = PAGE * BLOCK_PAGES as usize;
const DATA: usize = PAGE * HEADER_PAGES as usize;

const ATTEMPTS: u32 = 3;
/// More blocks than this do not go bad at once.  The chip fails as a whole,
/// and the blocks keep their marks.
const MAX_NEW_BAD: u32 = 20;

#[derive(Debug)]
pub enum Error<E> {
    NoAnswer,
    /// Too many blocks are bad.
    NoRoom {
        needed: u32,
        good: u32,
    },
    /// Too many blocks failed, this one last.
    Failing {
        block: u32,
    },
    /// The device or the volume cannot be read.
    Read(read::Error),
    /// The data does not fit in the volume.
    TooLarge {
        limit: usize,
    },
    /// The source of the data failed.
    Source(E),
}

impl<E> From<NoAnswer> for Error<E> {
    fn from(_: NoAnswer) -> Self {
        Error::NoAnswer
    }
}

impl<E> From<read::Error> for Error<E> {
    fn from(e: read::Error) -> Self {
        Error::Read(e)
    }
}

/// A UBI image, block by block.
pub trait Image {
    type Error;

    /// The number of blocks.
    fn blocks(&self) -> u32;
    /// Fills `block`, of [`PEB`] bytes, unless the image has ended.  The
    /// erase counters do not matter.
    fn next(&mut self, block: &mut [u8]) -> Result<bool, Self::Error>;
}

impl<T: Image + ?Sized> Image for Box<T> {
    type Error = T::Error;

    fn blocks(&self) -> u32 {
        (**self).blocks()
    }

    fn next(&mut self, block: &mut [u8]) -> Result<bool, Self::Error> {
        (**self).next(block)
    }
}

/// A good block, with the count for its next erase.
struct Block {
    number: u32,
    count: u64,
}

struct Writer<'a, F> {
    flash: &'a mut F,
    /// The erased blocks, the next one last.
    blocks: Vec<Block>,
    new_bad: u32,
    page: [u8; PAGE],
}

/// Erases `blocks`, of which `needed` must be good, and writes the UBI image
/// that `image` gives for the number of good blocks.  `progress` gets the
/// percentage, and 0 right before the first erase.
///
/// The volume table is erased first and written last, and a device without
/// the table has no volumes.  So after a power cut, the blocks hold the whole
/// old image, no volume, or the whole new image.
pub fn format<F: Program, I: Image>(
    flash: &mut F,
    blocks: Range<u32>,
    needed: u32,
    image: impl FnOnce(u32) -> Result<I, I::Error>,
    mut progress: impl FnMut(u32),
) -> Result<(), Error<I::Error>> {
    if needed > blocks.len() as u32 {
        let limit = blocks.len() * PEB;
        return Err(Error::TooLarge { limit });
    }
    let found = states(flash, blocks)?;
    let good = found.len() as u32;
    if good < needed {
        return Err(Error::NoRoom { needed, good });
    }
    let mean = mean(&found);
    let is_table = |state: &State| state.volume == Some(LAYOUT_VOLUME);

    progress(0);
    let mut writer = Writer::new(flash);
    for (number, _) in found.iter().filter(|(_, state)| is_table(state)) {
        writer.erase(*number)?;
    }
    for (number, state) in found.iter().rev() {
        if !writer.flash.is_bad(*number)? {
            // The tables' blocks are erased for the second time.
            let count = state.count.unwrap_or(mean) + u64::from(is_table(state));
            writer.free(*number, count)?;
        }
    }
    let good = writer.blocks.len() as u32;
    if good < needed {
        return Err(Error::NoRoom { needed, good });
    }

    let mut image = image(good).map_err(Error::Source)?;
    let mut block = vec![0; PEB];
    let mut tables = Vec::new();
    let mut device = 0;
    for done in 1.. {
        if !image.next(&mut block).map_err(Error::Source)? {
            break;
        }
        device = be32(&block, 24);
        if block[PAGE..].starts_with(b"UBI!") && be32(&block, PAGE + 8) == LAYOUT_VOLUME {
            tables.push(block.clone());
        } else {
            writer.write(&mut block)?;
        }
        progress((done * 100 / image.blocks()).min(99));
    }
    for table in &mut tables {
        writer.write(table)?;
    }
    progress(100);
    writer.finish(device)
}

/// Replaces the content of the volume `name` of the device in `blocks` with
/// `len` bytes, which `source` gives in order, a LEB at a time.  `progress`
/// gets the percentage.
///
/// The other volumes stay as they are.  After a power cut, the volume is
/// incomplete, and the next call works all the same.
pub fn replace<F: Program, E>(
    flash: &mut F,
    blocks: Range<u32>,
    name: &[u8],
    len: usize,
    mut source: impl FnMut(&mut [u8]) -> Result<(), E>,
    mut progress: impl FnMut(u32),
) -> Result<(), Error<E>> {
    let (layout, record) = Volume::record(flash, blocks.clone(), name)?;
    let used = len.div_ceil(LEB) as u32;
    if used > record.blocks {
        let limit = record.blocks as usize * LEB;
        return Err(Error::TooLarge { limit });
    }
    let found = states(flash, blocks)?;
    let mean = mean(&found);
    let device = found.iter().find_map(|(_, s)| s.device).unwrap_or(0);
    let mut sequence = found.iter().map(|(_, s)| s.sequence).max().unwrap_or(0);

    progress(0);
    let mut writer = Writer::new(flash);
    for (number, state) in found.iter().filter(|(_, s)| s.is_free) {
        writer.free(*number, state.count.unwrap_or(mean))?;
    }
    // UBI rejects a device with blocks of the old and the new content of a
    // volume.
    for (number, state) in &found {
        if state.volume == Some(record.id) {
            writer.free(*number, state.count.unwrap_or(mean))?;
        }
    }

    let mut block = vec![0; PEB];
    for leb in 0..used {
        let size = LEB.min(len - leb as usize * LEB);
        block.fill(0xff);
        let (head, data) = block.split_at_mut(DATA);
        source(&mut data[..size]).map_err(Error::Source)?;
        sequence += 1;
        headers(head, record.id, leb, sequence, device);
        if record.kind == Kind::Static {
            let crc = CRC.checksum(&data[..size]);
            let id = &mut head[PAGE..];
            id[5] = Kind::Static as u8;
            put(id, &[(20, size as u32), (24, used), (32, crc)]);
            seal(id);
        }
        writer.write(&mut block)?;
        progress(((leb + 1) * 100 / used).min(99));
    }
    // A system whose update was interrupted left the mark.
    if record.is_updating {
        for leb in 0..2 {
            block.fill(0xff);
            let (head, data) = block.split_at_mut(DATA);
            layout.table(writer.flash, &mut data[..RECORD * RECORDS])?;
            let row = &mut data[record.id as usize * RECORD..][..RECORD];
            row[UPDATE_MARKER] = 0;
            seal_record(row);
            sequence += 1;
            headers(head, LAYOUT_VOLUME, leb, sequence, device);
            writer.write(&mut block)?;
        }
        for (number, state) in &found {
            if state.volume == Some(LAYOUT_VOLUME) {
                writer.free(*number, state.count.unwrap_or(mean))?;
            }
        }
    }
    progress(100);
    writer.finish(device)
}

/// The good blocks.
fn states<E>(flash: &mut impl Program, blocks: Range<u32>) -> Result<Vec<(u32, State)>, Error<E>> {
    let mut found = Vec::new();
    for number in blocks {
        if !flash.is_bad(number)? {
            found.push((number, state(flash, number)?));
        }
    }
    Ok(found)
}

/// As `ubiformat` does, a block without a counter gets the mean.
fn mean(found: &[(u32, State)]) -> u64 {
    let counts = || found.iter().filter_map(|(_, state)| state.count);
    counts().sum::<u64>() / counts().count().max(1) as u64
}

impl<'a, F: Program> Writer<'a, F> {
    fn new(flash: &'a mut F) -> Self {
        Writer {
            flash,
            blocks: Vec::new(),
            new_bad: 0,
            page: [0; PAGE],
        }
    }

    /// Erases a block, which has been erased `count` times, for the next
    /// write.
    fn free<E>(&mut self, number: u32, count: u64) -> Result<(), Error<E>> {
        if self.erase(number)? {
            let count = count + 1;
            self.blocks.push(Block { number, count });
        }
        Ok(())
    }

    /// Erases a block, or marks the block as bad, and returns whether the
    /// block can be written.
    fn erase<E>(&mut self, number: u32) -> Result<bool, Error<E>> {
        for _ in 0..ATTEMPTS {
            if self.flash.erase(number)? {
                return Ok(true);
            }
        }
        self.mark_bad(number)?;
        Ok(false)
    }

    fn mark_bad<E>(&mut self, block: u32) -> Result<(), Error<E>> {
        if self.new_bad == MAX_NEW_BAD {
            return Err(Error::Failing { block });
        }
        self.new_bad += 1;
        Ok(self.flash.mark_bad(block)?)
    }

    /// Writes `data`, a block of the device, into the next block that takes
    /// the data, with the erase counter of that block.
    fn write<E>(&mut self, data: &mut [u8]) -> Result<(), Error<E>> {
        if self.write_any(data)? {
            return Ok(());
        }
        Err(Error::NoRoom { needed: 1, good: 0 })
    }

    /// Returns whether a block was left.
    fn write_any<E>(&mut self, data: &mut [u8]) -> Result<bool, Error<E>> {
        let device = be32(data, 24);
        while let Some(Block { number, mut count }) = self.blocks.pop() {
            for attempt in 0..ATTEMPTS {
                if attempt > 0 {
                    if !self.flash.erase(number)? {
                        break;
                    }
                    count += 1;
                }
                counter_header(data, count, device);
                if self.program(number, data)? {
                    return Ok(true);
                }
            }
            // Old data in a block whose mark does not last would confuse UBI.
            let _ = self.flash.erase(number)?;
            self.mark_bad(number)?;
        }
        Ok(false)
    }

    /// Writes and compares an erased block.
    fn program(&mut self, number: u32, data: &[u8]) -> Result<bool, NoAnswer> {
        let first = number * BLOCK_PAGES;
        // UBIFS writes the empty pages at the end later, which works only
        // once after an erase.
        let used = data.iter().rposition(|&b| b != 0xff).map_or(0, |i| i + 1);
        for (page, data) in (first..).zip(data[..used.next_multiple_of(PAGE)].chunks(PAGE)) {
            if !self.flash.program(page, data)? {
                return Ok(false);
            }
        }
        for (page, data) in (first..).zip(data.chunks(PAGE)) {
            self.flash.read(page, 0, &mut self.page)?;
            if self.page != *data {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Writes the counters of the free blocks.
    fn finish<E>(mut self, device: u32) -> Result<(), Error<E>> {
        let mut block = vec![0xff; PEB];
        counter_header(&mut block, 0, device);
        while self.write_any(&mut block)? {}
        Ok(())
    }
}

fn seal(header: &mut [u8]) {
    let crc = CRC.checksum(&header[..HEADER - 4]);
    put(header, &[(HEADER - 4, crc)]);
}

fn seal_record(record: &mut [u8]) {
    let crc = CRC.checksum(&record[..RECORD - 4]);
    put(record, &[(RECORD - 4, crc)]);
}

fn put(out: &mut [u8], words: &[(usize, u32)]) {
    for &(at, word) in words {
        out[at..at + 4].copy_from_slice(&word.to_be_bytes());
    }
}

fn counter_header(out: &mut [u8], count: u64, device: u32) {
    out[..HEADER].fill(0);
    put(
        out,
        &[
            (0, u32::from_be_bytes(*b"UBI#")),
            (4, 1 << 24),
            (8, (count >> 32) as u32),
            (12, count as u32),
            (16, PAGE as u32),
            (20, DATA as u32),
            (24, device),
        ],
    );
    seal(out);
}

/// Fills the two header pages of a block: the block `leb` of a dynamic
/// volume, or of the volume table, on the device with the number `device`.
/// Of several copies of a block, the one with the highest `sequence` counts.
pub fn headers(pages: &mut [u8], volume: u32, leb: u32, sequence: u64, device: u32) {
    let (count, id) = pages.split_at_mut(PAGE);
    counter_header(count, 0, device);
    // A UBI that does not know the volume table must reject the device.
    let compat = if volume == LAYOUT_VOLUME { 5 } else { 0 };
    id[..HEADER].fill(0);
    put(
        id,
        &[
            (0, u32::from_be_bytes(*b"UBI!")),
            (4, 1 << 24 | (Kind::Dynamic as u32) << 16 | compat),
            (8, volume),
            (12, leb),
            (40, (sequence >> 32) as u32),
            (44, sequence as u32),
        ],
    );
    seal(id);
}

pub struct NewVolume<'a> {
    pub name: &'a [u8],
    pub blocks: u32,
    pub kind: Kind,
}

/// The volume table, the content of both blocks of [`LAYOUT_VOLUME`].  The
/// IDs count from 0.
pub fn table(volumes: &[NewVolume<'_>]) -> Vec<u8> {
    let mut table = vec![0; RECORD * RECORDS];
    for (i, record) in table.chunks_mut(RECORD).enumerate() {
        if let Some(v) = volumes.get(i) {
            let len = v.name.len();
            // The size, the alignment, the kind, and the name.
            let kind = (v.kind as u32) << 24 | len as u32;
            put(record, &[(0, v.blocks), (4, 1), (12, kind)]);
            record[16..16 + len].copy_from_slice(v.name);
        }
        seal_record(record);
    }
    table
}
