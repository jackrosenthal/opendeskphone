//! The backlight, which a PWM of the DVF9A companion chip drives.  The
//! DVF9A is behind the DAIF, which mirrors the chip's first registers.  The
//! register sequences are those of Open Desk Phone's Linux drivers, `dvf9a`
//! and `dvf9a_bl`.

use crate::cmu::{self, CLKDIV5, CLKSWCTL, Clock, Reset};
use crate::regs::{self, DAIF};
use crate::timer;

const RAPU: usize = DAIF + 0xA4;
const WAPU: usize = DAIF + 0x100;
const CTRL: usize = DAIF + 0x1D4;
const WAPU_BUSY: usize = DAIF + 0x1D8;
const PENDING: usize = DAIF + 0x1DC;

const RAPU_VALID: u16 = 1 << 15;
const CTRL_LOAD: u16 = 2;
const MIRRORS: u8 = 0x40;
/// The one register without a mirror: its place holds [`RAPU`].
const RAPU_PORT: u8 = 0x29;
const TIMEOUT_MS: u32 = 100;
const RESET_MS: u32 = 3;

const CLKSWCTL_APU_AUDCLK: u32 = 1 << 16;
const CLKDIV5_APU: u32 = 0xFF << 24;

const PWM_CLOCKS: u8 = 0x1D;
const PWM_CLOCKS_ON: u16 = 7 << 1;
const PWM_CTRL: u8 = 0x27;
/// A period of 256 steps.
const PWM_PERIOD: u16 = 7 << 2;
const PWM_ON: u16 = 1 << 5;
const PWM_DUTY: u8 = 0x47;
const PWM_CONFIG: u8 = 0x49;
const PWM_PRESCALER: u8 = 0x4A;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timeout;

/// Sets the DAIF up and lights the backlight at `brightness`.
pub fn backlight(brightness: u8) -> Result<(), Timeout> {
    // 13.824 MHz, from the audio clock.
    regs::modify(CLKSWCTL, |v| v | CLKSWCTL_APU_AUDCLK);
    regs::modify(CLKDIV5, |v| v & !CLKDIV5_APU);
    cmu::enable(Clock::DAIF);
    cmu::enable(Clock::APU);
    cmu::deassert_reset(Reset::DAIF);
    if load_mirrors().is_err() {
        cmu::assert_reset(Reset::DAIF);
        timer::delay_us(RESET_MS * 1000);
        cmu::deassert_reset(Reset::DAIF);
        timer::delay_us(RESET_MS * 1000);
        load_mirrors()?;
    }
    write_mirror(PWM_CLOCKS, read_mirror(PWM_CLOCKS) | PWM_CLOCKS_ON)?;
    write(PWM_CONFIG, 0)?;
    write_mirror(PWM_CTRL, PWM_PERIOD)?;
    write(PWM_PRESCALER, 255)?;
    write(PWM_DUTY, brightness)?;
    write_mirror(PWM_CTRL, PWM_PERIOD | PWM_ON)
}

fn poll(mut done: impl FnMut() -> bool) -> Result<(), Timeout> {
    let start = timer::ticks();
    while !done() {
        if timer::since(start) > TIMEOUT_MS * timer::ticks_per_ms() {
            return Err(Timeout);
        }
    }
    Ok(())
}

fn mirror(reg: u8) -> usize {
    DAIF + usize::from(reg) * 4
}

/// Copies the DVF9A's registers into the DAIF.
fn load_mirrors() -> Result<(), Timeout> {
    regs::write16(CTRL, CTRL_LOAD);
    let result = (0..MIRRORS).filter(|&r| r != RAPU_PORT).try_for_each(|r| {
        let value = read(r)?;
        timer::delay_us(20);
        regs::write16(mirror(r), value);
        Ok(())
    });
    regs::write16(CTRL, 0);
    result
}

/// Reads a register of the DVF9A, past the mirror.
fn read(reg: u8) -> Result<u16, Timeout> {
    let mut value = 0;
    regs::write16(RAPU, reg.into());
    poll(|| {
        value = regs::read16(RAPU);
        if value & RAPU_VALID == 0 {
            return false;
        }
        let is_same = value >> 8 & 0x7F == u16::from(reg);
        if !is_same {
            // The answer to an older request.
            regs::write16(RAPU, reg.into());
        }
        is_same
    })?;
    Ok(value & 0xFF)
}

/// Writes a register without a mirror.
fn write(reg: u8, value: u8) -> Result<(), Timeout> {
    regs::write16(WAPU, u16::from(reg) << 8 | u16::from(value));
    poll(|| regs::read16(WAPU_BUSY) == 0)
}

fn read_mirror(reg: u8) -> u16 {
    regs::read16(mirror(reg))
}

fn write_mirror(reg: u8, value: u16) -> Result<(), Timeout> {
    let pending = PENDING + 4 * usize::from(reg / 16);
    let is_done = || regs::read16(pending) & 1 << (reg % 16) == 0;
    poll(is_done)?;
    regs::write16(mirror(reg), value);
    poll(is_done)
}
