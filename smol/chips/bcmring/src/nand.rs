//! The UMI NAND controller, polled, with its BCH-8 engine, in the page
//! layout of the BCMRING kernels (see [`ecc`]).
//!
//! Commands, addresses, and data go through the controller's byte-wide
//! aperture, with the one chip select asserted throughout.  Page reads and
//! programs run the engine as the hardware path of Open Desk Phone's
//! `bcmring_nand.c` does, step by step.  Only 8-bit chips with 2 KiB pages
//! are supported.

use core::cell::Cell;

use critical_section::Mutex;

use crate::chipc::{self, Block};
use crate::regs::{self, NAND_IO, UMI};
use crate::timer;

#[cfg(test)]
mod bch;
pub mod ecc;

use ecc::{ECC_BYTES, ECC_OFFSET, Report, STEP, STEP_OOB, STEPS};
pub use ecc::{Geometry, OOB, PAGE};

const MMD_ICR: usize = UMI + 0x0C;
const NAND_TCR: usize = UMI + 0x18;
const NAND_RCSR: usize = UMI + 0x1C;
const BCH_N: usize = UMI + 0x40;
const BCH_K: usize = UMI + 0x44;
const BCH_T: usize = UMI + 0x48;
const BCH_CTRL: usize = UMI + 0x4C;
const BCH_WR_ECC: usize = UMI + 0x50;
const BCH_RD_ERR_LOC: usize = UMI + 0x64;

const CMD: usize = NAND_IO;
const ADDR: usize = NAND_IO + 0x04;
const DATA: usize = NAND_IO + 0x08;

/// Set: not write protected.
const ICR_FLASH_WP: u32 = 1 << 15;
const TCR_CS_SWCTRL: u32 = 1 << 31;
const TCR_WORD16: u32 = 1 << 30;
const TCR_TIMING: u32 = 0x7_FFFF;
/// The timings the vendor kernels program.
const TCR_TIMING_VENDOR: u32 = 0x0005_2267;
const RCSR_READY: u32 = 1 << 1;
const RCSR_CS: u32 = 1 << 0;

const BCH_RD_VALID: u32 = 1 << 17;
const BCH_WR_VALID: u32 = 1 << 16;
const BCH_PAUSE: u32 = 1 << 4;
const BCH_RD_EN: u32 = 1 << 1;
const BCH_WR_EN: u32 = 1 << 0;
const BCH_IDLE: u32 = BCH_RD_VALID | BCH_WR_VALID;

const CMD_READ0: u8 = 0x00;
const CMD_READSTART: u8 = 0x30;
const CMD_RNDOUT: u8 = 0x05;
const CMD_RNDOUTSTART: u8 = 0xE0;
const CMD_SEQIN: u8 = 0x80;
const CMD_PAGEPROG: u8 = 0x10;
const CMD_ERASE1: u8 = 0x60;
const CMD_ERASE2: u8 = 0xD0;
const CMD_STATUS: u8 = 0x70;
const CMD_READID: u8 = 0x90;
const CMD_RESET: u8 = 0xFF;

const STATUS_FAIL: u8 = 1 << 0;
const STATUS_WRITABLE: u8 = 1 << 7;

const RESET_MS: u32 = 250;
const BUSY_MS: u32 = 1000;
const ENGINE_MS: u32 = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Another [`Nand`] holds the controller.
    Busy,
    /// The chip's ID decodes to no supported geometry.
    Unsupported([u8; 5]),
    OutOfRange,
    Timeout,
    Uncorrectable,
    /// The chip reports a failed program or erase.
    Failed,
    WriteProtected,
}

static TAKEN: Mutex<Cell<bool>> = Mutex::new(Cell::new(false));

/// The controller and its chip.
pub struct Nand {
    id: [u8; 5],
    geometry: Geometry,
}

