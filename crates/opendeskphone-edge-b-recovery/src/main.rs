//! The Edge B's recovery system: the `/init` of the recovery image.  The
//! recovery first finishes a write of mtd0 that a restart cut.  The phone
//! takes an address by DHCP, or a link-local one without a DHCP server,
//! shows it on the LCD, and announces it by UDP broadcast.  An OTA
//! package uploaded through the web interface, as `odp-installer` and the
//! Firmware page send it, goes into a slot, and the boot state boots the
//! slot next.
//!
//! `odp.recovery=dry-run` on the kernel command line, or in `odp_args` in
//! the boot state, leaves UBI alone: an install writes only the partitions
//! after `ubi`.

mod app;
mod data;
mod net;
mod screen;

use std::cell::RefCell;
use std::ffi::CStr;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use odp_edge_b_boot::layout::{FACTORY, MFD_MODEL, MFD_MODEL_LEN};
use odp_edge_b_boot::mtd0::Block0;
use odp_edge_b_boot::store::Record;
use opendeskphone_config::nvstore::ConfigStore;
use opendeskphone_hal::phone::{PhoneMtd, PhoneWatchdog};
use opendeskphone_hal::{Mtd, Watchdog};
use opendeskphone_net::{Ipv4Config, MacAddr, NetConfig, NetManager, PcPort};
use opendeskphone_state::{Family, FirmwareVersion, Model, Network, Phase, Store, System};
use opendeskphone_tls::certificate::{Identity, server_config, stored_or_new};
use opendeskphone_update::edge_b;
use rustix::mount::{MountFlags, mount};

use crate::app::{Flash, OWN_DIR, Recovery};

/// Where the phone announces its address, once every [`BEACON_PERIOD`].
const BEACON_PORT: u16 = 50005;
const BEACON_PERIOD: Duration = Duration::from_secs(5);
const WATCHDOG_SECS: u32 = 30;

// The `std` implementation behind `embassy_time` and the state store.
use critical_section as _;

fn main() {
    let flags = MountFlags::NOSUID | MountFlags::NOEXEC;
    for (fs, target) in [
        ("proc", "/proc"),
        ("sysfs", "/sys"),
        ("devtmpfs", "/dev"),
        ("tmpfs", "/tmp"),
    ] {
        if let Err(e) = mount(fs, target, fs, flags, None::<&CStr>) {
            eprintln!("recovery: mount {target}: {e}");
        }
    }
    let cmdline = std::fs::read_to_string("/proc/cmdline").unwrap_or_default();
    let mut mtd: Box<dyn Mtd> = match PhoneMtd::open() {
        Ok(m) => Box::new(m),
        Err(e) => halt(&format!("the flash: {e}")),
    };
    let dry_run = edge_b::recovery_dry_run(mtd.as_mut(), &cmdline);
    let Some(model) = detect(mtd.as_mut()) else {
        halt("neither the manufacturing data nor the devicetree names an Edge B model");
    };

    let store = Store::new(model);
    let _ = store.install_logger(log::LevelFilter::Info, true);
    log::info!(
        "recovery {} on the {model}{}",
        FirmwareVersion::CURRENT.dotted(),
        if dry_run { ", dry run" } else { "" }
    );
    let version = FirmwareVersion::CURRENT.underscored();
    let mut ports = NetConfig::new(model.name(), &version, None);
    ports.set_edge_b_ports(model);
    let mac = MacAddr::of_interface(ports.ifaces.conduit.as_deref().unwrap_or(&ports.ifaces.lan));
    let mut net = NetConfig::new(model.name(), &version, mac);
    net.ifaces = ports.ifaces;
    net.pc_port = PcPort::Disabled;
    net.ipv4 = Ipv4Config::Dhcp {
        arp_check: true,
        requested_ip: None,
        link_local: true,
    };
    store.update::<System, _>(|s| {
        s.phase = Phase::Recovery;
        s.mac = mac.map(|m| m.0);
        s.hostname = net.hostname.clone();
    });
    screen::start(store.clone(), dry_run);
    if let Err(e) = rustix::system::sethostname(net.hostname.as_bytes()) {
        log::warn!("hostname: {e}");
    }
    match edge_b::Running::from_cmdline(&cmdline) {
        Some(running) => {
            edge_b::seed_state(&store, mtd.as_mut(), &running);
            if running.bootenv_ro {
                log::warn!("the loader could not save the boot state; saving it again");
                if let Err(e) = edge_b::repair(mtd.as_mut()) {
                    log::error!("saving the boot state: {e}");
                }
            }
        }
        None => log::error!("the kernel command line has no odp.boot=; uploads are refused"),
    }
    match edge_b::loader_log(std::path::Path::new(edge_b::NVMEM_DEVICES)) {
        Some(log) => log
            .lines()
            .for_each(|l| log::info!("loader: {}", l.trim_end())),
        None => log::warn!("the loader's log is not readable"),
    }
    if let Err(e) = std::fs::create_dir_all(OWN_DIR) {
        log::error!("{OWN_DIR}: {e}");
    }

    let settings = data::settings(mtd.as_mut(), model, dry_run);
    let tls = tls(&settings, &net.hostname);
    let app = Recovery {
        store: store.clone(),
        flash: Flash::new(Mutex::new(mtd)),
        model,
        cmdline,
        dry_run,
        settings: RefCell::new(settings),
        tls,
        staged: RefCell::new(None),
    };
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(e) => halt(&format!("the runtime: {e}")),
    };
    runtime.block_on(async {
        let rest = async {
            let block0 = repair(app.flash.clone()).await;
            let web = async {
                match net::LinuxNet::bind(store.clone()).await {
                    Ok(n) => opendeskphone_web_services::server::serve(&n, &app).await,
                    Err(e) => log::error!("web: {e}"),
                }
            };
            tokio::join!(
                network(&store, net),
                beacon(&store, block0),
                web,
                app.return_staged()
            );
        };
        tokio::join!(watchdog(), rest);
    });
}

