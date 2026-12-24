//! The SPI NAND flash through the SoC's flash controller, whose clock the
//! miniloader has set.
//!
//! The chip can ignore the bus for some milliseconds, and then answers with
//! zeros or ones.  So a page counts as read only when the chip's
//! configuration reads right before and after.  One data line is in use:
//! with four, a line doubles as the pin that makes the chip ignore the bus.

use odp_boot0::Hal;
use odp_t5x_boot::block::{self, ENV_LEN};

use super::Phone;
use super::soc::{read, write};
use odp_boot_ubi::{BLOCK_PAGES, Flash, NoAnswer, PAGE};

// The controller's registers.
const SFC: usize = 0xff4c_0000;
pub(super) const CTRL: usize = SFC;
const ICLR: usize = SFC + 0x8;
const RCVR: usize = SFC + 0x10;
const ABIT: usize = SFC + 0x18;
pub(super) const FSR: usize = SFC + 0x20;
const SR: usize = SFC + 0x24;
pub(super) const CMD: usize = SFC + 0x100;
const ADDR: usize = SFC + 0x104;
pub(super) const DATA: usize = SFC + 0x108;

const FSR_TX_EMPTY: u32 = 1 << 1;
const FSR_RX_EMPTY: u32 = 1 << 2;
pub(super) const FSR_TX_FREE: u32 = 0x1f << 8;
const FSR_RX_LEVEL: u32 = 0x1f << 16;

/// Writes data.  A command with an address and without data needs this bit too:
/// the controller can otherwise wait for data that never comes.
pub(super) const WRITE: u32 = 1 << 12;

// The chip's commands.
const GET_FEATURE: u32 = 0x0f;
const SET_FEATURE: u32 = 0x1f;
const READ_ID: u32 = 0x9f;
const READ_PAGE: u32 = 0x13;
const READ_CACHE: u32 = 0x03;
const SELECT_DIE: u32 = 0xc2;

const CONFIG: u32 = 0xb0;
const CONFIG_ECC: u32 = 1 << 4;
const CONFIG_BUFFER: u32 = 1 << 3;
pub(super) const STATUS: u32 = 0xc0;
pub(super) const STATUS_BUSY: u32 = 1;
const STATUS_ECC: u32 = 3 << 4;
const STATUS_UNCORRECTABLE: u32 = 2 << 4;

const TIMEOUT_MS: u32 = 20;
const ATTEMPTS: u32 = 8;
const PAUSE_MS: u32 = 10;

const ENV_PAGES: u32 = 0x8_0000 / PAGE as u32;
const ENV_COPIES: u32 = 2;

pub(super) type Result<T> = core::result::Result<T, NoAnswer>;

pub(super) fn wait(done: impl Fn() -> bool) -> Result<()> {
    let start = Phone::ticks();
    while !done() {
        if Phone::since(start) > TIMEOUT_MS * Phone::ticks_per_ms() {
            return Err(NoAnswer);
        }
    }
    Ok(())
}

/// The address is 24 bits long, or 8 bits for the registers and the ID.
pub(super) fn begin(command: u32, address: u32, bits: u32, len: usize) -> Result<()> {
    let idle = FSR_TX_EMPTY | FSR_RX_EMPTY;
    if read(FSR) & idle != idle || read(SR) & 1 != 0 {
        write(RCVR, 1);
        wait(|| read(RCVR) & 1 == 0)?;
    }
    write(ICLR, !0);
    // One data line, and data sampled on the falling edge.
    write(CTRL, 2);
    write(ABIT, bits - 1);
    write(CMD, command | 3 << 14 | (len as u32) << 16);
    write(ADDR, address);
    Ok(())
}

pub(super) fn end() -> Result<()> {
    wait(|| read(FSR) & FSR_TX_EMPTY != 0)?;
    wait(|| read(SR) & 1 == 0)
}

fn receive(command: u32, address: u32, bits: u32, buf: &mut [u8]) -> Result<()> {
    begin(command, address, bits, buf.len())?;
    for word in buf.chunks_mut(4) {
        wait(|| read(FSR) & FSR_RX_LEVEL != 0)?;
        let value = read(DATA).to_le_bytes();
        word.copy_from_slice(&value[..word.len()]);
    }
    end()
}

pub(super) fn feature(register: u32) -> Result<u32> {
    let mut value = [0; 1];
    receive(GET_FEATURE, register, 8, &mut value)?;
    Ok(value[0].into())
}

pub(super) fn set_feature(register: u32, value: u32) -> Result<()> {
    begin(SET_FEATURE | WRITE, register, 8, 1)?;
    wait(|| read(FSR) & FSR_TX_FREE != 0)?;
    write(DATA, value);
    end()
}

pub struct Nand {
    /// Bit 12 of a column selects the plane, which is the block's bit 0.
    planes: bool,
    config: u32,
    /// A page that the ECC cannot correct is not read.
    pub strict: bool,
}

