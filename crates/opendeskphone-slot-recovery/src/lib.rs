//! The recovery system of a family whose loader boots kernel slots
//! (`opendeskphone_update::slots`): the `/init` of the recovery image.
//! The phone takes an address by DHCP, or a link-local one without a DHCP
//! server, shows it on the LCD, and announces it by UDP broadcast.  An OTA
//! package uploaded through the web interface, as `odp-installer` and the
//! Firmware page send it, goes into a slot, and the boot state boots the
//! slot next.
//!
//! `odp.recovery=dry-run` on the kernel command line, or in `odp_args` in
//! the boot state, leaves UBI alone: an install writes only the partitions
//! after `ubi`.
//!
//! A family's `/init` calls [`init`], detects the model, and hands the
//! phone to [`run`].

mod app;
mod data;
mod net;
mod screen;

use std::cell::RefCell;
use std::ffi::CStr;
use std::future::Future;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use opendeskphone_config::nvstore::ConfigStore;
use opendeskphone_hal::phone::{PhoneMtd, PhoneWatchdog};
use opendeskphone_hal::{Mtd, Watchdog};
use opendeskphone_net::{IfaceNames, Ipv4Config, MacAddr, NetConfig, NetManager, PcPort};
use opendeskphone_state::{FirmwareVersion, Model, Network, Phase, Store, System};
use opendeskphone_tls::certificate::{Identity, server_config, stored_or_new};
use opendeskphone_update::slots;
use rustix::mount::{MountFlags, mount};

use crate::app::OWN_DIR;
pub use crate::app::{Flash, Recovery, restart};

/// Where the phone announces its address, once every [`BEACON_PERIOD`].
const BEACON_PORT: u16 = 50005;
const BEACON_PERIOD: Duration = Duration::from_secs(5);
const WATCHDOG_SECS: u32 = 30;

// The `std` implementation behind `embassy_time` and the state store.
use critical_section as _;

/// The phone a family's `/init` found.
pub struct Phone {
    pub model: Model,
    /// The address set on the network interfaces before they come up;
    /// `None` keeps the kernel's.
    pub mac: Option<MacAddr>,
    pub ifaces: IfaceNames,
    /// The UBI partition and the settings' volume in the partition.
    pub ubi: &'static str,
    pub data: &'static str,
    /// Why UBI must stay detached, if it must: the settings are then the
    /// defaults, and a factory reset leaves the settings' volume alone.
    pub keep_ubi: Option<&'static str>,
}

/// What a family adds to the recovery system.
pub trait Platform {
    /// Runs before the network starts, while the watchdog is fed.  Returns
    /// the beacon's last field, if any, such as `block0=h0`.
    fn start(&self, flash: Flash) -> impl Future<Output = Option<String>>;

    /// Runs beside the network and the web server.
    fn alongside(&self, app: &Recovery) -> impl Future<Output = ()> {
        let _ = app;
        async {}
    }
}

/// Mounts the kernel's file systems, and opens the flash.  Returns the
/// kernel command line and the flash.
pub fn init() -> (String, Box<dyn Mtd>) {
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
    match PhoneMtd::open() {
        Ok(m) => (cmdline, Box::new(m)),
        Err(e) => halt(&format!("the flash: {e}")),
    }
}

/// Logs why the recovery cannot run, and waits for the watchdog or a
/// power cycle.
pub fn halt(why: &str) -> ! {
    eprintln!("recovery: {why}");
    loop {
        std::thread::park();
    }
}

