//! NOR flash with the AMD/Spansion command set on the 16-bit MPMC static
//! bank 0, and partitions over it as `embedded-storage` NOR objects.
//!
//! Partitions implement both the blocking and the async traits.  The
//! blocking ones spin (feeding the watchdog before the timer runs) and
//! serve code that runs before the executor; the async ones poll erase
//! and program status with `embassy-time`, so other tasks keep running
//! during a sector erase.  Offsets are relative to the partition.
//!
//! Erase and write are refused until [`Nor::identify`] finds a known chip.

use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, Ordering};

use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::mutex::Mutex;
use embassy_time::Timer;
use embedded_storage::nor_flash::{
    ErrorType, MultiwriteNorFlash, NorFlash, NorFlashError, NorFlashErrorKind, ReadNorFlash,
};

use crate::{regs, timer, watchdog};

/// A run of equal sectors, by offset from the start of the array as the
/// CPU sees it.
#[derive(Clone, Copy, Debug)]
pub struct Region {
    pub offset: u32,
    pub sector_size: u32,
    pub count: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    NotAligned,
    OutOfBounds,
    /// Another operation holds the chip.
    Busy,
    /// The chip reported a failed erase or program, or a word reads back
    /// wrong.
    Device,
    /// A write would need a 0 bit to become 1.
    NotErased,
    /// The chip's ID is not one [`Nor::identify`] knows.
    UnknownChip,
}

impl NorFlashError for Error {
    fn kind(&self) -> NorFlashErrorKind {
        match self {
            Error::NotAligned => NorFlashErrorKind::NotAligned,
            Error::OutOfBounds => NorFlashErrorKind::OutOfBounds,
            _ => NorFlashErrorKind::Other,
        }
    }
}

/// Words in one write-buffer program.
const BUFFER_WORDS: u32 = 16;
const ERASE_ERRORS: u16 = 1 << 5;
const PROGRAM_ERRORS: u16 = 1 << 5 | 1 << 1;

enum Status {
    Busy,
    Done,
    Failed,
}

/// Sets MEMCTRL as stock U-Boot does for a 4 MiB flash on bank 0.  Stock
/// stage 1's value decodes only the low 2 MiB, so reads, erases, and
/// writes from 2 MiB up land on the low 2 MiB.
pub fn map_4mib() {
    regs::modify(regs::MEMCTRL, |v| v | 0x5_0000);
}

/// The chip.  All access goes through one lock, because the array reads
/// as status while an erase or program runs.
pub struct Nor {
    base: usize,
    regions: &'static [Region],
    lock: Mutex<CriticalSectionRawMutex, ()>,
    writable: AtomicBool,
}

impl Nor {
    /// `base` is the KSEG1 address of offset 0.
    pub const fn new(base: usize, regions: &'static [Region]) -> Self {
        Nor {
            base,
            regions,
            lock: Mutex::new(()),
            writable: AtomicBool::new(false),
        }
    }

    pub fn size(&self) -> u32 {
        self.regions
            .iter()
            .map(|r| r.offset + r.sector_size * r.count)
            .max()
            .unwrap_or(0)
    }

    /// Reads the chip's autoselect ID (the manufacturer and the three
    /// device words) and allows erase and write when the ID is in `known`.
    /// Must run while code and data stay out of the flash, e.g., before the
    /// executor starts.
    pub fn identify(&self, known: &[[u16; 4]]) -> Result<[u16; 4], Error> {
        let _g = self.lock.try_lock().map_err(|_| Error::Busy)?;
        self.command(0x90);
        let id = [0x00, 0x02, 0x1C, 0x1E].map(|a| self.rd16(a));
        self.reset();
        self.writable.store(known.contains(&id), Ordering::Relaxed);
        Ok(id)
    }

    fn check_writable(&self) -> Result<(), Error> {
        self.writable
            .load(Ordering::Relaxed)
            .then_some(())
            .ok_or(Error::UnknownChip)
    }

    /// The sector holding `offset`, as (start, size).
    fn sector(&self, offset: u32) -> Option<(u32, u32)> {
        self.regions.iter().find_map(|r| {
            let end = r.offset + r.sector_size * r.count;
            (offset >= r.offset && offset < end)
                .then(|| (offset - (offset - r.offset) % r.sector_size, r.sector_size))
        })
    }

