//! The NAND flash controller, polled, with its BCH engine, in the page
//! layout that the bootrom, the preloader, stock U-Boot, and Linux use
//! (see [`ecc`]).
//!
//! The controller runs a whole command sequence (commands, address cycles,
//! ready waits, and a DMA data phase) from one SEQUENCE write.  Pages go
//! through one buffer in `.bss`: the data at its start, the spare bytes
//! right after.  Only 8-bit chips with 2 KiB pages are supported.

use core::cell::{Cell, UnsafeCell};

use critical_section::Mutex;

use crate::cmu::{self, Clock, Reset};
use crate::gpio::{self, Pin, pad};
use crate::regs::{self, NFC};
use crate::{ccu, timer};

#[cfg(test)]
mod bch;
pub mod ecc;

use ecc::{Codes, STEPS};
pub use ecc::{Geometry, Layout, OOB, PAGE};

const CTL: usize = NFC;
const STATUS: usize = NFC + 0x04;
const STS_CLR: usize = NFC + 0x08;
const SEQUENCE: usize = NFC + 0x14;
const ADDR_COL: usize = NFC + 0x18;
const ADDR_ROW: usize = NFC + 0x1C;
const CMD1: usize = NFC + 0x20;
const CMD2: usize = NFC + 0x24;
const WAIT1: usize = NFC + 0x28;
const WAIT2: usize = NFC + 0x2C;
const WAIT3: usize = NFC + 0x30;
const WAIT4: usize = NFC + 0x34;
const PULSETIME: usize = NFC + 0x38;
const DCOUNT: usize = NFC + 0x3C;
const FTSR: usize = NFC + 0x40;
const DPR: usize = NFC + 0x44;
const RDPR: usize = NFC + 0x48;
const TIMEOUT: usize = NFC + 0x4C;
const BCH: usize = NFC + 0x50;
const START: usize = NFC + 0x58;
const FBYP_DATA: usize = NFC + 0x60;
const CHIEN_SEARCH: usize = NFC + 0x68;

/// BCH with 4 correctable bits per step, and the Chien search start that
/// goes with the [`CHIEN`] table.
const CTL_BCH4: u32 = 0x0E6C << 16 | 1;

const ST_TRANS_DONE: u32 = 1 << 0;
const ST_ECC_DONE: u32 = 1 << 1;
const ST_ERR_FOUND: u32 = 1 << 2;
const ST_NC_ERR: u32 = 1 << 11;
const ST_AHB_ERR: u32 = 1 << 16;
const ST_AHB_DONE: u32 = 1 << 17;

const SEQ_CMD1: u32 = 1 << 0;
const SEQ_WAIT0: u32 = 1 << 1;
const fn seq_addr(n: u32) -> u32 {
    1 << (2 + n)
}
const SEQ_WAIT1: u32 = 1 << 7;
const SEQ_CMD2: u32 = 1 << 8;
const SEQ_WAIT2: u32 = 1 << 9;
const SEQ_RW: u32 = 1 << 10;
const SEQ_WRITE: u32 = 1 << 11;
const SEQ_ECC: u32 = 1 << 12;
const SEQ_CMD3: u32 = 1 << 13;
const SEQ_WAIT3: u32 = 1 << 14;
const SEQ_CMD4: u32 = 1 << 15;
const SEQ_WAIT4: u32 = 1 << 16;
const SEQ_READ_ONCE: u32 = 1 << 17;
/// Wait on ready line 0; chip select 0.
const SEQ_RDY_EN: u32 = 1 << 22;
const SEQ_CMD5: u32 = 1 << 24;
const SEQ_WAIT5: u32 = 1 << 25;
const SEQ_CMD6: u32 = 1 << 26;
const SEQ_WAIT6: u32 = 1 << 27;
const SEQ_ROW: u32 = seq_addr(2) | seq_addr(3);
const SEQ_ROW3: u32 = seq_addr(4);

const SEQ_READ: u32 = SEQ_RDY_EN
    | SEQ_CMD1
    | seq_addr(0)
    | seq_addr(1)
    | SEQ_ROW
    | SEQ_WAIT1
    | SEQ_CMD2
    | SEQ_WAIT2
    | SEQ_RW
    | SEQ_CMD5
    | SEQ_WAIT5
    | SEQ_CMD6
    | SEQ_WAIT6;
