//! The display, a Sitronix ST7567 with 132x64 pixels.  The values are those
//! of Open Desk Phone's devicetree.  A display that does not answer stays
//! dark, and the recovery goes on.

use core::convert::Infallible;

use embedded_graphics::mono_font::ascii::FONT_5X8;
use embedded_graphics::pixelcolor::BinaryColor;
use embedded_graphics::prelude::*;
use odp_boot_recovery::{Style, View, draw};
use odp_smol_dvf99::gpio::{self, Pin, Pull, pad};
use odp_smol_dvf99::spi::{Spi, Timeout};
use odp_smol_dvf99::{dvf9a, timer};

use crate::console::say;

const SELECT: Pin = Pin::new('A', 27);
/// Low for commands, high for pixels.
const DATA: Pin = Pin::new('D', 17);
const RESET: Pin = Pin::new('D', 16);
const OUTPUTS: [Pin; 2] = [Pin::new('B', 13), Pin::new('B', 16)];
const INPUT: Pin = Pin::new('B', 14);
const SPI_HZ: u32 = 12_000_000;
const RESET_US: u32 = 3000;
const BRIGHTNESS: u8 = 221;

const WIDTH: usize = 132;
const HEIGHT: usize = 64;
/// Each page has 8 rows; the last one has the icons that this glass lacks.
const PAGES: usize = 9;

/// Bias 1/9, both directions, 1 is dark, regulator ratio 3, contrast 50,
/// start line 0, then the booster, the regulator, and the follower.
const SETUP: [u8; 11] = [
    0xae, 0xa2, 0xa1, 0xc0, 0xa6, 0x23, 0x81, 50, 0x40, 0x2c, 0x2e,
];
const SETUP_END: [u8; 2] = [0x2f, 0xa4];
const ON: u8 = 0xaf;

const STYLE: Style<'_, BinaryColor> = Style {
    font: &FONT_5X8,
    background: BinaryColor::Off,
    foreground: BinaryColor::On,
    error: BinaryColor::On,
    margin: 1,
};

/// As the display takes the pixels: each byte is 8 rows of a column.
struct Picture([[u8; WIDTH]; PAGES]);

impl OriginDimensions for Picture {
    fn size(&self) -> Size {
        Size::new(WIDTH as u32, HEIGHT as u32)
    }
}

impl DrawTarget for Picture {
    type Color = BinaryColor;
    type Error = Infallible;

    fn draw_iter<I: IntoIterator<Item = Pixel<BinaryColor>>>(
        &mut self,
        pixels: I,
    ) -> Result<(), Infallible> {
        let bounds = self.bounding_box();
        for Pixel(at, color) in pixels {
            if bounds.contains(at) {
                let column = &mut self.0[at.y as usize / 8][at.x as usize];
                let bit = 1 << (at.y % 8);
                *column = *column & !bit | if color.is_on() { bit } else { 0 };
            }
        }
        Ok(())
    }
}

pub struct Display {
    spi: Option<Spi>,
    picture: Picture,
}

impl Display {
    /// Sets the display up, with an empty picture and the light on.
    pub fn new() -> Display {
        let mut display = Display::none();
        match display.set_up() {
            Ok(spi) => display.spi = Some(spi),
            Err(e) => say!("display: {e:?}\n"),
        }
        if let Err(e) = dvf9a::backlight(BRIGHTNESS) {
            say!("backlight: {e:?}\n");
        }
        display
    }

    /// A display that stays dark.
    pub fn none() -> Display {
        Display {
            spi: None,
            picture: Picture([[0; WIDTH]; PAGES]),
        }
    }

    fn set_up(&self) -> Result<Spi, Timeout> {
        for pin in OUTPUTS {
            gpio::pull(pin, Pull::Up);
            gpio::peripheral(pin);
        }
        gpio::pull(INPUT, Pull::Down);
        gpio::peripheral(INPUT);
        gpio::pad(pad::SPI2, true);
        gpio::output(SELECT, true);
        gpio::output(DATA, false);
        let mut spi = Spi::init(SPI_HZ)?;
        gpio::output(RESET, false);
        timer::delay_us(RESET_US);
        gpio::set(RESET, true);
        timer::delay_us(RESET_US);
        send(&mut spi, false, &SETUP)?;
        send(&mut spi, false, &SETUP_END)?;
        self.picture.send(&mut spi)?;
        send(&mut spi, false, &[ON])?;
        Ok(spi)
    }

    pub fn show(&mut self, view: &View<'_>) {
        let Some(spi) = &mut self.spi else {
            return;
        };
        let Ok(()) = draw(&mut self.picture, &STYLE, view);
        if let Err(e) = self.picture.send(spi) {
            say!("display: {e:?}\n");
            self.spi = None;
        }
    }
}

impl Picture {
    fn send(&self, spi: &mut Spi) -> Result<(), Timeout> {
        for (columns, page) in self.0.iter().zip(0xb0..) {
            send(spi, false, &[page, 0x10, 0])?;
            send(spi, true, columns)?;
        }
        Ok(())
    }
}

fn send(spi: &mut Spi, is_data: bool, bytes: &[u8]) -> Result<(), Timeout> {
    gpio::set(DATA, is_data);
    gpio::set(SELECT, false);
    let result = spi.write(bytes);
    gpio::set(SELECT, true);
    result
}
