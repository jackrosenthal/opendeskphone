//! The microcontroller, which knows the hardware version, sets the
//! backlight, and has a watchdog.

use odp_boot0::Hal;

use super::Phone;
use super::soc::Pin;

const CS: Pin = Pin { bank: 4, bit: 10 };
const CLOCK: Pin = Pin { bank: 4, bit: 30 };
const DATA: Pin = Pin { bank: 4, bit: 16 };

const SET_BACKLIGHT: u32 = 2;
const SET_WATCHDOG: u32 = 3;
const SET_LEDS: u32 = 4;
const GET_VERSION: u32 = 14;

const HALF_CLOCK_US: u32 = 125;
const SELECT_US: u32 = 500;

fn delay_us(us: u32) {
    let start = Phone::ticks();
    while Phone::since(start) < us * (Phone::ticks_per_ms() / 1000) {}
}

fn select(on: bool) {
    CS.drive(!on);
    delay_us(SELECT_US);
}

fn send(value: u32, bits: u32) {
    for bit in (0..bits).rev() {
        DATA.drive(value >> bit & 1 != 0);
        delay_us(HALF_CLOCK_US);
        CLOCK.drive(false);
        delay_us(HALF_CLOCK_US);
        CLOCK.drive(true);
    }
}

fn command(command: u32, value: u32, bits: u32) {
    select(true);
    send(command, 4);
    send(value, bits);
    delay_us(HALF_CLOCK_US);
    DATA.drive(true);
    select(false);
}

/// Ends a message that an earlier program left unfinished.
pub fn set_up() {
    CLOCK.drive(true);
    DATA.drive(true);
    select(true);
    select(false);
}

pub fn version() -> u64 {
    select(true);
    send(GET_VERSION, 4);
    DATA.release();
    delay_us(HALF_CLOCK_US);
    let mut value = 0;
    for _ in 0..64 {
        CLOCK.drive(false);
        delay_us(HALF_CLOCK_US);
        value = value << 1 | u64::from(DATA.is_high());
        CLOCK.drive(true);
        delay_us(HALF_CLOCK_US);
    }
    select(false);
    value
}

/// Restarts the phone after `seconds`, up to 200, without another call.  0
/// turns the watchdog off.
pub fn set_watchdog(seconds: u8) {
    command(SET_WATCHDOG, seconds.into(), 8);
}

/// What U-Boot sends.
pub fn set_leds() {
    command(SET_LEDS, 1, 32);
}

/// Half of the full brightness.
pub fn set_backlight() {
    command(SET_BACKLIGHT, 0x3232, 16);
}
