//! Timer 1 of the SP804 block, free-running at the 25 MHz crystal, as a
//! tick counter for timeouts and delays.
//!
//! Every wait counts on [`ticks`] advancing.  [`ticks`] watches the
//! counter: a value that stays the same across [`STALL_POLLS`] reads marks
//! the counter stopped, and from then on each read advances the ticks by a
//! fixed step instead, so that every wait still ends.

use core::cell::Cell;

use critical_section::Mutex;

use crate::chipc::{self, Block};
use crate::regs::{self, TIMER1};

const LOAD: usize = TIMER1;
const VALUE: usize = TIMER1 + 0x04;
const CTRL: usize = TIMER1 + 0x08;
const INT_CLR: usize = TIMER1 + 0x0C;

/// Enabled, periodic from a load of `u32::MAX`, 32-bit, undivided, without
/// interrupts: Linux's SP804 clock source setup.
const CTRL_RUN: u32 = 1 << 7 | 1 << 6 | 1 << 1;

pub const TICKS_PER_MS: u32 = chipc::XTAL_HZ / 1000;

/// Reads of an unchanged counter that mark the counter stopped: far longer
/// than one count, which lasts a few reads at most.
pub const STALL_POLLS: u32 = 10_000;
/// Ticks per read once the counter is stopped: about the time one read of
/// a polling loop takes.
const STALLED_STEP: u32 = 8;

#[derive(Clone, Copy)]
struct State {
    last: u32,
    same: u32,
    stalled: bool,
    ticks: u32,
}

const START: State = State {
    last: 0,
    same: 0,
    stalled: false,
    ticks: 0,
};

static STATE: Mutex<Cell<State>> = Mutex::new(Cell::new(START));

/// Restarts the count from any state.
pub fn init() {
    chipc::bring_up(Block::TIMER);
    regs::write(CTRL, 0);
    regs::write(LOAD, u32::MAX);
    regs::write(INT_CLR, 1);
    regs::write(CTRL, CTRL_RUN);
    critical_section::with(|cs| STATE.borrow(cs).set(START));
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

/// Reads the counter until the counter moves, at most [`STALL_POLLS`]
/// times; returns whether the counter moved.
pub fn check() -> bool {
    let start = ticks();
    for _ in 0..STALL_POLLS {
        if ticks() != start {
            break;
        }
    }
    !stalled()
}

pub fn since(start: u32) -> u32 {
    ticks().wrapping_sub(start)
}

pub fn delay_us(us: u32) {
    let ticks = us.saturating_mul(TICKS_PER_MS / 1000);
    let start = self::ticks();
    while since(start) < ticks {}
}

pub fn delay_ms(ms: u32) {
    for _ in 0..ms {
        delay_us(1000);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::regs::trace;

    #[test]
    fn a_stopped_counter_still_advances() {
        let _regs = trace::reset();
        init();
        trace::set(VALUE, !0);
        assert!(!check());
        let t = ticks();
        assert_eq!(ticks().wrapping_sub(t), STALLED_STEP);
    }

    #[test]
    fn a_running_counter_counts_its_own_ticks() {
        let _regs = trace::reset();
        init();
        trace::set(VALUE, !100);
        let t = ticks();
        trace::set(VALUE, !150);
        assert_eq!(ticks().wrapping_sub(t), 50);
        assert!(!stalled());
    }
}
