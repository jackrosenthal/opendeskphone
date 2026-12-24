//! The display.  A panel that does not answer stays dark, and the recovery
//! goes on.  The panels' values are those of ODP's kernel.

mod st7567;
mod tft;
mod uc1698;

use alloc::vec;
use alloc::vec::Vec;
use core::convert::Infallible;
use core::mem::MaybeUninit;

use embedded_graphics::mono_font::ascii::{FONT_5X8, FONT_6X13, FONT_10X20};
use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::prelude::*;
use odp_boot_recovery::{Style, View, draw};
use odp_smol_bcmring::gpio::{self, Pin};
use odp_smol_bcmring::{pif, spi, timer};

use crate::console::say;
use crate::model::Panel;

const BACKLIGHT: Pin = Pin::new(35);
const REFRESH_MS: u32 = 2000;

const DARK_ON_LIGHT: Style<'_, Rgb565> = Style {
    font: &FONT_6X13,
    background: Rgb565::WHITE,
    foreground: Rgb565::BLACK,
    error: Rgb565::BLACK,
    margin: 2,
};
const SMALL: Style<'_, Rgb565> = Style {
    font: &FONT_5X8,
    margin: 1,
    ..DARK_ON_LIGHT
};
const COLOR: Style<'_, Rgb565> = Style {
    font: &FONT_10X20,
    background: Rgb565::BLACK,
    foreground: Rgb565::WHITE,
    error: Rgb565::new(31, 45, 8),
    margin: 6,
};

/// The panel's controller does not answer.
#[derive(Debug)]
struct Timeout;

impl From<pif::Timeout> for Timeout {
    fn from(_: pif::Timeout) -> Timeout {
        Timeout
    }
}

impl From<spi::Timeout> for Timeout {
    fn from(_: spi::Timeout) -> Timeout {
        Timeout
    }
}

trait Driver {
    fn show(&mut self, picture: &Picture) -> Result<(), Timeout>;
    /// Repeats a setup that static electricity can undo.
    fn refresh(&mut self) -> Result<(), Timeout> {
        Ok(())
    }
}

/// A picture in memory, row by row.
struct Picture {
    size: Size,
    pixels: Vec<Rgb565>,
}

impl Picture {
    fn rows(&self) -> impl Iterator<Item = &[Rgb565]> {
        self.pixels.chunks_exact(self.size.width as usize)
    }
}

impl OriginDimensions for Picture {
    fn size(&self) -> Size {
        self.size
    }
}

impl DrawTarget for Picture {
    type Color = Rgb565;
    type Error = Infallible;

    fn draw_iter<I: IntoIterator<Item = Pixel<Rgb565>>>(
        &mut self,
        pixels: I,
    ) -> Result<(), Infallible> {
        let bounds = self.bounding_box();
        for Pixel(at, color) in pixels {
            if bounds.contains(at) {
                self.pixels[at.y as usize * self.size.width as usize + at.x as usize] = color;
            }
        }
        Ok(())
    }
}

pub struct Display {
    driver: Option<alloc::boxed::Box<dyn Driver>>,
    style: Style<'static, Rgb565>,
    picture: Picture,
    refreshed: u32,
}

impl Display {
    /// The backlight comes on with the first picture.
    pub fn new(panel: Panel, frame: &'static mut [MaybeUninit<u16>]) -> Display {
        let (size, style) = match panel {
            Panel::St7567 => (st7567::SIZE, SMALL),
            Panel::Uc1698Gpio | Panel::Uc1698Pif => (uc1698::SIZE, DARK_ON_LIGHT),
            Panel::Fg040370 | Panel::Am480272 => (Size::new(480, 272), COLOR),
            _ => (Size::new(320, 240), COLOR),
        };
        let driver = match panel {
            Panel::St7567 => st7567::new(),
            Panel::Uc1698Gpio => uc1698::on_gpios(),
            Panel::Uc1698Pif => uc1698::on_pif(),
            _ => tft::new(panel, frame),
        };
        let pixels = vec![style.background; (size.width * size.height) as usize];
        Display {
            driver: driver.inspect_err(|e| say!("display: {e:?}\n")).ok(),
            style,
            picture: Picture { size, pixels },
            refreshed: timer::ticks(),
        }
    }

    /// A display that stays dark.
    pub fn none() -> Display {
        Display {
            driver: None,
            style: COLOR,
            picture: Picture {
                size: Size::zero(),
                pixels: Vec::new(),
            },
            refreshed: 0,
        }
    }

    pub fn show(&mut self, view: &View<'_>) {
        let Some(driver) = &mut self.driver else {
            return;
        };
        let Ok(()) = draw(&mut self.picture, &self.style, view);
        match driver.show(&self.picture) {
            Ok(()) => gpio::output(BACKLIGHT, true),
            Err(e) => {
                say!("display: {e:?}\n");
                self.driver = None;
            }
        }
    }

    /// Call this often.
    pub fn refresh(&mut self) {
        if let Some(driver) = &mut self.driver
            && timer::since(self.refreshed) >= REFRESH_MS * timer::TICKS_PER_MS
        {
            self.refreshed = timer::ticks();
            // The picture may still be there after a failure.
            let _ = driver.refresh();
        }
    }
}
