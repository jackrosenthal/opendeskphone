//! The Sitronix ST7567, one bit a pixel, on the parallel interface.

use alloc::boxed::Box;

use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::prelude::*;
use odp_smol_bcmring::pif::Pif;
use odp_smol_bcmring::timer;

use super::{Driver, Picture, Timeout};

pub const SIZE: Size = Size::new(132, 64);

const COMMAND: u8 = 0x10;
const DATA: u8 = 0x11;

const RESET: u8 = 0xe2;
#[rustfmt::skip]
const SETUP: [u8; 15] = [
    0xae, // display off
    0xa2, // bias 1/9
    0xa1, // columns from right to left
    0xc0, // rows from top to bottom
    0x25, // regulator ratio
    0x81, 25, // contrast
    0x40, // first line
    0xf8, 0x00, // booster x4
    0x2c, 0x2e, 0x2f, // the power stages, one by one
    0xa6, 0xa4, // the picture as in memory
];
const ON: u8 = 0xaf;
/// The last page of the controller, below the panel's.
const HIDDEN_PAGE: u8 = 8;

struct St7567 {
    bus: Pif,
    on: bool,
}

pub(super) fn new() -> Result<Box<dyn Driver>, Timeout> {
    let display = St7567 {
        bus: Pif::new(),
        on: false,
    };
    display.command(RESET)?;
    timer::delay_ms(50);
    SETUP.into_iter().try_for_each(|c| display.command(c))?;
    display.page(HIDDEN_PAGE, core::iter::repeat_n(0, SIZE.width as usize))?;
    Ok(Box::new(display))
}

impl St7567 {
    fn command(&self, value: u8) -> Result<(), Timeout> {
        Ok(self.bus.write(COMMAND, value, || {})?)
    }

    fn page(&self, page: u8, columns: impl IntoIterator<Item = u8>) -> Result<(), Timeout> {
        for command in [0x00, 0x10, 0xb0 | page] {
            self.command(command)?;
        }
        for column in columns {
            self.bus.write(DATA, column, || {})?;
        }
        Ok(())
    }
}

impl Driver for St7567 {
    fn show(&mut self, picture: &Picture) -> Result<(), Timeout> {
        let mut rows = picture.rows();
        for page in 0..HIDDEN_PAGE {
            let mut columns = [0; SIZE.width as usize];
            for (y, row) in rows.by_ref().take(8).enumerate() {
                for (column, &pixel) in columns.iter_mut().zip(row) {
                    *column |= u8::from(pixel == Rgb565::BLACK) << y;
                }
            }
            self.page(page, columns)?;
        }
        if !self.on {
            self.command(ON)?;
            self.on = true;
        }
        Ok(())
    }
}
