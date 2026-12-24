//! Writes of the SPI NAND flash, for the recovery.
//!
//! The chip's ECC stays on throughout, and makes the ECC bytes.  The chip
//! can ignore the bus for some milliseconds, so an operation starts only
//! after the chip shows the write enable latch, and the caller compares the
//! pages, since a lost command looks like a success.

use odp_boot0::Hal;

use super::Phone;
use super::flash::{
    CMD, CTRL, DATA, FSR, FSR_TX_FREE, Nand, Result, STATUS, STATUS_BUSY, WRITE, begin, end,
    feature, retry, set_feature, wait,
};
use super::soc::{read, write};
use odp_boot_ubi::{BLOCK_PAGES, NoAnswer, PAGE, Program};

const WRITE_ENABLE: u32 = 0x06;
const PROGRAM_LOAD: u32 = 0x02;
const PROGRAM: u32 = 0x10;
const ERASE: u32 = 0xd8;

/// The blocks that the chip protects.
const LOCK: u32 = 0xa0;
const LOCKED_BLOCKS: u32 = 0xf << 3;
const STATUS_WRITE_ENABLED: u32 = 1 << 1;
const STATUS_ERASE_FAILED: u32 = 1 << 2;
const STATUS_PROGRAM_FAILED: u32 = 1 << 3;

/// The part of a page's spare bytes that every chip has.
const SPARE: usize = 64;
/// Bad blocks have zeros in the first spare bytes.
const MARK: usize = 2;
const TIMEOUT_MS: u32 = 500;

/// Starts `command`, which changes the flash, on `page`, and returns whether
/// the chip reports success, i.e., clears the bit `failed`.
fn run(nand: &Nand, command: u32, page: u32, failed: u32) -> Result<bool> {
    begin(command | WRITE, page, 24, 0)?;
    end()?;
    let start = Phone::ticks();
    loop {
        // The status counts only when the chip answers.
        if nand.check().is_ok()
            && let Ok(status) = feature(STATUS)
            && status & STATUS_BUSY == 0
            && nand.check().is_ok()
        {
            return Ok(status & failed == 0);
        }
        if Phone::since(start) > TIMEOUT_MS * Phone::ticks_per_ms() {
            return Err(NoAnswer);
        }
    }
}

fn enable(nand: &Nand) -> Result<()> {
    retry(|| {
        // This command has no address, unlike those of `begin`.
        nand.check()?;
        write(CTRL, 2);
        write(CMD, WRITE_ENABLE);
        end()?;
        nand.check()?;
        match feature(STATUS)? & STATUS_WRITE_ENABLED {
            0 => Err(NoAnswer),
            _ => Ok(()),
        }
    })
}

/// Fills the chip's cache with a page and spare bytes that begin with `mark`.
fn load(nand: &Nand, page: u32, data: &[u8], mark: [u8; MARK]) -> Result<()> {
    retry(|| {
        enable(nand)?;
        // The chip may keep the old spare bytes, so they need new ones too.
        begin(PROGRAM_LOAD | WRITE, nand.column(page, 0), 16, PAGE + SPARE)?;
        let spare = mark.iter().copied().chain(core::iter::repeat(0xff));
        let mut bytes = data.iter().copied().chain(spare);
        for _ in 0..(PAGE + SPARE) / 4 {
            let word = core::array::from_fn(|_| bytes.next().unwrap_or(0xff));
            wait(|| read(FSR) & FSR_TX_FREE != 0)?;
            write(DATA, u32::from_le_bytes(word));
        }
        end()?;
        nand.check()
    })
}

/// Lets every block change, until the chip loses power.
pub fn unlock(nand: &Nand) -> Result<()> {
    retry(|| {
        set_feature(LOCK, 0)?;
        match feature(LOCK)? & LOCKED_BLOCKS {
            0 => nand.check(),
            _ => Err(NoAnswer),
        }
    })
}

impl Program for Nand {
    fn erase(&mut self, block: u32) -> Result<bool> {
        Phone::poll_watchdog();
        enable(self)?;
        run(self, ERASE, block * BLOCK_PAGES, STATUS_ERASE_FAILED)
    }

    fn program(&mut self, page: u32, data: &[u8]) -> Result<bool> {
        Phone::poll_watchdog();
        load(self, page, data, [0xff; MARK])?;
        // The load needs the latch on some chips, and the program on all.
        enable(self)?;
        run(self, PROGRAM, page, STATUS_PROGRAM_FAILED)
    }

    fn mark_bad(&mut self, block: u32) -> Result<()> {
        let page = block * BLOCK_PAGES;
        load(self, page, &[0xff; PAGE], [0; MARK])?;
        enable(self)?;
        run(self, PROGRAM, page, STATUS_PROGRAM_FAILED)?;
        Ok(())
    }
}
