//! Chip control: soft resets and bus interface gates, the UART clock,
//! PLL2, the reset cause, and the chip soft reset.  PLL1 and the DDR
//! clocks stay as `BootL1` set them.

use crate::regs::{self, CHIPC};
use crate::timer;
use crate::watchdog::{self, Period};

const CHIP_ID: usize = CHIPC;
const SWITCH_CLK: usize = CHIPC + 0x0C;
const UART_CLK: usize = CHIPC + 0x18;
const SPI_CLK: usize = CHIPC + 0x24;
const LCD_CLK: usize = CHIPC + 0x54;
const BUS_INTF: usize = CHIPC + 0x5C;
const PLL_STATUS: usize = CHIPC + 0x60;
const SOFT_RESET1: usize = CHIPC + 0x80;
const SOFT_RESET2: usize = CHIPC + 0x84;
const STICKY: usize = CHIPC + 0x8C;
const PLL2_STATUS: usize = CHIPC + 0xA0;
const PLL2_CONFIG: usize = CHIPC + 0xA4;
const PLL2_PREDIV: usize = CHIPC + 0xA8;
const PLL2_DIVIDER: usize = CHIPC + 0xAC;
const PLL2_CONTROL1: usize = CHIPC + 0xB0;
const PLL2_CONTROL2: usize = CHIPC + 0xB4;
const LCD_PINS: usize = CHIPC + 0x114;
pub(crate) const PIN_MUX: usize = CHIPC + 0x118;
const LCD_PIN_DRIVE: usize = CHIPC + 0x15C;
const LCD_PIN_PULL: usize = CHIPC + 0x170;

/// The power-down bit that only PLL2's clocks have.
const CLK_POWER_DOWN: u32 = 1 << 19;
const CLK_FROM_GPIO: u32 = 1 << 18;
const CLK_BYPASS: u32 = 1 << 17;
const CLK_ENABLE: u32 = 1 << 16;
/// 0 is 256.
const CLK_DIVIDER: u32 = 0xFF;

const PLL_STATUS_CONTROL: u32 = 1 << 31;
const PLL_LOCKED: u32 = 1 << 0;
const PLL_D_RESET: u32 = 1 << 3;
const PLL_A_RESET: u32 = 1 << 2;
const PLL_POWER_DOWN: u32 = 1 << 0;
/// The VCO range above 1.6 GHz.
const PLL_VCO_HIGH: u32 = 1 << 7;
const PREDIV_POWER_DOWN: u32 = 1 << 25;
/// NDIV, the modulator mode (0: integer-N), P2, and P1.
const PREDIV_RATE: u32 = 0x1FF << 8 | 7 << 20 | 0xFF;
/// 1.8 GHz from the crystal: NDIV 72, P1 = P2 = 1.
const PREDIV_1800: u32 = 72 << 8 | 1 << 4 | 1;
/// The analog settings `chipcHw_pll2Enable` writes.
const PLL2_ANALOG: (u32, u32) = (0x3800_0700, 0x0000_0015);
const PLL2_LOCK_MS: u32 = 10;

const SOFT_RESET_CHIP: u32 = 1 << 0;

pub const XTAL_HZ: u32 = 25_000_000;
/// The UART clock that `BootL1` sets: PLL1 at 2 GHz divided by 14.
pub const UART_PLL_HZ: u32 = 142_857_143;

/// A block's soft reset bit in SoftReset1 and bus interface gate bit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Block {
    reset: u8,
    gate: Option<u8>,
}

