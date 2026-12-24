//! Ethernet, for the recovery.

use odp_boot_dwmac::{Controller, MEMORY_LEN, Mac, Speed};
use odp_boot_recovery::{Link, Net};

use super::Phone;
use super::start::DMA;
use super::switch::{self, Switch};

const _: () = assert!(MEMORY_LEN <= 1 << 20);
// SAFETY: the SoC's controller, and memory for it alone.  The MDIO clock's
// divisor is U-Boot's.
const GMAC: Controller = unsafe { Controller::new(0xff4e_0000, DMA, 4, Speed::Mbit100) };

pub fn mdio_read(phy: u32, register: u32) -> u32 {
    GMAC.mdio_read::<Phone>(phy, register)
}

pub fn mdio_write(phy: u32, register: u32, value: u32) {
    GMAC.mdio_write::<Phone>(phy, register, value);
}

impl Link for Switch {
    fn has_link(&mut self) -> bool {
        Switch::has_link(*self)
    }
}

/// Resets the switch, and starts the network.
pub fn set_up(mac: [u8; 6]) -> Net<Phone, Mac<Phone>, Switch> {
    let switch = switch::set_up();
    Net::new(Mac::new(GMAC, mac), switch, mac)
}

/// Ends the DMA.
pub fn stop() {
    GMAC.stop();
    super::soc::reset_ethernet();
}