/// Logs why the recovery cannot run, and waits for the watchdog or a
/// power cycle.
fn halt(why: &str) -> ! {
    eprintln!("recovery: {why}");
    loop {
        std::thread::park();
    }
}

/// The model the manufacturing data names, or else the one the devicetree
/// names.
fn detect(mtd: &mut dyn Mtd) -> Option<Model> {
    let mut field = [0; MFD_MODEL_LEN];
    let mfd = mtd
        .open(FACTORY.name)
        .and_then(|mut p| p.read(MFD_MODEL.into(), &mut field))
        .ok()
        .and_then(|()| Model::from_edge_b_mfd(&field));
    let model = mfd.or_else(|| {
        std::fs::read_to_string("/proc/device-tree/compatible")
            .ok()?
            .split('\0')
            .find_map(Model::from_compatible)
    })?;
    (model.family() == Family::EdgeB).then_some(model)
}

/// The server configuration for the stored certificate, or for a new one,
/// which is not kept.
fn tls(settings: &ConfigStore, hostname: &str) -> Option<Arc<rustls::ServerConfig>> {
    let stored = settings.identity().map(|id| Identity {
        key: id.web_key_der.clone(),
        certificate: id.web_certificate_der.clone(),
    });
    let fill = |b: &mut [u8]| getrandom::fill(b).map_err(|e| e.to_string());
    let config = |i: &Identity| {
        server_config(
            Arc::new(rustls_rustcrypto::provider()),
            Arc::new(rustls::time_provider::DefaultTimeProvider),
            &i.certificate,
            &i.key,
        )
        .ok()
    };
    stored_or_new(stored.as_ref(), hostname, fill, config).map(|(c, _)| Arc::new(c))
}

/// Runs the network manager, and copies its state into the store.
async fn network(store: &Store, cfg: NetConfig) {
    let manager = loop {
        match NetManager::start(cfg.clone()) {
            Ok(m) => break m,
            Err(e) => {
                log::error!("net: {e}; retrying");
                tokio::time::sleep(Duration::from_secs(10)).await;
            }
        }
    };
    let mut state = manager.state();
    loop {
        let now = state.borrow_and_update().clone();
        opendeskphone_net::publish(store, &now, &cfg);
        if state.changed().await.is_err() {
            log::error!("net: the network manager ended");
            return;
        }
    }
}

/// Finishes a write of mtd0 that a restart cut, on a blocking thread while
/// the runtime feeds the watchdog, and restarts into stock after a return
/// to stock.  Returns what block 0 holds after.
async fn repair(flash: Flash) -> Option<Block0> {
    let done = tokio::task::spawn_blocking(move || {
        let mut mtd = flash.lock().unwrap_or_else(|p| p.into_inner());
        let mut host = edge_b::ProcessHost::new(|| {});
        match edge_b::repair_mtd0(mtd.as_mut(), &mut host) {
            Ok(edge_b::Repaired::Done(r @ Record::Return { .. })) => {
                log::info!("finished {r:?} in mtd0, which a restart cut; restarting into stock");
                app::restart()
            }
            Ok(edge_b::Repaired::Done(r)) => {
                log::info!("finished {r:?} in mtd0, which a restart cut")
            }
            Ok(_) => {}
            Err(e) => log::error!("finishing a cut write of mtd0: {e}"),
        }
        edge_b::block0(mtd.as_mut())
            .inspect_err(|e| log::error!("block 0: {e}"))
            .ok()
    })
    .await;
    done.unwrap_or_else(|e| {
        log::error!("the repair of mtd0 failed: {e}");
        None
    })
}

/// Arms the watchdog and feeds it while the runtime runs.
async fn watchdog() {
    let mut wd = PhoneWatchdog::new();
    let timeout = match wd.start(WATCHDOG_SECS) {
        Ok(t) => t,
        Err(e) => {
            log::warn!("watchdog: {e}");
            return;
        }
    };
    let period = Duration::from_secs(u64::from(timeout.max(3) / 3));
    loop {
        if let Err(e) = wd.feed() {
            log::warn!("watchdog: {e}");
        }
        tokio::time::sleep(period).await;
    }
}

/// Broadcasts one line on the phone's subnet: `opendeskphone-recovery`,
/// the model, the version, the hostname, the address, and, when block 0
/// read, `block0=` and what block 0 holds.
async fn beacon(store: &Store, block0: Option<Block0>) {
    let block0 = block0
        .map(|b| format!(" block0={}", b.as_str()))
        .unwrap_or_default();
    let socket = match tokio::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await {
        Ok(s) => s,
        Err(e) => return log::error!("beacon: {e}"),
    };
    if let Err(e) = socket.set_broadcast(true) {
        return log::error!("beacon: {e}");
    }
    loop {
        let ipv4 = store.read(|n: &Network| n.ipv4.clone());
        if let Some(address) = ipv4.address {
            let (model, version, hostname) =
                store.read(|s: &System| (s.model, s.version.dotted(), s.hostname.clone()));
            let line =
                format!("opendeskphone-recovery {model} {version} {hostname} {address}{block0}\n");
            let mask = u32::MAX
                .checked_shr(u32::from(ipv4.prefix_len))
                .unwrap_or(0);
            let to = SocketAddrV4::new(Ipv4Addr::from(u32::from(address) | mask), BEACON_PORT);
            if let Err(e) = socket.send_to(line.as_bytes(), to).await {
                log::debug!("beacon: {e}");
            }
        }
        tokio::time::sleep(BEACON_PERIOD).await;
    }
}