impl Nand {
    /// Brings the controller up from any state, as the kernel's
    /// `bcmring_nand_init_hw` does, resets the chip, and reads its ID.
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
        };
        chipc::bring_up(Block::NAND);
        let mut tcr = regs::read(NAND_TCR) & !TCR_TIMING | TCR_TIMING_VENDOR;
        regs::write(NAND_TCR, tcr);
        tcr |= TCR_CS_SWCTRL;
        regs::write(NAND_TCR, tcr);
        regs::modify(NAND_RCSR, |v| v | RCSR_CS);
        regs::write(NAND_TCR, tcr & !TCR_WORD16);
        regs::modify(MMD_ICR, |v| v | ICR_FLASH_WP);

        command(CMD_RESET);
        wait_ready(RESET_MS)?;
        regs::write(BCH_CTRL, BCH_IDLE);
        regs::write(BCH_N, ecc::BCH_N);
        regs::write(BCH_T, ecc::STRENGTH);
        regs::write(BCH_K, ecc::BCH_K);

        command(CMD_READID);
        regs::write8(ADDR, 0);
        timer::delay_us(1);
        read_data(&mut nand.id);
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

    fn check(&self, page: u32) -> Result<(), Error> {
        if page < self.geometry.pages() {
            Ok(())
        } else {
            Err(Error::OutOfRange)
        }
    }

    fn row(&self, page: u32) {
        let cycles = if self.geometry.pages() > 1 << 16 {
            3
        } else {
            2
        };
        for byte in page.to_le_bytes().into_iter().take(cycles) {
            regs::write8(ADDR, byte);
        }
    }

    /// Starts a page read at `column` and waits for the chip.
    fn start_read(&self, page: u32, column: usize) -> Result<(), Error> {
        command(CMD_READ0);
        column_address(column);
        self.row(page);
        command(CMD_READSTART);
        wait_ready(BUSY_MS)
    }

    /// Reads a page with ECC; returns the most bit errors corrected in one
    /// step.  On an uncorrectable read, `data` and `oob` get the page as
    /// read, with the other steps corrected.
    pub fn read_page(
        &mut self,
        page: u32,
        data: &mut [u8; PAGE],
        oob: Option<&mut [u8; OOB]>,
    ) -> Result<u32, Error> {
        self.check(page)?;
        let mut spare = [0xFF; OOB];
        let result = self.read_steps(page, data, &mut spare);
        regs::write(BCH_CTRL, BCH_IDLE);
        if let Some(oob) = oob {
            *oob = spare;
        }
        result
    }

    fn read_steps(
        &mut self,
        page: u32,
        data: &mut [u8; PAGE],
        spare: &mut [u8; OOB],
    ) -> Result<u32, Error> {
        self.start_read(page, 0)?;
        let mut worst = Ok(0);
        for step in 0..STEPS {
            let data: &mut [u8; STEP] = (&mut data[step * STEP..][..STEP]).try_into().unwrap();
            let spare = &mut spare[step * STEP_OOB..][..STEP_OOB];
            if step > 0 {
                change_column(step * STEP);
            }
            regs::write(BCH_CTRL, BCH_RD_VALID);
            regs::write(BCH_CTRL, BCH_RD_EN);
            read_data(data);
            // The free bytes stay outside the code.
            regs::write(BCH_CTRL, BCH_RD_EN | BCH_PAUSE);
            change_column(PAGE + step * STEP_OOB);
            read_data(&mut spare[..ECC_OFFSET]);
            regs::write(BCH_CTRL, BCH_RD_EN);
            let ecc: &mut [u8; ECC_BYTES] = (&mut spare[ECC_OFFSET..]).try_into().unwrap();
            read_data(ecc);
            let status = engine_wait(BCH_RD_VALID)?;
            let report = Report {
                status,
                locations: core::array::from_fn(|i| regs::read(BCH_RD_ERR_LOC + 4 * i)),
            };
            worst = match (worst, ecc::correct(data, ecc, &report)) {
                (Ok(a), Ok(b)) => Ok(a.max(b)),
                _ => Err(Error::Uncorrectable),
            };
        }
        worst
    }

    /// Reads a page's spare bytes, without ECC.
    pub fn read_oob(&mut self, page: u32, oob: &mut [u8; OOB]) -> Result<(), Error> {
        self.check(page)?;
        self.start_read(page, PAGE)?;
        read_data(oob);
        Ok(())
    }

    /// Whether `block` is bad by [`ecc::bbm_pages`].
    pub fn is_bad(&mut self, block: u32) -> Result<bool, Error> {
        self.markers(block).map(ecc::is_bad)
    }

    /// The first spare byte of each of [`ecc::bbm_pages`] in `block`.
    pub fn markers(&mut self, block: u32) -> Result<[u8; 3], Error> {
        let ppb = self.geometry.pages_per_block;
        let first = block.checked_mul(ppb).ok_or(Error::OutOfRange)?;
        let mut markers = [0; 3];
        let mut oob = [0; OOB];
        for (m, page) in markers.iter_mut().zip(ecc::bbm_pages(ppb)) {
            self.read_oob(first + page, &mut oob)?;
            *m = oob[0];
        }
        Ok(markers)
    }

    /// Programs a page with ECC.  `oob` gives the spare bytes, all ones
    /// when `None`; the engine's ECC bytes replace bytes 3 to 15 of each
    /// step's.
    pub fn program_page(
        &mut self,
        page: u32,
        data: &[u8; PAGE],
        oob: Option<&[u8; OOB]>,
    ) -> Result<(), Error> {
        self.check(page)?;
        let mut spare = *oob.unwrap_or(&[0xFF; OOB]);
        command(CMD_SEQIN);
        column_address(0);
        self.row(page);
        let result = program_steps(data, &mut spare);
        regs::write(BCH_CTRL, BCH_IDLE);
        result?;
        command(CMD_PAGEPROG);
        wait_ready(BUSY_MS)?;
        chip_status()
    }

    /// Marks `block` bad in the pages that [`Nand::is_bad`] reads.  One mark
    /// is enough.
    pub fn mark_bad(&mut self, block: u32) -> Result<(), Error> {
        let ppb = self.geometry.pages_per_block;
        let first = block.checked_mul(ppb).ok_or(Error::OutOfRange)?;
        self.check(first)?;
        let mut marked = Err(Error::Failed);
        for page in ecc::bbm_pages(ppb) {
            command(CMD_SEQIN);
            column_address(PAGE);
            self.row(first + page);
            regs::write8(DATA, 0);
            command(CMD_PAGEPROG);
            wait_ready(BUSY_MS)?;
            marked = marked.or(chip_status());
        }
        // A failed program can leave a mark all the same.
        match marked {
            Err(Error::Failed) if self.is_bad(block)? => Ok(()),
            marked => marked,
        }
    }

    pub fn erase_block(&mut self, block: u32) -> Result<(), Error> {
        let page = block
            .checked_mul(self.geometry.pages_per_block)
            .ok_or(Error::OutOfRange)?;
        self.check(page)?;
        command(CMD_ERASE1);
        self.row(page);
        command(CMD_ERASE2);
        wait_ready(BUSY_MS)?;
        chip_status()
    }
}

