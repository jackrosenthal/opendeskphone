//! The keypad controller, polled: the controller scans the matrix by
//! itself and holds each key's debounced state.  Column `c` is GPIO 43 +
//! `c` and row `r` is GPIO 52 + `r`, both on pad function 1.

use core::ops::RangeInclusive;

use crate::chipc::{self, Block};
use crate::gpio::{self, Pin};
use crate::regs::{self, KEYPAD};
use crate::timer;

const STATE: usize = KEYPAD;
const PRESCALE: usize = KEYPAD + 0x14;
const DEBOUNCE: usize = KEYPAD + 0x18;
const CTRL: usize = KEYPAD + 0x1C;

const CTRL_ENABLE: u32 = 1 << 0;
const CTRL_IRQ_ENABLE: u32 = 1 << 1;
/// Cleared and set by the vendor driver; meanings unknown.
const CTRL_BIT3: u32 = 1 << 3;
const CTRL_BIT4: u32 = 1 << 4;

/// The bus clock that `BootL1` sets, which the prescaler counts.
const BUS_HZ: u32 = 166_666_667;
const SAMPLE_HZ: u32 = 9000;
/// The controller cycles through nine lines.
const LINES: u32 = 9;
/// 10 ms of samples, as Linux debounces the VVX keys.
const DEBOUNCE_SAMPLES: u32 = 90;
/// Two debounce periods: enough for every key's state to settle.
const SETTLE_MS: u32 = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Key {
    pub row: u8,
    pub col: u8,
}

/// Brings the controller up from any state with the matrix's `columns`
/// and `rows`, without interrupts, and waits until the keys' states
/// settle.
pub fn init(columns: RangeInclusive<u8>, rows: RangeInclusive<u8>) {
    chipc::bring_up(Block::KEYPAD);
    for c in columns {
        gpio::function(Pin::new(43 + c), 1);
    }
    for r in rows {
        gpio::function(Pin::new(52 + r), 1);
    }
    regs::modify(CTRL, |v| v & !(CTRL_ENABLE | CTRL_IRQ_ENABLE));
    regs::modify(CTRL, |v| v & !CTRL_BIT3);
    regs::modify(CTRL, |v| v | CTRL_BIT4);
    regs::write(DEBOUNCE, DEBOUNCE_SAMPLES);
    regs::write(PRESCALE, BUS_HZ / SAMPLE_HZ / LINES - 1);
    regs::modify(CTRL, |v| v | CTRL_ENABLE);
    timer::delay_ms(SETTLE_MS);
}

/// Whether `key` (row 0 to 9, column 0 to 8) is down.  Each state register
/// holds rows 2n (bits 24:16) and 2n + 1 (bits 8:0), with a 0 bit for a key
/// that is down.
pub fn pressed(key: Key) -> bool {
    let state = regs::read(STATE + 4 * (key.row as usize / 2));
    let shift = if key.row.is_multiple_of(2) { 16 } else { 0 };
    state >> shift & 1 << key.col == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::regs::trace::{self, Access};

    use Access::Write as W;

    #[test]
    fn reads_active_low_rows_in_pairs() {
        let _regs = trace::reset();
        // Home (row 3, column 5) and Select (row 3, column 6) down.
        trace::set(STATE + 4, 0x01FF_01FF & !(1 << 5 | 1 << 6));
        let home = Key { row: 3, col: 5 };
        let select = Key { row: 3, col: 6 };
        assert!(pressed(home) && pressed(select));
        assert!(!pressed(Key { row: 2, col: 5 }));
        assert!(!pressed(Key { row: 3, col: 4 }));
    }

    #[test]
    fn init_trace() {
        let _regs = trace::reset();
        timer::init();
        trace::set(CTRL, CTRL_BIT3 | CTRL_IRQ_ENABLE);
        init(2..=7, 0..=6);
        let mux = chipc::PIN_MUX;
        assert_eq!(
            trace::writes(&trace::take_log(), mux..KEYPAD + 0x20),
            [
                W(mux + 0x14, 0x0010_0000),
                W(mux + 0x14, 0x0110_0000),
                W(mux + 0x14, 0x1110_0000),
                W(mux + 0x18, 0x0000_0001),
                W(mux + 0x18, 0x0000_0011),
                W(mux + 0x18, 0x0000_0111),
                W(mux + 0x18, 0x0001_0111),
                W(mux + 0x18, 0x0011_0111),
                W(mux + 0x18, 0x0111_0111),
                W(mux + 0x18, 0x1111_0111),
                W(mux + 0x1C, 0x0000_0001),
                W(mux + 0x1C, 0x0000_0011),
                W(mux + 0x1C, 0x0000_0111),
                W(CTRL, CTRL_BIT3),
                W(CTRL, 0),
                W(CTRL, CTRL_BIT4),
                W(DEBOUNCE, 90),
                W(PRESCALE, 2056),
                W(CTRL, CTRL_BIT4 | CTRL_ENABLE),
            ]
        );
    }
}
