//! What the application and the recovery image share: settings, NVRAM,
//! firmware installs, housekeeping, and the state the web UI shows.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use core::marker::PhantomData;

use buffa::{EnumValue, Message as _};
use dpma_proto::config::layers::Resolved;
use dpma_proto::firmware::ht5xx;
use embassy_sync::blocking_mutex::raw::NoopRawMutex;
use embassy_sync::mutex::Mutex;
use embassy_time::{Duration, Instant, Timer};
use embedded_storage::nor_flash::{ErrorType, NorFlash as BlockingNorFlash, NorFlashError};
use embedded_storage_async::nor_flash::{NorFlash, ReadNorFlash};
use odp_smol_image::slot::{self, Version};
use odp_smol_image::{Checked as CheckedSlot, UpdateError, Updater};
use odp_smol_nvram::{Nvram, proto};
use opendeskphone_config::nvstore::{ConfigStore, Kind, SharedStore, Writer};
use opendeskphone_config::store_records::ServerSource;
#[cfg(feature = "tls")]
use opendeskphone_dpma::fetch::Trust;
use opendeskphone_dpma::fetch::{Connect, io_message};
use opendeskphone_dpma::firmware::{FirmwareInstaller, ImageChecksum, ImageInfo, InstallError};
use opendeskphone_ht5xx_image::Model;
use opendeskphone_ht5xx_image::gs::{self, BundleReader, Part};
use opendeskphone_ht5xx_image::stock::{self, Collector, Stock};
#[cfg(not(feature = "tls"))]
use opendeskphone_platform::NoStream;
use opendeskphone_platform::{Board, Net, NetConfig};
use opendeskphone_state::{self as state, Command, HealthStatus, Reply, Store, Subsystem};
use opendeskphone_web_services::server::Services;
use opendeskphone_web_services::{Code, Error, pb};

use crate::{Platform, golden, metrics};
use odp_smol_net::Sntp;
use opendeskphone_config::view;

/// The hardware types both images have, as one parameter.
pub trait Base: 'static {
    type N: Net + Clone + 'static;
    type B: Platform + 'static;
    type NF: NorFlash + embedded_storage_async::nor_flash::MultiwriteNorFlash + 'static;
    type SF: BlockingNorFlash + embedded_storage::nor_flash::MultiwriteNorFlash + NorFlash + 'static;
    /// The developer console's byte stream.
    type C: embedded_io_async::Read + embedded_io_async::Write + 'static;
}

pub struct BaseOf<N, B, NF, SF, C>(PhantomData<(N, B, NF, SF, C)>);

impl<N, B, NF, SF, C> Base for BaseOf<N, B, NF, SF, C>
where
    N: Net + Clone + 'static,
    B: Platform + 'static,
    NF: NorFlash + embedded_storage_async::nor_flash::MultiwriteNorFlash + 'static,
    SF: BlockingNorFlash + embedded_storage::nor_flash::MultiwriteNorFlash + NorFlash + 'static,
    C: embedded_io_async::Read + embedded_io_async::Write + 'static,
{
    type N = N;
    type B = B;
    type NF = NF;
    type SF = SF;
    type C = C;
}

pub struct Core<K: Base> {
    pub net: K::N,
    pub board: &'static K::B,
    pub fill_random: fn(&mut [u8]),
    pub store: &'static SharedStore<NoopRawMutex>,
    /// Writes the store's changes to NVRAM; flush it before a reboot.
    pub writer: Writer<'static, NoopRawMutex, Nvram<K::NF>>,
    pub slots: Mutex<NoopRawMutex, Vec<K::SF>>,
    /// The golden image's partition.
    pub golden: Mutex<NoopRawMutex, K::SF>,
    golden_capacity: usize,
    /// The golden image failed its check at boot, or its update failed.
    pub golden_damaged: Cell<bool>,
    pub stock_flash: Mutex<NoopRawMutex, Option<[K::SF; 5]>>,
    /// Stock firmware is in flash, waiting for the reboot.
    stock_installed: Cell<bool>,
    /// A web upload, checked, waiting for its install.
    staged: RefCell<Option<Staged<K>>>,
    pub running_slot: Option<u8>,
    /// The running slot's header at boot: an update may overwrite the
    /// running slot.
    pub running: Option<slot::SlotHeader>,
    pub board_id: u32,
    /// `a.b.c` of the running slot's header, else the compiled one.
    pub version: String,
    pub model: &'static str,
    pub updating: Cell<bool>,
    /// Why to reboot once no call would be cut.
    pub reboot_when_idle: Cell<Option<&'static str>>,
    /// The NVRAM `State` record as the board stored it this boot; `None`
    /// when the board could not store it.
    boot_state: Option<proto::State>,
    pub net_config: RefCell<Option<NetConfig>>,
    pub started: Instant,
    /// What the web UI shows.
    pub state: Store,
    /// Counts the changes of the settings.
    pub generation: Cell<u64>,
    /// The TLS server configuration with the device's certificate, made
    /// on first use.
    pub(crate) certificate: Mutex<NoopRawMutex, Option<Arc<rustls::ServerConfig>>>,
}

/// The static address `c` asks for; `None`: DHCP.
pub fn static_config(c: &Resolved) -> Option<NetConfig> {
    let s = view::static_ipv4(c)?;
    Some(NetConfig {
        address: s.address,
        prefix_len: s.prefix_len,
        gateway: s.gateway,
        dns: s.dns.into_iter().take(3).collect(),
        ntp: None,
        tftp_server_name: None,
    })
}

