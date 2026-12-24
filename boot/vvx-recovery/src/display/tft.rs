//! The color panels, which the LCD controller drives.  Most take a setup
//! over SPI.

use alloc::boxed::Box;
use core::mem::MaybeUninit;

use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::prelude::*;
use odp_smol_bcmring::gpio::{self, Pin};
use odp_smol_bcmring::lcd::{self, Mode, Timing};
use odp_smol_bcmring::spi::Spi;
use odp_smol_bcmring::timer;

use super::{Driver, Picture, Timeout};
use crate::model::{Board, Panel};

/// The switch of the panel's supply, active low.
const POWER: Pin = Pin::new(27);

const fn timing([active, front, sync, back]: [u32; 4]) -> Timing {
    Timing {
        active,
        front,
        sync,
        back,
    }
}

const FX03056: Mode = Mode {
    pixel_hz: 8_037_000,
    horizontal: timing([320, 20, 1, 68]),
    vertical: timing([240, 4, 4, 18]),
    enable_low: true,
    falling_edge: true,
};
const WM_F3224VT: Mode = Mode {
    pixel_hz: 8_068_000,
    horizontal: timing([320, 18, 1, 70]),
    vertical: timing([240, 10, 1, 13]),
    enable_low: false,
    falling_edge: true,
};
const FG040370: Mode = Mode {
    pixel_hz: 11_071_000,
    horizontal: timing([480, 8, 1, 42]),
    vertical: timing([272, 4, 10, 2]),
    enable_low: false,
    falling_edge: false,
};
const AM_480272: Mode = Mode {
    pixel_hz: 8_677_440,
    horizontal: timing([480, 2, 2, 40]),
    vertical: timing([272, 2, 10, 2]),
    enable_low: false,
    falling_edge: true,
};
const AM_240320: Mode = Mode {
    pixel_hz: 6_926_000,
    horizontal: timing([240, 38, 10, 10]),
    vertical: timing([320, 8, 4, 4]),
    enable_low: false,
    falling_edge: true,
};

/// The registers of the NT39016 and their values, the one that starts the
/// panel first.
const NT39016: [(u8, u8); 19] = [
    (0x00, 0x07),
    (0x01, 0x00),
    (0x02, 0x00),
    (0x03, 0xcc),
    (0x04, 0x46),
    (0x05, 0x0d),
    (0x07, 0x00),
    (0x08, 0x08),
    (0x09, 0x40),
    (0x0a, 0x88),
    (0x0b, 0x88),
    (0x0c, 0x20),
    (0x0d, 0x20),
    (0x0e, 0x6e),
    (0x0f, 0xa6),
    (0x10, 0x04),
    (0x11, 0x24),
    (0x12, 0x1c),
    (0x20, 0x00),
];

/// Commands of the ST7789V, each with the data.
#[rustfmt::skip]
const ST7789V: [&[u8]; 16] = [
    &[0x36, 0x00],
    &[0x3a, 0x55],
    &[0xb2, 0x0c, 0x0c, 0x00, 0x33, 0x33],
    &[0xb7, 0x35],
    &[0xbb, 0x28],
    &[0xc0, 0x2c],
    &[0xc2, 0x01],
    &[0xc3, 0x10],
    &[0xc4, 0x20],
    &[0xc6, 0x0f],
    &[0xd0, 0xa4, 0xa1],
    &[0xe0, 0xd0, 0x00, 0x02, 0x07, 0x0a, 0x28, 0x32, 0x44, 0x42, 0x06, 0x0e, 0x12, 0x14, 0x17],
    &[0xe1, 0xd0, 0x00, 0x02, 0x07, 0x0a, 0x28, 0x31, 0x54, 0x47, 0x0e, 0x1c, 0x17, 0x1b, 0x1e],
    &[0x20],
    &[0xb0, 0x11, 0xf0],
    &[0xb1, 0xc0, 0x08, 0x14],
];
const EXIT_SLEEP: &[u8] = &[0x11];
const DISPLAY_ON: &[u8] = &[0x29];

struct Tft {
    frame: &'static mut [MaybeUninit<u16>],
    /// On a panel that stands on its side, whose first row is the picture's
    /// right edge.
    on_side: bool,
    refresh: Box<dyn Fn() -> Result<(), Timeout>>,
}

