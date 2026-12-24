//! The Ethernet switch, one of four, which connects the LAN jack with the
//! SoC.  The steps are those of stock's U-Boot, and for the SR8334, which
//! U-Boot does not know, those of stock's driver.

use odp_boot0::Hal;

use super::Phone;
use super::net::{mdio_read, mdio_write};
use super::soc::Pin;

const RESET: Pin = Pin { bank: 4, bit: 11 };

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Switch {
    Qca8334,
    Ar8236,
    Sr8334,
    Rtl8363,
}

impl Switch {
    /// Whether the Internet jack has a link.
    pub fn has_link(self) -> bool {
        match self {
            // The status of port 2.
            Switch::Qca8334 => read32(0x84) & 1 << 8 != 0,
            Switch::Ar8236 => read32(0x300) & 1 << 8 != 0,
            // The PHY keeps the loss of a link until the first read.
            Switch::Sr8334 => (0..2).any(|_| mdio_read(1, 1) & 1 << 2 != 0),
            // The status of port 1.
            Switch::Rtl8363 => realtek_read(0x1353) & 1 << 4 != 0,
        }
    }
}

/// Ends the reset, for a kernel that expects the switch's clock.
pub fn release() {
    RESET.drive(true);
}

/// Resets the switch and connects the ports.
pub fn set_up() -> Switch {
    RESET.drive(false);
    Phone::delay_ms(100);
    RESET.drive(true);
    Phone::delay_ms(100);
    let switch = detect();
    match switch {
        Switch::Qca8334 => {
            for (register, value) in [
                (0x624, 0x7f_7f7f),
                // RMII, with the clock from the switch.
                (0x04, 0x4000_0000),
                // The pinout of the 88-pin package.
                (0x10, 0x1026_1320),
                (0x7c, 0x7d),
            ] {
                write32(register, value, false);
            }
        }
        Switch::Ar8236 => {
            write32(0x100, 0xfd, true);
            write32(0x04, read32(0x04) | 1 << 17, true);
            write32(0x78, read32(0x78) | 1 << 8, true);
            write32(0x2c, 0x7e3f_003f, true);
        }
        Switch::Sr8334 => {
            write32(0x04, 0x6000_0b00, false);
            write32(0x9c, 6, false);
            write32(0x30, 1, false);
        }
        Switch::Rtl8363 => set_up_realtek(),
    }
    switch
}

fn detect() -> Switch {
    // The first PHY's ID.
    let (high, low) = (mdio_read(1, 2), mdio_read(1, 3));
    if high & 0xfff == 0x392 && low & 0xfff0 == 0x9010 {
        return Switch::Sr8334;
    }
    match read32(0) & 0xffff {
        0x0301 => Switch::Ar8236,
        id if id >> 8 == 0x13 => Switch::Qca8334,
        _ => Switch::Rtl8363,
    }
}

/// The MDIO address and register of the low half of `register`.
fn select(register: u32) -> (u32, u32) {
    mdio_write(0x18, 0, register >> 9);
    (0x10 | register >> 6 & 7, register >> 1 & 0x1e)
}

fn read32(register: u32) -> u32 {
    let (phy, low) = select(register);
    mdio_read(phy, low) | mdio_read(phy, low + 1) << 16
}

fn write32(register: u32, value: u32, high_first: bool) {
    let (phy, low) = select(register);
    let halves = [(low, value & 0xffff), (low + 1, value >> 16)];
    for i in 0..2 {
        let (register, value) = halves[i ^ usize::from(high_first)];
        mdio_write(phy, register, value);
    }
}

fn realtek_read(register: u32) -> u32 {
    for (r, value) in [(31, 0xe), (23, register), (21, 1)] {
        mdio_write(0, r, value);
    }
    mdio_read(0, 25)
}

fn realtek_write(register: u32, value: u32) {
    for (r, value) in [(31, 0xe), (23, register), (24, value), (21, 3)] {
        mdio_write(0, r, value);
    }
}

fn realtek_modify(register: u32, clear: u32, set: u32) {
    realtek_write(register, realtek_read(register) & !clear | set);
}

fn set_up_realtek() {
    let start = Phone::ticks();
    while realtek_read(0x1d9d) == 0 && Phone::since(start) < 2000 * Phone::ticks_per_ms() {
        Phone::delay_ms(10);
    }
    realtek_write(0x137c, 0x1000);
    for (register, clear) in [
        (0x1d3d, 1 << 10),
        (0x03f7, 1 << 1),
        (0x1d11, 1 << 11 | 1 << 6),
        (0x1d41, 1 << 7 | 1 << 5),
    ] {
        realtek_modify(register, clear, 0);
    }
    // RMII in the PHY's role, at 100 Mbit/s, with full duplex and the link up.
    realtek_modify(0x1305, 0xf0, 0x80);
    realtek_modify(0x1311, 0x17, 0x15);
    realtek_write(0x137c, 0);
}
