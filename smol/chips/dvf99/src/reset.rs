//! SoC reset.

use crate::cmu;
use crate::regs;

/// Resets the SoC through the CMU, as stock Linux restarts, and marks the
/// reset as a software reset in RSTSR.
pub fn reset() -> ! {
    regs::modify(cmu::RSTSR, |v| v | 0x38);
    regs::write(cmu::SWSYSRST, 0x7496_398B);
    regs::write(cmu::SWSYSRST, 0xB5C9_C674);
    loop {
        core::hint::spin_loop();
    }
}
