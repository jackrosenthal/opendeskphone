//! Runs the shared application crates on a board: the lines
//! (`opendeskphone-fxs`), the user agent, DPMA, and the web UI, with
//! odp-smol's firmware installs, recovery, console, and housekeeping.
//!
//! A board builds its drivers and calls [`start`] once from the executor's
//! init closure; a recovery image calls [`start_recovery`] instead.

#![no_std]
#![allow(async_fn_in_trait)]

extern crate alloc;

mod app;
mod base;
pub mod console;
mod golden;
mod recovery;
mod spawn;
mod stock;
mod syslog;
mod web;

use alloc::string::{String, ToString};
use alloc::vec::Vec;

pub use base::{sntp, static_config};
pub use dpma_proto::config::CallerIdStandard;
use embassy_executor::Spawner;
use embedded_io_async::{Read, Write};
use odp_smol_nvram::Nvram;
pub use opendeskphone_config::nvstore::ConfigStore;
pub use opendeskphone_config::view::mac_override;
use opendeskphone_fxs::Fxs;
pub use opendeskphone_fxs::Lifeline;
use opendeskphone_logs::LogRing;
use opendeskphone_platform::{Board, Net, NetConfig, TlsConnector};
pub use opendeskphone_web_services::metrics;

/// The records the web UI's Logs page shows: the newest 1000, or 64 KiB of
/// text, whichever is fewer.
static LOGS: LogRing = LogRing::new(1000, 64 * 1024);

/// Keeps `record` for the web UI, and sends it to the syslog server the
/// settings name; the board's `log` backend calls this for each record.
pub fn log_record(record: &log::Record) {
    let mono_ms = embassy_time::Instant::now().as_millis();
    // Until the clock is set, wall time counts from boot, as on the phones.
    let unix_ms = odp_smol_net::unix_micros().map_or(mono_ms, |us| us / 1000);
    let level = record.level().into();
    let message = record.args().to_string();
    syslog::record(level, record.target(), &message, unix_ms);
    LOGS.push(level, record.target(), message, mono_ms, unix_ms);
}

/// The settings in `nvram`'s records, over the defaults of a board with
/// `lines` lines whose line coefficients default to `country`.
pub async fn open_settings<F>(nvram: &mut Nvram<F>, lines: u8, country: &str) -> ConfigStore
where
    F: embedded_storage_async::nor_flash::NorFlash
        + embedded_storage_async::nor_flash::MultiwriteNorFlash,
{
    use opendeskphone_config::nvstore::Backend as _;
    let records = nvram.load_all().await.unwrap_or_default();
    ConfigStore::open(records, opendeskphone_config::model::fxs(lines, country))
}

/// A country the board has line coefficients and tones for.
#[derive(Clone, Copy, Debug)]
pub struct Country {
    /// `region.line_country`, e.g., "usa".
    pub code: &'static str,
    pub name: &'static str,
}

/// Board services beyond [`Board`] that settings and slot confirmation
/// need.  Every method has a default for boards without the feature.
pub trait Platform: Board {
    /// Countries the board has line coefficients and tones for.
    fn countries(&self) -> &'static [Country] {
        &[]
    }
    /// Applies `region.line_country` to the lines.
    async fn set_country(&self, _country: &str) {}
    /// Applies `region.caller_id_standard`; unspecified: the country's.
    async fn set_caller_id_standard(&self, _standard: CallerIdStandard) {}
    /// Switches the network to static addressing, or to DHCP with `None`.
    fn set_static_ipv4(&self, _config: Option<NetConfig>) {}
    /// Applies the time server settings, or stops SNTP with `None`.
    fn set_sntp(&self, _sntp: Option<odp_smol_net::Sntp>) {}
    /// Runs once per boot when the running slot is confirmed, at least 60 s
    /// after start; never in the recovery image or the golden image.
    async fn slot_confirmed(&self) {}
    /// The Ethernet jacks' links, for `/metrics`.
    fn links(&self) -> Vec<metrics::Link> {
        Vec::new()
    }
    /// Heap bytes in use and free, for `/metrics`.
    fn heap(&self) -> Option<(usize, usize)> {
        None
    }
    /// Milliseconds of CPU time used since boot, for `/metrics`.
    fn cpu_ms(&self) -> Option<u64> {
        None
    }
    /// The lifeline relay, which the application drives in
    /// [`opendeskphone_fxs::lifeline::Mode::Auto`].
    fn lifeline(&self) -> Option<&dyn Lifeline> {
        None
    }
}