impl Block {
    pub const TIMER: Block = Block {
        reset: 5,
        gate: None,
    };
    pub const WATCHDOG: Block = Block {
        reset: 6,
        gate: None,
    };
    pub const NAND: Block = Block {
        reset: 7,
        gate: Some(7),
    };
    pub const UART_A: Block = Block {
        reset: 8,
        gate: Some(24),
    };
    pub const UART_B: Block = Block {
        reset: 9,
        gate: Some(25),
    };
    pub const GPIO0: Block = Block {
        reset: 10,
        gate: None,
    };
    pub const GPIO1: Block = Block {
        reset: 11,
        gate: None,
    };
    pub const SPI0: Block = Block {
        reset: 12,
        gate: Some(22),
    };
    pub const PIF: Block = Block {
        reset: 21,
        gate: Some(18),
    };
    pub const LCDC: Block = Block {
        reset: 22,
        gate: Some(14),
    };
    pub const KEYPAD: Block = Block {
        reset: 27,
        gate: Some(15),
    };
}

/// The Ethernet switch's clock and core resets, in SoftReset2.
const SWITCH_RESETS: u32 = 1 << 5 | 1 << 6;
const SWITCH_GATE: u32 = 1 << 8;
const DMAC1_GATE: u32 = 1 << 6;
/// 2 GHz / 20: 100 MHz.
const SWITCH_DIVIDER: u32 = 20;
/// 2 GHz / 40: 50 MHz.
const SPI_DIVIDER: u32 = 40;

/// The LCD clock's source: PLL2 / 2, except on a chip of revision A0.
const LCD_PLL_HZ: u32 = 900_000_000;
const REVISION: u32 = 0xFFF;
const REVISION_A0: u32 = 0xA00;

/// Runs a PLL's clock with `divider`, as Linux's `clk-bcmring-chipc` does.
fn clock(reg: usize, divider: u32) {
    let v = regs::read(reg);
    if v & (CLK_BYPASS | CLK_FROM_GPIO) != 0 || v & CLK_DIVIDER != divider {
        regs::modify(reg, |v| v & !CLK_FROM_GPIO);
        regs::modify(reg, |v| v | CLK_BYPASS);
        regs::modify(reg, |v| v & !CLK_DIVIDER | divider);
        timer::delay_us(1);
        regs::modify(reg, |v| v & !CLK_BYPASS);
    }
    regs::set_bits(reg, CLK_ENABLE);
}

/// Runs the LCD clock, which [`enable_pll2`] must have given a source, at
/// the rate nearest to `hz`.
pub(crate) fn lcd_clock(hz: u32) {
    let source = match regs::read(CHIP_ID) & REVISION {
        REVISION_A0 => 2 * LCD_PLL_HZ,
        _ => LCD_PLL_HZ,
    };
    regs::clear_bits(LCD_CLK, CLK_POWER_DOWN);
    clock(LCD_CLK, ((source + hz / 2) / hz).clamp(1, 255));
}

pub(crate) fn spi_clock() {
    clock(SPI_CLK, SPI_DIVIDER);
}

/// Clocks the Ethernet switch, and releases the switch's resets.
pub(crate) fn bring_up_switch() {
    clock(SWITCH_CLK, SWITCH_DIVIDER);
    regs::set_bits(BUS_INTF, SWITCH_GATE);
    regs::clear_bits(SOFT_RESET2, SWITCH_RESETS);
}

/// Clocks the registers of the switch's DMA controller.
pub(crate) fn open_dmac1() {
    regs::set_bits(BUS_INTF, DMAC1_GATE);
}

/// Resets the switch, which ends the traffic of the DMA controller.
pub(crate) fn reset_switch() {
    regs::set_bits(SOFT_RESET2, SWITCH_RESETS);
}

/// Reads a register without an effect, which the vendor's kernel does
/// before each read of the switch.
pub(crate) fn settle_switch() {
    regs::read(CHIP_ID);
}

/// The block that has the LCD's pads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LcdPins {
    Lcdc = 1,
    Pif = 2,
}

pub(crate) fn lcd_pins(owner: LcdPins) {
    if owner == LcdPins::Pif {
        // 12 mA, and a pull-up on CLFP, as in stock's kernel.
        regs::set_bits(LCD_PIN_DRIVE, 0x0707_7777);
        regs::modify(LCD_PIN_PULL, |v| v & !(3 << 26) | 1 << 26);
    }
    regs::modify(LCD_PINS, |v| v & !3 | owner as u32);
}