/// The SNTP settings `c` asks for; `None` when the time is set by hand.
pub fn sntp(c: &dpma_proto::config::Config) -> Option<Sntp> {
    let t = view::time(c);
    t.ntp_enabled().then(|| Sntp {
        resync: Duration::from_secs(t.ntp_resync().as_secs()),
        server: t.ntp_server,
        prefer_dhcp: t.ntp_prefer_option42,
    })
}

/// Whether the DPMA client runs.
pub fn dpma_enabled(c: &dpma_proto::config::Config) -> bool {
    c.provisioning.enabled.unwrap_or(true)
}

/// Changes the settings with `f`, all or none, and applies what changed.
pub async fn change_settings<R: Role, T, E>(
    role: &R,
    f: impl FnOnce(&mut ConfigStore) -> Result<T, E>,
) -> Result<T, E> {
    let core = role.core();
    let old = core.snapshot();
    let r = core.store.lock(f)?;
    core.generation.set(core.generation.get() + 1);
    let new = core.snapshot();
    core.apply(&old, &new);
    if dpma_enabled(&old.config.config) != dpma_enabled(&new.config.config) || old.dpma != new.dpma
    {
        role.restart_dpma();
    }
    role.settings_changed(&old, &new).await;
    Ok(r)
}

const NO_SLOT: &str = "The device does not run a firmware slot.";

/// Seconds the running slot must run, with an address, before it is
/// confirmed.
const CONFIRM_AFTER: Duration = Duration::from_secs(60);
const RESET_HOLD: Duration = Duration::from_secs(5);
/// The bytes that tell whether a file is `<stem>fw.bin`.
const HEAD_LEN: usize = gs::BUNDLE_HEADER_LEN + gs::HEADER_LEN;

/// The settings, and the provisioning record's choice of server and user,
/// at one time.
pub struct Snapshot {
    pub config: Arc<Resolved>,
    /// The server, how it was set, the user, and the PIN.
    pub dpma: Option<(String, EnumValue<ServerSource>, String, String)>,
}

/// What the application and the recovery image each add to [`Core`].
pub trait Role: 'static {
    type K: Base;
    fn core(&self) -> &'static Core<Self::K>;
    /// The FXS ports, in port order.
    fn fxs_lines(&self) -> Vec<pb::FxsLineStatus>;
    /// The web UI's services beyond those every image serves.
    type Services: Services;
    fn banner(&self) -> Option<String>;
    /// Applies what changed beyond the log level and the static address.
    async fn settings_changed(&self, _old: &Snapshot, _new: &Snapshot) {}
    /// Starts the DPMA client over with the stored settings.
    fn restart_dpma(&self) {}
    /// Runs a web UI command that the role handles: the accounts' and
    /// provisioning's.
    async fn command(&self, _command: Command) -> Result<Reply, Error> {
        Err(Error::unimplemented())
    }
    /// Fetches the DPMA configuration again.
    async fn provision(&self) -> Result<(), String>;
    /// The SIP User-Agent; empty without SIP.
    fn user_agent(&self) -> String;
    /// The subsystems the role runs, as the status lists them.
    const SUBSYSTEMS: &'static [Subsystem];
    /// The health of the subsystems the role runs.
    fn health(&self) -> Vec<state::SubsystemHealth> {
        self.core().health(Vec::new())
    }
    /// Every 250 ms; `blink` alternates each 500 ms.
    fn tick(&self, blink: bool);
    /// No call would be cut by a reboot.
    fn idle(&self) -> bool;
    /// Adds the calls in progress and ended to a `/metrics` scrape.
    fn call_metrics(&self, _scrape: &mut metrics::Scrape) {}
}

