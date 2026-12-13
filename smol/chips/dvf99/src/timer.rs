//! Timer 1, free-running at a sixteenth of the AHB clock (8.33 MHz at the
//! stock 133.33 MHz), as a tick counter for timeouts and delays.

use core::cell::Cell;

use critical_section::Mutex;

use crate::cmu::{self, Clock, Reset};
use crate::regs::{self, TIMER1};

const LOAD: usize = TIMER1;
const VALUE: usize = TIMER1 + 0x04;
const CTRL: usize = TIMER1 + 0x08;
const INTCLR: usize = TIMER1 + 0x0C;

/// Enabled, free-running, divided by 16, 32-bit.
const CTRL_FREE_DIV16: u32 = 1 << 7 | 1 << 2 | 1 << 1;

/// Ticks per second; 0 until [`init`].
static RATE: Mutex<Cell<u32>> = Mutex::new(Cell::new(0));

fn rate() -> u32 {
    critical_section::with(|cs| RATE.borrow(cs).get())
}

/// Starts the counter from any state.
pub fn init() {
    cmu::power_up(Clock::TIMER1, Reset::TIMER1);
    regs::write(CTRL, 0);
    regs::write(INTCLR, 1);
    regs::write(LOAD, u32::MAX);
    regs::write(CTRL, CTRL_FREE_DIV16);
    let rate = cmu::hclk() / 16;
    critical_section::with(|cs| RATE.borrow(cs).set(rate));
}

/// Counts up, wrapping at `u32::MAX`.
pub fn ticks() -> u32 {
    !regs::read(VALUE)
}

pub fn ticks_per_ms() -> u32 {
    rate() / 1000
}

pub fn since(start: u32) -> u32 {
    ticks().wrapping_sub(start)
}

pub fn delay_us(us: u32) {
    let ticks = (us as u64 * rate() as u64 / 1_000_000) as u32;
    let start = self::ticks();
    while since(start) < ticks {}
}

/// Stops the counter and holds timers 1 and 2, which share a reset, in
/// reset with timer 1's clock gated.
pub fn shutdown() {
    regs::write(CTRL, 0);
    cmu::power_down(Clock::TIMER1, Reset::TIMER1);
    critical_section::with(|cs| RATE.borrow(cs).set(0));
}
