//! Registers, the pins, and what the models have on them.

use core::ptr::{read_volatile, write_volatile};

use odp_boot0::Hal;

use super::Phone;
use crate::model::{Family, Key};

pub fn read(address: usize) -> u32 {
    // SAFETY: the callers pass addresses of registers.
    unsafe { read_volatile(address as *const u32) }
}

pub fn write(address: usize, value: u32) {
    // SAFETY: as for `read`.
    unsafe { write_volatile(address as *mut u32, value) }
}

pub fn modify(address: usize, clear: u32, set: u32) {
    write(address, read(address) & !clear | set);
}

pub const GRF: usize = 0xff00_0000;
/// Left by the DDR's setup.
pub const RAM_SIZE: usize = GRF + 0x508;
/// `GRF_OS_REG7`, for [`Crashes`](crate::bank::Crashes).
pub const CRASHES: usize = GRF + 0x51c;

// Offsets from `GRF`.  In most registers, the high half is the write mask of
// the low half.
pub const CRU: u32 = 0x50_0000;
const PWM: u32 = 0x18_0000;

type Settings = &'static [(u32, u32)];

/// The console's pins, and those of the microcontroller.
const FIRST: Settings = &[(0x40, 0xf_0005), (0x314, 0xc_0004), (0x98, 0xf0_00a0)];

/// The pins, the I/O voltage, and the pixel clock of the display.
const fn display(family: Family) -> Settings {
    match family {
        Family::T53 => &[
            (0x34, 0xff_0000),
            (0x40, 0x3000_0000),
            (0x34, 0xf00_0300),
            (0x38, 0xf_000f),
            (CRU + 0x180, 0xffff_ffff),
        ],
        Family::T54 => &[
            (0x20, 0xffff_5555),
            (0x28, 0xffff_1555),
            (0x2c, 0x3_0001),
            (0x30, 0xffff_1115),
            (0x110, 0x3_0001),
            (CRU + 0x120, 0xccff_0002),
        ],
        Family::T57 => &[
            (0x20, 0xffff_5555),
            (0x28, 0xffff_1555),
            (0x2c, 0x3_0001),
            (0x30, 0xffff_1115),
            (0x34, 0xfff_0661),
            (0x48, 0xc03c_c03c),
            (0x50, 0x3_0003),
            (0x610, 0x700_0300),
            (0x110, 0xffff_aaab),
            (0x114, 0xffff_aaaa),
            (0x118, 0xffff_aaaa),
            (0x124, 0xc03c_8028),
            (0x128, 0x3_0002),
            (CRU + 0x120, 0xccff_0800),
        ],
        Family::T53c | Family::Unknown => &[],
    }
}

/// The high time of the PWM outputs for the backlight and the CPU's voltage.
const fn duty(family: Family) -> (u32, u32) {
    match family {
        Family::T53c => (0x1f40, 0x18b),
        Family::T57 => (0xc80, 0x121),
        _ => (0xfa0, 0x18b),
    }
}

pub const BACKLIGHT_OFF: u32 = 0x1f40;

fn set_up_pwm(channel: u32, period: u32, duty: u32) {
    let at = PWM + channel * 0x10;
    apply(&[
        (at + 0xc, 0x40),
        (at + 0x4, period),
        (at + 0x8, duty),
        (at + 0xc, 0x18),
        (at + 0xc, 0x1b),
    ]);
}

/// `dark` of [`BACKLIGHT_OFF`] is the part of the time in which the backlight
/// is off.
pub fn set_backlight(dark: u32) {
    set_up_pwm(2, BACKLIGHT_OFF, dark);
}