const SEQ_PROGRAM: u32 = SEQ_RDY_EN
    | SEQ_CMD1
    | seq_addr(0)
    | seq_addr(1)
    | SEQ_ROW
    | SEQ_RW
    | SEQ_WRITE
    | SEQ_CMD3
    | SEQ_WAIT3
    | SEQ_CMD4
    | SEQ_WAIT4
    | SEQ_READ_ONCE
    | SEQ_CMD5
    | SEQ_WAIT5
    | SEQ_WAIT6;
const SEQ_ERASE: u32 = SEQ_RDY_EN
    | SEQ_CMD1
    | SEQ_WAIT0
    | SEQ_ROW
    | SEQ_CMD2
    | SEQ_WAIT2
    | SEQ_CMD4
    | SEQ_WAIT4
    | SEQ_READ_ONCE;

/// CMD1 holds commands 1 to 4 and CMD2 commands 5 and 6, one per byte.
const CMD_READ: (u32, u32) = (
    u32::from_le_bytes([0x00, 0x30, 0, 0]),
    u32::from_le_bytes([0x05, 0xE0, 0, 0]),
);
const CMD_PROGRAM: (u32, u32) = (
    u32::from_le_bytes([0x80, 0, 0x10, 0x70]),
    u32::from_le_bytes([0x85, 0, 0, 0]),
);
const CMD_ERASE: u32 = u32::from_le_bytes([0x60, 0xD0, 0, 0x70]);
const CMD_RESET: u32 = 0xFF;
const CMD_READID: u32 = 0x90;

const STATUS_FAIL: u8 = 1 << 0;
const STATUS_WRITABLE: u8 = 1 << 7;

/// The wait and strobe timings of the stock drivers: 4 clocks each.
const WAIT_DEFAULT: u32 = 0x0404_0404;
const WAIT4_DEFAULT: u32 = 0x0000_0404;
const PULSE_DEFAULT: u32 = 0x0044_4444;

/// The REV1 Chien search coefficients, which the stock drivers program.
pub(crate) const CHIEN: [u16; 32] = [
    0x0B19, 0x14E2, 0x0D8D, 0x01E8, 0x0D7D, 0x1B24, 0x1351, 0x14AE, 0x1EA6, 0x0E12, 0x1512, 0x09E9,
    0x1365, 0x0AE3, 0x1E4A, 0x11B8, 0x14A1, 0x11ED, 0x1C13, 0x0CE5, 0x0D18, 0x02C4, 0x11B9, 0x0FBC,
    0x0D62, 0x1A03, 0x0772, 0x1346, 0x1980, 0x1DF5, 0x1140, 0x1D45,
];

/// The bootrom's version strings, which decide the spare layout.
const BOOTROM_V1: (usize, u32) = (0x5464, u32::from_le_bytes(*b"1.0\n"));
const BOOTROM_V2: (usize, u32) = (0x112E4, u32::from_le_bytes(*b"2.0\n"));

const NAND_PINS: core::ops::RangeInclusive<u8> = 0..=13;
const TIMEOUT_MS: u32 = 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Another [`Nand`] holds the controller.
    Busy,
    /// The chip's ID decodes to no supported geometry.
    Unsupported([u8; 5]),
    OutOfRange,
    Timeout,
    /// The controller's DMA failed.
    Dma,
    Uncorrectable,
    /// The chip reports a failed program or erase.
    Failed,
    WriteProtected,
}

#[repr(C, align(64))]
struct Buffer(UnsafeCell<[u8; PAGE + OOB]>);

// SAFETY: only the one `Nand`, which `TAKEN` guards, touches the buffer.
unsafe impl Sync for Buffer {}

#[unsafe(link_section = ".bss.dma")]
static BUFFER: Buffer = Buffer(UnsafeCell::new([0; PAGE + OOB]));
static TAKEN: Mutex<Cell<bool>> = Mutex::new(Cell::new(false));

/// The controller and its chip.
pub struct Nand {
    id: [u8; 5],
    geometry: Geometry,
    layout: Layout,
}

