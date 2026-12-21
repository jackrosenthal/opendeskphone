//! GPIO 0 to 60 and the pad multiplexer, whose function 0 is the GPIO.
//!
//! The data register reads the pins' levels and writes the output latches,
//! which ignore writes while the pin is an input.

use crate::chipc::{self, Block, PIN_MUX};
use crate::regs::{self, GPIO0, GPIO1};

const DIR: usize = 0x400;

pub const PINS: u8 = 61;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pin(u8);

impl Pin {
    pub const fn new(n: u8) -> Pin {
        assert!(n < PINS);
        Pin(n)
    }

    fn base(self) -> usize {
        if self.0 < 32 { GPIO0 } else { GPIO1 }
    }

    fn mask(self) -> u32 {
        1 << (self.0 % 32)
    }
}

/// Brings both banks up from any state.
pub fn init() {
    chipc::bring_up(Block::GPIO0);
    chipc::bring_up(Block::GPIO1);
}

/// Gives `pin`'s pad to function `f` (0 to 15).
pub fn function(pin: Pin, f: u8) {
    let reg = PIN_MUX + (pin.0 as usize / 8) * 4;
    let shift = (pin.0 % 8) * 4;
    regs::modify(reg, |v| v & !(0xF << shift) | ((f & 0xF) as u32) << shift);
}

/// Makes `pin` a GPIO output driving `high`.
pub fn output(pin: Pin, high: bool) {
    function(pin, 0);
    regs::modify(pin.base() + DIR, |v| v | pin.mask());
    set(pin, high);
}

pub fn input(pin: Pin) {
    function(pin, 0);
    regs::modify(pin.base() + DIR, |v| v & !pin.mask());
}

pub fn set(pin: Pin, high: bool) {
    let mask = pin.mask();
    regs::modify(pin.base(), |v| if high { v | mask } else { v & !mask });
}

pub fn get(pin: Pin) -> bool {
    regs::read(pin.base()) & pin.mask() != 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::regs::trace::{self, Access};

    use Access::Write as W;

    #[test]
    fn sets_the_direction_before_the_level() {
        let _regs = trace::reset();
        trace::set(PIN_MUX + 0x14, 0xFFFF_FFFF);
        output(Pin::new(45), true);
        let log = trace::take_log();
        assert_eq!(
            trace::writes(&log, 0..usize::MAX),
            [
                W(PIN_MUX + 0x14, 0xFF0F_FFFF),
                W(GPIO1 + DIR, 1 << 13),
                W(GPIO1, 1 << 13),
            ]
        );
    }
}