impl<K: Base> Core<K> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        net: K::N,
        board: &'static K::B,
        fill_random: fn(&mut [u8]),
        store: ConfigStore,
        nvram: Nvram<K::NF>,
        mut slots: Vec<K::SF>,
        golden: K::SF,
        stock_flash: Option<[K::SF; 5]>,
        running_slot: Option<u8>,
        board_id: u32,
        version: &'static str,
        model: &'static str,
        last_reboot_reason: String,
        phase: state::Phase,
    ) -> Self {
        let store: &'static SharedStore<NoopRawMutex> =
            Box::leak(Box::new(SharedStore::new(store)));
        log::set_max_level(view::logging(&store.config().config).filter());
        let running = running_slot
            .and_then(|i| slots.get_mut(usize::from(i)))
            .and_then(|s| slot::inspect(s, board_id))
            .map(|(h, _)| h);
        let version = running.map_or_else(|| version.into(), |h| Version(h.version).to_string());
        state::clock::set_wall_clock(|| {
            odp_smol_net::clock::unix_micros().map_or(0, |us| us / 1000)
        });
        let state = Store::new(model.parse().expect("a model the state store knows"));
        state.update::<state::System, _>(|s| {
            s.version = version.parse().unwrap_or(s.version);
            s.phase = phase;
            s.mac = Some(board.mac());
            s.hostname = state::hostname(model, board.mac());
        });
        state.set(state::Health {
            healthy: true,
            ..Default::default()
        });
        state.update::<state::System, _>(|s| s.last_reboot_reason = last_reboot_reason);
        let boot_state = nvram.state();
        let core = Core {
            net,
            board,
            fill_random,
            store,
            writer: Writer::new(store, nvram),
            slots: Mutex::new(slots),
            golden_capacity: ReadNorFlash::capacity(&golden),
            golden: Mutex::new(golden),
            golden_damaged: Cell::new(false),
            stock_flash: Mutex::new(stock_flash),
            stock_installed: Cell::new(false),
            staged: RefCell::new(None),
            running_slot,
            running,
            board_id,
            version,
            model,
            updating: Cell::new(false),
            reboot_when_idle: Cell::new(None),
            boot_state,
            net_config: RefCell::new(None),
            started: Instant::now(),
            state,
            generation: Cell::new(0),
            certificate: Mutex::new(None),
        };
        core.poll_address();
        core
    }

    /// Publishes the network, the clock, the settings' generation, and
    /// `banner` to the state.
    fn publish(&self, banner: Option<String>) {
        let net = self.net_config.borrow().clone();
        let link = self.net.link_up();
        let synced = self.net.unix_time().is_some();
        let config = self.store.config();
        let source = match config.config.network.dhcp {
            Some(false) => state::AddrSource::Static,
            _ => state::AddrSource::Dhcp,
        };
        let ntp_synced_mono_ms = match self
            .state
            .read::<state::Network, _>(|n| n.ntp_synced_mono_ms)
        {
            _ if !synced => None,
            None => Some(state::clock::mono_ms()),
            since => since,
        };
        self.state.set(state::Network {
            phase: match &net {
                Some(_) => state::NetPhase::Up,
                None if link => state::NetPhase::Configuring,
                None => state::NetPhase::Down,
            },
            lan: state::PortLink {
                up: link,
                ..Default::default()
            },
            ipv4: net
                .as_ref()
                .map_or_else(Default::default, |c| state::Ipv4State {
                    source,
                    address: Some(c.address),
                    prefix_len: c.prefix_len,
                    gateway: c.gateway,
                    ..Default::default()
                }),
            dns: net
                .iter()
                .flat_map(|c| c.dns.iter().map(|&d| d.into()))
                .collect(),
            ntp_servers: net
                .iter()
                .flat_map(|c| c.ntp.iter().map(|t| t.to_string()))
                .collect(),
            ntp_synced_mono_ms,
            ..Default::default()
        });
        self.state.update::<state::System, _>(|s| {
            s.time_synced = synced;
            s.timezone = config.config.time.time_zone.clone().unwrap_or_default();
        });
        self.state.update::<state::ConfigInfo, _>(|c| {
            c.generation = self.generation.get();
            c.error = banner.unwrap_or_default();
        });
    }

    /// Reads the network's configuration now.  The address selects the
    /// network profile; when the address changed, the settings before.
    pub fn poll_address(&self) -> Option<Snapshot> {
        let cfg = match embassy_futures::poll_once(self.net.config()) {
            core::task::Poll::Ready(c) => Some(c),
            core::task::Poll::Pending => None,
        };
        let address = cfg.as_ref().map(|c| c.address);
        let changed = self.net_config.borrow().as_ref().map(|c| c.address) != address;
        *self.net_config.borrow_mut() = cfg;
        changed.then(|| {
            let old = self.snapshot();
            self.store.lock(|c| c.set_ip(address));
            old
        })
    }

    pub fn dpma_on(&self) -> bool {
        dpma_enabled(&self.store.config().config)
    }

    pub fn snapshot(&self) -> Snapshot {
        self.store.lock(|c| Snapshot {
            config: c.config(),
            dpma: c.provisioning().map(|p| {
                (
                    p.server_url.clone(),
                    p.server_source,
                    p.user.clone(),
                    p.pin.clone(),
                )
            }),
        })
    }

    /// Applies the log level, the static address, and the time server of
    /// `new`.
    pub fn apply(&self, old: &Snapshot, new: &Snapshot) {
        log::set_max_level(view::logging(&new.config.config).filter());
        crate::syslog::changed();
        let (o, n) = (&old.config.config.network, &new.config.config.network);
        if o.dhcp != n.dhcp || o.static_ipv4 != n.static_ipv4 {
            self.board.set_static_ipv4(static_config(&new.config));
        }
        if old.config.config.time != new.config.config.time {
            self.board.set_sntp(sntp(&new.config.config));
        }
    }

    /// Writes what is still to be written to NVRAM.
    pub async fn flush(&self) {
        if let Err(e) = self.writer.flush().await {
            log::error!("settings: writing NVRAM: {e:?}");
        }
    }

    /// Writes the settings, then `reason` to the `State` record, and
    /// reboots.
    pub async fn reboot(&self, reason: &str) -> ! {
        // A flush writes records in the order they changed: this one last.
        if let Some(mut s) = self.boot_state.clone() {
            s.reboot_reason = reason.into();
            self.store.lock(|c| c.set_state(s.encode_to_vec()));
        }
        self.flush().await;
        self.board.reboot()
    }

    /// `list`, the health of a role's own subsystems, with that of the
    /// subsystems both images run.
    pub fn health(&self, mut list: Vec<state::SubsystemHealth>) -> Vec<state::SubsystemHealth> {
        let config = self.store.lock(|c| {
            c.warnings()
                .next()
                .map(|w| HealthStatus::Degraded(w.into()))
        });
        let update = match self.golden_damaged.get() {
            true => HealthStatus::Degraded("the golden image is damaged".into()),
            false => HealthStatus::Ok,
        };
        for (subsystem, status) in [
            (Subsystem::Core, HealthStatus::Ok),
            (Subsystem::Config, config.unwrap_or(HealthStatus::Ok)),
            (Subsystem::Net, self.net_health()),
            // Whoever reads this status reads it from the web server.
            (Subsystem::Web, HealthStatus::Ok),
            (Subsystem::Update, update),
        ] {
            list.push(state::SubsystemHealth { subsystem, status });
        }
        list
    }

    /// Up with an address, starting while it waits for one, and failed
    /// without a link.
    pub fn net_health(&self) -> HealthStatus {
        match self.state.read::<state::Network, _>(|n| n.phase) {
            state::NetPhase::Up => HealthStatus::Ok,
            state::NetPhase::Down => HealthStatus::Failed("no network link".into()),
            _ => HealthStatus::Starting,
        }
    }

    fn begin_install(&'static self) -> Result<Upload<K>, String> {
        if self.stock_installed.get() {
            return Err("Stock firmware is installed and starts at the next reboot.".into());
        }
        if self.updating.replace(true) {
            return Err("Another update is running.".into());
        }
        // Its slot is about to be rewritten.
        self.staged.take();
        Ok(Upload {
            core: self,
            state: UploadState::Start(Vec::new()),
        })
    }

    /// Opens a TCP connection for a download.
    async fn connect(&self, host: &str, port: u16) -> Result<<K::N as Net>::Tcp, String> {
        let ip = match host.parse() {
            Ok(ip) => ip,
            Err(_) => self
                .net
                .resolve(host)
                .await
                .map_err(|e| format!("cannot resolve {host}: {e:?}"))?,
        };
        self.net
            .tcp_connect(core::net::SocketAddrV4::new(ip, port))
            .await
            .map_err(|e| format!("cannot connect to {host}: {e:?}"))
    }

    /// How https servers are checked: against the trusted certificates of
    /// the settings, unless `sip.allow_insecure_tls` is set.
    #[cfg(feature = "tls")]
    pub fn trust(&self) -> Trust {
        let r = self.store.config();
        let c = &r.config;
        Trust::of(c.sip.allow_insecure_tls == Some(true), || {
            c.certs
                .trusted
                .items
                .iter()
                .filter_map(|cert| cert.pem.as_deref())
                .flat_map(|pem| [pem.as_bytes(), b"\n"])
                .flatten()
                .copied()
                .collect()
        })
    }

    async fn confirm_slot(&self) {
        let Some(i) = self.running_slot else { return };
        let mut slots = self.slots.lock().await;
        let Some(s) = slots.get_mut(usize::from(i)) else {
            return;
        };
        match slot::inspect(s, self.board_id) {
            Some((h, state)) if !state.confirmed && Some(h.seq) == self.running.map(|r| r.seq) => {
                match slot::confirm(s) {
                    Ok(()) => log::info!("slot {i} confirmed"),
                    Err(e) => log::error!("slot {i}: confirm failed: {:?}", e.kind()),
                }
            }
            _ => {}
        }
    }

    /// Whether the running image is a confirmed slot, still installed.
    pub(crate) async fn running_confirmed(&self) -> bool {
        let Some(i) = self.running_slot else {
            return false;
        };
        let mut slots = self.slots.lock().await;
        slots
            .get_mut(usize::from(i))
            .and_then(|s| slot::inspect(s, self.board_id))
            .is_some_and(|(h, s)| s.confirmed && Some(h.seq) == self.running.map(|r| r.seq))
    }

    /// Publishes the running slot and the trial state: pending while the
    /// running slot is unconfirmed, rolled back when a newer slot ran out of
    /// tries.
    pub async fn publish_firmware(&self) {
        let running = self.running.map(|h| h.seq);
        let mut seen = Vec::new();
        for (i, s) in self.slots.lock().await.iter_mut().enumerate() {
            if let Some((h, state)) = slot::inspect(s, self.board_id) {
                seen.push(SlotSeen {
                    running: self.running_slot == Some(i as u8) && running == Some(h.seq),
                    seq: h.seq,
                    tries: state.tries,
                    confirmed: state.confirmed,
                    bootable: state.bootable(),
                    revoked: state.revoked,
                });
            }
        }
        self.state.update::<state::Update, _>(|u| {
            u.running_bank = match self.running_slot {
                Some(0) => Some(state::Bank::A),
                Some(1) => Some(state::Bank::B),
                _ => None,
            };
            u.trial = trial(running, &seen);
        });
    }

    /// Keeps the running slot on trial: confirms it now.
    pub async fn confirm_trial(&self) -> Result<Reply, Error> {
        if self.running_slot.is_none() {
            return Err(Error::new(Code::FailedPrecondition, NO_SLOT));
        }
        self.confirm_slot().await;
        self.publish_firmware().await;
        Ok(Reply::Done)
    }

    /// Retires the running slot and reboots into the newest other bootable
    /// one.
    pub async fn rollback(&self) -> Result<Reply, Error> {
        let Some(running) = self.running_slot.map(usize::from) else {
            return Err(Error::new(Code::FailedPrecondition, NO_SLOT));
        };
        let mut slots = self.slots.lock().await;
        let other = slots.iter_mut().enumerate().any(|(i, s)| {
            i != running && slot::inspect(s, self.board_id).is_some_and(|(_, s)| s.bootable())
        });
        if !other {
            return Err(Error::new(
                Code::FailedPrecondition,
                "No other firmware is installed.",
            ));
        }
        slot::revoke(&mut slots[running]).map_err(|e| {
            Error::new(
                Code::Internal,
                format!("Retiring slot {running}: {:?}", e.kind()),
            )
        })?;
        drop(slots);
        log::warn!("update: slot {running} retired; rebooting when the lines are idle");
        self.reboot_when_idle.set(Some("firmware rolled back"));
        Ok(Reply::Done)
    }

    async fn check_golden(&self) {
        let intact = golden::intact(&mut *self.golden.lock().await).await;
        if !intact {
            log::error!("golden image: damaged; installing firmware repairs it");
        }
        self.golden_damaged.set(!intact);
    }

    /// Writes the golden image of an installed `<stem>fw.bin`, only from a
    /// confirmed slot: the recovery image and an unconfirmed slot may be
    /// what the golden image has to rescue.
    async fn update_golden(&self, entry: Option<golden::Entry>) {
        let Some(entry) = entry else {
            log::warn!("golden image: skipped: the file holds none");
            return;
        };
        if !self.running_confirmed().await {
            log::info!("golden image: skipped: the running image is not a confirmed slot");
            return;
        }
        match golden::write(&mut *self.golden.lock().await, &entry).await {
            Ok(golden::Outcome::Updated) => {
                log::info!("golden image: updated");
                self.golden_damaged.set(false);
            }
            Ok(golden::Outcome::Unchanged) => log::info!("golden image: unchanged"),
            Err(e) => {
                log::error!("golden image: update failed: {e}");
                self.golden_damaged.set(true);
            }
        }
    }

    /// Erases the settings and the provisioning results, keeps the DPMA
    /// identity, and reboots for `reason`.
    pub async fn factory_reset(&self, reason: &str) -> ! {
        self.store
            .lock(|c| c.factory_reset(&[Kind::KIND_IDENTITY, Kind::KIND_STATE]));
        self.reboot(reason).await
    }
}