/// SPI for the panel.  `others` are the chip selects of the bus's other
/// devices.
fn bus(vvx500: bool, others: &[u8]) -> Spi {
    for &pin in others {
        gpio::output(Pin::new(pin), true);
    }
    match vvx500 {
        true => Spi::new([22, 23, 24].map(Pin::new), Pin::new(25)),
        false => Spi::new([38, 39, 40].map(Pin::new), Pin::new(36)),
    }
}

fn power_on() {
    gpio::output(POWER, false);
    timer::delay_ms(50);
}

pub(super) fn new(
    panel: Panel,
    frame: &'static mut [MaybeUninit<u16>],
) -> Result<Box<dyn Driver>, Timeout> {
    frame.fill(MaybeUninit::new(0));
    let address = frame.as_ptr() as u32;
    let mut refresh: Box<dyn Fn() -> Result<(), Timeout>> = Box::new(|| Ok(()));
    match panel {
        Panel::Fx03056(board) => {
            if matches!(board, Board::Vvx401 | Board::Vvx350) {
                power_on();
            }
            let spi = match board {
                Board::Vvx400 | Board::Vvx401 => bus(false, &[37, 41]),
                Board::Vvx350 => bus(false, &[37]),
                Board::Vvx500 => bus(true, &[21, 51]),
            };
            lcd::start(&FX03056, address);
            fx03056(&spi)?;
            timer::delay_ms(50);
            refresh = Box::new(move || fx03056(&spi));
        }
        Panel::WmF3224vt | Panel::Fg040370 => {
            let spi = bus(true, &[21, 51]);
            nt39016(&spi, &NT39016)?;
            let mode = match panel {
                Panel::WmF3224vt => &WM_F3224VT,
                _ => &FG040370,
            };
            lcd::start(mode, address);
            nt39016(&spi, &NT39016[..1])?;
            timer::delay_ms(150);
            refresh = Box::new(move || nt39016(&spi, &NT39016));
        }
        Panel::Am240320 => {
            power_on();
            let spi = bus(false, &[]);
            timer::delay_ms(150);
            st7789v(&spi, EXIT_SLEEP)?;
            timer::delay_ms(120);
            ST7789V.iter().try_for_each(|c| st7789v(&spi, c))?;
            lcd::start(&AM_240320, address);
            st7789v(&spi, DISPLAY_ON)?;
        }
        _ => {
            power_on();
            lcd::start(&AM_480272, address);
        }
    }
    Ok(Box::new(Tft {
        frame,
        on_side: panel == Panel::Am240320,
        refresh,
    }))
}

fn fx03056(spi: &Spi) -> Result<(), Timeout> {
    spi.write(8, [0x70, 0x00, 0x01])?;
    Ok(spi.write(8, [0x72, 0x21, 0x00])?)
}

fn nt39016(spi: &Spi, registers: &[(u8, u8)]) -> Result<(), Timeout> {
    registers.iter().try_for_each(|&(register, value)| {
        spi.write(8, [u16::from(register) << 2 | 2, value.into()])?;
        timer::delay_us(2);
        Ok(())
    })
}

fn st7789v(spi: &Spi, command: &[u8]) -> Result<(), Timeout> {
    const DATA: u16 = 1 << 8;
    command.iter().enumerate().try_for_each(|(i, &byte)| {
        let kind = if i == 0 { 0 } else { DATA };
        Ok(spi.write(9, [kind | u16::from(byte)])?)
    })
}

impl Driver for Tft {
    fn show(&mut self, picture: &Picture) -> Result<(), Timeout> {
        let color = |pixel: &Rgb565| MaybeUninit::new(pixel.into_storage());
        let height = picture.size.height as usize;
        if self.on_side {
            for (y, row) in picture.rows().enumerate() {
                for (x, pixel) in row.iter().rev().enumerate() {
                    self.frame[x * height + y] = color(pixel);
                }
            }
        } else {
            for (to, pixel) in self.frame.iter_mut().zip(&picture.pixels) {
                *to = color(pixel);
            }
        }
        Ok(())
    }

    fn refresh(&mut self) -> Result<(), Timeout> {
        (self.refresh)()
    }
}

impl Drop for Tft {
    fn drop(&mut self) {
        lcd::stop();
    }
}