/// Opens the block's bus gate and releases the block's reset, writing only
/// what differs.
pub(crate) fn bring_up(block: Block) {
    if let Some(gate) = block.gate {
        regs::set_bits(BUS_INTF, 1 << gate);
    }
    regs::clear_bits(SOFT_RESET1, 1 << block.reset);
}

pub(crate) fn is_up(block: Block) -> bool {
    let gated = block
        .gate
        .is_some_and(|g| regs::read(BUS_INTF) & 1 << g == 0);
    !gated && regs::read(SOFT_RESET1) & 1 << block.reset == 0
}

/// Turns the UART clock on, as found otherwise; returns its rate: the
/// crystal when bypassed, else [`UART_PLL_HZ`].
pub(crate) fn uart_clock() -> u32 {
    regs::set_bits(UART_CLK, CLK_ENABLE);
    if regs::read(UART_CLK) & CLK_BYPASS != 0 {
        XTAL_HZ
    } else {
        UART_PLL_HZ
    }
}

/// The Sticky register, whose bits record the last reset's cause.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sticky(pub u32);

impl Sticky {
    pub const ARM_SOFT_RESET: u32 = 1 << 1;
    pub const ARM_RESET: u32 = 1 << 8;
    pub const CHIP_SOFT_RESET: u32 = 1 << 9;
    pub const CHIP_WARM_RESET: u32 = 1 << 10;
    pub const WATCHDOG_RESET: u32 = 1 << 11;

    pub fn watchdog(self) -> bool {
        self.0 & Self::WATCHDOG_RESET != 0
    }
}

pub fn sticky() -> Sticky {
    Sticky(regs::read(STICKY))
}