/// The pins of the PWM outputs and the keys, and Ethernet.
const LAST: Settings = &[
    (0x08, 0xc000_4000),
    (0x60, 0xfff_0fff),
    (0x08, 0x33ff_0000),
    (0x00, 0xfcff_0000),
    // Pull-downs, so that a key raises its row only from a driven column.
    (0xa0, 0xfcff_a8aa),
    (0xa4, 0x33ff_22aa),
    (0x08, 0xc00_4400),
    // The flash's pull-ups.
    (0xd0, 0xfff_0555),
    // RMII with the clock from outside, at 100 Mbit/s.
    (0xe0, 0xc_0008),
    (0x80, 0xfff_0aaa),
    (0x88, 0xffc0_aa00),
    (0x314, 0x4000_4004),
    (CRU + 0x320, 0x4000_4000),
    (CRU + 0x324, 0x4003_0000),
    (CRU + 0x1ac, 0xc01f_c017),
    (0x4a0, 0x1f_0013),
];

pub fn apply(settings: &[(u32, u32)]) {
    for &(offset, value) in settings {
        write(GRF + offset as usize, value);
    }
}

/// Before the microcontroller tells the model.
pub fn set_up_console() {
    apply(FIRST);
}

/// What U-Boot sets up for the kernels, except for the display's controller.
pub fn set_up(family: Family) {
    apply(display(family));
    let (backlight, core) = duty(family);
    set_up_pwm(2, BACKLIGHT_OFF, backlight);
    set_up_pwm(0, 0x21d, core);
    apply(LAST);
}

/// Stops the DMA that a U-Boot may have left running.
pub fn reset_ethernet() {
    write(GRF + CRU as usize + 0x41c, 0x2000_2000);
    Phone::delay_ms(1);
    write(GRF + CRU as usize + 0x41c, 0x2000_0000);
    Phone::delay_ms(1);
}

/// Has no effect on a watchdog that is off.
pub fn feed_watchdog() {
    write(0xff08_000c, 0x76);
}

/// A pin that is a GPIO.
#[derive(Clone, Copy)]
pub struct Pin {
    pub bank: usize,
    pub bit: u32,
}

impl Pin {
    const fn base(self) -> usize {
        0xff22_0000 + self.bank * 0x1_0000
    }

    pub fn drive(self, high: bool) {
        modify(self.base(), 1 << self.bit, u32::from(high) << self.bit);
        modify(self.base() + 4, 0, 1 << self.bit);
    }

    pub fn release(self) {
        modify(self.base() + 4, 1 << self.bit, 0);
    }

    pub fn is_high(self) -> bool {
        read(self.base() + 0x50) >> self.bit & 1 != 0
    }
}

const ROWS: [u32; 6] = [8, 9, 10, 11, 12, 14];
const COLUMNS: [u32; 7] = [0, 1, 2, 3, 5, 6, 7];

pub fn is_pressed((row, column): Key) -> bool {
    let pin = |bit| Pin { bank: 0, bit };
    for column in COLUMNS {
        pin(column).release();
    }
    let row = pin(ROWS[row as usize]);
    row.release();
    Phone::delay_ms(1);
    // A row that is up without a column is no key.
    let idle = row.is_high();
    let column = pin(COLUMNS[column as usize]);
    column.drive(true);
    Phone::delay_ms(1);
    let pressed = row.is_high();
    column.release();
    pressed && !idle
}

/// An LED, which is lit when low.
#[derive(Clone, Copy)]
pub enum Led {
    Speaker,
    Mute,
}

impl Led {
    pub fn set(self, family: Family, on: bool) {
        // The T57's mute LED is where the others have the headset LED.
        let bit = match (self, family) {
            (Led::Speaker, _) => 12,
            (Led::Mute, Family::T57) => 7,
            (Led::Mute, _) => 13,
        };
        Pin { bank: 3, bit }.drive(!on);
    }
}

const UART: usize = 0xff0a_0000;

/// 1500000 baud, 8 data bits, and no parity, as U-Boot sets up.
pub fn set_up_uart() {
    for (offset, value) in [
        (0x4, 0),
        (0xc, 0x83),
        (0x0, 1),
        (0x4, 0),
        (0xc, 3),
        (0x8, 1),
    ] {
        write(UART + offset, value);
    }
}

pub fn putc(byte: u8) {
    let start = Phone::ticks();
    // Transmit register empty.
    while read(UART + 0x14) & 0x20 == 0 {
        if Phone::since(start) > Phone::ticks_per_ms() {
            return;
        }
    }
    write(UART, byte.into());
}