    fn rd16(&self, offset: u32) -> u16 {
        unsafe { read_volatile((self.base + offset as usize) as *const u16) }
    }

    fn wr16(&self, offset: u32, v: u16) {
        unsafe { write_volatile((self.base + offset as usize) as *mut u16, v) }
    }

    /// Unlock cycles; the chip decodes only A0-A10 in them, so the A16
    /// inversion on the HT502 needs no handling.
    fn command(&self, cmd: u16) {
        self.wr16(0xAAA, 0xAA);
        self.wr16(0x554, 0x55);
        self.wr16(0xAAA, cmd);
    }

    fn reset(&self) {
        self.wr16(0, 0xF0);
    }

    /// Toggle-bit status at `offset`.  `errors` holds DQ5 (time limit),
    /// and for a buffer program also DQ1 (abort); DQ1 is undefined during
    /// an erase.
    fn status(&self, offset: u32, errors: u16) -> Status {
        let a = self.rd16(offset);
        let b = self.rd16(offset);
        if (a ^ b) & 0x40 == 0 {
            return Status::Done;
        }
        // Check the toggle once more, as the operation may have just
        // finished.
        if b & errors != 0 {
            let a = self.rd16(offset);
            let b = self.rd16(offset);
            if (a ^ b) & 0x40 != 0 {
                return Status::Failed;
            }
            return Status::Done;
        }
        Status::Busy
    }

    fn fail(&self) -> Error {
        // Write-to-buffer-abort reset; also leaves a plain failure state.
        self.command(0xF0);
        self.reset();
        Error::Device
    }

    fn read_raw(&self, offset: u32, buf: &mut [u8]) {
        let mut a = self.base + offset as usize;
        let mut i = 0;
        while i < buf.len() && (a % 4 != 0 || buf.len() - i < 4) {
            buf[i] = unsafe { read_volatile(a as *const u8) };
            a += 1;
            i += 1;
        }
        while buf.len() - i >= 4 {
            let w = unsafe { read_volatile(a as *const u32) };
            buf[i..i + 4].copy_from_slice(&w.to_le_bytes());
            a += 4;
            i += 4;
        }
        while i < buf.len() {
            buf[i] = unsafe { read_volatile(a as *const u8) };
            a += 1;
            i += 1;
        }
    }

    fn start_erase(&self, sector: u32) {
        self.command(0x80);
        self.wr16(0xAAA, 0xAA);
        self.wr16(0x554, 0x55);
        self.wr16(sector, 0x30);
    }

    /// Writes one write-buffer page: `words` start at `offset` and stay
    /// within one 32-byte page.  Returns the offset to poll, or `None`
    /// when the flash already holds the data.
    fn start_program(&self, offset: u32, words: &[u16]) -> Result<Option<u32>, Error> {
        let mut same = true;
        for (i, &w) in words.iter().enumerate() {
            let cur = self.rd16(offset + 2 * i as u32);
            if w & !cur != 0 {
                return Err(Error::NotErased);
            }
            same &= w == cur;
        }
        if same {
            return Ok(None);
        }
        self.wr16(0xAAA, 0xAA);
        self.wr16(0x554, 0x55);
        self.wr16(offset, 0x25);
        self.wr16(offset, words.len() as u16 - 1);
        for (i, &w) in words.iter().enumerate() {
            self.wr16(offset + 2 * i as u32, w);
        }
        self.wr16(offset, 0x29);
        Ok(Some(offset + 2 * (words.len() as u32 - 1)))
    }

    fn verify(&self, offset: u32, words: &[u16]) -> Result<(), Error> {
        for (i, &w) in words.iter().enumerate() {
            if self.rd16(offset + 2 * i as u32) != w {
                return Err(Error::Device);
            }
        }
        Ok(())
    }

    fn poll_blocking(&self, offset: u32, errors: u16) -> Result<(), Error> {
        loop {
            match self.status(offset, errors) {
                Status::Done => return Ok(()),
                Status::Failed => return Err(self.fail()),
                Status::Busy => watchdog::feed_early(),
            }
        }
    }

