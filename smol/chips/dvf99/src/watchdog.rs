//! The watchdog, which counts the slow clock and resets the SoC when a
//! period passes without a feed.  Once started, the watchdog cannot be
//! stopped.

use crate::cmu;
use crate::regs::{self, WDT};
use crate::timer;

const CTRL: usize = WDT;
const KEY: usize = WDT + 0x04;
const REFRESH: usize = WDT + 0x08;
const STATUS: usize = WDT + 0x0C;
const CNT: usize = WDT + 0x10;

const CTRL_EN: u16 = 1 << 2;
const KEY_START: u16 = 0xABCD;
const STATUS_MASK: u16 = 7;
const STATUS_RUNNING: u16 = 3;

/// The slow clock rate that gives the periods below.
const SLOW_HZ: u32 = 32768;

/// The time without a feed before the watchdog resets the SoC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Period {
    S1 = 0,
    S10 = 1,
    S100 = 2,
    S1000 = 3,
}

/// Sets the slow clock to 32768 Hz and runs the watchdog with `period`:
/// starts a stopped watchdog, or feeds a running one before changing its
/// clock and period.  Returns whether the watchdog runs.
pub fn start(period: Period) -> bool {
    if running() {
        feed();
        cmu::set_slow_clock(SLOW_HZ);
        regs::write16(CTRL, period as u16 | CTRL_EN);
        return true;
    }
    cmu::set_slow_clock(SLOW_HZ);
    regs::write16(CTRL, period as u16);
    for _ in 0..100 {
        regs::write16(KEY, KEY_START);
        regs::write16(KEY, KEY_START);
        if running() {
            regs::write16(CTRL, period as u16 | CTRL_EN);
            return true;
        }
        timer::delay_us(2);
    }
    false
}

pub fn running() -> bool {
    regs::read16(STATUS) & STATUS_MASK == STATUS_RUNNING
}

/// Slow clock ticks since the last feed.
fn count() -> u32 {
    (regs::read16(CNT + 8) as u32 & 0x1FF) << 16
        | (regs::read16(CNT + 4) as u32 & 0xFF) << 8
        | regs::read16(CNT) as u32 & 0xFF
}

/// Restarts the period; returns whether the counter restarted.  A refresh
/// can be lost, so `feed` refreshes again until the counter goes back, for
/// at most 2 ms.
pub fn feed() -> bool {
    let old = count();
    // Zero: just fed, and a refresh now would be lost.
    if old == 0 {
        return true;
    }
    for _ in 0..100 {
        regs::write16(REFRESH, 0xA5A5);
        regs::write16(REFRESH, 0x5A5A);
        timer::delay_us(20);
        if count() < old {
            return true;
        }
    }
    false
}
