//! Timer 1, free-running at a sixteenth of the AHB clock (8.33 MHz at the
//! stock 133.33 MHz), as a tick counter for timeouts and delays.
//!
//! Every wait counts on [`ticks`] advancing.  [`ticks`] watches the
//! counter: a value that stays the same across [`STALL_POLLS`] reads marks
//! the counter stopped, and from then on each read advances the ticks by a
//! fixed step instead, so that every wait still ends.

use core::cell::Cell;

use critical_section::Mutex;

use crate::cmu::{self, Clock, Reset};
use crate::regs::{self, TIMER1};

const VALUE: usize = TIMER1 + 0x04;
const CTRL: usize = TIMER1 + 0x08;

/// 32-bit, divided by 16, stopped.
const CTRL_DIV16: u32 = 1 << 2 | 1 << 1;
const CTRL_EN: u32 = 1 << 7;

/// Reads of an unchanged counter that mark it stopped: far longer than one
/// count, which lasts a few reads at most.
pub const STALL_POLLS: u32 = 10_000;
/// Ticks per read once the counter is stopped: about the time one read of
/// a polling loop takes.
const STALLED_STEP: u32 = 8;

#[derive(Clone, Copy)]
struct State {
    /// Ticks per second; 0 until [`init`].
    rate: u32,
    last: u32,
    same: u32,
    stalled: bool,
    ticks: u32,
}

static STATE: Mutex<Cell<State>> = Mutex::new(Cell::new(State {
    rate: 0,
    last: 0,
    same: 0,
    stalled: false,
    ticks: 0,
}));

/// Releases the timer's reset, enables its clock, and sets it up for a
/// free-running count of the AHB clock `hclk` divided by 16, still
/// stopped.  [`start`] starts the count.
pub fn init(hclk: u32) {
    cmu::power_up(Clock::TIMER1, Reset::TIMER1);
    regs::write(CTRL, CTRL_DIV16);
    critical_section::with(|cs| {
        STATE.borrow(cs).set(State {
            rate: hclk / 16,
            last: 0,
            same: 0,
            stalled: false,
            ticks: 0,
        })
    });
}

pub fn start() {
    regs::write(CTRL, CTRL_DIV16 | CTRL_EN);
}

/// Counts up, wrapping at `u32::MAX`.
pub fn ticks() -> u32 {
    critical_section::with(|cs| {
        let cell = STATE.borrow(cs);
        let mut s = cell.get();
        if !s.stalled {
            let now = !regs::read(VALUE);
            if now == s.last {
                s.same += 1;
                s.stalled = s.same >= STALL_POLLS;
            } else {
                s.ticks = s.ticks.wrapping_add(now.wrapping_sub(s.last));
                s.last = now;
                s.same = 0;
            }
        }
        if s.stalled {
            s.ticks = s.ticks.wrapping_add(STALLED_STEP);
        }
        cell.set(s);
        s.ticks
    })
}

/// Whether the counter has been seen stopped.
pub fn stalled() -> bool {
    critical_section::with(|cs| STATE.borrow(cs).get().stalled)
}

/// Reads the counter until it moves, at most [`STALL_POLLS`] times;
/// returns whether it moved.
pub fn check() -> bool {
    let start = ticks();
    for _ in 0..STALL_POLLS {
        if ticks() != start {
            break;
        }
    }
    !stalled()
}

pub fn ticks_per_ms() -> u32 {
    critical_section::with(|cs| STATE.borrow(cs).get().rate) / 1000
}

pub fn since(start: u32) -> u32 {
    ticks().wrapping_sub(start)
}

pub fn delay_us(us: u32) {
    let rate = critical_section::with(|cs| STATE.borrow(cs).get().rate);
    let ticks = (us as u64 * rate as u64 / 1_000_000) as u32;
    let start = self::ticks();
    while since(start) < ticks {}
}

/// Stops the counter and holds timers 1 and 2, which share a reset, in
/// reset with timer 1's clock gated.
pub fn shutdown() {
    regs::write(CTRL, 0);
    cmu::power_down(Clock::TIMER1, Reset::TIMER1);
    critical_section::with(|cs| {
        let cell = STATE.borrow(cs);
        cell.set(State {
            rate: 0,
            ..cell.get()
        })
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::regs::trace;

    #[test]
    fn a_stopped_counter_still_advances() {
        let _regs = trace::reset();
        init(cmu::PRELOADER_HCLK);
        start();
        assert!(!check());
        let t = ticks();
        assert_eq!(ticks().wrapping_sub(t), STALLED_STEP);
    }

    #[test]
    fn a_running_counter_counts_its_own_ticks() {
        let _regs = trace::reset();
        init(cmu::PRELOADER_HCLK);
        trace::set(VALUE, !100);
        let t = ticks();
        trace::set(VALUE, !150);
        assert_eq!(ticks().wrapping_sub(t), 50);
        assert!(!stalled());
    }
}