/// The reset button, the address, slot confirmation, and the LEDs.
pub async fn housekeeping<R: Role>(role: &'static R) {
    let core = role.core();
    let mut tick = 0u32;
    let mut pressed: Option<Instant> = None;
    let mut confirmed = core.running_slot.is_none();
    core.check_golden().await;
    core.publish_firmware().await;
    core.publish(role.banner());
    let mut ticker = embassy_time::Ticker::every(Duration::from_millis(250));
    loop {
        ticker.next().await;
        tick = tick.wrapping_add(1);
        role.tick(tick % 4 < 2);
        if core.board.reset_button() {
            let since = *pressed.get_or_insert_with(Instant::now);
            if since.elapsed() >= RESET_HOLD {
                log::warn!("reset button held: factory reset");
                core.factory_reset("factory reset by the reset button")
                    .await;
            }
        } else {
            pressed = None;
        }
        if !tick.is_multiple_of(4) {
            continue;
        }
        if let Some(old) = core.poll_address() {
            let new = core.snapshot();
            core.apply(&old, &new);
            role.settings_changed(&old, &new).await;
        }
        core.publish(role.banner());
        // Not during an install: a stock install rewrites the boot sector,
        // which a confirmed slot may upgrade.
        if !confirmed
            && !core.updating.get()
            && core.started.elapsed() >= CONFIRM_AFTER
            && core.net_config.borrow().is_some()
        {
            confirmed = true;
            core.confirm_slot().await;
            core.publish_firmware().await;
            if !R::Services::RECOVERY && core.running_confirmed().await {
                core.board.slot_confirmed().await;
            }
        }
        if let Some(reason) = core.reboot_when_idle.get()
            && role.idle()
        {
            log::info!("rebooting: {reason}");
            Timer::after_millis(200).await;
            core.reboot(reason).await;
        }
    }
}

