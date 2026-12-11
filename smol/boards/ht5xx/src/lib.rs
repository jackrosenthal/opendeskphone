//! The wiring of the HT5xx boards (the Grandstream HT502, HT503, GXW4004,
//! and GXW4008) on the ADM5120: pins, flash partitions, the switch ports,
//! and the VINETIC host bus.  The boards differ in their row of
//! [`MODELS`](opendeskphone_ht5xx_image::MODELS); a build is for one, [`MODEL`],
//! which a Cargo feature of the model's stem chooses.
//!
//! A binary names its entry function with [`entry!`], whose first step
//! arms the watchdog, and calls [`init`] when it is ready for interrupts.

#![no_std]
#![feature(asm_experimental_arch)]
#![allow(async_fn_in_trait)]

#[cfg(not(any(
    feature = "ht502",
    feature = "ht503",
    feature = "gxw4004",
    feature = "gxw4008"
)))]
compile_error!("enable one of the features ht502, ht503, gxw4004, and gxw4008");

extern crate alloc;

use alloc::vec;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use embedded_storage::nor_flash::ReadNorFlash;

pub use odp_smol_adm5120 as chip;
use odp_smol_adm5120::gpio::{LedMode, PortLed};
use odp_smol_adm5120::switch::Switch;
use odp_smol_adm5120::watchdog;
pub use opendeskphone_ht5xx_image::MODEL;
use opendeskphone_ht5xx_image::{FLASH_IDS, GOLDEN_SIZE, Model, factory, gs};

pub mod boot0;
pub mod chain;
mod console;
pub mod dsp;
pub mod flash;
pub mod platform;
mod vinetic;

pub use console::Console;
pub use vinetic::{Ht5xxVineticBus, Ht5xxVineticPins, vinetic_bus};

/// GPIO7 drives WDI of the AME8510 supervisor.
const WATCHDOG_GPIO: u8 = 7;
/// P1_LED0 drives the VINETIC's RESETQ: low (mode 3) holds the chip in
/// reset.
const VINETIC_RESET: PortLed = PortLed::new(1, 0);
/// P0_LED2 reads the K1 reset button, low while pressed.
const RESET_BUTTON: PortLed = PortLed::new(0, 2);
/// On models with a lifeline, P0_LED1 drives the relay: high connects FXS
/// port 1 to its SLIC; as an input, as at power-up, the relay hands the
/// port to the PSTN jack.
const LIFELINE: PortLed = PortLed::new(0, 1);
/// PHY port 2 is WAN and port 3 is LAN; the switch bridges them.  On each,
/// LED0 drives the front-panel LED, and LED1 and LED2 drive the jack LEDs.
pub const WAN_PORT: u8 = 2;
pub const LAN_PORT: u8 = 3;
/// The longest a [`blocking`] computation may stall the executor.
const BLOCKING_LIMIT_MS: u32 = 300_000;

/// Defines the image's entry function.  `$main` is `fn(a0: u32, a1: u32)
/// -> !` and receives the boot loader's `a0` and `a1` with the watchdog
/// armed and interrupts off; until [`init`] it must call
/// [`chip::watchdog::feed`] at least every second.
#[macro_export]
macro_rules! entry {
    ($main:path) => {
        #[unsafe(no_mangle)]
        fn __adm5120_main(a0: u32, a1: u32) -> ! {
            $crate::early();
            let f: fn(u32, u32) -> ! = $main;
            f(a0, a1)
        }
    };
}

#[doc(hidden)]
pub fn early() {
    watchdog::arm(WATCHDOG_GPIO);
    chip::flash::map_4mib();
    chip::reset::set_hook(|| VINETIC_RESET.set_mode(LedMode::Low));
}

