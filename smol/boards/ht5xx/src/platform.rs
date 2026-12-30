//! Brings up the board's services for the application: NVRAM, the random
//! number generator, the network stack on the switch, the VINETIC with the
//! embedded DSP image, and TLS.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::Cell;
use core::net::SocketAddrV4;

use embassy_executor::Spawner;
use embassy_time::Timer;
use embedded_storage::nor_flash::ReadNorFlash;
use embedded_storage_async::nor_flash::NorFlash;
use odp_smol_adm5120::switch::Switch;
use odp_smol_app::{CallerIdStandard as CidStandard, ConfigStore, Country, Platform, metrics};
use odp_smol_net::{Sntp, Stack, rng};
use odp_smol_nvram::Nvram;
use odp_smol_nvram::proto::State;
use opendeskphone_ht5xx_image::{Port, factory};
use opendeskphone_platform::{Background, Board, Net, NetConfig, NetError, TlsConnector};
use opendeskphone_vinetic::{Bank, CallerIdStandard};

use crate::chain::Boot;
use crate::{Ht5xxVineticBus, Ht5xxVineticPins, LAN_PORT, WAN_PORT, chip, dsp, flash};

pub type Net5xx = &'static Stack<Switch>;
pub type Fxs5xx = Bank<Ht5xxVineticBus, Ht5xxVineticPins>;

/// The lines: the FXS ports before the first FXO port.
const FXS_LINES: u8 = {
    let ports = crate::MODEL.ports;
    let mut n = 0;
    while n < ports.len() && matches!(ports[n], Port::Fxs) {
        n += 1;
    }
    n as u8
};

/// The board as the application's [`Board`] and [`Platform`].
pub struct Ht5xx {
    mac: [u8; 6],
    net: Net5xx,
    /// `None` in the recovery image.
    fxs: Option<&'static Fxs5xx>,
    /// The country code and the caller ID standard last applied.
    lines: critical_section::Mutex<Cell<(&'static str, CidStandard)>>,
}

impl Ht5xx {
    /// Applies the stored standard, or the country's when none is.
    fn apply_caller_id(&self) {
        let Some(fxs) = self.fxs else { return };
        let (country, standard) = critical_section::with(|cs| self.lines.borrow(cs).get());
        fxs.set_caller_id_standard(match standard {
            CidStandard::CALLER_ID_STANDARD_BELL_202 => CallerIdStandard::Bell202,
            CidStandard::CALLER_ID_STANDARD_ETSI_FSK => CallerIdStandard::EtsiV23,
            _ if country == "usa" => CallerIdStandard::Bell202,
            _ => CallerIdStandard::EtsiV23,
        });
    }

    fn update(&self, f: impl FnOnce(&mut (&'static str, CidStandard))) {
        critical_section::with(|cs| {
            let cell = self.lines.borrow(cs);
            let mut v = cell.get();
            f(&mut v);
            cell.set(v);
        });
        self.apply_caller_id();
    }

    pub fn net(&self) -> Net5xx {
        self.net
    }

    /// # Panics
    ///
    /// In the recovery image.
    pub fn fxs(&self) -> &'static Fxs5xx {
        self.fxs.unwrap()
    }
}

impl Background for Ht5xx {
    async fn run<R: Send + 'static>(&self, f: impl FnOnce() -> R + Send + 'static) -> R {
        chip::worker::run(f).await
    }
}

impl Board for Ht5xx {
    fn mac(&self) -> [u8; 6] {
        self.mac
    }

    fn fill_random(&self, buf: &mut [u8]) {
        rng::fill(buf)
    }

    fn reset_button(&self) -> bool {
        crate::reset_button()
    }

    fn reboot(&self) -> ! {
        crate::reboot()
    }

    fn blocking<R>(&self, f: impl FnOnce() -> R) -> R {
        crate::blocking(f)
    }
}

impl Platform for Ht5xx {
    fn countries(&self) -> &'static [Country] {
        dsp::COUNTRIES
    }

    async fn set_country(&self, country: &str) {
        if let Some(fxs) = self.fxs {
            let country = start_fxs(fxs, country).await;
            self.update(|v| v.0 = country);
        }
    }

    async fn set_caller_id_standard(&self, standard: CidStandard) {
        self.update(|v| v.1 = standard);
    }

    fn set_static_ipv4(&self, config: Option<NetConfig>) {
        self.net.set_static(config);
    }

    fn set_sntp(&self, sntp: Option<Sntp>) {
        self.net.set_sntp(sntp);
    }

    async fn slot_confirmed(&self) {
        crate::boot0::upgrade().await;
    }