/// Clears the watchdog bit.  The reset bits clear when written with 1;
/// the general purpose bits toggle, so every other bit is written 0.
pub fn clear_watchdog_reset() {
    regs::write(STICKY, Sticky::WATCHDOG_RESET);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pll2Timeout;

/// Runs PLL2 at 1.8 GHz, as `chipcHw_pll2Enable` of the GPL mach-bcmring
/// does; returns whether PLL2 changed.  A locked PLL2 at 1.8 GHz is left
/// alone, since the LCD and APM clocks may run from PLL2 already.
pub fn enable_pll2() -> Result<bool, Pll2Timeout> {
    let running = regs::read(PLL2_CONFIG) & (PLL_D_RESET | PLL_A_RESET | PLL_POWER_DOWN) == 0
        && regs::read(PLL2_STATUS) & PLL_LOCKED != 0
        && regs::read(PLL2_PREDIV) & PREDIV_RATE == PREDIV_1800;
    if running {
        return Ok(false);
    }
    regs::write(PLL2_CONFIG, PLL_D_RESET | PLL_A_RESET);
    regs::modify(PLL_STATUS, |v| v | PLL_STATUS_CONTROL);
    regs::write(PLL2_PREDIV, PREDIV_POWER_DOWN | PREDIV_1800);
    regs::write(PLL2_DIVIDER, 0);
    regs::write(PLL2_CONTROL1, PLL2_ANALOG.0);
    regs::write(PLL2_CONTROL2, PLL2_ANALOG.1);
    regs::write(
        PLL2_CONFIG,
        PLL_D_RESET | PLL_A_RESET | PLL_VCO_HIGH | PLL_POWER_DOWN,
    );
    timer::delay_us(1);
    regs::modify(PLL2_CONFIG, |v| v & !(PLL_A_RESET | PLL_POWER_DOWN));
    let start = timer::ticks();
    while regs::read(PLL2_STATUS) & PLL_LOCKED == 0 {
        if timer::since(start) > PLL2_LOCK_MS * timer::TICKS_PER_MS {
            return Err(Pll2Timeout);
        }
    }
    regs::modify(PLL2_CONFIG, |v| v & !PLL_D_RESET);
    Ok(true)
}

/// Resets the chip, as Linux restarts the BCMRING: the UART and SPI clocks
/// on the crystal for the boot ROM, then the chip soft reset.  The ARM
/// clock stays on PLL1, since the code runs from DDR.  Should the reset
/// not take, the watchdog resets the chip 10 s later: a watchdog that
/// survives the reset could otherwise reset the next boot before the
/// loader feeds it.
pub fn soft_reset() -> ! {
    regs::modify(UART_CLK, |v| v | CLK_BYPASS);
    regs::modify(SPI_CLK, |v| v | CLK_BYPASS);
    regs::modify(SOFT_RESET1, |v| v | SOFT_RESET_CHIP);
    watchdog::start(Period::from_secs(10));
    loop {
        core::hint::spin_loop();
    }
}

#[cfg(test)]
mod tests {
    use std::vec::Vec;

    use super::*;
    use crate::regs::trace::{self, Access};

    use Access::Write as W;

    fn pll2_writes() -> Vec<Access> {
        trace::writes(&trace::take_log(), CHIPC..CHIPC + 0x1000)
    }

    #[test]
    fn programs_pll2_as_chipc_hw_does() {
        let _regs = trace::reset();
        trace::set(PLL2_CONFIG, PLL_POWER_DOWN);
        trace::set(PLL2_STATUS, PLL_LOCKED);
        assert_eq!(enable_pll2(), Ok(true));
        assert_eq!(
            pll2_writes(),
            [
                W(PLL2_CONFIG, 0x0C),
                W(PLL_STATUS, 0x8000_0000),
                W(PLL2_PREDIV, 0x0200_4811),
                W(PLL2_DIVIDER, 0),
                W(PLL2_CONTROL1, 0x3800_0700),
                W(PLL2_CONTROL2, 0x15),
                W(PLL2_CONFIG, 0x8D),
                W(PLL2_CONFIG, 0x88),
                W(PLL2_CONFIG, 0x80),
            ]
        );
    }

    #[test]
    fn leaves_a_running_pll2_at_1800_mhz() {
        let _regs = trace::reset();
        trace::set(PLL2_CONFIG, PLL_VCO_HIGH);
        trace::set(PLL2_STATUS, PLL_LOCKED);
        trace::set(PLL2_PREDIV, PREDIV_POWER_DOWN | PREDIV_1800);
        assert_eq!(enable_pll2(), Ok(false));
        assert_eq!(pll2_writes(), []);

        trace::set(PLL2_PREDIV, PREDIV_POWER_DOWN | 64 << 8 | 0x11);
        assert_eq!(enable_pll2(), Ok(true));
    }

    #[test]
    fn reports_a_pll2_that_never_locks() {
        let _regs = trace::reset();
        timer::init();
        assert_eq!(enable_pll2(), Err(Pll2Timeout));
        // The digital reset stays asserted.
        assert_eq!(regs::read(PLL2_CONFIG), PLL_D_RESET | PLL_VCO_HIGH);
    }

    #[test]
    fn brings_up_only_what_is_down() {
        let _regs = trace::reset();
        trace::set(BUS_INTF, 1 << 24);
        bring_up(Block::UART_A);
        assert_eq!(pll2_writes(), []);

        trace::set(SOFT_RESET1, 1 << 8 | 1 << 27);
        trace::set(BUS_INTF, 1 << 24);
        bring_up(Block::KEYPAD);
        assert_eq!(
            pll2_writes(),
            [W(BUS_INTF, 1 << 24 | 1 << 15), W(SOFT_RESET1, 1 << 8)]
        );
        assert!(!is_up(Block::UART_A));
        assert!(is_up(Block::KEYPAD));
    }
}
