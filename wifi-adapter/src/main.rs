#![no_std]
#![no_main]

#[cfg(all(feature = "link-uart", feature = "link-usb"))]
compile_error!("enable one of the features link-uart and link-usb");

#[cfg(not(any(feature = "link-uart", feature = "link-usb")))]
compile_error!("enable one of the features link-uart and link-usb");

mod bridge;
mod link;
mod update;
mod wifi;

use embassy_executor::Spawner;
use esp_backtrace as _;
use esp_bootloader_esp_idf::partitions::FlashStorage;
use esp_hal::clock::CpuClock;
use esp_hal::interrupt::Priority;
use esp_hal::rng::Rng;
use esp_hal::timer::timg::TimerGroup;
use esp_radio::wifi::{ControllerConfig, Interface, PowerSaveMode, WifiController};
use esp_rtos::embassy::InterruptExecutor;
use opendeskphone_espwifi::{AdapterHello, VERSION, capability, chip};
use static_cell::StaticCell;

esp_bootloader_esp_idf::esp_app_desc!();

/// The executor of the phone link, above the Wi-Fi driver's tasks, so that
/// the UART's receive FIFO is emptied in time at a high rate.
static LINK_EXECUTOR: StaticCell<InterruptExecutor<1>> = StaticCell::new();

#[esp_rtos::main]
async fn main(spawner: Spawner) -> ! {
    esp_println::logger::init_logger_from_env();
    let p = esp_hal::init(esp_hal::Config::default().with_cpu_clock(CpuClock::max()));
    esp_alloc::heap_allocator!(#[esp_hal::ram(reclaimed)] size: 64 * 1024);
    esp_alloc::heap_allocator!(size: 48 * 1024);

    let timg0 = TimerGroup::new(p.TIMG0);
    esp_rtos::start(timg0.timer0, p.FROM_CPU_INTR0);

    let station = Interface::station();
    let mac = station.mac_address();
    let mut controller =
        WifiController::new(p.WIFI, ControllerConfig::default()).expect("starting Wi-Fi");
    // Power save delays frames to the station by up to a beacon interval.
    controller
        .set_power_saving(PowerSaveMode::None)
        .expect("turning power save off");
    let boot_id = Rng::new().random();
    let mut flash = FlashStorage::new(p.FLASH);
    let boot = update::boot(&mut flash);
    let version = boot.build.as_ref().map_or("?", |b| b.version());
    log::info!(
        "Wi-Fi adapter {mac:02x?}, boot {boot_id:08x}, firmware {version}{}",
        if boot.trial { " on trial" } else { "" }
    );

    let capabilities = capability::WIFI
        | if boot.updatable {
            capability::FIRMWARE_UPDATE
        } else {
            0
        };
    let hello = AdapterHello {
        version: VERSION,
        capabilities,
        mac,
        max_baud: 0,
        boot_id,
        build: boot.build,
    };
    let link_spawner = LINK_EXECUTOR
        .init(InterruptExecutor::new(p.FROM_CPU_INTR1))
        .start(Priority::Priority2);
    #[cfg(feature = "link-uart")]
    link_spawner.spawn(link::uart(p.UART1, p.GPIO7, p.GPIO6, hello).expect("spawning the link"));
    #[cfg(feature = "link-usb")]
    link_spawner.spawn(link::usb(p.USB_DEVICE, hello).expect("spawning the link"));
    spawner.spawn(bridge::run(station).expect("spawning the bridge"));
    spawner.spawn(update::run(flash, chip::ESP32_C3, boot.trial).expect("spawning the updater"));
    wifi::run(controller).await
}
