//! The display of the recovery.  The T53C, T54, and T57 have RGB panels
//! behind the SoC's display controller (VOP), and the T53 a gray panel on
//! SPI, whose controller also has the picture.  The T53C's panel takes its
//! setup by SPI.
//!
//! The values are those of stock's U-Boot 2.6.18.14.

use core::arch::asm;
use core::convert::Infallible;

use embedded_graphics::mono_font::ascii::FONT_10X20;
use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::pixelcolor::raw::RawU16;
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::Rectangle;
use odp_boot_recovery::{Style, View, draw};
use odp_boot0::Hal;

use super::soc::{self, BACKLIGHT_OFF, CRU, GRF, Pin, apply, read, write};
use super::{Phone, mcu};
use crate::model::{Family, Model};

/// Two pictures, in RAM that is free during the recovery.
const PICTURES: [usize; 2] = [0x0020_0000, 0x0030_0000];

const STYLE: Style<'_, Rgb565> = Style {
    font: &FONT_10X20,
    background: Rgb565::BLACK,
    foreground: Rgb565::WHITE,
    error: Rgb565::new(31, 45, 8),
    margin: 6,
};

const LINE: usize = 64;

/// A VOP timing: the pixel clock in Hz, and the active pixels, the front
/// porch, the pulse, and the back porch of the line and of the picture.
struct Timing {
    clock: u32,
    line: [u32; 4],
    picture: [u32; 4],
}

const T54: Timing = Timing {
    clock: 10_000_000,
    line: [480, 4, 2, 18],
    picture: [272, 8, 2, 8],
};
const T57: Timing = Timing {
    clock: 30_000_000,
    line: [800, 128, 48, 40],
    picture: [480, 13, 3, 29],
};
const T53C_LOW: Timing = Timing {
    clock: 11_000_000,
    line: [320, 28, 10, 20],
    picture: [480, 8, 4, 4],
};
const T53C: Timing = Timing {
    clock: 14_000_000,
    line: [320, 70, 50, 70],
    picture: [480, 8, 4, 4],
};

/// Setups of panels: each command with the length in front, and waits in ms.
const WAIT: u8 = 0x80;

/// Without the contrast and the temperature compensation, which depend on the
/// glass.
#[rustfmt::skip]
const GRAY: &[u8] = &[
    2, 0xd7, 0x9f,
    2, 0xe0, 0x00,
    WAIT | 10,
    1, 0xe3,
    WAIT | 20,
    1, 0xe1,
    1, 0x11,
    1, 0x28,
    WAIT | 50,
    2, 0xc3, 0x02,
    2, 0xc4, 0x07,
    2, 0xd0, 0x1d,
    2, 0xb5, 0x8c,
    1, 0x39,
    2, 0x3a, 0x02,
    2, 0x36, 0x80,
    2, 0xb0, 0x9f,
    2, 0xb1, 0x00,
    2, 0xb4, 0xa0,
    5, 0x30, 0x00, 0x00, 0x00, 0x9f,
    1, 0x20,
    5, 0x2a, 0x00, 0x00, 0x00, 0x77,
    5, 0x2b, 0x00, 0x00, 0x00, 0x9f,
    5, 0xf1, 0x0c, 0x0c, 0x0c, 0x0c,
];

#[rustfmt::skip]
const COLOR_LOW: &[u8] = &[
    1, 0x11,
    WAIT | 120,
    2, 0x36, 0x4c,
    2, 0x3a, 0x55,
    2, 0xf0, 0xc3,
    2, 0xf0, 0x96,
    2, 0xb0, 0x82,
    2, 0xb4, 0x01,
    5, 0xb5, 0x02, 0x02, 0x00, 0x04,
    4, 0xb6, 0xa0, 0x02, 0x3b,
    9, 0xe8, 0x40, 0x8a, 0x00, 0x00, 0x29, 0x0f, 0x32, 0x33,
    3, 0xc0, 0x80, 0x31,
    2, 0xc1, 0x18,
    2, 0xc2, 0xa7,
    2, 0xc5, 0x10,
    15, 0xe0, 0x78, 0x0c, 0x17, 0x11, 0x11, 0x1b, 0x3d, 0x44, 0x4c, 0x38, 0x12, 0x10, 0x1c, 0x1f,
    15, 0xe1, 0xf0, 0x06, 0x11, 0x0c, 0x0e, 0x19, 0x3b, 0x44, 0x4e, 0x3b, 0x16, 0x16, 0x22, 0x26,
    2, 0xf0, 0x3c,
    2, 0xf0, 0x69,
    1, 0x29,
    WAIT | 120,
];