// ------------------------------------------------------------ firmware

/// One slot of the shared slot list, as an owned async flash handle, so an
/// update in progress does not hold the list.
pub struct SlotFlash<K: Base> {
    core: &'static Core<K>,
    index: usize,
    capacity: usize,
}

impl<K: Base> ErrorType for SlotFlash<K> {
    type Error = <K::SF as ErrorType>::Error;
}

impl<K: Base> ReadNorFlash for SlotFlash<K> {
    const READ_SIZE: usize = <K::SF as ReadNorFlash>::READ_SIZE;
    async fn read(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), Self::Error> {
        ReadNorFlash::read(&mut self.core.slots.lock().await[self.index], offset, bytes).await
    }
    fn capacity(&self) -> usize {
        self.capacity
    }
}

impl<K: Base> NorFlash for SlotFlash<K> {
    const WRITE_SIZE: usize = <K::SF as NorFlash>::WRITE_SIZE;
    const ERASE_SIZE: usize = <K::SF as NorFlash>::ERASE_SIZE;
    async fn erase(&mut self, from: u32, to: u32) -> Result<(), Self::Error> {
        NorFlash::erase(&mut self.core.slots.lock().await[self.index], from, to).await
    }
    async fn write(&mut self, offset: u32, bytes: &[u8]) -> Result<(), Self::Error> {
        NorFlash::write(&mut self.core.slots.lock().await[self.index], offset, bytes).await
    }
}