    async fn erase_wait(&self, offset: u32) -> Result<(), Error> {
        loop {
            match self.status(offset, ERASE_ERRORS) {
                Status::Done => return Ok(()),
                Status::Failed => return Err(self.fail()),
                Status::Busy => Timer::after_millis(5).await,
            }
        }
    }

    /// The sectors of `[from, to)`, which must start and end on sector
    /// boundaries.
    fn sectors(&self, from: u32, to: u32) -> Result<impl Iterator<Item = u32> + '_, Error> {
        if self.sector(from).is_none_or(|(s, _)| s != from)
            || (to < self.size() && self.sector(to).is_none_or(|(s, _)| s != to))
        {
            return Err(Error::NotAligned);
        }
        let mut next = from;
        Ok(core::iter::from_fn(move || {
            let (start, size) = self.sector(next).filter(|_| next < to)?;
            next = start + size;
            Some(start)
        }))
    }

    /// The write-buffer pages of a write of `len` bytes at `offset`, as
    /// (byte offset within the data, flash offset, length).
    fn pages(offset: u32, len: u32) -> impl Iterator<Item = (usize, u32, u32)> {
        let mut done = 0;
        core::iter::from_fn(move || {
            if done >= len {
                return None;
            }
            let at = offset + done;
            let page_end = (at / (2 * BUFFER_WORDS) + 1) * (2 * BUFFER_WORDS);
            let n = (page_end - at).min(len - done);
            let item = (done as usize, at, n);
            done += n;
            Some(item)
        })
    }
}

fn words<'a>(bytes: &'a [u8], out: &'a mut [u16; BUFFER_WORDS as usize]) -> &'a [u16] {
    for (o, b) in out.iter_mut().zip(bytes.as_chunks::<2>().0) {
        *o = u16::from_le_bytes(*b);
    }
    &out[..bytes.len() / 2]
}

/// A range of the chip with a uniform erase size `ERASE`.
#[derive(Clone, Copy)]
pub struct Partition<const ERASE: usize> {
    nor: &'static Nor,
    start: u32,
    len: u32,
}

impl<const ERASE: usize> Partition<ERASE> {
    /// # Panics
    ///
    /// When `start` or `len` is not a multiple of `ERASE`.
    pub const fn new(nor: &'static Nor, start: u32, len: u32) -> Self {
        assert!(start.is_multiple_of(ERASE as u32) && len.is_multiple_of(ERASE as u32));
        Partition { nor, start, len }
    }

    pub fn start(&self) -> u32 {
        self.start
    }

    fn check(&self, offset: u32, len: usize, align: usize) -> Result<u32, Error> {
        if !(offset as usize).is_multiple_of(align) || !len.is_multiple_of(align) {
            return Err(Error::NotAligned);
        }
        if offset as u64 + len as u64 > self.len as u64 {
            return Err(Error::OutOfBounds);
        }
        Ok(self.start + offset)
    }
}

impl<const ERASE: usize> ErrorType for Partition<ERASE> {
    type Error = Error;
}

impl<const ERASE: usize> ReadNorFlash for Partition<ERASE> {
    const READ_SIZE: usize = 1;

    fn read(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), Error> {
        let at = self.check(offset, bytes.len(), 1)?;
        let _g = self.nor.lock.try_lock().map_err(|_| Error::Busy)?;
        self.nor.read_raw(at, bytes);
        Ok(())
    }

    fn capacity(&self) -> usize {
        self.len as usize
    }
}

impl<const ERASE: usize> NorFlash for Partition<ERASE> {
    const WRITE_SIZE: usize = 2;
    const ERASE_SIZE: usize = ERASE;

    fn erase(&mut self, from: u32, to: u32) -> Result<(), Error> {
        if to < from {
            return Err(Error::OutOfBounds);
        }
        let at = self.check(from, (to - from) as usize, ERASE)?;
        let _g = self.nor.lock.try_lock().map_err(|_| Error::Busy)?;
        self.nor.check_writable()?;
        for s in self.nor.sectors(at, at + (to - from))? {
            self.nor.start_erase(s);
            self.nor.poll_blocking(s, ERASE_ERRORS)?;
        }
        Ok(())
    }

