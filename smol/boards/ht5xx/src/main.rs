//! The slot image: the whole application.

#![no_std]
#![no_main]

use odp_smol_ht5xx::{chain, chip, entry, flash, platform};

entry!(main);

fn main(a0: u32, a1: u32) -> ! {
    let boot = chain::Boot::of(a0, a1);
    odp_smol_ht5xx::init(log::LevelFilter::Info);
    chip::uart::set_log_hook(log_hook);
    chip::run_executor(|spawner| spawner.spawn(start(spawner, boot).unwrap()))
}

/// Keeps each record for the web UI, and the console's input line intact
/// around log output.
fn log_hook(record: &log::Record, log: &mut dyn FnMut()) {
    odp_smol_app::log_record(record);
    odp_smol_app::console::with_input_hidden(chip::uart::write, log);
}

#[embassy_executor::task]
async fn start(spawner: embassy_executor::Spawner, boot: chain::Boot) {
    let p = platform::start(spawner, boot).await;
    odp_smol_app::start(
        spawner,
        odp_smol_app::Parts {
            fxs: p.board.fxs(),
            net: p.board.net(),
            board: p.board,
            fill_random: odp_smol_net::rng::fill,
            tls: p.tls,
            store: p.store,
            nvram: p.nvram,
            slots: platform::slots(),
            golden: flash::golden(),
            // SAFETY: only a checked stock bundle writes the boot sector.
            stock: Some(unsafe { flash::stock() }),
            running_slot: boot.slot(),
            board_id: odp_smol_ht5xx::board_id(),
            version: env!("ODP_SMOL_VERSION"),
            model: odp_smol_ht5xx::model_name(),
            console: Some(odp_smol_ht5xx::Console),
            last_reboot_reason: p.last_reboot_reason,
        },
    );
}
