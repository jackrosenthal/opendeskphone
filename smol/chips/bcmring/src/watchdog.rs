//! The SP805 watchdog, which counts the 25 MHz crystal.  The counter runs
//! down from the load value twice: the first run raises the interrupt, and
//! the second, with the interrupt still pending, resets the chip.  A feed
//! clears the interrupt and reloads the counter.  Writes take effect only
//! between an unlock and the next lock.

use crate::chipc::{self, Block, XTAL_HZ};
use crate::regs::{self, WDT};

const LOAD: usize = WDT;
const CTRL: usize = WDT + 0x08;
const INT_CLR: usize = WDT + 0x0C;
/// At +0xC00 in the SP805, aliased to +0x400 by the 2 KiB window.
const LOCK: usize = WDT + 0x400;

const CTRL_INT_EN: u32 = 1 << 0;
const CTRL_RESET_EN: u32 = 1 << 1;
const UNLOCK: u32 = 0x1ACC_E551;

/// The time without a feed before the watchdog resets the chip, at most
/// 343 s.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Period {
    load: u32,
}

impl Period {
    pub const fn from_secs(secs: u32) -> Period {
        let load = secs as u64 * XTAL_HZ as u64 / 2;
        assert!(load > 0 && load <= u32::MAX as u64);
        Period { load: load as u32 }
    }
}

fn unlocked(f: impl FnOnce()) {
    regs::write(LOCK, UNLOCK);
    f();
    regs::write(LOCK, 0);
}

/// Runs the watchdog with `period`, from any state.  A running watchdog is
/// fed first, so that its old period cannot end during the change.
pub fn start(period: Period) {
    chipc::bring_up(Block::WATCHDOG);
    unlocked(|| {
        if running() {
            regs::write(INT_CLR, 1);
        }
        regs::write(LOAD, period.load);
        regs::write(INT_CLR, 1);
        regs::write(CTRL, CTRL_INT_EN | CTRL_RESET_EN);
    });
}

pub fn running() -> bool {
    chipc::is_up(Block::WATCHDOG) && regs::read(CTRL) & CTRL_INT_EN != 0
}

pub fn feed() {
    unlocked(|| regs::write(INT_CLR, 1));
}

pub fn stop() {
    unlocked(|| regs::write(CTRL, 0));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::regs::trace::{self, Access};

    use Access::Write as W;

    fn writes() -> std::vec::Vec<Access> {
        trace::writes(&trace::take_log(), WDT..WDT + 0x800)
    }

    #[test]
    fn interrupts_at_half_the_period() {
        assert_eq!(Period::from_secs(100).load, 1_250_000_000);
        assert_eq!(Period::from_secs(343).load, 4_287_500_000);
    }

    #[test]
    fn starts_a_stopped_watchdog() {
        let _regs = trace::reset();
        start(Period::from_secs(100));
        assert_eq!(
            writes(),
            [
                W(LOCK, UNLOCK),
                W(LOAD, 1_250_000_000),
                W(INT_CLR, 1),
                W(CTRL, 3),
                W(LOCK, 0),
            ]
        );
    }

    #[test]
    fn feeds_a_running_watchdog_before_the_change() {
        let _regs = trace::reset();
        trace::set(CTRL, 3);
        start(Period::from_secs(100));
        assert_eq!(
            writes()[..3],
            [W(LOCK, UNLOCK), W(INT_CLR, 1), W(LOAD, 1_250_000_000)]
        );
    }
}
