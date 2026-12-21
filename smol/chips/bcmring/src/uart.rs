//! The PL011 UARTs, polled, 8N1, with the FIFOs on.
//!
//! No call waits long for the line: [`Port::putc`] gives up on a FIFO that
//! stays full for a few milliseconds and drops the byte, and later bytes
//! are dropped without waiting until the FIFO has room again.  Waits count
//! polls rather than timer ticks, so they stay bounded without the timer.

use core::cell::Cell;

use critical_section::Mutex;

use crate::chipc::{self, Block};
use crate::gpio::{self, Pin};
use crate::regs;

const DR: usize = 0x00;
const FR: usize = 0x18;
const IBRD: usize = 0x24;
const FBRD: usize = 0x28;
const LCR_H: usize = 0x2C;
const CR: usize = 0x30;
const ICR: usize = 0x44;

const FR_BUSY: u32 = 1 << 3;
const FR_RXFE: u32 = 1 << 4;
const FR_TXFF: u32 = 1 << 5;
const FR_TXFE: u32 = 1 << 7;
/// Framing, parity, and break errors.
const DR_ERRORS: u32 = 7 << 8;
const LCR_H_8N1_FIFO: u32 = 3 << 5 | 1 << 4;
const CR_ENABLE: u32 = 1 << 9 | 1 << 8 | 1 << 0;
const ICR_ALL: u32 = 0x7FF;

/// Polls of a full TX FIFO before a byte is dropped: a few milliseconds,
/// many character times at 115200 baud.
const TX_POLLS: u32 = 50_000;
/// Polls while a running UART empties its FIFO.
const DRAIN_POLLS: u32 = 1_000_000;

/// Bit `index` set: the port's last byte found the FIFO full.
static STUCK: Mutex<Cell<u8>> = Mutex::new(Cell::new(0));

#[derive(Clone, Copy, Debug)]
pub struct Port {
    base: usize,
    index: u8,
    block: Block,
    /// The TX and RX pads and their function, for a UART without its own.
    pads: Option<(Pin, Pin, u8)>,
}

/// UART A, the console, on its own pads.
pub const UART_A: Port = Port {
    base: regs::UART_A,
    index: 0,
    block: Block::UART_A,
    pads: None,
};

/// UART B on GPIO 14 (TX) and 15 (RX).
pub const UART_B: Port = Port {
    base: regs::UART_B,
    index: 1,
    block: Block::UART_B,
    pads: Some((Pin::new(14), Pin::new(15), 4)),
};

/// The divisor for `baud` from `clock` in 64ths: IBRD, then FBRD.
fn divisor(clock: u32, baud: u32) -> (u32, u32) {
    let div = ((clock as u64 * 4 + baud as u64 / 2) / baud as u64) as u32;
    (div >> 6, div & 0x3F)
}

impl Port {
    fn read(self, reg: usize) -> u32 {
        regs::read(self.base + reg)
    }

    fn write(self, reg: usize, value: u32) {
        regs::write(self.base + reg, value)
    }

    fn set_stuck(self, stuck: bool) {
        critical_section::with(|cs| {
            let s = STUCK.borrow(cs);
            let bit = 1 << self.index;
            s.set(if stuck { s.get() | bit } else { s.get() & !bit });
        });
    }

    fn stuck(self) -> bool {
        critical_section::with(|cs| STUCK.borrow(cs).get() & 1 << self.index != 0)
    }

    /// Brings the UART up at `baud` from any state.  A UART left running,
    /// as `BootL1` and Linux leave the console, sends what its FIFO holds
    /// first.  Interrupt masks stay as found: the UART is polled.
    pub fn init(self, baud: u32) {
        if chipc::is_up(self.block) && self.read(CR) & 1 != 0 {
            self.flush();
        }
        chipc::bring_up(self.block);
        let clock = chipc::uart_clock();
        if let Some((tx, rx, f)) = self.pads {
            gpio::function(tx, f);
            gpio::function(rx, f);
        }
        let (ibrd, fbrd) = divisor(clock, baud);
        self.write(CR, 0);
        self.write(ICR, ICR_ALL);
        self.write(IBRD, ibrd);
        self.write(FBRD, fbrd);
        // The divisor takes effect with this write.
        self.write(LCR_H, LCR_H_8N1_FIFO);
        self.write(CR, CR_ENABLE);
        self.set_stuck(false);
    }

    /// Queues `c`, or drops `c` if the FIFO stays full.
    pub fn putc(self, c: u8) {
        let polls = if self.stuck() { 1 } else { TX_POLLS };
        for _ in 0..polls {
            if self.read(FR) & FR_TXFF == 0 {
                self.write(DR, c as u32);
                self.set_stuck(false);
                return;
            }
        }
        self.set_stuck(true);
    }

    /// The next received byte, or `Err` with a byte received with a
    /// framing, parity, or break error.
    pub fn try_getc(self) -> Option<Result<u8, u8>> {
        if self.read(FR) & FR_RXFE != 0 {
            return None;
        }
        let data = self.read(DR);
        Some(if data & DR_ERRORS == 0 {
            Ok(data as u8)
        } else {
            Err(data as u8)
        })
    }

    /// Waits, bounded, until the UART has sent the FIFO's contents.
    pub fn flush(self) {
        for _ in 0..DRAIN_POLLS {
            if self.read(FR) & (FR_TXFE | FR_BUSY) == FR_TXFE {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn divides_both_uart_clocks() {
        assert_eq!(divisor(chipc::UART_PLL_HZ, 115_200), (77, 32));
        assert_eq!(divisor(chipc::XTAL_HZ, 115_200), (13, 36));
    }
}
