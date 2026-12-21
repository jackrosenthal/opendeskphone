//! The bring-up from the handoff to the banner: timer 1, then UART A at
//! 115200 8N1 from the UART clock that `BootL1` set.  Beyond the two
//! blocks, chip control is only read, unless a block is held in reset or
//! gated.

use crate::{timer, uart};

pub const BAUD: u32 = 115_200;

/// Brings up the timer and UART A, then calls `banner`.
pub fn init(banner: impl FnOnce()) {
    timer::init();
    uart::UART_A.init(BAUD);
    banner();
}

#[cfg(test)]
mod tests {
    use std::vec::Vec;

    use super::*;
    use crate::regs::trace::{self, Access};

    const UART_CLK: usize = 0x8000_0018;
    const BUS_INTF: usize = 0x8000_005C;
    const SOFT_RESET1: usize = 0x8000_0080;
    const TIMER1: usize = 0x8001_7020;
    const UART: usize = 0x8001_2000;

    use Access::{Read as R, Write as W};

    /// From `BootL1`'s handoff: UART A running from PLL1, every block
    /// out of reset and clocked.
    const BOOTL1_LOG: &[Access] = &[
        R(SOFT_RESET1),
        W(TIMER1 + 0x08, 0),
        W(TIMER1, !0),
        W(TIMER1 + 0x0C, 1),
        W(TIMER1 + 0x08, 0xC2),
        R(BUS_INTF),
        R(SOFT_RESET1),
        R(UART + 0x30),
        R(UART + 0x18),
        R(BUS_INTF),
        R(SOFT_RESET1),
        R(UART_CLK),
        R(UART_CLK),
        W(UART + 0x30, 0),
        W(UART + 0x44, 0x7FF),
        W(UART + 0x24, 77),
        W(UART + 0x28, 32),
        W(UART + 0x2C, 0x70),
        W(UART + 0x30, 0x301),
        R(UART + 0x18),
        W(UART, b'U' as u32),
    ];

    fn trace_from(state: &[(usize, u32)]) -> Vec<Access> {
        for &(addr, value) in state {
            trace::set(addr, value);
        }
        trace::set(UART + 0x18, 0x80);
        init(|| uart::UART_A.putc(b'U'));
        trace::take_log()
    }

    #[test]
    fn from_boot_l1() {
        let _regs = trace::reset();
        let log = trace_from(&[
            (UART_CLK, 1 << 16 | 14),
            (BUS_INTF, 1 << 24),
            (UART + 0x30, 0x301),
        ]);
        assert_eq!(log, BOOTL1_LOG);
    }

    #[test]
    fn brings_up_blocks_held_in_reset() {
        let _regs = trace::reset();
        let log = trace_from(&[(SOFT_RESET1, 1 << 5 | 1 << 8), (UART_CLK, 1 << 17)]);
        let mut expected = std::vec![W(SOFT_RESET1, 1 << 8)];
        expected.extend(trace::writes(&BOOTL1_LOG[..5], 0..usize::MAX));
        expected.extend([
            W(BUS_INTF, 1 << 24),
            W(SOFT_RESET1, 0),
            W(UART_CLK, 1 << 17 | 1 << 16),
            W(UART + 0x30, 0),
            W(UART + 0x44, 0x7FF),
            W(UART + 0x24, 13),
            W(UART + 0x28, 36),
        ]);
        expected.extend(trace::writes(&BOOTL1_LOG[17..], 0..usize::MAX));
        assert_eq!(trace::writes(&log, 0..usize::MAX), expected);
    }
}