/// A checked firmware file, not yet installed.
enum Staged<K: Base> {
    /// `<stem>fw.bin`: its application in a slot without a header, and its
    /// golden image.
    Slot(CheckedSlot<SlotFlash<K>>, Option<golden::Entry>),
    Stock(Box<Stock>),
}

enum UploadState<K: Base> {
    /// The first bytes, until they tell whether the file is `<stem>fw.bin`.
    Start(Vec<u8>),
    Bundle(Box<Bundle<K>>),
    Stock(Box<StockBundle>),
}

/// Grandstream's `<stem>fw.bin` arriving, into RAM until the whole bundle
/// checks out.
struct StockBundle {
    reader: BundleReader,
    collector: Collector,
}

impl StockBundle {
    fn write(&mut self, mut chunk: &[u8]) -> Result<(), String> {
        while let Some(part) = self.reader.next(&mut chunk).map_err(bundle_error)? {
            match part {
                Part::File { name, header } => {
                    self.collector.file(name, header).map_err(stock_error)?
                }
                Part::Image(bytes) => self.collector.push(bytes),
            }
        }
        Ok(())
    }
}

/// The entry of `<stem>fw.bin` being read.
#[derive(Clone, Copy)]
enum File {
    Golden,
    App,
    Other,
}

/// `<stem>fw.bin` arriving: its application entry goes to a slot, and its
/// golden image entry to RAM until the slot is installed.
struct Bundle<K: Base> {
    reader: BundleReader,
    file: File,
    golden: Option<golden::Entry>,
    slot: Option<Updater<SlotFlash<K>>>,
}

/// A firmware file being written.
struct Upload<K: Base> {
    core: &'static Core<K>,
    state: UploadState<K>,
}

impl<K: Base> Drop for Upload<K> {
    fn drop(&mut self) {
        self.core.updating.set(false);
    }
}

struct SlotSeen {
    running: bool,
    seq: u32,
    tries: u32,
    confirmed: bool,
    bootable: bool,
    revoked: bool,
}

/// A running slot not yet confirmed is on trial; a newer image that boot0
/// stopped booting, without a revocation, was rolled back.
fn trial(running: Option<u32>, slots: &[SlotSeen]) -> state::TrialBoot {
    if let Some(s) = slots.iter().find(|s| s.running && !s.confirmed) {
        state::TrialBoot::Pending {
            boots_left: slot::MAX_TRIES.saturating_sub(s.tries) as u8,
        }
    } else if slots
        .iter()
        .any(|s| !s.running && !s.bootable && !s.revoked && running.is_none_or(|r| s.seq > r))
    {
        state::TrialBoot::RolledBack {
            reason: "The newer firmware did not start.".into(),
        }
    } else {
        state::TrialBoot::None
    }
}

fn update_error(e: UpdateError) -> String {
    e.to_string()
}

fn bundle_error(e: gs::Error) -> String {
    format!("Firmware file: {e}")
}

fn stock_error(e: stock::Error) -> String {
    format!("Firmware file: stock firmware: {e}")
}

impl<K: Base> Core<K> {
    /// Refuses a file whose entries carry `key`.
    fn wrong_model(&self, key: u16) -> String {
        let name = |k: u32| {
            u16::try_from(k)
                .ok()
                .and_then(Model::from_key)
                .map(|m| m.name)
        };
        match (name(key.into()), name(self.board_id)) {
            (Some(file), Some(board)) => format!("The file is for the {file}, not the {board}."),
            // A board ID that is no model's key, e.g., the simulator's.
            (file, _) => format!(
                "The file is for model key {key:#06x}{}, and this board takes {:#06x}.",
                file.map(|f| format!(" ({f})")).unwrap_or_default(),
                self.board_id
            ),
        }
    }

    /// Starts writing the slot an update goes to.
    async fn begin_slot(&'static self) -> Updater<SlotFlash<K>> {
        let (index, seq, capacity) = {
            let mut slots = self.slots.lock().await;
            let index = slot::install_target(&mut slots, self.board_id, self.running_slot);
            let capacity = ReadNorFlash::capacity(&slots[usize::from(index)]);
            (index, slot::next_seq(&mut slots, self.board_id), capacity)
        };
        log::info!("update: writing slot {index}");
        let flash = SlotFlash {
            core: self,
            index: usize::from(index),
            capacity,
        };
        Updater::begin(flash, seq, self.board_id)
    }
}

impl<K: Base> Bundle<K> {
    async fn write(&mut self, core: &'static Core<K>, mut chunk: &[u8]) -> Result<(), String> {
        while let Some(part) = self.reader.next(&mut chunk).map_err(bundle_error)? {
            match part {
                Part::File { header, .. } if u32::from(header.model_key) != core.board_id => {
                    return Err(core.wrong_model(header.model_key));
                }
                // The stock installer's match.
                Part::File { name, header } if name.contains("core") => {
                    self.file = File::Golden;
                    self.golden = match self.golden {
                        None if header.id == gs::ID_CORE => {
                            golden::Entry::new(header, core.golden_capacity)
                        }
                        _ => None,
                    };
                    if self.golden.is_none() {
                        return Err("Firmware file: the golden image entry is not valid.".into());
                    }
                }
                Part::File { name, header } if name.contains("base") => {
                    self.file = File::App;
                    if header.id != gs::ID_BASE || self.slot.is_some() {
                        return Err("Firmware file: the application entry is not valid.".into());
                    }
                    self.slot = Some(core.begin_slot().await);
                }
                Part::File { .. } => self.file = File::Other,
                Part::Image(bytes) => match (self.file, &mut self.golden, &mut self.slot) {
                    (File::Golden, Some(golden), _) => golden
                        .push(bytes)
                        .map_err(|e| format!("Firmware file: the golden image: {e}"))?,
                    (File::App, _, Some(slot)) => slot.write(bytes).await.map_err(update_error)?,
                    _ => {}
                },
            }
        }
        Ok(())
    }
}

