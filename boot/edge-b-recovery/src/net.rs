//! Ethernet: the B10 and the B20 have an RTL8304MB at 100 Mbit/s, and the
//! B30 has an RTL8363NB at 1000 Mbit/s.  Both have the PC jack and the LAN
//! jack, and pass frames between all ports after a reset.

use odp_boot_dwmac::{Controller, Mac, Speed};
use odp_boot_recovery::{Error, Link, Net};
use odp_boot0::Hal;
use odp_smol_dvf99::eth;
use odp_smol_dvf99::gpio::{self, Pin, pad};

use crate::console::EdgeB;
use crate::memory;

const GMAC: usize = 0x06e0_0000;
const BUS_MODE: usize = 0x1000;
/// Stays set without the clock from the switch.
const IN_RESET: u32 = 1;
/// The MDIO clock is the AHB's, divided by 62.
const MDIO_DIVISOR: u32 = 1;
const RESET: Pin = Pin::new('E', 10);

/// The switch of the B30.
const GIGABIT_ID: u32 = 0x6367;
const ID_MS: u32 = 1000;
/// The values of stock's U-Boot, which Linux writes too: the pads and the
/// analog parts, then RGMII instead of the SerDes, with the clock delays,
/// and the port's link up at 1000 Mbit/s with full duplex.
const GIGABIT_SETUP: [(u32, u32); 12] = [
    (0x13eb, 0x15bb),
    (0x1303, 0x06d6),
    (0x1304, 0x0700),
    (0x13e2, 0x003f),
    (0x13f9, 0x0090),
    (0x121e, 0x03ca),
    (0x1233, 0x0352),
    (0x1237, 0x00a0),
    (0x123a, 0x0030),
    (0x1239, 0x0084),
    (0x0301, 0x1000),
    (0x1349, 0x001f),
];

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Switch {
    Rtl8304,
    Rtl8363,
}

/// The switch, once it answered.
#[derive(Clone, Copy)]
pub struct Jacks {
    controller: Controller,
    switch: Option<Switch>,
}

/// Starts the network.  With an error, no frame gets through.
pub fn set_up(switch: Switch, mac: [u8; 6]) -> (Net<EdgeB, Mac<EdgeB>, Jacks>, Option<Error>) {
    let speed = match switch {
        Switch::Rtl8304 => Speed::Mbit100,
        Switch::Rtl8363 => Speed::Mbit1000,
    };
    // SAFETY: the SoC's controller, and memory for it alone.
    let controller = unsafe { Controller::new(GMAC, memory::ethernet(), MDIO_DIVISOR, speed) };
    let mut jacks = Jacks {
        controller,
        switch: None,
    };
    let result = jacks.set_up(switch);
    let device = Mac::new(controller, mac);
    // SAFETY: a register of the controller.
    let bus_mode = unsafe { ((GMAC + BUS_MODE) as *const u32).read_volatile() };
    let result = match bus_mode & IN_RESET {
        0 => result,
        _ => result.and(Err(Error::Other("Ethernet MAC: no clock".into()))),
    };
    if result.is_ok() {
        jacks.switch = Some(switch);
    }
    (Net::new(device, jacks, mac), result.err())
}

/// Ends the DMA.
pub fn stop() {
    eth::shutdown();
}

impl Link for Jacks {
    fn has_link(&mut self) -> bool {
        match self.switch {
            // The PHYs keep the loss of a link until the first read.
            Some(Switch::Rtl8304) => [0, 3].iter().any(|&phy| {
                (0..2).any(|_| {
                    let status = self.controller.mdio_read::<EdgeB>(phy, 1);
                    status != 0xffff && status & 1 << 2 != 0
                })
            }),
            // The status of ports 1 and 3.
            Some(Switch::Rtl8363) => [0x1353, 0x1355]
                .iter()
                .any(|&register| self.read(register) & 1 << 4 != 0),
            None => false,
        }
    }
}

impl Jacks {
    fn set_up(&self, switch: Switch) -> Result<(), Error> {
        for n in [0, 1, 2, 3, 4, 5, 7, 8, 9] {
            gpio::peripheral(Pin::new('E', n));
        }
        let (low_ms, high_ms) = match switch {
            Switch::Rtl8304 => {
                eth::init_rmii();
                gpio::input(Pin::new('E', 6));
                (15, 150)
            }
            Switch::Rtl8363 => {
                if !eth::init_rgmii() {
                    return Err(Error::Other("Ethernet clock failed".into()));
                }
                for n in 11..=15 {
                    gpio::peripheral(Pin::new('E', n));
                }
                (150, 300)
            }
        };
        gpio::pad(pad::EMACA, true);
        gpio::output(RESET, false);
        EdgeB::delay_ms(low_ms);
        gpio::set(RESET, true);
        EdgeB::delay_ms(high_ms);
        let id = match switch {
            // The LAN jack's PHY.
            Switch::Rtl8304 => self.controller.mdio_read::<EdgeB>(3, 2),
            Switch::Rtl8363 => self.gigabit_id(),
        };
        match (switch, id) {
            (_, 0 | 0xffff) => Err(Error::Other("Ethernet switch: no answer".into())),
            (Switch::Rtl8304, _) => Ok(()),
            (Switch::Rtl8363, GIGABIT_ID) => {
                self.set_up_gigabit();
                Ok(())
            }
            (Switch::Rtl8363, id) => Err(Error::Other(alloc::format!(
                "Ethernet switch: unknown ID {id:#06x}"
            ))),
        }
    }

    /// The switch may take a second to answer.
    fn gigabit_id(&self) -> u32 {
        let start = EdgeB::ticks();
        loop {
            // The key of the ID register.
            self.write(0x13c2, 0x0249);
            let id = self.read(0x1300);
            self.write(0x13c2, 0);
            let is_late = EdgeB::since(start) >= ID_MS * EdgeB::ticks_per_ms();
            if !matches!(id, 0 | 0xffff) || is_late {
                return id;
            }
            EdgeB::delay_ms(20);
        }
    }

    fn set_up_gigabit(&self) {
        for (register, value) in GIGABIT_SETUP {
            self.write(register, value);
        }
        self.modify(0x03f7, 1 << 1, 0);
        self.modify(0x1d11, 1 << 11 | 1 << 6, 0);
        // Port 6, the SoC's: 2 ns for TX, and 0.3 ns for RX.
        self.write(0x1307, 0x0009);
        self.modify(0x1305, 0xf0, 0x10);
        self.write(0x1311, 0x1016);
    }

    fn read(&self, register: u32) -> u32 {
        for (r, value) in [(31, 0xe), (23, register), (21, 1)] {
            self.controller.mdio_write::<EdgeB>(0, r, value);
        }
        self.controller.mdio_read::<EdgeB>(0, 25)
    }

    fn write(&self, register: u32, value: u32) {
        for (r, value) in [(31, 0xe), (23, register), (24, value), (21, 3)] {
            self.controller.mdio_write::<EdgeB>(0, r, value);
        }
    }

    fn modify(&self, register: u32, clear: u32, set: u32) {
        self.write(register, self.read(register) & !clear | set);
    }
}