#[rustfmt::skip]
const COLOR_MIDDLE: &[u8] = &[
    1, 0x11,
    WAIT | 120,
    2, 0xf0, 0xc3,
    2, 0xf0, 0x96,
    2, 0xb0, 0x82,
    2, 0xb4, 0x01,
    4, 0xb6, 0xa0, 0x02, 0x3b,
    2, 0xb7, 0xc6,
    9, 0xe8, 0x40, 0x8a, 0x00, 0x00, 0x29, 0x19, 0xa5, 0x33,
    2, 0xc2, 0xa7,
    2, 0xc5, 0x3c,
    15, 0xe0, 0xf0, 0x00, 0x02, 0x0a, 0x0d, 0x1d, 0x35, 0x55, 0x45, 0x3c, 0x17, 0x17, 0x18, 0x1b,
    15, 0xe1, 0xf0, 0x00, 0x02, 0x07, 0x06, 0x04, 0x2e, 0x44, 0x45, 0x0b, 0x17, 0x16, 0x18, 0x1b,
    2, 0xf0, 0x3c,
    2, 0xf0, 0x69,
    2, 0x36, 0x4c,
    2, 0x3a, 0x55,
    1, 0x29,
];

#[rustfmt::skip]
const COLOR_HIGH: &[u8] = &[
    1, 0x01,
    WAIT | 120,
    1, 0x11,
    WAIT | 120,
    2, 0xf0, 0xc3,
    2, 0xf0, 0x96,
    2, 0x36, 0x4c,
    2, 0x3a, 0x55,
    2, 0xb0, 0x82,
    2, 0xb4, 0x02,
    5, 0xb5, 0x04, 0x02, 0x00, 0x10,
    4, 0xb6, 0xb0, 0x22, 0x3b,
    9, 0xe8, 0x40, 0x82, 0x07, 0x18, 0x27, 0x0a, 0xb6, 0x33,
    3, 0xc0, 0x80, 0x25,
    2, 0xc2, 0xa7,
    2, 0xc5, 0x30,
    2, 0xc6, 0x00,
    15, 0xe0, 0xf0, 0x03, 0x08, 0x0c, 0x0d, 0x19, 0x37, 0x44, 0x49, 0x2b, 0x16, 0x16, 0x1c, 0x20,
    15, 0xe1, 0xf0, 0x03, 0x08, 0x0c, 0x0d, 0x19, 0x37, 0x44, 0x49, 0x2b, 0x16, 0x16, 0x1c, 0x20,
    2, 0xf0, 0x3c,
    2, 0xf0, 0x69,
    WAIT | 120,
    1, 0x29,
];

const DISPLAY_ON: u8 = 0x29;
const WRITE_RAM: u8 = 0x2c;

const GRAY_RESET: Pin = Pin { bank: 1, bit: 21 };
/// High for data, and low for commands.
const GRAY_DATA: Pin = Pin { bank: 1, bit: 22 };
const GRAY_GLASS: Pin = Pin { bank: 2, bit: 6 };
const COLOR_RESET: Pin = Pin { bank: 2, bit: 14 };
/// The T57's.
const BACKLIGHT: Pin = Pin { bank: 2, bit: 6 };

/// How a panel is mounted, as `rotation` in Linux's device tree.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Rotation {
    Deg0,
    /// The first row of the panel is at the bottom.
    Deg180,
    /// A row of the picture is a column of the panel, from the bottom up.
    Deg270,
}

enum Panel {
    Gray,
    Rgb {
        timing: &'static Timing,
        rotation: Rotation,
    },
}

pub struct Display {
    family: Family,
    /// `None` for a model without a known display.
    panel: Option<Panel>,
    next: usize,
    lit: bool,
}

impl Display {
    /// Sets up the display, which stays dark until the first picture.
    pub fn new(model: &Model) -> Display {
        let panel = match model.family {
            Family::T53 => Some(Panel::Gray),
            Family::T53c => Some(set_up_t53c()),
            Family::T54 => Some(rgb(&T54, Rotation::Deg180)),
            Family::T57 => Some(rgb(&T57, Rotation::Deg0)),
            Family::Unknown => None,
        };
        if panel.is_some() {
            soc::set_backlight(BACKLIGHT_OFF);
        }
        if let Some(Panel::Gray) = panel {
            set_up_gray();
        }
        Display {
            family: model.family,
            panel,
            next: 0,
            lit: false,
        }
    }

