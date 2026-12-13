//! The bring-up from the preloader's handoff to the banner, register for
//! register as U-Boot runs it from the same handoff: timer 1 set up but
//! stopped, then UART1 at 115200 8N1 from the preloader's AHB clock.  The
//! straps, the PLLs, and every other block stay untouched.  The loader
//! prints its banner after [`init`], then calls [`crate::timer::start`].

use crate::cmu::PRELOADER_HCLK;
use crate::{timer, uart};

pub const BAUD: u32 = 115_200;

pub fn init() {
    timer::init(PRELOADER_HCLK);
    uart::UART1.init(PRELOADER_HCLK, BAUD);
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

    #[test]
    fn matches_u_boots_sequence_to_the_banner() {
        let _regs = trace::reset();
        trace::set(SWCHWRST1, !0);
        trace::set(SWCHWRST2, !0);
        init();
        uart::UART1.putc(b'U');
        timer::start();

        let log = trace::take_log();
        let writes: Vec<_> = log
            .iter()
            .filter_map(|a| match *a {
                Access::Write(addr, value) => Some((addr, value)),
                Access::Read(_) => None,
            })
            .collect();
        assert_eq!(
            writes,
            [
                (SWCHWRST2, !1),
                (SWCLKENR2, 1),
                (TIMER1_CTRL, 0x06),
                (SWCHWRST1, !(1 << 6)),
                (SWCLKENR1, 1 << 6),
                (GPIO_D_EN_CLR, 1 << 20),
                (GPIO_D_EN_CLR, 1 << 21),
                (SPCR1, 1 << 26),
                (UART1, 0),
                (UART1 + 0x04, 0x800),
                (UART1 + 0x08, 0x48),
                (UART1 + 0x0C, 5),
                (UART1 + 0x20, 0x1301),
                (UART1 + 0x10, 64),
                (UART1 + 0x14, 64),
                (UART1, 1),
                (UART1 + 0x2C, b'U'.into()),
                (TIMER1_CTRL, 0x86),
            ]
        );
        let reads = [
            SWCHWRST1,
            SWCHWRST2,
            SWCLKENR1,
            SWCLKENR2,
            SPCR1,
            UART1 + 0x34,
        ];
        for a in log {
            if let Access::Read(addr) = a {
                assert!(reads.contains(&addr), "read of {addr:#x}");
            }
        }
    }
}
