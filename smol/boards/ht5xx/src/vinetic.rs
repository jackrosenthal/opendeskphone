use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

use odp_smol_adm5120::extio::{ExtIo, Intx, StaticTiming};
use odp_smol_adm5120::gpio::LedMode;

use crate::{MODEL, VINETIC_RESET};

/// The bytes of EXTIO0 that each VINETIC-2ATA takes, in chip order.
const CHIP_STRIDE: usize = 0x2_0000;

/// One VINETIC-2ATA on EXTIO0 (8-bit, Intel demultiplexed).
pub struct Ht5xxVineticBus {
    io: ExtIo,
}

/// The interrupt on INTX0 (active low) and the reset on P1_LED0, which
/// every VINETIC shares.
pub struct Ht5xxVineticPins {
    irq: Intx,
}

/// The model's chips, in port order, and their shared pins.
///
/// # Panics
///
/// On a second call.
pub fn vinetic_bus() -> (Vec<Ht5xxVineticBus>, Ht5xxVineticPins) {
    static DONE: AtomicBool = AtomicBool::new(false);
    assert!(
        !DONE.swap(true, Ordering::Relaxed),
        "vinetic_bus called twice"
    );
    // The stock BSP's timing.
    let timing = StaticTiming {
        config: 0x80,
        wait_wen: 2,
        wait_oen: 2,
        wait_rd: 0xE,
        wait_page: 0xE,
        wait_wr: 0xE,
        wait_turn: 0xE,
    };
    let bank = unsafe { ExtIo::new(0, timing) };
    let chips = (0..usize::from(MODEL.vinetic_chips))
        .map(|n| Ht5xxVineticBus {
            io: bank.at(n * CHIP_STRIDE),
        })
        .collect();
    (
        chips,
        Ht5xxVineticPins {
            irq: Intx::new(0, true),
        },
    )
}

impl opendeskphone_vinetic::VineticPort for Ht5xxVineticBus {
    fn read8(&mut self, offset: u8) -> u8 {
        self.io.read8(offset as usize)
    }

    fn write8(&mut self, offset: u8, value: u8) {
        self.io.write8(offset as usize, value)
    }
}

impl opendeskphone_vinetic::VineticPins for Ht5xxVineticPins {
    fn set_reset(&mut self, asserted: bool) {
        VINETIC_RESET.set_mode(if asserted {
            LedMode::Low
        } else {
            LedMode::High
        });
    }

    async fn wait_irq(&mut self) {
        self.irq.wait().await
    }
}