    pub fn show(&mut self, view: &View) {
        let Some(panel) = &self.panel else { return };
        let (width, height, rotation) = match panel {
            Panel::Gray => (360, 160, Rotation::Deg0),
            Panel::Rgb { timing, rotation } => (
                timing.line[0] as usize,
                timing.picture[0] as usize,
                *rotation,
            ),
        };
        let picture = PICTURES[self.next];
        let mut canvas = Canvas {
            // SAFETY: the recovery uses the memory only here, and the VOP
            // shows the other picture.
            pixels: unsafe { core::slice::from_raw_parts_mut(picture as *mut u16, width * height) },
            width,
            rotation,
            scale: if self.family == Family::T57 { 2 } else { 1 },
        };
        let Ok(()) = draw(&mut canvas, &STYLE, view);
        match panel {
            Panel::Gray => send_gray(canvas.pixels),
            Panel::Rgb { timing, .. } => {
                clean(picture, width * height * 2);
                if self.lit {
                    write(VOP + WINDOW, picture as u32);
                    write(VOP, 1);
                } else {
                    start_vop(timing, picture as u32, self.family == Family::T57);
                }
                self.next ^= 1;
            }
        }
        if !self.lit {
            self.lit = true;
            self.light();
        }
    }

    fn light(&self) {
        if self.family == Family::T53 {
            // As long as stock waits after turning the panel on.
            command(&[DISPLAY_ON]);
            Phone::delay_ms(300);
        } else {
            Phone::delay_ms(50);
        }
        let dark = if self.family == Family::T57 { 40 } else { 50 };
        soc::set_backlight(BACKLIGHT_OFF * dark / 100);
        match self.family {
            Family::T53c | Family::T54 => mcu::set_backlight(),
            Family::T57 => BACKLIGHT.drive(true),
            _ => {}
        }
    }
}

struct Canvas<'a> {
    pixels: &'a mut [u16],
    /// Of the panel's rows.
    width: usize,
    rotation: Rotation,
    /// Each pixel of the picture is a square of this many pixels.
    scale: usize,
}

impl OriginDimensions for Canvas<'_> {
    fn size(&self) -> Size {
        let (width, height) = (self.width, self.pixels.len() / self.width);
        let (width, height) = match self.rotation {
            Rotation::Deg270 => (height, width),
            _ => (width, height),
        };
        Size::new((width / self.scale) as u32, (height / self.scale) as u32)
    }
}

impl DrawTarget for Canvas<'_> {
    type Color = Rgb565;
    type Error = Infallible;

    fn draw_iter<I: IntoIterator<Item = Pixel<Rgb565>>>(
        &mut self,
        pixels: I,
    ) -> Result<(), Infallible> {
        for Pixel(at, color) in pixels {
            self.fill_solid(&Rectangle::new(at, Size::new(1, 1)), color)?;
        }
        Ok(())
    }

    fn fill_solid(&mut self, area: &Rectangle, color: Rgb565) -> Result<(), Infallible> {
        let area = area.intersection(&self.bounding_box());
        let start = (area.top_left.x as usize, area.top_left.y as usize);
        let size = (area.size.width as usize, area.size.height as usize);
        let color = RawU16::from(color).into_inner();
        for y in (start.1 * self.scale..).take(size.1 * self.scale) {
            for x in (start.0 * self.scale..).take(size.0 * self.scale) {
                let at = match self.rotation {
                    Rotation::Deg0 => y * self.width + x,
                    Rotation::Deg180 => self.pixels.len() - 1 - (y * self.width + x),
                    Rotation::Deg270 => self.pixels.len() - (x + 1) * self.width + y,
                };
                self.pixels[at] = color;
            }
        }
        Ok(())
    }
}

/// Writes the cached lines to the RAM, which the VOP reads.
fn clean(start: usize, len: usize) {
    for at in (start..start + len).step_by(LINE) {
        // SAFETY: changes no data.
        unsafe { asm!("mcr p15, 0, {}, c7, c10, 1", in(reg) at) };
    }
    // SAFETY: a barrier.
    unsafe { asm!("dsb") };
}

