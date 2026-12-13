//! SoC reset.

use crate::cmu;
use crate::regs;
use crate::watchdog::{self, Period};

/// Resets the SoC through the CMU, as stock Linux restarts, and marks the
/// reset as a software reset in RSTSR.  Should the CMU reset not take, the
/// watchdog resets the SoC 10 s later: a watchdog that survives the reset
/// at 1 s could reset the next boot before the loader feeds it.
pub fn reset() -> ! {
    regs::modify(cmu::RSTSR, |v| v | 0x38);
    regs::write(cmu::SWSYSRST, 0x7496_398B);
    regs::write(cmu::SWSYSRST, 0xB5C9_C674);
    watchdog::start(Period::S10);
    loop {
        core::hint::spin_loop();
    }
}
