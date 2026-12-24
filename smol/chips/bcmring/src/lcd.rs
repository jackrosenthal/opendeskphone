//! The LCD controller, an ARM PL111, for a TFT panel with 16-bit pixels, in
//! the steps of Linux's `pl111`.

use crate::chipc::{self, Block, LcdPins};
use crate::regs::{self, LCDC};
use crate::timer;

const TIMING0: usize = LCDC;
const TIMING1: usize = LCDC + 0x04;
const TIMING2: usize = LCDC + 0x08;
const TIMING3: usize = LCDC + 0x0C;
const FRAME: usize = LCDC + 0x10;
const CONTROL: usize = LCDC + 0x18;
const INT_ENABLE: usize = LCDC + 0x1C;

const NO_DIVIDER: u32 = 1 << 26;
const ENABLE_LOW: u32 = 1 << 14;
const FALLING_EDGE: u32 = 1 << 13;
const SYNCS_LOW: u32 = 1 << 12 | 1 << 11;

const POWER: u32 = 1 << 11;
/// On, RGB565 for a TFT, and the interrupt at the back porch, which stays
/// masked.
const ON: u32 = 1 << 12 | 1 << 8 | 1 << 5 | 6 << 1 | 1 << 0;

/// Pixels, or lines: the picture, the front porch, the sync pulse, and the
/// back porch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timing {
    pub active: u32,
    pub front: u32,
    pub sync: u32,
    pub back: u32,
}

/// A panel's signals.  Both syncs are active low.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mode {
    pub pixel_hz: u32,
    pub horizontal: Timing,
    pub vertical: Timing,
    /// The data enable is active low.
    pub enable_low: bool,
    /// Pixels change on the falling edge of the pixel clock.
    pub falling_edge: bool,
}

/// Shows the RGB565 frame at the address `frame`, which the controller
/// reads until [`stop`].
pub fn start(mode: &Mode, frame: u32) {
    chipc::bring_up(Block::LCDC);
    // The bus hangs on a write to TIMING2 without the pixel clock.
    chipc::lcd_clock(mode.pixel_hz);
    chipc::lcd_pins(LcdPins::Lcdc);
    regs::write(CONTROL, 0);
    regs::write(INT_ENABLE, 0);
    let (h, v) = (mode.horizontal, mode.vertical);
    regs::write(
        TIMING0,
        (h.back - 1) << 24 | (h.front - 1) << 16 | (h.sync - 1) << 8 | (h.active / 16 - 1) << 2,
    );
    regs::write(
        TIMING1,
        v.back << 24 | v.front << 16 | (v.sync - 1) << 10 | (v.active - 1),
    );
    let mut signals = NO_DIVIDER | (h.active - 1) << 16 | SYNCS_LOW;
    if mode.enable_low {
        signals |= ENABLE_LOW;
    }
    if mode.falling_edge {
        signals |= FALLING_EDGE;
    }
    regs::write(TIMING2, signals);
    regs::write(TIMING3, 0);
    regs::write(FRAME, frame);
    regs::write(CONTROL, ON);
    timer::delay_ms(20);
    regs::write(CONTROL, ON | POWER);
}

/// Ends the reads of the frame.
pub fn stop() {
    if chipc::is_up(Block::LCDC) {
        regs::write(CONTROL, 0);
    }
}
