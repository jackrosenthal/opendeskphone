//! The bring-up from the preloader's handoff to the banner, register for
//! register as U-Boot runs it from the same handoff: timer 1 set up but
//! stopped, UART1 at 115200 8N1 from the preloader's AHB clock, the
//! banner, then timer 1 started.  The straps, the PLLs, and every other
//! block stay untouched.

use crate::cmu::PRELOADER_HCLK;
use crate::{timer, uart};

pub const BAUD: u32 = 115_200;

/// Brings up the timer and UART1, calls `banner`, and starts the timer.
pub fn init(banner: impl FnOnce()) {
    timer::init(PRELOADER_HCLK);
    uart::UART1.init(PRELOADER_HCLK, BAUD);
    banner();
    timer::start();
}

#[cfg(test)]
mod tests {
    use std::vec::Vec;

    use super::*;
    use crate::regs::trace::{self, Access};

    const SWCHWRST1: usize = 0x0530_0050;
    const SWCHWRST2: usize = 0x0530_0054;
    const SWCLKENR1: usize = 0x0530_0058;
    const SWCLKENR2: usize = 0x0530_005C;
    const GPIO_D_EN_CLR: usize = 0x0500_0140;
    const SPCR1: usize = 0x0520_0054;
    const TIMER1_CTRL: usize = 0x0580_0008;
    const UART1: usize = 0x05A0_0000;

    use Access::{Read as R, Write as W};

    /// From the preloader's handoff: UART1 clocked, out of reset, and
    /// disabled, and timer 1 held in reset.
    const PRELOADER_LOG: &[Access] = &[
        R(SWCHWRST2),
        W(SWCHWRST2, !1),
        R(SWCHWRST2),
        R(SWCLKENR2),
        W(SWCLKENR2, 1),
        R(SWCLKENR2),
        W(TIMER1_CTRL, 0x06),
        R(SWCLKENR1),
        R(SWCHWRST1),
        R(UART1),
        R(SWCHWRST1),
        W(SWCHWRST1, !(1 << 6)),
        R(SWCHWRST1),
        R(SWCLKENR1),
        W(SWCLKENR1, 1 << 6),
        R(SWCLKENR1),
        W(GPIO_D_EN_CLR, 1 << 20),
        W(GPIO_D_EN_CLR, 1 << 21),
        R(SPCR1),
        W(SPCR1, 1 << 26),
        W(UART1, 0),
        W(UART1 + 0x04, 0x800),
        W(UART1 + 0x08, 0x48),
        W(UART1 + 0x0C, 5),
        W(UART1 + 0x20, 0x1301),
        W(UART1 + 0x10, 64),
        W(UART1 + 0x14, 64),
        W(UART1, 1),
        R(UART1 + 0x34),
        W(UART1 + 0x2C, b'U' as u32),
        W(TIMER1_CTRL, 0x86),
    ];

    fn trace_from(state: &[(usize, u32)]) -> Vec<Access> {
        for &(addr, value) in state {
            trace::set(addr, value);
        }
        init(|| uart::UART1.putc(b'U'));
        trace::take_log()
    }

    fn writes(log: &[Access]) -> Vec<Access> {
        log.iter().copied().filter(|a| matches!(a, W(..))).collect()
    }

    #[test]
    fn matches_u_boots_sequence_from_the_preloader() {
        let _regs = trace::reset();
        let log = trace_from(&[(SWCHWRST1, !(1 << 6)), (SWCLKENR1, 1 << 6), (SWCHWRST2, !0)]);
        assert_eq!(log, PRELOADER_LOG);
    }

    #[test]
    fn brings_up_blocks_held_in_reset() {
        let _regs = trace::reset();
        let log = trace_from(&[(SWCHWRST1, !0), (SWCHWRST2, !0)]);
        assert_eq!(writes(&log), writes(PRELOADER_LOG));
    }
}
