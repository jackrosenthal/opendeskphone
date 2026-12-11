//! The S29GL032N NOR flash on MPMC static bank 0, 16 bits wide.
//!
//! Offsets are as the CPU sees the chip.  Board address bit 16 is inverted,
//! so the chip's eight 8 KiB boot sectors appear at 0x010000–0x01FFFF.
//! Erase and program are refused until [`identify`] finds a known chip.

use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, Ordering};

use embedded_storage::nor_flash::{
    ErrorType, MultiwriteNorFlash, NorFlash, NorFlashErrorKind, ReadNorFlash,
};

use crate::soc::{time, wdt};

pub const SIZE: u32 = 0x40_0000;
const KSEG1: usize = 0xBFC0_0000;
const KSEG0: usize = 0x9FC0_0000;
const BUFFER: u32 = 32;
const ERASE_MS: u32 = 5_000;
const PROGRAM_MS: u32 = 100;
const DQ5: u16 = 0x20;
const DQ1: u16 = 0x02;

static WRITABLE: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// An erase range that does not start and end on sector boundaries, an
    /// odd program offset, or a range past the end of the chip.
    Range,
    Erase(u32),
    Program(u32),
    Verify(u32),
    /// The chip's ID is not one [`identify`] knows.
    UnknownChip,
}

impl Error {
    pub fn offset(self) -> u32 {
        match self {
            Error::Range | Error::UnknownChip => 0,
            Error::Erase(o) | Error::Program(o) | Error::Verify(o) => o,
        }
    }
}

pub fn sector_size(off: u32) -> u32 {
    if (0x1_0000..0x2_0000).contains(&off) {
        0x2000
    } else {
        0x1_0000
    }
}

/// `len` bytes at `off`, read through the cached KSEG0 window.  Flash
/// written since the last [`crate::soc::cache::flush_all`] may read stale.
pub fn cached(off: u32, len: u32) -> &'static [u8] {
    assert!(off.checked_add(len).is_some_and(|e| e <= SIZE));
    unsafe { core::slice::from_raw_parts((KSEG0 + off as usize) as *const u8, len as usize) }
}

fn rd(off: u32) -> u16 {
    unsafe { read_volatile((KSEG1 + off as usize) as *const u16) }
}

fn wr(off: u32, v: u16) {
    unsafe { write_volatile((KSEG1 + off as usize) as *mut u16, v) }
}

fn unlock() {
    wr(0xAAA, 0xAA);
    wr(0x554, 0x55);
}

/// Reads the chip's autoselect ID (the manufacturer and the three device
/// words) and allows erase and program when the ID is in `known`.
pub fn identify(known: &[[u16; 4]]) -> [u16; 4] {
    unlock();
    wr(0xAAA, 0x90);
    let id = [0x00, 0x02, 0x1C, 0x1E].map(rd);
    wr(0, 0xF0);
    WRITABLE.store(known.contains(&id), Ordering::Relaxed);
    id
}

fn check_writable() -> Result<(), Error> {
    WRITABLE
        .load(Ordering::Relaxed)
        .then_some(())
        .ok_or(Error::UnknownChip)
}

/// Waits for the embedded algorithm at `off` to finish with `want` in the
/// cell.  A status bit in `fail` (DQ5 timeout, DQ1 buffer abort) or a timeout
/// fails the operation and resets the chip.
fn wait(off: u32, want: u16, fail: u16, ms: u32) -> bool {
    let start = time::now();
    loop {
        let v = rd(off);
        if v == want && rd(off) == want {
            return true;
        }
        if v & fail != 0 && rd(off) & fail != 0 && rd(off) != want
            || time::since(start) > ms * time::TICKS_PER_MS
        {
            unlock();
            wr(0xAAA, 0xF0);
            wr(0, 0xF0);
            return false;
        }
        wdt::poll();
    }
}

