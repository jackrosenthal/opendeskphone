//! SPI 0, an ARM PL022, for writes in mode 3 at 1.9 MHz with a GPIO as chip
//! select, as the displays need.

use crate::chipc::{self, Block};
use crate::gpio::{self, Pin};
use crate::regs::{self, SPI0};
use crate::timer;

const CR0: usize = SPI0;
const CR1: usize = SPI0 + 0x04;
const DATA: usize = SPI0 + 0x08;
const STATUS: usize = SPI0 + 0x0C;
const PRESCALE: usize = SPI0 + 0x10;
const INT_MASK: usize = SPI0 + 0x14;
const DMA: usize = SPI0 + 0x24;

/// 50 MHz / 2 / 13, with the clock idle high and data taken on the second
/// edge.
const MODE: u32 = 12 << 8 | 1 << 7 | 1 << 6;
const DIVIDER: u32 = 2;
const ENABLE: u32 = 1 << 1;

const NOT_FULL: u32 = 1 << 1;
const NOT_EMPTY: u32 = 1 << 2;
const BUSY: u32 = 1 << 4;

const TIMEOUT_MS: u32 = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timeout;

pub struct Spi {
    select: Pin,
}

impl Spi {
    /// Takes the three pins of `bus`, which carry SPI 0 as their function
    /// 3, and `select`, which is active low.
    pub fn new(bus: [Pin; 3], select: Pin) -> Spi {
        gpio::output(select, true);
        for pin in bus {
            gpio::function(pin, 3);
        }
        chipc::bring_up(Block::SPI0);
        chipc::spi_clock();
        regs::write(CR1, 0);
        regs::write(INT_MASK, 0);
        regs::write(DMA, 0);
        regs::write(PRESCALE, DIVIDER);
        Spi { select }
    }

    /// Sends `words` of `bits` bits (4 to 16) in one cycle of the chip
    /// select.
    pub fn write(&self, bits: u32, words: impl IntoIterator<Item = u16>) -> Result<(), Timeout> {
        regs::write(CR1, 0);
        regs::write(CR0, MODE | (bits - 1));
        regs::write(CR1, ENABLE);
        gpio::set(self.select, false);
        timer::delay_us(1);
        let result = words
            .into_iter()
            .try_for_each(|word| {
                wait(NOT_FULL, NOT_FULL)?;
                regs::write(DATA, word.into());
                Ok(())
            })
            .and_then(|()| wait(BUSY, 0));
        timer::delay_us(1);
        gpio::set(self.select, true);
        timer::delay_us(1);
        for _ in 0..8 {
            if regs::read(STATUS) & NOT_EMPTY == 0 {
                break;
            }
            regs::read(DATA);
        }
        result
    }
}

fn wait(mask: u32, value: u32) -> Result<(), Timeout> {
    let start = timer::ticks();
    while regs::read(STATUS) & mask != value {
        if timer::since(start) > TIMEOUT_MS * timer::TICKS_PER_MS {
            return Err(Timeout);
        }
    }
    Ok(())
}
