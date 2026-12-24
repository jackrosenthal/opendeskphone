//! Pin functions, GPIO, and the SYSCFG pad selects.
//!
//! A pin is either a GPIO or hands its pad to a peripheral, which also
//! needs its pad select bit set.

use crate::regs::{self, GPIO, SYSCFG};

const DATA: usize = 0x00;
const DATA_SET: usize = 0x04;
const DATA_CLR: usize = 0x08;
const DIR_OUT: usize = 0x10;
const DIR_IN: usize = 0x14;
const EN_SET: usize = 0x1C;
const EN_CLR: usize = 0x20;
const PULL_EN: usize = 0x28;
const PULL_DIS: usize = 0x2C;
const PULL_UP: usize = 0x34;
const PULL_DOWN: usize = 0x38;

const SPCR1: usize = SYSCFG + 0x54;

/// One pin of banks A to E.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pin(u8);

impl Pin {
    /// Pin `n` (0 to 31) of `bank` (`'A'` to `'E'`).
    pub const fn new(bank: char, n: u8) -> Pin {
        assert!(matches!(bank, 'A'..='E') && n < 32);
        Pin((bank as u8 - b'A') * 32 + n)
    }

    fn reg(self, offset: usize) -> usize {
        GPIO + (self.0 as usize / 32) * 0x60 + offset
    }

    fn mask(self) -> u32 {
        1 << (self.0 % 32)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pull {
    None,
    Up,
    Down,
}

/// Pad select bits: 0 to 31 in SPCR1, 32 to 63 in SPCR2.
pub mod pad {
    pub const EMACA: u8 = 14;
    pub const SPI2: u8 = 19;
    /// UART2 on A28 and A29 when set, E16 and E17 when clear.
    pub const UART2_LOCATION: u8 = 24;
    pub const UART2: u8 = 25;
    pub const UART1: u8 = 26;
    /// The NAND controller.
    pub const FC: u8 = 27;
    pub const QSPI: u8 = 34;
    /// The memory address pads, which share pins with the NAND controller.
    pub const MEMA: core::ops::RangeInclusive<u8> = 40..=46;
}

/// Hands `pin` to its peripheral.
pub fn peripheral(pin: Pin) {
    regs::write(pin.reg(EN_CLR), pin.mask());
}

/// Makes `pin` a GPIO output driving `high`.
pub fn output(pin: Pin, high: bool) {
    set(pin, high);
    regs::write(pin.reg(DIR_OUT), pin.mask());
    regs::write(pin.reg(EN_SET), pin.mask());
}

pub fn input(pin: Pin) {
    regs::write(pin.reg(DIR_IN), pin.mask());
    regs::write(pin.reg(EN_SET), pin.mask());
}

pub fn set(pin: Pin, high: bool) {
    let reg = if high { DATA_SET } else { DATA_CLR };
    regs::write(pin.reg(reg), pin.mask());
}

pub fn get(pin: Pin) -> bool {
    regs::read(pin.reg(DATA)) & pin.mask() != 0
}

pub fn pull(pin: Pin, pull: Pull) {
    match pull {
        Pull::None => regs::write(pin.reg(PULL_DIS), pin.mask()),
        Pull::Up | Pull::Down => {
            let reg = if pull == Pull::Up { PULL_UP } else { PULL_DOWN };
            regs::write(pin.reg(reg), pin.mask());
            regs::write(pin.reg(PULL_EN), pin.mask());
        }
    }
}

pub fn pad(bit: u8, on: bool) {
    let reg = SPCR1 + (bit as usize / 32) * 4;
    let mask = 1 << (bit % 32);
    regs::modify(reg, |v| if on { v | mask } else { v & !mask });
}