impl Nand {
    /// Brings the controller up from any state, resets the chip, and reads
    /// its ID.
    pub fn init() -> Result<Nand, Error> {
        if critical_section::with(|cs| TAKEN.borrow(cs).replace(true)) {
            return Err(Error::Busy);
        }
        let mut nand = Nand {
            id: [0; 5],
            geometry: Geometry {
                pages_per_block: 0,
                blocks: 0,
            },
            layout: if old_bootrom() {
                Layout::OLD_BOOTROM
            } else {
                Layout::NEW_BOOTROM
            },
        };
        // U-Boot's order from the preloader's handoff.
        cmu::deassert_reset(Reset::NFC);
        cmu::deassert_reset(Reset::CCU);
        cmu::enable(Clock::NFC);
        for n in NAND_PINS {
            gpio::peripheral(Pin::new('A', n));
        }
        for bit in pad::MEMA {
            gpio::pad(bit, false);
        }
        gpio::pad(pad::QSPI, false);
        gpio::pad(pad::FC, true);

        regs::write(STS_CLR, !0);
        regs::write(WAIT1, WAIT_DEFAULT);
        regs::write(WAIT2, WAIT_DEFAULT);
        regs::write(WAIT3, WAIT_DEFAULT);
        regs::write(WAIT4, WAIT4_DEFAULT);
        regs::write(PULSETIME, PULSE_DEFAULT);
        for (i, &c) in CHIEN.iter().enumerate() {
            regs::write(CHIEN_SEARCH + 4 * i, c as u32);
        }
        ccu::init();

        nand.simple(CMD_RESET, None, 0)?;
        nand.simple(CMD_READID, Some(0), 8)?;
        let id: [u8; 5] = nand.buffer()[..5].try_into().unwrap();
        nand.id = id;
        nand.geometry = ecc::geometry(&nand.id).ok_or(Error::Unsupported(nand.id))?;
        Ok(nand)
    }

    /// The first five ID bytes: maker, device, and the size bytes.
    pub fn id(&self) -> [u8; 5] {
        self.id
    }

    pub fn geometry(&self) -> Geometry {
        self.geometry
    }

    /// The spare layout, which follows the bootrom's version.
    pub fn layout(&self) -> Layout {
        self.layout
    }

    fn buffer(&mut self) -> &mut [u8; PAGE + OOB] {
        // SAFETY: `self` is the only `Nand`, and the controller writes the
        // buffer only during a sequence that `self` runs.
        unsafe { &mut *BUFFER.0.get() }
    }

    fn check(&self, page: u32) -> Result<(), Error> {
        if page < self.geometry.pages() {
            Ok(())
        } else {
            Err(Error::OutOfRange)
        }
    }

    fn row_cycles(&self) -> u32 {
        if self.geometry.pages() > 1 << 16 {
            SEQ_ROW3
        } else {
            0
        }
    }

    /// Reads a page with ECC; returns the most bit errors corrected in one
    /// 512-byte step.  On an uncorrectable read, `data` and `oob` get the
    /// page as read.
    pub fn read_page(
        &mut self,
        page: u32,
        data: &mut [u8; PAGE],
        oob: Option<&mut [u8; OOB]>,
    ) -> Result<u32, Error> {
        self.check(page)?;
        let mut codes = Codes::new();
        let seq = SEQ_READ | SEQ_ECC | self.row_cycles();
        self.transfer(seq, CMD_READ, page, 0, PAGE as u32, OOB as u32);
        self.run(seq, Some(&mut codes))?;
        fetch(&mut codes);
        let layout = self.layout;
        let buf = self.buffer();
        let result = ecc::correct(&layout, buf, &codes);
        data.copy_from_slice(&buf[..PAGE]);
        if let Some(oob) = oob {
            oob.copy_from_slice(&buf[PAGE..]);
        }
        result.map_err(|_| Error::Uncorrectable)
    }

    /// Reads a page's spare bytes, without ECC.
    pub fn read_oob(&mut self, page: u32, oob: &mut [u8; OOB]) -> Result<(), Error> {
        self.check(page)?;
        let seq = SEQ_READ | self.row_cycles();
        self.transfer(seq, CMD_READ, page, PAGE as u32, OOB as u32, 0);
        self.run(seq, None)?;
        oob.copy_from_slice(&self.buffer()[..OOB]);
        Ok(())
    }

