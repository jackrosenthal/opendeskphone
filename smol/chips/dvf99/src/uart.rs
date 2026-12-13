//! The DSPG UART, polled, 8N1.
//!
//! No call waits long for the line: [`Port::putc`] gives up on a FIFO that
//! stays full for a few milliseconds and drops the byte, and later bytes
//! are dropped without waiting until the FIFO has room again.  Waits count
//! polls rather than timer ticks, so they stay bounded without the timer.

use core::cell::Cell;

use critical_section::Mutex;

use crate::cmu::{self, Clock, Reset};
use crate::gpio::{self, Pin, pad};
use crate::regs;

const CTL: usize = 0x00;
const CFG: usize = 0x04;
const INT_DIV: usize = 0x08;
const FRAC_DIV: usize = 0x0C;
const TX_WM: usize = 0x10;
const RX_WM: usize = 0x14;
const ICR: usize = 0x20;
const TX_LVL: usize = 0x24;
const TX_DATA: usize = 0x2C;
const RX_DATA: usize = 0x30;
const STAT: usize = 0x34;

const CTL_EN: u32 = 1 << 0;
/// 8N1 with break detection, as the preloader and stock U-Boot set the UART.
const CFG_8N1: u32 = 1 << 11;
/// The latched interrupts: TX overrun, RX underrun, RX overrun, and break.
const ICR_ALL: u32 = 1 << 12 | 1 << 9 | 1 << 8 | 1 << 0;
const FIFO_HALF: u32 = 64;
const STAT_TX_EMPTY: u32 = 1 << 0;
const STAT_TX_FULL: u32 = 1 << 1;
const STAT_RX_EMPTY: u32 = 1 << 8;
const RX_ERRORS: u32 = 1 << 9 | 1 << 10;

/// Polls of a full TX FIFO before a byte is dropped: a few milliseconds,
/// many character times at 115200 baud.
const TX_POLLS: u32 = 50_000;
/// Polls while a running UART empties its FIFO before init or shutdown.
const DRAIN_POLLS: u32 = 1_000_000;

/// Bit `index` set: the port's last byte found the FIFO full.
static STUCK: Mutex<Cell<u8>> = Mutex::new(Cell::new(0));

/// A UART and the UART's pins.
#[derive(Clone, Copy, Debug)]
pub struct Port {
    base: usize,
    index: u8,
    clock: Clock,
    reset: Reset,
    pad: u8,
    location: Option<bool>,
    tx: Pin,
    rx: Pin,
}

/// UART1 on D20 (TX) and D21 (RX).
pub const UART1: Port = Port {
    base: regs::UART1,
    index: 0,
    clock: Clock::UART1,
    reset: Reset::UART1,
    pad: pad::UART1,
    location: None,
    tx: Pin::new('D', 20),
    rx: Pin::new('D', 21),
};

/// UART2 on E16 (TX) and E17 (RX).
pub const UART2_E: Port = Port {
    base: regs::UART2,
    index: 1,
    clock: Clock::UART2,
    reset: Reset::UART2,
    pad: pad::UART2,
    location: Some(false),
    tx: Pin::new('E', 16),
    rx: Pin::new('E', 17),
};

/// UART2 on A28 (TX) and A29 (RX).
pub const UART2_A: Port = Port {
    base: regs::UART2,
    index: 1,
    clock: Clock::UART2,
    reset: Reset::UART2,
    pad: pad::UART2,
    location: Some(true),
    tx: Pin::new('A', 28),
    rx: Pin::new('A', 29),
};

/// The console UART that the boot straps select, by the preloader's rule.
pub fn console() -> Port {
    match regs::read(cmu::RSTSR) >> 8 & 0x11 {
        0x01 => UART2_E,
        0x10 => UART2_A,
        _ => UART1,
    }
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

    /// Brings the UART up at `baud` from the AHB clock `hclk`, from any
    /// state.  A UART left running, as stock U-Boot leaves the console,
    /// sends what its FIFO holds first.  Interrupt enables stay as found:
    /// the UART is polled.
    pub fn init(self, hclk: u32, baud: u32) {
        if cmu::is_up(self.clock, self.reset) && self.read(CTL) & CTL_EN != 0 {
            self.flush();
        }
        cmu::power_up(self.clock, self.reset);
        gpio::peripheral(self.tx);
        gpio::peripheral(self.rx);
        gpio::pad(self.pad, true);
        if let Some(on) = self.location {
            gpio::pad(pad::UART2_LOCATION, on);
        }
        // Clock cycles per bit, which is the 16x sample clock's divisor in
        // sixteenths, truncated as the preloader computes the divisor.
        let div = hclk / baud;
        self.write(CTL, 0);
        self.write(CFG, CFG_8N1);
        self.write(INT_DIV, div >> 4);
        self.write(FRAC_DIV, div & 0xF);
        self.write(ICR, ICR_ALL);
        self.write(TX_WM, FIFO_HALF);
        self.write(RX_WM, FIFO_HALF);
        self.write(CTL, CTL_EN);
        self.set_stuck(false);
    }

    /// Queues `c`, or drops `c` if the FIFO stays full.
    pub fn putc(self, c: u8) {
        let polls = if self.stuck() { 1 } else { TX_POLLS };
        for _ in 0..polls {
            if self.read(STAT) & STAT_TX_FULL == 0 {
                self.write(TX_DATA, c as u32);
                self.set_stuck(false);
                return;
            }
        }
        self.set_stuck(true);
    }

    /// The next received byte, or `Err` with a byte received with a parity
    /// or framing error.
    pub fn try_getc(self) -> Option<Result<u8, u8>> {
        if self.read(STAT) & STAT_RX_EMPTY != 0 {
            return None;
        }
        let data = self.read(RX_DATA);
        Some(if data & RX_ERRORS == 0 {
            Ok(data as u8)
        } else {
            Err(data as u8)
        })
    }

    /// Waits, bounded, until the UART has sent the FIFO's contents.
    pub fn flush(self) {
        for _ in 0..DRAIN_POLLS {
            if self.read(TX_LVL) == 0 && self.read(STAT) & STAT_TX_EMPTY != 0 {
                return;
            }
        }
    }

    /// Sends what the FIFO holds, then holds the UART in reset with its
    /// clock gated.
    pub fn shutdown(self) {
        if cmu::is_up(self.clock, self.reset) {
            self.flush();
            self.write(CTL, 0);
        }
        cmu::power_down(self.clock, self.reset);
    }
}