    /// WAN is the network jack; LAN, bridged to it, is the one for a
    /// computer, as a desk phone's PC jack.
    fn links(&self) -> Vec<metrics::Link> {
        [
            (WAN_PORT, metrics::Port::Lan),
            (LAN_PORT, metrics::Port::Pc),
        ]
        .into_iter()
        .map(|(phy, port)| {
            let link = chip::switch::link(phy);
            metrics::Link {
                port,
                up: link.is_some(),
                speed_mbps: Some(link.map_or(0, |l| if l.speed_100 { 100 } else { 10 })),
                full_duplex: Some(link.is_some_and(|l| l.full_duplex)),
            }
        })
        .collect()
    }

    fn heap(&self) -> Option<(usize, usize)> {
        let free = chip::heap::free();
        Some((chip::heap::size() - free, free))
    }

    fn cpu_ms(&self) -> Option<u64> {
        Some(chip::executor::busy_ms())
    }

    fn lifeline(&self) -> Option<&dyn odp_smol_app::Lifeline> {
        crate::MODEL.lifeline.then_some(&crate::Ht5xxLifeline)
    }
}

/// Opens SIP's TLS connections without checking the server's certificate:
/// PBX certificates are usually self-signed.
#[derive(Clone)]
pub struct Tls {
    net: Net5xx,
    #[cfg(feature = "tls")]
    config: alloc::sync::Arc<rustls::ClientConfig>,
}

impl Tls {
    fn new(net: Net5xx) -> Self {
        Tls {
            net,
            #[cfg(feature = "tls")]
            config: odp_smol_net::tls::client_config(opendeskphone_tls::Verify::Any)
                .expect("the provider supports TLS 1.2 and 1.3"),
        }
    }
}

#[cfg(feature = "tls")]
impl TlsConnector for Tls {
    type Stream = opendeskphone_tls::TlsStream<odp_smol_net::TcpSocket>;

    async fn connect(&self, server_name: &str, to: SocketAddrV4) -> Result<Self::Stream, NetError> {
        let tcp = self.net.tcp_connect(to).await?;
        opendeskphone_tls::TlsStream::connect(tcp, self.config.clone(), server_name, &Worker)
            .await
            .map_err(|e| {
                log::warn!("tls: {server_name}: {e:?}");
                match e {
                    opendeskphone_tls::TlsError::Net(e) => e,
                    _ => NetError::Refused,
                }
            })
    }
}

#[cfg(not(feature = "tls"))]
impl TlsConnector for Tls {
    type Stream = opendeskphone_platform::NoStream;

    async fn connect(&self, _: &str, _: SocketAddrV4) -> Result<Self::Stream, NetError> {
        let _ = self.net;
        Err(NetError::Refused)
    }
}

/// The chip's worker thread.
#[cfg(feature = "tls")]
struct Worker;

#[cfg(feature = "tls")]
impl Background for Worker {
    async fn run<R: Send + 'static>(&self, f: impl FnOnce() -> R + Send + 'static) -> R {
        chip::worker::run(f).await
    }
}

/// What [`start`] hands on.
pub struct Started {
    pub board: &'static Ht5xx,
    pub nvram: Nvram<flash::Small>,
    pub store: ConfigStore,
    pub tls: Tls,
    /// Why the previous boot rebooted; empty when it did not record why.
    pub last_reboot_reason: String,
}

/// The MAC address stock uses on the network, from the factory record, or
/// from the record's raw bytes 6-11 when the record does not check out.
fn stock_mac() -> [u8; 6] {
    let mut sector = vec![0; factory::SIZE as usize];
    let _ = flash::factory().read(0, &mut sector);
    let mac = factory::factory_record(&sector)
        .map_or_else(|_| sector[6..12].try_into().unwrap(), |f| f.mac);
    factory::wan_mac(mac)
}

/// Brings up everything [`start_recovery`] does, then the VINETIC.
pub async fn start(spawner: Spawner, boot: Boot) -> Started {
    let (mac, net, nvram, store, last_reboot_reason) = start_base(spawner, boot).await;
    let region = store.config().config.region.clone();
    let (chips, pins) = crate::vinetic_bus();
    // The FXO port stays idle until the trunk driver serves the port.
    let fxs: &'static Fxs5xx = Box::leak(Box::new(Bank::new(chips, pins).with_lines(FXS_LINES)));
    spawner.spawn(fxs_task(fxs).unwrap());
    let country = start_fxs(fxs, region.line_country.as_deref().unwrap_or_default()).await;
    let standard = region
        .caller_id_standard
        .and_then(|s| s.as_known())
        .unwrap_or_default();
    let board = Box::leak(Box::new(Ht5xx {
        mac,
        net,
        fxs: Some(fxs),
        lines: critical_section::Mutex::new(Cell::new((country, standard))),
    }));
    board.apply_caller_id();
    Started {
        board,
        nvram,
        store,
        tls: Tls::new(net),
        last_reboot_reason,
    }
}