impl Nand {
    /// Turns on the chip's ECC, which outlives a restart when off.
    pub fn open() -> Result<Nand> {
        retry(|| {
            let mut id = [0; 2];
            receive(READ_ID, 0, 8, &mut id)?;
            if matches!(id, [0, 0] | [0xff, 0xff]) {
                return Err(NoAnswer);
            }
            // The banks and the environment are in the first die.
            if matches!(id, [0xc8, 0x0a] | [0xef, 0xab]) {
                begin(SELECT_DIE | WRITE, 0, 8, 0)?;
                end()?;
            }
            let mut nand = Nand {
                planes: id == [0xc2, 0x22],
                config: feature(CONFIG)?,
                strict: false,
            };
            if nand.config == 0xff {
                return Err(NoAnswer);
            }
            // Winbond's chips can start in a mode that ignores the column.
            if id[0] == 0xef {
                nand.config |= CONFIG_BUFFER;
            }
            nand.set_ecc(true)?;
            Ok(nand)
        })
    }

    fn set_ecc(&mut self, on: bool) -> Result<()> {
        self.config = self.config & !CONFIG_ECC | if on { CONFIG_ECC } else { 0 };
        if feature(CONFIG)? != self.config {
            set_feature(CONFIG, self.config)?;
        }
        self.check()
    }

    /// Whether the chip answers, with the configuration that it should have.
    pub(super) fn check(&self) -> Result<()> {
        match feature(CONFIG)? == self.config {
            true => Ok(()),
            false => Err(NoAnswer),
        }
    }

    #[inline(always)]
    pub(super) fn column(&self, page: u32, column: usize) -> u32 {
        let plane = if self.planes {
            (page / BLOCK_PAGES) & 1
        } else {
            0
        };
        column as u32 | plane << 12
    }

    fn try_read(&self, page: u32, column: usize, buf: &mut [u8]) -> Result<()> {
        self.check()?;
        begin(READ_PAGE | WRITE, page, 24, 0)?;
        end()?;
        let start = Phone::ticks();
        let status = loop {
            let status = feature(STATUS)?;
            if status & STATUS_BUSY == 0 {
                break status;
            }
            if Phone::since(start) > TIMEOUT_MS * Phone::ticks_per_ms() {
                return Err(NoAnswer);
            }
        };
        if self.strict && status & STATUS_ECC == STATUS_UNCORRECTABLE {
            return Err(NoAnswer);
        }
        // The low byte is a dummy.
        let address = self.column(page, column) << 8;
        receive(READ_CACHE, address, 24, buf)?;
        self.check()
    }

    /// Reads the first good copy of the environment in the partition at
    /// `offset`, and returns whether there is one.
    pub fn environment(&mut self, offset: usize, out: &mut [u8; ENV_LEN]) -> Result<bool> {
        let first = (offset / PAGE) as u32;
        let mut copies = 0;
        for page in (first..first + ENV_PAGES).step_by(BLOCK_PAGES as usize) {
            if copies == ENV_COPIES {
                break;
            }
            if self.is_bad(page / BLOCK_PAGES)? {
                continue;
            }
            copies += 1;
            self.read_pages(page, out)?;
            if block::decode(out).is_some() {
                return Ok(true);
            }
            // U-Boot may write pages without ECC bytes, where the ECC
            // damages good data.
            let raw = retry(|| self.set_ecc(false)).and_then(|()| self.read_pages(page, out));
            retry(|| self.set_ecc(true))?;
            raw?;
            if block::decode(out).is_some() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn read_pages(&mut self, first: u32, out: &mut [u8; ENV_LEN]) -> Result<()> {
        for (data, page) in out.chunks_mut(PAGE).zip(first..) {
            self.read(page, 0, data)?;
        }
        Ok(())
    }
}

pub(super) fn retry<T>(mut f: impl FnMut() -> Result<T>) -> Result<T> {
    for _ in 1..ATTEMPTS {
        if let Ok(value) = f() {
            return Ok(value);
        }
        Phone::delay_ms(PAUSE_MS);
    }
    f()
}

impl Flash for Nand {
    /// The mark counts only when a second read finds the mark too.
    fn is_bad(&mut self, block: u32) -> Result<bool> {
        let mut marked = || {
            let mut mark = [0];
            self.read(block * BLOCK_PAGES, PAGE, &mut mark)?;
            Ok(mark != [0xff])
        };
        if !marked()? {
            return Ok(false);
        }
        Phone::delay_ms(PAUSE_MS);
        marked()
    }

    fn read(&mut self, page: u32, column: usize, buf: &mut [u8]) -> Result<()> {
        Phone::poll_watchdog();
        retry(|| self.try_read(page, column, buf))
    }
}