impl Drop for Nand {
    fn drop(&mut self) {
        critical_section::with(|cs| TAKEN.borrow(cs).set(false));
    }
}

fn program_steps(data: &[u8; PAGE], spare: &mut [u8; OOB]) -> Result<(), Error> {
    for step in 0..STEPS {
        regs::write(BCH_CTRL, BCH_WR_VALID);
        regs::write(BCH_CTRL, BCH_WR_EN);
        for &b in &data[step * STEP..][..STEP] {
            regs::write8(DATA, b);
        }
        engine_wait(BCH_WR_VALID)?;
        let mut wr_ecc = [0; 4];
        for i in (0..4).rev() {
            wr_ecc[i] = regs::read(BCH_WR_ECC + 4 * i);
        }
        spare[ecc::ecc(step)].copy_from_slice(&ecc::ecc_bytes(wr_ecc));
    }
    for &b in spare.iter() {
        regs::write8(DATA, b);
    }
    Ok(())
}

fn command(cmd: u8) {
    regs::write8(CMD, cmd);
}

fn column_address(column: usize) {
    regs::write8(ADDR, column as u8);
    regs::write8(ADDR, (column >> 8) as u8);
}

/// Moves a running page read to `column`.
fn change_column(column: usize) {
    command(CMD_RNDOUT);
    column_address(column);
    command(CMD_RNDOUTSTART);
    // tCCS
    timer::delay_us(1);
}

fn read_data(buf: &mut [u8]) {
    for b in buf {
        *b = regs::read8(DATA);
    }
}

fn wait_ready(ms: u32) -> Result<(), Error> {
    // tWB: the chip may take 100 ns to drop its ready line.
    timer::delay_us(1);
    let start = timer::ticks();
    while regs::read(NAND_RCSR) & RCSR_READY == 0 {
        if timer::since(start) > ms * timer::TICKS_PER_MS {
            return Err(Error::Timeout);
        }
    }
    Ok(())
}

