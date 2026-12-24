//! The DCX SPI controller, SPI2, for writes in SPI mode 3 with 8-bit
//! frames.  The register sequences are those of Open Desk Phone's Linux
//! driver, `spi-dspg-dcx`.  The caller sets up the pins and drives the
//! chip select.

use crate::cmu::{self, CLKDIV3, Clock, Reset};
use crate::regs::{self, SPI2};
use crate::timer;

const GLOBAL: usize = SPI2;
const CON: usize = SPI2 + 0x04;
const FRM: usize = SPI2 + 0x08;
const IER: usize = SPI2 + 0x0C;
const STAT: usize = SPI2 + 0x10;
const DAT: usize = SPI2 + 0x14;

const GLOBAL_BLOCK_RESET: u16 = 1 << 1;
const GLOBAL_FIFO_RESET: u16 = 1 << 2;
const CON_MASTER: u16 = 1 << 7;
const CON_MODE3: u16 = 1 << 8;
const CON_8_BITS: u16 = 7 << 9;
const CON_SHIFT_OFF: u16 = 1 << 13;
const IER_END: u16 = 1 << 6;
const STAT_BUSY: u16 = 1 << 6;

const CLKDIV3_SPI2: u32 = 0xFF << 24;
/// The divider that stock Linux runs with.
const CLOCK_DIV: u32 = 17;
const FIFO: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timeout;

pub struct Spi {
    con: u16,
    /// Timer ticks that a full FIFO takes at most.
    limit: u32,
}

fn wait(register: usize, mask: u16, limit: u32) -> Result<(), Timeout> {
    let start = timer::ticks();
    while regs::read16(register) & mask != 0 {
        if timer::since(start) > limit {
            return Err(Timeout);
        }
    }
    Ok(())
}

impl Spi {
    /// Brings the controller up from any state, for a bus clock of at most
    /// `hz`.
    pub fn init(hz: u32) -> Result<Spi, Timeout> {
        regs::modify(CLKDIV3, |v| v & !CLKDIV3_SPI2 | (CLOCK_DIV - 1) << 24);
        cmu::power_up(Clock::SPI2, Reset::SPI2);
        let clock = cmu::sysclk() / CLOCK_DIV;
        let div = clock.div_ceil(2 * hz).clamp(1, 127) as u16;
        let ms = timer::ticks_per_ms();
        regs::write16(IER, 0);
        regs::write16(GLOBAL, GLOBAL_BLOCK_RESET | GLOBAL_FIFO_RESET);
        wait(GLOBAL, !0, ms)?;
        Ok(Spi {
            con: CON_MASTER | CON_MODE3 | CON_8_BITS | div,
            limit: 10 * ms,
        })
    }

    pub fn write(&mut self, data: &[u8]) -> Result<(), Timeout> {
        for frames in data.chunks(FIFO) {
            regs::write16(GLOBAL, GLOBAL_FIFO_RESET);
            wait(GLOBAL, !0, self.limit)?;
            regs::write16(CON, self.con);
            // One frame counts as 0.
            let count = if frames.len() == 1 { 0 } else { frames.len() };
            regs::write16(FRM, count as u16);
            regs::write16(IER, IER_END);
            for &frame in frames {
                regs::write16(DAT, frame.into());
            }
            self.finish(frames.len())?;
            regs::write16(CON, self.con | CON_SHIFT_OFF);
            for _ in frames {
                regs::read16(DAT);
            }
        }
        Ok(())
    }

    /// Waits for the time that `frames` take, since the busy bit may come
    /// late, and then for the busy bit.  Linux takes the interrupt instead.
    fn finish(&self, frames: usize) -> Result<(), Timeout> {
        let clock = (cmu::sysclk() / CLOCK_DIV).max(1);
        let cycles = (frames as u32 + 1) * 8 * 2 * u32::from(self.con & 0x7F);
        let us = (cycles * 1000).div_ceil(clock / 1000);
        timer::delay_us(us);
        let result = wait(STAT, STAT_BUSY, self.limit);
        regs::write16(IER, 0);
        result
    }
}
