//! The UltraChip UC1698, 32 levels of gray, on GPIOs or on the parallel
//! interface.

use alloc::boxed::Box;

use embedded_graphics::prelude::*;
use odp_smol_bcmring::gpio::{self, Pin};
use odp_smol_bcmring::pif::Pif;
use odp_smol_bcmring::timer;

use super::{Driver, Picture, Timeout};

pub const SIZE: Size = Size::new(208, 104);

/// D0 to D7, on GPIOs.
const BUS: [Pin; 8] = [
    Pin::new(18),
    Pin::new(19),
    Pin::new(20),
    Pin::new(21),
    Pin::new(22),
    Pin::new(23),
    Pin::new(24),
    Pin::new(25),
];
/// High for data, low for commands.
const DATA: Pin = Pin::new(26);
/// Active low, as are the next two.
const WRITE: Pin = Pin::new(27);
const SELECT: Pin = Pin::new(28);
const RESET: Pin = Pin::new(44);
/// On the parallel interface; the lowest bit is that of [`DATA`].
const ADDRESS: u8 = 0x10;

const SOFT_RESET: u8 = 0xe2;
const SETUP: [u8; 12] = [
    0x24, 0x2b, 0x32, 0xd8, 0xc2, 0xc8, 0x10, 0xa2, 0xd0, 0x8d, 0xd6, 0xe9,
];
/// The contrast, the window, and display on.
const START: [u8; 14] = [
    0x81, 0x3a, 0xf1, 0x67, 0xf4, 0x00, 0xf5, 0x00, 0xf6, 0x67, 0xf7, 0x46, 0xa7, 0xaf,
];
/// The controller's column, of three pixels, at the left edge.
const LEFT: u8 = 29;

struct Uc1698 {
    /// GPIOs without one.
    pif: Option<Pif>,
}

pub(super) fn on_gpios() -> Result<Box<dyn Driver>, Timeout> {
    for pin in BUS {
        gpio::output(pin, false);
    }
    set_up(Uc1698 { pif: None })
}

pub(super) fn on_pif() -> Result<Box<dyn Driver>, Timeout> {
    let pif = Some(Pif::new());
    gpio::output(RESET, false);
    timer::delay_ms(10);
    gpio::set(RESET, true);
    timer::delay_ms(100);
    set_up(Uc1698 { pif })
}

fn set_up(display: Uc1698) -> Result<Box<dyn Driver>, Timeout> {
    for pin in [SELECT, WRITE, DATA] {
        gpio::output(pin, true);
    }
    display.write(false, [SOFT_RESET])?;
    timer::delay_ms(20);
    display.write(false, SETUP)?;
    timer::delay_ms(20);
    display.write(false, START)?;
    timer::delay_ms(10);
    Ok(Box::new(display))
}

impl Uc1698 {
    fn write(&self, data: bool, bytes: impl IntoIterator<Item = u8>) -> Result<(), Timeout> {
        gpio::set(SELECT, false);
        gpio::set(DATA, data);
        let result = bytes.into_iter().try_for_each(|byte| {
            if let Some(pif) = &self.pif {
                gpio::set(WRITE, false);
                let address = ADDRESS | u8::from(data);
                return pif.write(address, byte, || gpio::set(WRITE, true));
            }
            for (i, pin) in BUS.into_iter().enumerate() {
                gpio::set(pin, byte >> i & 1 != 0);
            }
            gpio::set(WRITE, false);
            gpio::set(WRITE, true);
            Ok(())
        });
        gpio::set(SELECT, true);
        Ok(result?)
    }
}

impl Driver for Uc1698 {
    fn show(&mut self, picture: &Picture) -> Result<(), Timeout> {
        for (y, row) in (0..).zip(picture.rows()) {
            let at = [
                0x60 | y & 0x0f,
                0x70 | y >> 4,
                LEFT & 0x0f,
                0x10 | LEFT >> 4,
            ];
            self.write(false, at)?;
            let data = row.chunks(3).flat_map(|pixels| {
                let level = |i: usize| pixels.get(i).map_or(31, |p| p.r());
                let [a, b, c] = [level(0), level(1), level(2)];
                [a << 3 | b >> 2, b << 6 | c]
            });
            self.write(true, data)?;
        }
        Ok(())
    }
}