    /// Reads a page without ECC: the data, then the spare bytes.
    pub fn read_raw(&mut self, page: u32, raw: &mut [u8; PAGE + OOB]) -> Result<(), Error> {
        self.check(page)?;
        let seq = SEQ_READ | self.row_cycles();
        self.transfer(seq, CMD_READ, page, 0, PAGE as u32, OOB as u32);
        self.run(seq, None)?;
        raw.copy_from_slice(self.buffer());
        Ok(())
    }

    /// Whether `block` carries a bad block marker: a first spare byte other
    /// than 0xFF in its first or second page.
    pub fn is_bad(&mut self, block: u32) -> Result<bool, Error> {
        let first = block
            .checked_mul(self.geometry.pages_per_block)
            .ok_or(Error::OutOfRange)?;
        let mut oob = [0; OOB];
        for page in [first, first + 1] {
            self.read_oob(page, &mut oob)?;
            if oob[0] != 0xFF {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Programs a page with ECC.  `oob` gives the spare bytes, all ones
    /// when `None`; the controller fills in the ECC bytes, and the driver
    /// clears the dirty marker.  A page of all ones is skipped and stays
    /// erased, as stock U-Boot does.
    pub fn program_page(
        &mut self,
        page: u32,
        data: &[u8; PAGE],
        oob: Option<&[u8; OOB]>,
    ) -> Result<(), Error> {
        self.check(page)?;
        let layout = self.layout;
        let buf = self.buffer();
        buf[..PAGE].copy_from_slice(data);
        match oob {
            Some(oob) => buf[PAGE..].copy_from_slice(oob),
            None => buf[PAGE..].fill(0xFF),
        }
        for step in 0..STEPS {
            buf[PAGE..][layout.ecc(step)].fill(0xFF);
        }
        buf[PAGE + layout.dirty] = 0xFF;
        if buf.iter().all(|&b| b == 0xFF) {
            return Ok(());
        }
        buf[PAGE + layout.dirty] = 0;
        let seq = SEQ_PROGRAM | SEQ_ECC | self.row_cycles();
        self.transfer(seq, CMD_PROGRAM, page, 0, PAGE as u32, OOB as u32);
        self.run(seq, None)?;
        chip_status()
    }

    pub fn erase_block(&mut self, block: u32) -> Result<(), Error> {
        let row = block
            .checked_mul(self.geometry.pages_per_block)
            .ok_or(Error::OutOfRange)?;
        self.check(row)?;
        regs::write(ADDR_COL, 0);
        regs::write(ADDR_ROW, row);
        regs::write(CMD1, CMD_ERASE);
        regs::write(CMD2, 0);
        regs::write(DCOUNT, 0);
        regs::write(FTSR, 0);
        regs::write(TIMEOUT, 0);
        self.run(SEQ_ERASE | self.row_cycles(), None)?;
        chip_status()
    }

    /// Erases `block` if the chip can, then programs a bad block marker,
    /// as Linux does.
    pub fn mark_bad(&mut self, block: u32) -> Result<(), Error> {
        let _ = self.erase_block(block);
        let page = block
            .checked_mul(self.geometry.pages_per_block)
            .ok_or(Error::OutOfRange)?;
        self.check(page)?;
        let buf = self.buffer();
        buf[0] = 0;
        buf[1..OOB].fill(0xFF);
        let seq = SEQ_PROGRAM | self.row_cycles();
        self.transfer(seq, CMD_PROGRAM, page, PAGE as u32, OOB as u32, 0);
        self.run(seq, None)?;
        // A failing block may take the mark all the same.
        match chip_status() {
            Err(Error::Failed) if self.is_bad(block)? => Ok(()),
            status => status,
        }
    }

    /// Holds the controller and both CCUs in reset, with the controller's
    /// clock gated.
    pub fn shutdown(self) {
        cmu::power_down(Clock::NFC, Reset::NFC);
        ccu::shutdown();
    }

    /// Sets up a page read or program at `column` of `page`: the whole page
    /// with ECC, else `len` bytes and `spare` spare bytes.
    fn transfer(
        &mut self,
        seq: u32,
        (cmd1, cmd2): (u32, u32),
        page: u32,
        column: u32,
        len: u32,
        spare: u32,
    ) {
        let buf = self.buffer().as_mut_ptr() as u32;
        if seq & SEQ_ECC != 0 {
            regs::write(CTL, CTL_BCH4);
        }
        regs::write(ADDR_COL, column);
        regs::write(ADDR_ROW, page & 0xFF_FFFF);
        regs::write(CMD1, cmd1);
        regs::write(CMD2, cmd2);
        regs::write(DPR, buf);
        regs::write(RDPR, buf + PAGE as u32);
        regs::write(TIMEOUT, 0);
        if seq & SEQ_ECC != 0 {
            regs::write(DCOUNT, self.layout.dcount());
            regs::write(FTSR, STEPS as u32);
        } else {
            regs::write(DCOUNT, len | spare << 16);
            regs::write(FTSR, len);
        }
        regs::write(PULSETIME, PULSE_DEFAULT | self.layout.spare_words() << 24);
    }

    /// One command, an optional address cycle, and `len` bytes read into
    /// the buffer.
    fn simple(&mut self, cmd: u32, addr: Option<u8>, len: u32) -> Result<(), Error> {
        let mut seq = SEQ_RDY_EN | SEQ_CMD1 | SEQ_WAIT1;
        if len > 0 {
            seq |= SEQ_RW;
        }
        if addr.is_some() {
            seq |= seq_addr(0);
        }
        regs::write(ADDR_COL, addr.unwrap_or(0) as u32);
        regs::write(DCOUNT, 0);
        regs::write(TIMEOUT, 0);
        regs::write(FTSR, len);
        regs::write(CMD1, cmd);
        regs::write(DPR, self.buffer().as_mut_ptr() as u32);
        self.run(seq, None)
    }

    /// Runs `seq` and waits for the end, collecting the BCH engine's codes
    /// into `codes` as they come.
    fn run(&mut self, seq: u32, mut codes: Option<&mut Codes>) -> Result<(), Error> {
        let mut done = ST_TRANS_DONE;
        if seq & SEQ_RW != 0 {
            done |= ST_AHB_DONE;
        }
        if seq & SEQ_ECC != 0 {
            done |= ST_ECC_DONE;
        }
        regs::write(SEQUENCE, seq);
        regs::write(STS_CLR, !0);
        regs::write(START, 1);
        let start = timer::ticks();
        let limit = TIMEOUT_MS * timer::ticks_per_ms();
        loop {
            let status = regs::read(STATUS);
            if let Some(codes) = codes.as_deref_mut()
                && status & (ST_ERR_FOUND | ST_NC_ERR) != 0
            {
                fetch(codes);
            }
            if status & ST_AHB_ERR != 0 {
                return Err(Error::Dma);
            }
            if status & done == done {
                break;
            }
            if timer::since(start) > limit {
                return Err(Error::Timeout);
            }
        }
        if seq & SEQ_RW != 0 && seq & SEQ_WRITE == 0 {
            regs::write(STS_CLR, ST_TRANS_DONE);
            ccu::barrier();
        }
        Ok(())
    }
}

impl Drop for Nand {
    fn drop(&mut self) {
        critical_section::with(|cs| TAKEN.borrow(cs).set(false));
    }
}

/// Moves the BCH engine's pending codes into `codes`.
fn fetch(codes: &mut Codes) {
    if regs::read(STATUS) & ST_NC_ERR != 0 {
        codes.set_uncorrectable();
        regs::write(STS_CLR, ST_NC_ERR);
    }
    for _ in 0..64 {
        if regs::read(STATUS) & ST_ERR_FOUND == 0 {
            return;
        }
        codes.push(regs::read(BCH));
    }
    codes.set_uncorrectable();
}

/// The status byte that a program or erase sequence read back.
fn chip_status() -> Result<(), Error> {
    let status = regs::read(FBYP_DATA) as u8;
    if status & STATUS_WRITABLE == 0 {
        Err(Error::WriteProtected)
    } else if status & STATUS_FAIL != 0 {
        Err(Error::Failed)
    } else {
        Ok(())
    }
}

fn old_bootrom() -> bool {
    [BOOTROM_V1, BOOTROM_V2]
        .iter()
        .any(|&(addr, magic)| regs::read(addr) == magic)
}