/// Platform initialization (see [`chip::init`]); prints the banner and reads
/// the board's model key.
pub fn init(log_level: log::LevelFilter) {
    static DONE: AtomicBool = AtomicBool::new(false);
    assert!(!DONE.swap(true, Ordering::Relaxed), "init called twice");
    unsafe { chip::init(log_level) };
    RESET_BUTTON.set_mode(LedMode::Input);
    log::info!(
        "odp-smol {} for the {}: {}, heap {} KiB",
        env!("ODP_SMOL_VERSION"),
        MODEL.name,
        chip::soc_info(),
        chip::heap::free() / 1024
    );
    match flash::identify() {
        Ok(id) if FLASH_IDS.contains(&id) => log::info!("flash: ID {id:04x?}"),
        Ok(id) => log::error!("flash: unknown chip, ID {id:04x?}; erase and write are off"),
        Err(e) => log::error!("flash: {e:?}"),
    }
    log::info!(
        "model: ports {:?}, {} VINETIC, lifeline {}",
        MODEL.ports,
        MODEL.vinetic_chips,
        if MODEL.lifeline { "yes" } else { "no" }
    );
    match board_key() {
        Some(k) => KEY.store(k.into(), Ordering::Relaxed),
        None => log::warn!(
            "model: no key in flash; taking the board for the {}",
            MODEL.name
        ),
    }
    if board_id() != u32::from(MODEL.key) {
        log::error!(
            "model: the board is the {}, not the {}",
            model_name(),
            MODEL.name
        );
    }
}

/// The board's model key: from flash once [`init`] has read one, else the
/// build's.
static KEY: AtomicU32 = AtomicU32::new(MODEL.key as u32);

fn board_key() -> Option<u16> {
    let mut record = vec![0; factory::SIZE as usize];
    if let Err(e) = flash::factory().read(0, &mut record) {
        log::error!("factory: {e:?}");
    }
    let record = factory::factory_record(&record);
    if let Err(e) = record {
        log::error!("factory: {e}");
    }
    let mut trailer = [0; gs::HEADER_LEN];
    let at = GOLDEN_SIZE - gs::HEADER_LEN as u32;
    if let Err(e) = flash::golden().read(at, &mut trailer) {
        log::error!("golden: {e:?}");
    }
    factory::model_key(&record, &trailer)
}

/// The board's model name, as DPMA and the web UI show the model; `HT5xx`
/// for a model odp-smol does not support.
pub fn model_name() -> &'static str {
    u16::try_from(board_id())
        .ok()
        .and_then(Model::from_key)
        .map_or("HT5xx", |m| m.name)
}

/// The ID a slot must carry to boot or install on this board: the board's
/// model key, so that recovery on another model installs that model's
/// files.
pub fn board_id() -> u32 {
    KEY.load(Ordering::Relaxed)
}

/// Starts the switch with WAN and LAN bridged; `mac` is the board's one
/// address.
///
/// # Panics
///
/// On a second call.
pub fn ethernet(mac: [u8; 6]) -> Switch {
    static DONE: AtomicBool = AtomicBool::new(false);
    assert!(!DONE.swap(true, Ordering::Relaxed), "ethernet called twice");
    for port in [WAN_PORT, LAN_PORT] {
        PortLed::new(port, 0).set_mode(LedMode::LinkActivity);
        PortLed::new(port, 1).set_mode(LedMode::Speed);
        PortLed::new(port, 2).set_mode(LedMode::LinkActivity);
    }
    unsafe { Switch::new(mac, 1 << WAN_PORT | 1 << LAN_PORT) }
}

/// Whether K1 is pressed.
pub fn reset_button() -> bool {
    !RESET_BUTTON.is_high()
}

/// Holds the VINETIC in reset and resets the board.
pub fn reboot() -> ! {
    chip::reset::reset()
}

struct Ht5xxLifeline;

impl odp_smol_app::Lifeline for Ht5xxLifeline {
    fn set(&self, connected: bool) {
        LIFELINE.set_mode(if connected {
            LedMode::Input
        } else {
            LedMode::High
        });
    }
}

/// Runs one long computation (e.g., RSA key generation) without a
/// watchdog reset, for at most five minutes.
pub fn blocking<R>(f: impl FnOnce() -> R) -> R {
    watchdog::blocking(BLOCKING_LIMIT_MS, f)
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    chip::panic::report(info)
}