/// Runs the recovery system on `phone`.
pub fn run(phone: Phone, mut mtd: Box<dyn Mtd>, cmdline: String, platform: impl Platform) {
    let model = phone.model;
    let dry_run = slots::recovery_dry_run(mtd.as_mut(), &cmdline);
    let store = Store::new(model);
    let _ = store.install_logger(log::LevelFilter::Info, true);
    log::info!(
        "recovery {} on the {model}{}",
        FirmwareVersion::CURRENT.dotted(),
        if dry_run { ", dry run" } else { "" }
    );
    let version = FirmwareVersion::CURRENT.underscored();
    let mut net = NetConfig::new(model.name(), &version, phone.mac);
    net.ifaces = phone.ifaces;
    net.pc_port = PcPort::Disabled;
    net.ipv4 = Ipv4Config::Dhcp {
        arp_check: true,
        requested_ip: None,
        link_local: true,
    };
    store.update::<System, _>(|s| {
        s.phase = Phase::Recovery;
        s.mac = phone.mac.map(|m| m.0);
        s.hostname = net.hostname.clone();
    });
    screen::start(store.clone(), dry_run);
    if let Err(e) = rustix::system::sethostname(net.hostname.as_bytes()) {
        log::warn!("hostname: {e}");
    }
    match slots::Running::from_cmdline(&cmdline) {
        Some(running) => {
            slots::seed_state(&store, mtd.as_mut(), &running);
            if running.bootenv_ro {
                log::warn!("the loader could not save the boot state; saving it again");
                if let Err(e) = slots::repair(mtd.as_mut()) {
                    log::error!("saving the boot state: {e}");
                }
            }
        }
        None => log::error!("the kernel command line has no odp.boot=; uploads are refused"),
    }
    match slots::loader_log(std::path::Path::new(slots::NVMEM_DEVICES)) {
        Some(log) => log
            .lines()
            .for_each(|l| log::info!("loader: {}", l.trim_end())),
        None => log::warn!("the loader's log is not readable"),
    }
    if let Err(e) = std::fs::create_dir_all(OWN_DIR) {
        log::error!("{OWN_DIR}: {e}");
    }

    let volumes = data::Volumes {
        ubi: phone.ubi,
        data: phone.data,
        keep: if dry_run {
            Some("a dry run leaves UBI alone")
        } else {
            phone.keep_ubi
        },
    };
    let settings = data::settings(mtd.as_mut(), &volumes, model);
    let tls = tls(&settings, &net.hostname);
    let app = Recovery {
        store: store.clone(),
        flash: Flash::new(Mutex::new(mtd)),
        model,
        cmdline,
        dry_run,
        volumes,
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
            let field = platform.start(app.flash.clone()).await;
            let web = async {
                match net::LinuxNet::bind(store.clone()).await {
                    Ok(n) => opendeskphone_web_services::server::serve(&n, &app).await,
                    Err(e) => log::error!("web: {e}"),
                }
            };
            tokio::join!(
                network(&store, net),
                beacon(&store, field),
                web,
                platform.alongside(&app)
            );
        };
        tokio::join!(watchdog(), rest);
    });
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

/// Broadcasts [`beacon_line`] on the phone's subnet.
async fn beacon(store: &Store, field: Option<String>) {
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
            let line = beacon_line(model, &version, &hostname, address, field.as_deref());
            let to = SocketAddrV4::new(broadcast(address, ipv4.prefix_len), BEACON_PORT);
            if let Err(e) = socket.send_to(line.as_bytes(), to).await {
                log::debug!("beacon: {e}");
            }
        }
        tokio::time::sleep(BEACON_PERIOD).await;
    }
}

/// One line: `opendeskphone-recovery`, the model, the version, the
/// hostname, the address, and the platform's field, if any.
fn beacon_line(
    model: Model,
    version: &str,
    hostname: &str,
    address: Ipv4Addr,
    field: Option<&str>,
) -> String {
    let field = field.map(|f| format!(" {f}")).unwrap_or_default();
    format!("opendeskphone-recovery {model} {version} {hostname} {address}{field}\n")
}

fn broadcast(address: Ipv4Addr, prefix_len: u8) -> Ipv4Addr {
    let host = u32::MAX.checked_shr(u32::from(prefix_len)).unwrap_or(0);
    Ipv4Addr::from(u32::from(address) | host)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn beacon_line_ends_with_the_platforms_field() {
        let address = Ipv4Addr::new(192, 168, 1, 20);
        assert_eq!(
            beacon_line(Model::B30, "3.5.0", "b30-a1b2c3", address, None),
            "opendeskphone-recovery B30 3.5.0 b30-a1b2c3 192.168.1.20\n"
        );
        assert_eq!(
            beacon_line(
                Model::Vvx400,
                "3.5.0",
                "vvx400-a1b2c3",
                address,
                Some("bootblock=other")
            ),
            "opendeskphone-recovery VVX400 3.5.0 vvx400-a1b2c3 192.168.1.20 bootblock=other\n"
        );
    }

    #[test]
    fn broadcast_on_the_subnet() {
        let address = Ipv4Addr::new(169, 254, 7, 9);
        assert_eq!(broadcast(address, 16), Ipv4Addr::new(169, 254, 255, 255));
        assert_eq!(broadcast(address, 32), address);
        assert_eq!(broadcast(address, 0), Ipv4Addr::BROADCAST);
    }
}