const VOP: usize = 0xff2e_0000;
/// The address of the picture.
const WINDOW: usize = 0x60;

const fn rgb(timing: &'static Timing, rotation: Rotation) -> Panel {
    Panel::Rgb { timing, rotation }
}

/// The rate of the DPLL, which clocks the RAM.
fn dpll() -> u32 {
    let con0 = read(GRF + CRU as usize + 0x20);
    let con1 = read(GRF + CRU as usize + 0x24);
    let divisor = (con1 & 0x3f) * (con0 >> 12 & 7) * (con1 >> 6 & 7);
    (con0 & 0xfff) * (24_000_000 / 1000) / divisor.max(1) * 1000
}

fn start_vop(timing: &Timing, picture: u32, eight_bits: bool) {
    let divisor = (dpll() + timing.clock / 2) / timing.clock;
    apply(&[(CRU + 0x120, 0xccff_0000 | (divisor.clamp(1, 256) - 1))]);

    let [width, front, pulse, back] = timing.line;
    let left = pulse + back;
    let [height, below, sync, above] = timing.picture;
    let top = sync + above;
    let size = (height - 1) << 16 | (width - 1);
    // In 32-bit words.
    let stride = width / 2;
    for (register, value) in [
        (0x14, 0x001e_1000),
        (0x18, 0x6000),
        (0x20, 0x0100_0101),
        // The output's colors: RGB888 or RGB565.
        (0x28, if eight_bits { 0 } else { 0x2_0000 }),
        // The background.
        (0x08, 0),
        (0x100, (left + width + front) << 16 | pulse),
        (0x104, left << 16 | (left + width)),
        (0x108, (top + height + below) << 16 | sync),
        (0x10c, top << 16 | (top + height)),
        (0x5c, stride),
        (WINDOW, picture),
        (0x68, size),
        (0x6c, size),
        (0x70, top << 16 | left),
        // No scaling.
        (0x74, 0x1000_1000),
        (0x80, 0xff0),
        // The second window.
        (0x90, 0),
        // RGB565, and on.
        (0x50, 2 << 1 | 1),
        // Takes the values at the next picture.
        (0x00, 1),
    ] {
        write(VOP + register, value);
    }
}

/// The T53C has one of three glasses, which SARADC channel 5 tells apart.
fn set_up_t53c() -> Panel {
    apply(&[
        (0x20, 0xffff_5555),
        (0x28, 0xffff_1555),
        (0x2c, 0x3_0001),
        (0x30, 0xffff_1115),
        (0x34, 0xf00_0300),
        (0x38, 0xf_000f),
        (0x48, 0x3000_0000),
    ]);
    // The drive strength.
    apply(match read(CHIP) == RK3308C {
        true => &[
            (0x160, 0xff_000f),
            (0x110, 0xffff_aa55),
            (0x114, 0xffff_aaaa),
            (0x118, 0xfff_0aaa),
            (0x11c, 0x3_0002),
        ],
        false => &[
            (0x110, 0xffff_55aa),
            (0x114, 0xffff_5555),
            (0x118, 0xfff_0555),
            (0x11c, 0x3_0001),
        ],
    });
    let (reset_ms, setup, timing) = match read_glass() {
        ..340 => ([10, 10, 200], COLOR_LOW, &T53C_LOW),
        340..850 => ([20, 40, 50], COLOR_MIDDLE, &T53C),
        850.. => ([10, 10, 200], COLOR_HIGH, &T53C),
    };
    for (high, ms) in [true, false, true].into_iter().zip(reset_ms) {
        COLOR_RESET.drive(high);
        Phone::delay_ms(ms);
    }
    set_up_spi();
    run(setup, command_of_nine_bits);
    rgb(timing, Rotation::Deg270)
}

const CHIP: usize = GRF + 0x800;
const RK3308C: u32 = 0x3308c;

const SARADC: usize = 0xff1e_0000;
const SARADC_CTRL: usize = SARADC + 0x8;

fn read_glass() -> u32 {
    // 1 MHz.
    apply(&[(CRU + 0x188, 0x7ff_0017)]);
    write(SARADC_CTRL, 0);
    write(SARADC + 0xc, 8);
    // The power, the interrupt, which tells the end, and the channel.
    write(SARADC_CTRL, 1 << 5 | 1 << 3 | 5);
    let start = Phone::ticks();
    let value = loop {
        if read(SARADC_CTRL) & 1 << 6 != 0 {
            break read(SARADC) & 0x3ff;
        }
        if Phone::since(start) > 10 * Phone::ticks_per_ms() {
            // The one glass that stock's kernels know.
            break 0x3ff;
        }
    };
    write(SARADC_CTRL, 0);
    value
}