/// Erases the sectors in `start..end`, which must be sector-aligned.
pub fn erase(start: u32, end: u32) -> Result<(), Error> {
    check_writable()?;
    if end > SIZE || start > end || start & (sector_size(start) - 1) != 0 {
        return Err(Error::Range);
    }
    let mut off = start;
    while off < end {
        let size = sector_size(off);
        if !(0..size / 2).all(|i| rd(off + 2 * i) == 0xFFFF) {
            unlock();
            wr(0xAAA, 0x80);
            unlock();
            wr(off, 0x30);
            if !wait(off, 0xFFFF, DQ5, ERASE_MS) {
                return Err(Error::Erase(off));
            }
        }
        off += size;
    }
    if off != end {
        return Err(Error::Range);
    }
    Ok(())
}

fn word(data: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([data[i], data.get(i + 1).copied().unwrap_or(0xFF)])
}

/// Programs `data` at the even offset `off` into erased flash, through the
/// chip's 32-byte write buffer, and reads it back.
pub fn program(off: u32, data: &[u8]) -> Result<(), Error> {
    check_writable()?;
    if off & 1 != 0 || off as usize + data.len() > SIZE as usize {
        return Err(Error::Range);
    }
    let mut i = 0;
    while i < data.len() {
        let at = off + i as u32;
        let n = ((BUFFER - at % BUFFER) as usize).min(data.len() - i);
        let words = n.div_ceil(2);
        if (0..words).any(|w| word(data, i + 2 * w) != 0xFFFF) {
            unlock();
            wr(at, 0x25);
            wr(at, words as u16 - 1);
            for w in 0..words {
                wr(at + 2 * w as u32, word(data, i + 2 * w));
            }
            wr(at, 0x29);
            let last = at + 2 * (words as u32 - 1);
            if !wait(last, word(data, i + 2 * (words - 1)), DQ5 | DQ1, PROGRAM_MS) {
                return Err(Error::Program(at));
            }
        }
        i += n;
    }
    verify(off, data)
}

pub fn verify(off: u32, data: &[u8]) -> Result<(), Error> {
    for i in (0..data.len()).step_by(2) {
        if rd(off + i as u32) != word(data, i) {
            return Err(Error::Verify(off + i as u32));
        }
    }
    Ok(())
}

impl embedded_storage::nor_flash::NorFlashError for Error {
    fn kind(&self) -> NorFlashErrorKind {
        match self {
            Error::Range => NorFlashErrorKind::OutOfBounds,
            _ => NorFlashErrorKind::Other,
        }
    }
}

/// A partition of 64 KiB sectors as `embedded_storage` NOR flash.  Reads
/// go through the cached window, and writes and erases flush the caches,
/// so reads see them.
pub struct Partition {
    start: u32,
    len: u32,
}

impl Partition {
    pub const fn new(start: u32, len: u32) -> Self {
        Self { start, len }
    }

    pub fn start(&self) -> u32 {
        self.start
    }

    fn span(&self, off: u32, len: usize) -> Result<u32, Error> {
        match off.checked_add(len as u32) {
            Some(end) if end <= self.len => Ok(self.start + off),
            _ => Err(Error::Range),
        }
    }
}

impl ErrorType for Partition {
    type Error = Error;
}

impl ReadNorFlash for Partition {
    const READ_SIZE: usize = 1;

    fn read(&mut self, off: u32, bytes: &mut [u8]) -> Result<(), Error> {
        let at = self.span(off, bytes.len())?;
        bytes.copy_from_slice(cached(at, bytes.len() as u32));
        Ok(())
    }

    fn capacity(&self) -> usize {
        self.len as usize
    }
}

impl NorFlash for Partition {
    const WRITE_SIZE: usize = 2;
    const ERASE_SIZE: usize = 0x1_0000;

    fn erase(&mut self, from: u32, to: u32) -> Result<(), Error> {
        let at = self.span(from, to.saturating_sub(from) as usize)?;
        let result = erase(at, self.start + to);
        crate::soc::cache::flush_all();
        result
    }

    fn write(&mut self, off: u32, bytes: &[u8]) -> Result<(), Error> {
        let at = self.span(off, bytes.len())?;
        let result = program(at, bytes);
        crate::soc::cache::flush_all();
        result
    }
}

impl MultiwriteNorFlash for Partition {}