impl<K: Base> Upload<K> {
    async fn write(&mut self, chunk: &[u8]) -> Result<(), String> {
        let head;
        let chunk = if let UploadState::Start(start) = &mut self.state {
            start.extend_from_slice(chunk);
            if start.len() < HEAD_LEN {
                return Ok(());
            }
            head = core::mem::take(start);
            if !gs::is_bundle(&head) {
                return Err("The file is not a firmware image.".into());
            }
            let (table, rest) = head.split_at(gs::BUNDLE_HEADER_LEN);
            let mut reader = BundleReader::default();
            reader.next(&mut &table[..]).map_err(bundle_error)?;
            self.state = if stock::is_stock(&reader) {
                log::info!("update: stock firmware");
                UploadState::Stock(Box::new(StockBundle {
                    reader,
                    collector: Collector::new(self.core.board_id as u16),
                }))
            } else {
                UploadState::Bundle(Box::new(Bundle {
                    reader,
                    file: File::Other,
                    golden: None,
                    slot: None,
                }))
            };
            rest
        } else {
            chunk
        };
        match &mut self.state {
            UploadState::Bundle(b) => b.write(self.core, chunk).await,
            UploadState::Stock(s) => s.write(chunk),
            UploadState::Start(_) => unreachable!(),
        }
    }

    async fn finish(&mut self) -> Result<(String, Staged<K>), String> {
        match core::mem::replace(&mut self.state, UploadState::Start(Vec::new())) {
            UploadState::Bundle(mut b) => {
                b.reader.finish().map_err(bundle_error)?;
                let mut slot = b
                    .slot
                    .ok_or("Firmware file: the application entry is missing.")?;
                let (crc32, len) = b.golden.as_ref().map_or((0, 0), golden::Entry::identity);
                slot.set_golden(crc32, len);
                let slot = slot.finish().await.map_err(update_error)?;
                let version = Version(slot.header().version).to_string();
                Ok((version, Staged::Slot(slot, b.golden)))
            }
            UploadState::Stock(s) => {
                let StockBundle {
                    mut reader,
                    collector,
                } = *s;
                reader.finish().map_err(bundle_error)?;
                let stock = collector.finish().map_err(stock_error)?;
                Ok((stock.version().to_string(), Staged::Stock(Box::new(stock))))
            }
            UploadState::Start(head) if head.is_empty() => Err("The file is empty.".into()),
            UploadState::Start(_) => Err("The file is not a firmware image.".into()),
        }
    }

    /// Writes `image` as it arrives and checks it.
    async fn receive<R: embedded_io_async::Read>(
        &mut self,
        image: &mut R,
    ) -> Result<(String, Staged<K>), String> {
        let mut buf = alloc::vec![0; 4096];
        let result = loop {
            match image.read(&mut buf).await {
                Ok(0) => break self.finish().await,
                Ok(n) => {
                    if let Err(e) = self.write(&buf[..n]).await {
                        break Err(e);
                    }
                }
                Err(e) => break Err(io_message(e)),
            }
        };
        self.core.publish_firmware().await;
        result
    }
}

impl<K: Base> Core<K> {
    /// Receives a firmware file and keeps it for [`Core::install_upload`];
    /// returns its version and whether it is stock firmware.
    pub async fn receive<R: embedded_io_async::Read>(
        &'static self,
        image: &mut R,
    ) -> Result<(String, bool), String> {
        let (version, staged) = self.begin_install()?.receive(image).await?;
        let stock = matches!(staged, Staged::Stock(_));
        log::info!("update: {version} received");
        *self.staged.borrow_mut() = Some(staged);
        Ok((version, stock))
    }

    /// Installs the file [`Core::receive`] kept.
    pub async fn install_upload(&self) -> Result<(), String> {
        let staged = self.staged.take().ok_or("The upload is gone.")?;
        self.updating.set(true);
        let result = self.install(staged).await;
        self.updating.set(false);
        result
    }

    pub fn discard_upload(&self) {
        if self.staged.take().is_some() {
            log::info!("update: upload discarded");
        }
    }

    async fn install(&self, staged: Staged<K>) -> Result<(), String> {
        let result = match staged {
            Staged::Slot(slot, golden) => match slot.commit().await {
                Ok(_) => {
                    self.update_golden(golden).await;
                    Ok(())
                }
                Err(e) => Err(update_error(e)),
            },
            Staged::Stock(stock) => {
                log::warn!("update: installing stock firmware {}", stock.version());
                let r = crate::stock::install(self, &stock).await;
                self.stock_installed.set(r.is_ok());
                r
            }
        };
        self.publish_firmware().await;
        result
    }
}

