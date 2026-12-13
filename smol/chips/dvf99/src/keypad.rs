//! The keypad matrix, polled: one column driven at a time, the rows read
//! back.  Columns 0 to 5 are E23 to E28 and column 6 is A26; rows 0 to 4
//! are E18 to E22 and rows 5 to 7 are E29 to E31, pulled up.

use crate::gpio::{self, Pin, Pull};
use crate::regs::{self, KEYPAD};
use crate::timer;

const CTRL: usize = KEYPAD;
const ROWS: usize = KEYPAD + 0x04;
const COLS: usize = KEYPAD + 0x08;

/// Rows 0 to 7 and columns 0 to 6 enabled.
const CTRL_ENABLE: u32 = 0xFF << 8 | 0x7F;
const ALL_COLUMNS: u32 = 0x7F;
/// How long a driven column takes to settle.
const DISCHARGE_US: u32 = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Key {
    pub row: u8,
    pub col: u8,
}

pub fn init() {
    for n in 23..=28 {
        gpio::peripheral(Pin::new('E', n));
    }
    gpio::peripheral(Pin::new('A', 26));
    for n in (18..=22).chain(29..=31) {
        let pin = Pin::new('E', n);
        gpio::pull(pin, Pull::Up);
        gpio::peripheral(pin);
    }
    regs::write(CTRL, CTRL_ENABLE);
    regs::write(COLS, ALL_COLUMNS);
}

pub fn pressed(key: Key) -> bool {
    regs::write(COLS, 1 << key.col);
    timer::delay_us(DISCHARGE_US);
    let rows = regs::read(ROWS);
    regs::write(COLS, ALL_COLUMNS);
    rows & 1 << key.row != 0
}
