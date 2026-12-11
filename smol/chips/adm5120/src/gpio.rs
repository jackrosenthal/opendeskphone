//! GPIO0-7 in GPIO_CONF0, and the switch's port LED pins used as GPIO.

use crate::regs;

/// One of GPIO0-7.
#[derive(Clone, Copy)]
pub struct Gpio(u8);

impl Gpio {
    pub const fn new(n: u8) -> Self {
        assert!(n < 8);
        Gpio(n)
    }

    pub fn set_output(&self, high: bool) {
        let n = self.0;
        critical_section::with(|_| {
            regs::modify(regs::GPIO_CONF0, |v| {
                let v = if high {
                    v | 1 << (24 + n)
                } else {
                    v & !(1 << (24 + n))
                };
                v | 1 << (16 + n)
            })
        });
    }

    pub fn set_input(&self) {
        let n = self.0;
        critical_section::with(|_| regs::modify(regs::GPIO_CONF0, |v| v & !(1 << (16 + n))));
    }

    pub fn is_high(&self) -> bool {
        regs::read(regs::GPIO_CONF0) & 1 << (8 + self.0) != 0
    }
}

/// The 4-bit mode of a port LED pin.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum LedMode {
    Input = 0,
    High = 2,
    Low = 3,
    Speed = 5,
    LinkActivity = 9,
}

/// LED pin `led` (0-2) of switch port `port` (0-4).
#[derive(Clone, Copy)]
pub struct PortLed {
    port: u8,
    led: u8,
}

impl PortLed {
    pub const fn new(port: u8, led: u8) -> Self {
        assert!(port < 5 && led < 3);
        PortLed { port, led }
    }

    fn reg(&self) -> usize {
        regs::SWITCH + 0x100 + 4 * self.port as usize
    }

    pub fn set_mode(&self, mode: LedMode) {
        let shift = 4 * self.led;
        critical_section::with(|_| {
            regs::modify(self.reg(), |v| {
                (v & !(0xF << shift)) | (mode as u32) << shift
            })
        });
    }

    /// The pin level; meaningful in [`LedMode::Input`].
    pub fn is_high(&self) -> bool {
        regs::read(self.reg()) & 1 << (12 + self.led) != 0
    }
}
