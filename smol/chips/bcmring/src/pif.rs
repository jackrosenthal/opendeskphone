//! The parallel interface, a host bus on the LCD's pads, for writes of
//! bytes, in the steps of Linux's `bcmring-pif`.

use crate::chipc::{self, Block, LcdPins};
use crate::regs::{self, PIF};
use crate::timer;

const SELECT: usize = PIF;
const INTERFACE: usize = PIF + 0x0C;
const DATA_SWAP: usize = PIF + 0x14;
const COMMAND: usize = PIF + 0x34;
const ADDRESS: usize = PIF + 0x38;
const DATA: usize = PIF + 0x3C;

const HIGH_SPEED: u32 = 1 << 8;
const DATA_SWAP_STOCK: u32 = 0x7F7F_3F3F;

const ENABLE: u32 = 1 << 0;
const START: u32 = 1 << 1;
const DONE: u32 = 1 << 2;
const WRITE: u32 = 1 << 3;

const CLOCK_HZ: u32 = 100_000_000;
const TIMEOUT_US: u32 = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timeout;

pub struct Pif(());

impl Pif {
    pub fn new() -> Pif {
        chipc::bring_up(Block::PIF);
        chipc::lcd_clock(CLOCK_HZ);
        chipc::lcd_pins(LcdPins::Pif);
        regs::write(COMMAND, 0);
        regs::write(SELECT, 0);
        regs::write(DATA_SWAP, DATA_SWAP_STOCK);
        regs::modify(INTERFACE, |v| v & !HIGH_SPEED);
        Pif(())
    }

    /// Writes `value` to the bus address `address` (0 to 63).  `started`
    /// runs between the start of the cycle and its end.
    pub fn write(&self, address: u8, value: u8, started: impl FnOnce()) -> Result<(), Timeout> {
        regs::write(COMMAND, 0);
        regs::write(SELECT, 0);
        regs::modify(INTERFACE, |v| v & !HIGH_SPEED);
        regs::write(ADDRESS, address.into());
        regs::write(DATA, value.into());
        regs::write(COMMAND, WRITE | DONE | ENABLE);
        regs::write(COMMAND, WRITE | DONE | ENABLE | START);
        started();
        let start = timer::ticks();
        let mut result = Ok(());
        while regs::read(COMMAND) & DONE == 0 {
            if timer::since(start) > TIMEOUT_US * timer::TICKS_PER_MS / 1000 {
                result = Err(Timeout);
                break;
            }
        }
        regs::write(COMMAND, DONE);
        result
    }
}

impl Default for Pif {
    fn default() -> Self {
        Pif::new()
    }
}