/// What a board hands the application.
pub struct Parts<F: 'static, N, B: 'static, T, NF, SF, C>
where
    NF: embedded_storage_async::nor_flash::NorFlash,
{
    pub fxs: &'static F,
    pub net: N,
    pub board: &'static B,
    /// A CSPRNG; `Board::fill_random` as a plain function.
    pub fill_random: fn(&mut [u8]),
    /// TLS for SIP over TLS.  https downloads check their servers as the
    /// settings say, with the `tls` feature.
    pub tls: T,
    /// The settings, from [`open_settings`].
    pub store: ConfigStore,
    /// Mounted, with the boot's `State` already stored.
    pub nvram: Nvram<NF>,
    /// The A/B update slots, in slot index order.
    pub slots: Vec<SF>,
    /// The golden image's partition, which an update rewrites.
    pub golden: SF,
    /// Grandstream's stock partitions, as
    /// `opendeskphone_ht5xx_image::stock::PARTITIONS` lists them, which
    /// installing stock firmware rewrites; `None` without stock firmware.
    pub stock: Option<[SF; 5]>,
    /// The slot running now; `None` for the golden image.
    pub running_slot: Option<u8>,
    /// The ID a slot image must carry to install on this board.
    pub board_id: u32,
    /// `a.b.c` as compiled; a boot from a slot reports the version in
    /// the slot's header instead.
    pub version: &'static str,
    /// The model DPMA knows the device as, e.g., `HT502`.
    pub model: &'static str,
    /// The developer console's byte stream, e.g., a UART.
    pub console: Option<C>,
    /// The `reboot_reason` the previous boot left in the `State` record,
    /// which the board clears; empty when it left none.
    pub last_reboot_reason: String,
}

/// Spawns the application's tasks and returns.  The board runs the
/// network stack and the FXS driver's own tasks.
pub fn start<F, N, B, T, NF, SF, C>(spawner: Spawner, parts: Parts<F, N, B, T, NF, SF, C>)
where
    F: Fxs,
    N: Net + Clone + 'static,
    B: Platform,
    T: TlsConnector + Clone + 'static,
    NF: embedded_storage_async::nor_flash::NorFlash
        + embedded_storage_async::nor_flash::MultiwriteNorFlash
        + 'static,
    SF: embedded_storage::nor_flash::NorFlash
        + embedded_storage::nor_flash::MultiwriteNorFlash
        + embedded_storage_async::nor_flash::NorFlash
        + 'static,
    C: Read + Write + 'static,
{
    app::start::<app::HwOf<F, N, B, T, NF, SF, C>>(spawner, parts)
}

/// [`Parts`] without the lines and TLS, for a recovery image.
pub struct RecoveryParts<N, B: 'static, NF, SF, C>
where
    NF: embedded_storage_async::nor_flash::NorFlash,
{
    pub net: N,
    pub board: &'static B,
    pub fill_random: fn(&mut [u8]),
    pub store: ConfigStore,
    pub nvram: Nvram<NF>,
    pub slots: Vec<SF>,
    pub golden: SF,
    pub stock: Option<[SF; 5]>,
    pub running_slot: Option<u8>,
    pub board_id: u32,
    pub version: &'static str,
    pub model: &'static str,
    pub console: Option<C>,
    pub last_reboot_reason: String,
}

/// Spawns the web UI and housekeeping of a recovery image, which installs
/// firmware (`<stem>fw.bin` uploads and http URLs) and
/// edits settings, and returns.
pub fn start_recovery<N, B, NF, SF, C>(spawner: Spawner, parts: RecoveryParts<N, B, NF, SF, C>)
where
    N: Net + Clone + 'static,
    B: Platform,
    NF: embedded_storage_async::nor_flash::NorFlash
        + embedded_storage_async::nor_flash::MultiwriteNorFlash
        + 'static,
    SF: embedded_storage::nor_flash::NorFlash
        + embedded_storage::nor_flash::MultiwriteNorFlash
        + embedded_storage_async::nor_flash::NorFlash
        + 'static,
    C: Read + Write + 'static,
{
    recovery::start::<base::BaseOf<N, B, NF, SF, C>>(spawner, parts)
}