    fn write(&mut self, offset: u32, bytes: &[u8]) -> Result<(), Error> {
        let at = self.check(offset, bytes.len(), 2)?;
        let _g = self.nor.lock.try_lock().map_err(|_| Error::Busy)?;
        self.nor.check_writable()?;
        let mut buf = [0; BUFFER_WORDS as usize];
        for (i, page, n) in Nor::pages(at, bytes.len() as u32) {
            let w = words(&bytes[i..i + n as usize], &mut buf);
            if let Some(poll) = self.nor.start_program(page, w)? {
                self.nor.poll_blocking(poll, PROGRAM_ERRORS)?;
                self.nor.verify(page, w)?;
            }
        }
        Ok(())
    }
}

impl<const ERASE: usize> MultiwriteNorFlash for Partition<ERASE> {}

impl<const ERASE: usize> embedded_storage_async::nor_flash::ReadNorFlash for Partition<ERASE> {
    const READ_SIZE: usize = 1;

    async fn read(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), Error> {
        let at = self.check(offset, bytes.len(), 1)?;
        let _g = self.nor.lock.lock().await;
        self.nor.read_raw(at, bytes);
        Ok(())
    }

    fn capacity(&self) -> usize {
        self.len as usize
    }
}

impl<const ERASE: usize> embedded_storage_async::nor_flash::NorFlash for Partition<ERASE> {
    const WRITE_SIZE: usize = 2;
    const ERASE_SIZE: usize = ERASE;

    async fn erase(&mut self, from: u32, to: u32) -> Result<(), Error> {
        if to < from {
            return Err(Error::OutOfBounds);
        }
        let at = self.check(from, (to - from) as usize, ERASE)?;
        let _g = self.nor.lock.lock().await;
        self.nor.check_writable()?;
        for s in self.nor.sectors(at, at + (to - from))? {
            self.nor.start_erase(s);
            self.nor.erase_wait(s).await?;
        }
        Ok(())
    }

    async fn write(&mut self, offset: u32, bytes: &[u8]) -> Result<(), Error> {
        let at = self.check(offset, bytes.len(), 2)?;
        let _g = self.nor.lock.lock().await;
        self.nor.check_writable()?;
        let mut buf = [0; BUFFER_WORDS as usize];
        let mut since_yield = timer::now_ms();
        for (i, page, n) in Nor::pages(at, bytes.len() as u32) {
            let w = words(&bytes[i..i + n as usize], &mut buf);
            if let Some(poll) = self.nor.start_program(page, w)? {
                // A page takes a few hundred microseconds; spin, and let
                // other tasks run every few milliseconds.
                self.nor.poll_blocking(poll, PROGRAM_ERRORS)?;
                self.nor.verify(page, w)?;
            }
            if timer::now_ms() - since_yield >= 2 {
                embassy_futures::yield_now().await;
                since_yield = timer::now_ms();
            }
        }
        Ok(())
    }
}

impl<const ERASE: usize> embedded_storage_async::nor_flash::MultiwriteNorFlash
    for Partition<ERASE>
{
}

/// A partition that refuses erase and write, e.g., a factory record.
#[derive(Clone, Copy)]
pub struct ReadOnly(Partition<1>);

impl ReadOnly {
    pub const fn new(nor: &'static Nor, start: u32, len: u32) -> Self {
        ReadOnly(Partition::new(nor, start, len))
    }
}

impl ErrorType for ReadOnly {
    type Error = Error;
}

impl ReadNorFlash for ReadOnly {
    const READ_SIZE: usize = 1;

    fn read(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), Error> {
        ReadNorFlash::read(&mut self.0, offset, bytes)
    }

    fn capacity(&self) -> usize {
        self.0.len as usize
    }
}

impl embedded_storage_async::nor_flash::ReadNorFlash for ReadOnly {
    const READ_SIZE: usize = 1;

    async fn read(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), Error> {
        embedded_storage_async::nor_flash::ReadNorFlash::read(&mut self.0, offset, bytes).await
    }

    fn capacity(&self) -> usize {
        self.0.len as usize
    }
}