/// Runs a setup, and gives each command with the data to `send`.
fn run(mut setup: &[u8], send: fn(&[u8])) {
    while let [first, rest @ ..] = setup {
        setup = rest;
        if first & WAIT != 0 {
            Phone::delay_ms((first & !WAIT).into());
        } else {
            let (command, rest) = rest.split_at(usize::from(*first));
            send(command);
            setup = rest;
        }
    }
}

const SPI: usize = 0xff14_0000;
const SPI_ENABLE: usize = SPI + 0x8;
const SPI_SELECT: usize = SPI + 0xc;
const SPI_STATUS: usize = SPI + 0x24;
const SPI_DATA: usize = SPI + 0x400;

const SPI_BUSY: u32 = 1 << 0;
const SPI_FULL: u32 = 1 << 1;

fn set_up_spi() {
    // 24 MHz from the crystal.
    apply(&[(CRU + 0x180, 0xc07f_8000)]);
    write(SPI_ENABLE, 0);
    // 4 MHz.
    write(SPI + 0x10, 6);
    // As U-Boot, i.e., mode 3 with 8 bits, but without receiving.
    write(SPI, 0x24c1 | 1 << 18);
    write(SPI_ENABLE, 1);
}

fn spi_wait(status: u32) {
    let start = Phone::ticks();
    while read(SPI_STATUS) & status != 0 && Phone::since(start) < Phone::ticks_per_ms() {}
}

fn send(bytes: impl Iterator<Item = u8>) {
    write(SPI_SELECT, 1);
    for byte in bytes {
        spi_wait(SPI_FULL);
        write(SPI_DATA, byte.into());
    }
    spi_wait(SPI_BUSY);
    write(SPI_SELECT, 0);
}

/// The ninth bit, which comes first, tells data from commands.
fn command_of_nine_bits(command: &[u8]) {
    // Eight words are nine bytes.  The words in front, 0, are commands
    // without an effect.
    let padding = command.len().next_multiple_of(8) - command.len();
    let word = |i: usize| match i.checked_sub(padding) {
        None => 0,
        Some(0) => u32::from(command[0]),
        Some(i) => 0x100 | u32::from(command[i]),
    };
    let bit = |at: usize| word(at / 9) >> (8 - at % 9) & 1;
    let bytes = (padding + command.len()) / 8 * 9;
    send((0..bytes).map(|i| (0..8).fold(0, |byte, b| byte << 1 | bit(8 * i + b) as u8)));
}

fn command(command: &[u8]) {
    let (command, data) = command.split_at(1);
    GRAY_DATA.drive(false);
    send(command.iter().copied());
    GRAY_DATA.drive(true);
    send(data.iter().copied());
}

fn set_up_gray() {
    GRAY_GLASS.release();
    GRAY_DATA.drive(true);
    GRAY_RESET.drive(false);
    Phone::delay_ms(10);
    GRAY_RESET.drive(true);
    Phone::delay_ms(200);
    set_up_spi();
    run(GRAY, command);
    let (contrast, compensation) = match GRAY_GLASS.is_high() {
        true => (0x43, [0x12, 0x00, 0x30, 0x14, 0x31, 0x87, 0xa9, 0xfb]),
        false => (0x4a, [0x0c, 0x22, 0x33, 0x02, 0x51, 0x65, 0xcc, 0xcc]),
    };
    command(&[0xc0, contrast, 0x01]);
    let mut words = [0xf4; 9];
    words[1..].copy_from_slice(&compensation);
    command(&words);
}

/// Three pixels are a byte, with the left one in the low bits, and the last
/// byte of a row is on the left.  A light pixel of the picture is dark here.
fn send_gray(pixels: &[u16]) {
    command(&[WRITE_RAM]);
    send(pixels.chunks(360).flat_map(|row| {
        row.rchunks(3).map(|three| {
            [0x03, 0x18, 0xc0]
                .into_iter()
                .zip(three)
                .filter(|(_, pixel)| **pixel != 0)
                .fold(0, |byte, (mask, _)| byte | mask)
        })
    }));
}