/// Mounts NVRAM, opens the settings, seeds the RNG, starts the network,
/// and erases the stock trailers' guard sectors once.  Returns the board,
/// NVRAM, the settings, and why the previous boot rebooted.
pub async fn start_recovery(
    spawner: Spawner,
    boot: Boot,
) -> (&'static Ht5xx, Nvram<flash::Small>, ConfigStore, String) {
    let (mac, net, nvram, store, last_reboot_reason) = start_base(spawner, boot).await;
    let board = Box::leak(Box::new(Ht5xx {
        mac,
        net,
        fxs: None,
        lines: critical_section::Mutex::new(Cell::new((
            dsp::DEFAULT_COUNTRY,
            CidStandard::default(),
        ))),
    }));
    (board, nvram, store, last_reboot_reason)
}

async fn start_base(
    spawner: Spawner,
    boot: Boot,
) -> ([u8; 6], Net5xx, Nvram<flash::Small>, ConfigStore, String) {
    let mut nvram = match Nvram::mount(flash::nvram()).await {
        Ok(n) => n,
        Err(e) => panic!("nvram: {e:?}"),
    };
    let store = odp_smol_app::open_settings(
        &mut nvram,
        crate::MODEL.fxs_ports() as u8,
        dsp::DEFAULT_COUNTRY,
    )
    .await;
    let config = store.config();
    let mut state: State = nvram.state().unwrap_or_default();

    let mac = odp_smol_app::mac_override(&config.config).unwrap_or_else(stock_mac);
    log::info!("boot: {boot:?}, mac {}", Mac(mac));

    let mut saved = [0; 64];
    let n = state.rng_seed.len().min(32);
    saved[..n].copy_from_slice(&state.rng_seed[..n]);
    saved[32..].copy_from_slice(&chip::entropy::read());
    rng::seed(&saved, mac);
    spawner.spawn(entropy().unwrap());

    if !state.guards_erased {
        for mut guard in flash::guards() {
            if let Err(e) = NorFlash::erase(&mut guard, 0, 64 * 1024).await {
                log::error!("guards: {e:?}");
            }
        }
        state.guards_erased = true;
    }
    state.rng_seed = rng::next_seed().to_vec();
    state.boot_count += 1;
    // A reset the firmware did not ask for leaves no reason.
    let last_reboot_reason = core::mem::take(&mut state.reboot_reason);
    if let Err(e) = nvram.store_state(&state).await {
        log::error!("nvram: {e:?}");
    }

    let net: Net5xx = Box::leak(Box::new(Stack::new(
        crate::ethernet(mac),
        mac,
        rng::next_u64(),
        odp_smol_app::static_config(&config),
    )));
    net.set_sntp(odp_smol_app::sntp(&config.config));
    spawner.spawn(net_task(net).unwrap());
    spawner.spawn(link_task(net).unwrap());
    (mac, net, nvram, store, last_reboot_reason)
}

/// Returns the country code in use.
async fn start_fxs(fxs: &Fxs5xx, country: &str) -> &'static str {
    let (code, bbd) = dsp::bbd(country);
    for (n, result) in fxs.start(dsp::FIRMWARE, bbd).await.into_iter().enumerate() {
        match result {
            Ok(v) => log::info!("vinetic {n}: firmware {:04x?}, country {code}", v.0),
            Err(e) => log::error!("vinetic {n}: {e}"),
        }
    }
    code
}

/// The board's slots, in index order, for updates.
pub fn slots() -> Vec<flash::Large> {
    vec![flash::slot(flash::Slot::A), flash::slot(flash::Slot::B)]
}

struct Mac([u8; 6]);

impl core::fmt::Display for Mac {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let m = self.0;
        write!(
            f,
            "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
            m[0], m[1], m[2], m[3], m[4], m[5]
        )
    }
}

#[embassy_executor::task]
async fn net_task(net: Net5xx) {
    net.run(async || chip::switch::wait_irq().await).await
}

/// Tells the stack whether either jack has a link.
#[embassy_executor::task]
async fn link_task(net: Net5xx) {
    let mut up = true;
    loop {
        let now = [WAN_PORT, LAN_PORT]
            .iter()
            .any(|&p| chip::switch::link(p).is_some());
        if now != up {
            log::info!("net: link {}", if now { "up" } else { "down" });
            net.set_link_up(now);
            up = now;
        }
        Timer::after_millis(500).await;
    }
}

#[embassy_executor::task]
async fn fxs_task(fxs: &'static Fxs5xx) {
    fxs.run().await
}

/// Mixes the interrupt timing pool into the RNG.
#[embassy_executor::task]
async fn entropy() {
    loop {
        Timer::after_secs(1).await;
        let w = chip::entropy::read();
        rng::add_sample(u32::from_le_bytes(w[..4].try_into().unwrap()));
    }
}