/// The device's side of firmware updates, for DPMA and the web UI.
pub struct Installer<K: Base>(pub &'static Core<K>);

impl<K: Base> Clone for Installer<K> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<K: Base> Copy for Installer<K> {}

fn checksum(h: &slot::SlotHeader) -> ImageChecksum {
    ImageChecksum {
        kernel_crc: h.golden_crc32,
        kernel_size: h.golden_len,
        rootfs_crc: h.crc32,
        rootfs_size: h.len,
    }
}

impl<K: Base> FirmwareInstaller for Installer<K> {
    /// The running slot and every installed one.  None while the golden
    /// image is damaged and the running slot is confirmed: installing
    /// `<stem>fw.bin` repairs the golden image.
    async fn installed(&self) -> Result<Vec<ImageChecksum>, String> {
        let core = self.0;
        let running = core
            .running
            .as_ref()
            .ok_or("the running image is not a slot")?;
        if core.golden_damaged.get() && core.running_confirmed().await {
            return Ok(Vec::new());
        }
        let mut sums = alloc::vec![checksum(running)];
        let mut slots = core.slots.lock().await;
        sums.extend(
            slots
                .iter_mut()
                .filter_map(|s| slot::inspect(s, core.board_id))
                .map(|(h, _)| checksum(&h)),
        );
        Ok(sums)
    }

    async fn peek<R: embedded_io_async::Read>(&self, image: &mut R) -> Result<ImageInfo, String> {
        peek(image).await
    }

    async fn install<R: embedded_io_async::Read>(
        &self,
        image: &mut R,
    ) -> Result<String, InstallError> {
        let failed = InstallError::Failed;
        let mut upload = self.0.begin_install().map_err(failed)?;
        let (version, staged) = upload.receive(image).await.map_err(failed)?;
        self.0.install(staged).await.map_err(failed)?;
        Ok(version)
    }

    async fn reboot(&self, reason: String) {
        log::info!("update: {reason}; rebooting when the lines are idle");
        self.0
            .reboot_when_idle
            .set(Some("firmware updated by provisioning"));
    }
}

/// Reads a `<stem>fw.bin` up to its slot header, or a stock one whole.
async fn peek<R: embedded_io_async::Read>(image: &mut R) -> Result<ImageInfo, String> {
    let mut reader = ht5xx::Reader::default();
    let mut buf = alloc::vec![0u8; 4096];
    let image = loop {
        let n = image.read(&mut buf).await.map_err(io_message)?;
        if n == 0 {
            break reader.finish()?;
        }
        if let Some(image) = reader.feed(&buf[..n])? {
            break image;
        }
    };
    Ok(ImageInfo {
        model: image.model,
        version: image.version,
        sum: image.checksum,
    })
}

/// Downloads without TLS, where the firmware has none.
#[cfg(not(feature = "tls"))]
pub struct Plain<K: Base>(pub &'static Core<K>);

#[cfg(not(feature = "tls"))]
impl<K: Base> Connect for Plain<K> {
    type Tcp = <K::N as Net>::Tcp;
    type Tls = NoStream;

    async fn tcp(&self, host: &str, port: u16) -> Result<Self::Tcp, String> {
        self.0.connect(host, port).await
    }

    async fn tls(&self, _: &str, _: u16) -> Result<NoStream, String> {
        Err("https is not available here".into())
    }
}

/// Downloads with TLS, the server checked as [`Core::trust`] says.
#[cfg(feature = "tls")]
pub struct Checked<K: Base>(pub &'static Core<K>);

#[cfg(feature = "tls")]
impl<K: Base> Connect for Checked<K> {
    type Tcp = <K::N as Net>::Tcp;
    type Tls = opendeskphone_tls::TlsStream<Self::Tcp>;

    async fn tcp(&self, host: &str, port: u16) -> Result<Self::Tcp, String> {
        self.0.connect(host, port).await
    }

    async fn tls(&self, host: &str, port: u16) -> Result<Self::Tls, String> {
        let config = self
            .0
            .trust()
            .with_verify(odp_smol_net::tls::client_config)
            .map_err(|e| format!("TLS with {host}: {e}"))?;
        let tcp = self.0.connect(host, port).await?;
        opendeskphone_tls::TlsStream::connect(tcp, config, host, self.0.board)
            .await
            .map_err(|e| format!("TLS handshake with {host} failed: {e:?}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use state::TrialBoot;

    fn slot(running: bool, seq: u32, confirmed: bool, bootable: bool) -> SlotSeen {
        SlotSeen {
            running,
            seq,
            tries: 1,
            confirmed,
            bootable,
            revoked: false,
        }
    }

    #[test]
    fn trial_states() {
        assert_eq!(
            trial(Some(2), &[slot(true, 2, false, true)]),
            TrialBoot::Pending { boots_left: 2 }
        );
        assert_eq!(
            trial(
                Some(2),
                &[slot(true, 2, true, true), slot(false, 1, true, true)]
            ),
            TrialBoot::None
        );
        let rolled_back = TrialBoot::RolledBack {
            reason: "The newer firmware did not start.".into(),
        };
        assert_eq!(
            trial(
                Some(2),
                &[slot(true, 2, true, true), slot(false, 3, false, false)]
            ),
            rolled_back
        );
        assert_eq!(
            trial(
                Some(2),
                &[slot(true, 2, true, true), slot(false, 1, false, false)]
            ),
            TrialBoot::None
        );
        assert_eq!(trial(None, &[slot(false, 1, false, false)]), rolled_back);
        let revoked = SlotSeen {
            revoked: true,
            ..slot(false, 3, false, false)
        };
        assert_eq!(trial(Some(2), &[revoked]), TrialBoot::None);
    }
}