/// Waits for the engine's `valid` bit; returns the status.
fn engine_wait(valid: u32) -> Result<u32, Error> {
    let start = timer::ticks();
    loop {
        let status = regs::read(BCH_CTRL);
        if status & valid != 0 {
            return Ok(status);
        }
        if timer::since(start) > ENGINE_MS * timer::TICKS_PER_MS {
            return Err(Error::Timeout);
        }
    }
}

fn chip_status() -> Result<(), Error> {
    command(CMD_STATUS);
    // tWHR
    timer::delay_us(1);
    let status = regs::read8(DATA);
    if status & STATUS_WRITABLE == 0 {
        Err(Error::WriteProtected)
    } else if status & STATUS_FAIL != 0 {
        Err(Error::Failed)
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::vec::Vec;

    use super::bch::Bch;
    use super::*;
    use crate::regs::trace::{self, Access};

    use Access::Write as W;

    const HYNIX: [u8; 5] = [0xAD, 0xDA, 0x10, 0x95, 0x44];

    fn init() -> Nand {
        timer::init();
        trace::set(NAND_RCSR, RCSR_READY);
        trace::queue(DATA, HYNIX.map(u32::from));
        let nand = Nand::init().unwrap();
        trace::take_log();
        nand
    }

    /// The bytes written to the aperture register `reg`.
    fn bytes(log: &[Access], reg: usize) -> Vec<u8> {
        log.iter()
            .filter_map(|a| match *a {
                W(addr, v) if addr == reg => Some(v as u8),
                _ => None,
            })
            .collect()
    }

    fn pseudo_random(seed: u32) -> [u8; PAGE] {
        let mut x = seed;
        core::array::from_fn(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
    }

    #[test]
    fn init_trace() {
        let _regs = trace::reset();
        timer::init();
        trace::set(NAND_TCR, TCR_WORD16 | 0x7_FFFF);
        trace::set(NAND_RCSR, RCSR_READY);
        trace::queue(DATA, HYNIX.map(u32::from));
        let nand = Nand::init().unwrap();
        assert_eq!(nand.geometry().pages(), 2048 * 64);
        assert_eq!(
            trace::writes(&trace::take_log(), UMI..NAND_IO + 0x800),
            [
                W(NAND_TCR, TCR_WORD16 | 0x5_2267),
                W(NAND_TCR, TCR_CS_SWCTRL | TCR_WORD16 | 0x5_2267),
                W(NAND_RCSR, RCSR_READY | RCSR_CS),
                W(NAND_TCR, TCR_CS_SWCTRL | 0x5_2267),
                W(MMD_ICR, ICR_FLASH_WP),
                W(CMD, 0xFF),
                W(BCH_CTRL, BCH_IDLE),
                W(BCH_N, 0x1068),
                W(BCH_T, 8),
                W(BCH_K, 0x1000),
                W(CMD, 0x90),
                W(ADDR, 0),
            ]
        );
    }

    #[test]
    fn refuses_other_chips_and_a_second_owner() {
        let _regs = trace::reset();
        let nand = init();
        assert_eq!(Nand::init().err(), Some(Error::Busy));
        drop(nand);
        trace::queue(DATA, [0xAD, 0xDA, 0x10, 0x96, 0x44]);
        assert_eq!(
            Nand::init().err(),
            Some(Error::Unsupported([0xAD, 0xDA, 0x10, 0x96, 0x44]))
        );
    }

    #[test]
    fn reads_and_corrects_a_page() {
        let _regs = trace::reset();
        let mut nand = init();
        let bch = Bch::new();
        let good = pseudo_random(1);
        let mut spare = [0xFF; OOB];
        spare[1] = 0x12;
        for step in 0..STEPS {
            spare[ecc::ecc(step)].copy_from_slice(&bch.encode(&good[step * STEP..][..STEP]));
        }
        let mut flash = good;
        // Step 1: three errors, reported in two registers.
        let flips = [(STEP + 4, 2u32), (STEP + 7, 0), (STEP + 300, 7)];
        for (byte, bit) in flips {
            flash[byte] ^= 1 << bit;
        }
        let engine =
            |byte: usize, bit: u32| ((byte % STEP) / 4 * 32 + (3 - byte % 4) * 8) as u32 + bit;
        for step in 0..STEPS {
            trace::queue(DATA, flash[step * STEP..][..STEP].iter().map(|&b| b.into()));
            trace::queue(
                DATA,
                spare[step * STEP_OOB..][..STEP_OOB]
                    .iter()
                    .map(|&b| b.into()),
            );
            let mut locations = [0; 4];
            let mut status = BCH_RD_VALID;
            if step == 1 {
                locations[0] =
                    engine(flips[0].0, flips[0].1) | engine(flips[1].0, flips[1].1) << 16;
                locations[1] = engine(flips[2].0, flips[2].1);
                status |= ecc::STATUS_CORRECTABLE | 3 << ecc::STATUS_ERRORS_SHIFT;
            }
            trace::queue(BCH_CTRL, [status]);
            trace::queue(BCH_RD_ERR_LOC, [locations[0]]);
            trace::queue(BCH_RD_ERR_LOC + 4, [locations[1]]);
        }
        let mut data = [0; PAGE];
        let mut oob = [0; OOB];
        assert_eq!(nand.read_page(70, &mut data, Some(&mut oob)), Ok(3));
        assert_eq!(data, good);
        assert_eq!(oob, spare);

        let log = trace::take_log();
        assert_eq!(bytes(&log, ADDR)[..5], [0, 0, 70, 0, 0]);
        // Each step's free bytes are read with the engine paused.
        let ctrl: Vec<_> = trace::writes(&log, BCH_CTRL..BCH_CTRL + 4);
        assert_eq!(
            ctrl[..3],
            [
                W(BCH_CTRL, BCH_RD_VALID),
                W(BCH_CTRL, BCH_RD_EN),
                W(BCH_CTRL, BCH_RD_EN | BCH_PAUSE)
            ]
        );
        assert_eq!(ctrl.last(), Some(&W(BCH_CTRL, BCH_IDLE)));
    }

    #[test]
    fn programs_the_engines_ecc_into_each_step() {
        let _regs = trace::reset();
        let mut nand = init();
        let bch = Bch::new();
        let data = pseudo_random(2);
        let mut spare = [0xFF; OOB];
        spare[1] = 0x34;
        for step in 0..STEPS {
            let r = bch.remainder(&data[step * STEP..][..STEP]);
            trace::queue(BCH_CTRL, [BCH_WR_VALID]);
            for i in (0..4).rev() {
                trace::queue(BCH_WR_ECC + 4 * i, [(r >> (32 * i)) as u32]);
            }
        }
        trace::queue(DATA, [u32::from(STATUS_WRITABLE)]);
        assert_eq!(nand.program_page(0x1_0203, &data, Some(&spare)), Ok(()));

        let log = trace::take_log();
        assert_eq!(bytes(&log, CMD), [0x80, 0x10, 0x70]);
        assert_eq!(bytes(&log, ADDR), [0, 0, 3, 2, 1]);
        let written = bytes(&log, DATA);
        assert_eq!(written[..PAGE], data);
        for step in 0..STEPS {
            spare[ecc::ecc(step)].copy_from_slice(&bch.encode(&data[step * STEP..][..STEP]));
        }
        assert_eq!(written[PAGE..], spare);
    }

    #[test]
    fn marks_a_block_bad() {
        let _regs = trace::reset();
        let mut nand = init();
        let failed = STATUS_WRITABLE | STATUS_FAIL;
        let states = |s: [u8; 3]| trace::queue(DATA, s.map(u32::from));
        states([failed, STATUS_WRITABLE, failed]);
        assert_eq!(nand.mark_bad(2), Ok(()));
        let log = trace::take_log();
        assert_eq!(bytes(&log, DATA), [0; 3]);
        assert_eq!(
            bytes(&log, ADDR),
            [0, 8, 128, 0, 0, 0, 8, 129, 0, 0, 0, 8, 191, 0, 0]
        );
        // The spare bytes stay erased.
        states([failed; 3]);
        trace::queue(DATA, [0xff; 3 * OOB]);
        assert_eq!(nand.mark_bad(2), Err(Error::Failed));
    }

    #[test]
    fn checks_three_pages_for_bad_block_markers() {
        let _regs = trace::reset();
        let mut nand = init();
        let oob = |marker: u32| core::iter::once(marker).chain([0xFF; OOB - 1]);
        trace::queue(DATA, oob(0xFF).chain(oob(0xFF)).chain(oob(0x00)));
        assert_eq!(nand.is_bad(2), Ok(true));
        let log = trace::take_log();
        // Pages 128, 129, and 191, at column 2048.
        assert_eq!(
            bytes(&log, ADDR),
            [0, 8, 128, 0, 0, 0, 8, 129, 0, 0, 0, 8, 191, 0, 0]
        );
    }
}
