//! Runs the network manager with Wi-Fi through an ESP32-C3 adapter, e.g.,
//! on a workstation with the adapter's firmware built with `link-usb` and
//! the board on USB.  It runs in a user and network namespace of its own,
//! so the workstation's interfaces and routes stay as they are, and needs
//! no privileges.  Other programs join the namespace with `nsenter --target
//! <pid> --user --net --preserve-credentials`.
//!
//! The manager's LAN port is a veth with no link, so it turns to Wi-Fi
//! after the grace period.  Once Wi-Fi has an address, the program pings
//! the gateway.  The passphrase is read from the first line of standard
//! input.

use std::io::BufRead;
use std::net::Ipv4Addr;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::PathBuf;
use std::time::Duration;

use clap::Parser;
use opendeskphone_net::netlink::Netlink;
use opendeskphone_net::*;

/// Join a Wi-Fi network through an ESP32-C3 adapter
#[derive(Parser)]
struct Args {
    /// The adapter's serial port
    #[arg(long, default_value = "/dev/ttyACM0")]
    tty: PathBuf,
    /// The highest rate to raise the link to
    #[arg(long, default_value_t = 3_000_000)]
    max_baud: u32,
    /// A file holding the SSID
    #[arg(long)]
    ssid_file: PathBuf,
    /// The network is open: read no passphrase
    #[arg(long)]
    open: bool,
    /// The network hides its SSID
    #[arg(long)]
    hidden: bool,
    /// Seconds to run
    #[arg(long, default_value_t = 90)]
    seconds: u64,
}

struct Logger;

impl log::Log for Logger {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.level() <= log::Level::Info
    }
    fn log(&self, r: &log::Record) {
        if self.enabled(r.metadata()) {
            eprintln!("{:5} {}", r.level(), r.args());
        }
    }
    fn flush(&self) {}
}

fn enter_namespace() -> std::io::Result<()> {
    // SAFETY: plain system calls with no pointers, before any thread starts.
    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
    // SAFETY: as above.
    if unsafe { libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNET) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    std::fs::write("/proc/self/setgroups", "deny")?;
    std::fs::write("/proc/self/uid_map", format!("0 {uid} 1"))?;
    std::fs::write("/proc/self/gid_map", format!("0 {gid} 1"))
}

fn summary(s: &NetState) -> String {
    let ssid = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    let wifi = match &s.wifi.status {
        WifiStatus::Disconnected => "disconnected".to_string(),
        WifiStatus::Connecting { ssid: n } => format!("connecting to {}", ssid(n)),
        WifiStatus::Connected {
            ssid: n,
            bssid,
            signal_dbm,
            freq_mhz,
        } => {
            format!(
                "connected to {} at {bssid}, {signal_dbm} dBm, {freq_mhz} MHz",
                ssid(n)
            )
        }
        WifiStatus::Failed { ssid: n, failure } => format!("failed on {}: {failure:?}", ssid(n)),
    };
    let ipv4 = s
        .ipv4
        .as_ref()
        .map(|v| format!("{}/{} via {:?}", v.address, v.prefix_len, v.gateways));
    format!(
        "uplink {:?} on {:?}, ipv4 {}, Wi-Fi {} (adapter {}, scanning {}, {} networks)",
        s.uplink,
        s.interface,
        ipv4.unwrap_or_else(|| "none".into()),
        wifi,
        if s.wifi.present { "present" } else { "absent" },
        s.wifi.scanning,
        s.wifi.scan.len(),
    )
}

/// One ping; the round trip, or `None` after a second.
async fn ping(dst: Ipv4Addr, seq: u16) -> Option<Duration> {
    // SAFETY: plain socket(2); the result is checked before being wrapped.
    let fd = unsafe {
        libc::socket(
            libc::AF_INET,
            libc::SOCK_RAW | libc::SOCK_NONBLOCK,
            libc::IPPROTO_ICMP,
        )
    };
    if fd < 0 {
        eprintln!("raw ICMP socket: {}", std::io::Error::last_os_error());
        return None;
    }
    // SAFETY: `fd` is a fresh descriptor that nothing else owns, and the
    // `AsyncFd` neither closes nor replaces it while registered.
    let fd = unsafe { tokio::io::unix::AsyncFd::register(OwnedFd::from_raw_fd(fd)) }.ok()?;
    let mut echo = [8u8, 0, 0, 0, 0x0d, 0x9e, 0, 0, b'o', b'd', b'p', b'!'];
    echo[6..8].copy_from_slice(&seq.to_be_bytes());
    let sum = opendeskphone_net::packet::checksum(&echo, 0);
    echo[2..4].copy_from_slice(&sum.to_be_bytes());
    // SAFETY: zero is a valid `sockaddr_in`.
    let mut to: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    to.sin_family = libc::AF_INET as libc::sa_family_t;
    to.sin_addr.s_addr = u32::from(dst).to_be();
    let start = tokio::time::Instant::now();
    // SAFETY: the pointers and lengths describe `echo` and `to`.
    unsafe {
        libc::sendto(
            fd.as_raw_fd(),
            echo.as_ptr().cast(),
            echo.len(),
            0,
            (&raw const to).cast(),
            std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
        )
    };
    tokio::time::timeout(Duration::from_secs(1), async {
        let mut buf = [0u8; 256];
        loop {
            let mut g = fd.readable().await.ok()?;
            // SAFETY: the pointer and length describe `buf`.
            let n = unsafe {
                libc::recv(
                    g.get_inner().as_raw_fd(),
                    buf.as_mut_ptr().cast(),
                    buf.len(),
                    0,
                )
            };
            if n < 0 {
                g.clear_ready();
                continue;
            }
            let ihl = (buf[0] & 0xf) as usize * 4;
            if n as usize >= ihl + 8
                && buf[12..16] == dst.octets()
                && buf[ihl] == 0
                && buf[ihl + 6..ihl + 8] == seq.to_be_bytes()
            {
                return Some(start.elapsed());
            }
        }
    })
    .await
    .ok()
    .flatten()
}

fn main() {
    let args = Args::parse();
    log::set_logger(&Logger).unwrap();
    log::set_max_level(log::LevelFilter::Info);
    // Before any thread starts: a process with threads cannot enter a new
    // user namespace.
    enter_namespace().expect("entering a new network namespace");
    println!(
        "joining the namespace: nsenter --target {} --user --net --preserve-credentials",
        std::process::id()
    );
    let ssid = std::fs::read(&args.ssid_file).expect("reading the SSID");
    let ssid = ssid.strip_suffix(b"\n").unwrap_or(&ssid).to_vec();
    let security = if args.open {
        WifiSecurity::Open
    } else {
        let mut line = String::new();
        std::io::stdin()
            .lock()
            .read_line(&mut line)
            .expect("reading the passphrase");
        WifiSecurity::Wpa2Psk {
            passphrase: line.trim_end_matches(['\r', '\n']).to_string(),
        }
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(run(args, ssid, security));
}

async fn run(args: Args, ssid: Vec<u8>, security: WifiSecurity) {
    let mut nl = Netlink::new().unwrap();
    let lo = nl.link_by_name("lo").await.unwrap().unwrap().index;
    nl.set_up(lo, true).await.unwrap();
    nl.add_veth("eslan", "essw")
        .await
        .expect("creating the stand-in LAN port");
    let mut cfg = NetConfig::new("D60", "esp-probe", None);
    cfg.ifaces = IfaceNames {
        conduit: None,
        lan: "eslan".into(),
        pc: None,
        bridge: "esbr".into(),
    };
    cfg.ntp.enabled = false;
    cfg.lldp.enabled = false;
    cfg.wifi = Some(WifiConfig {
        iface: "eswl0".into(),
        adapter: Some(EspAdapter {
            tty: args.tty.clone(),
            max_baud: args.max_baud,
            firmware: None,
        }),
        ethernet_grace: Duration::from_secs(2),
        networks: vec![WifiNetwork {
            ssid,
            security,
            hidden: args.hidden,
            ipv4: Ipv4Config::Dhcp {
                arp_check: true,
                requested_ip: None,
                link_local: false,
            },
        }],
    });
    let mgr = NetManager::start(cfg).unwrap();
    let mut rx = mgr.state();
    let start = tokio::time::Instant::now();
    let end = start + Duration::from_secs(args.seconds);
    let mut scanned = false;
    let mut pinged = None;
    let mut last = String::new();
    let mut last_scan = Vec::new();
    loop {
        let s = rx.borrow_and_update().clone();
        let line = summary(&s);
        if line != last {
            println!("{:6.1}s {line}", start.elapsed().as_secs_f32());
            last = line;
        }
        if s.wifi.scan != last_scan {
            for e in &s.wifi.scan {
                println!(
                    "        scan: {:32} {} {:4} dBm {:4} MHz {:?}",
                    String::from_utf8_lossy(&e.ssid),
                    e.bssid,
                    e.signal_dbm,
                    e.freq_mhz,
                    e.security
                );
            }
            last_scan = s.wifi.scan.clone();
        }
        if s.wifi.present && !scanned {
            mgr.wifi_scan().await;
            scanned = true;
        }
        let gateway = s.ipv4.as_ref().and_then(|v| v.gateways.first().copied());
        if let Some(gw) = gateway
            && pinged != Some(gw)
        {
            pinged = Some(gw);
            for seq in 1..=5 {
                match ping(gw, seq).await {
                    Some(rtt) => println!(
                        "        ping {gw}: seq {seq}, {:.1} ms",
                        rtt.as_secs_f64() * 1000.0
                    ),
                    None => println!("        ping {gw}: seq {seq}, no answer"),
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
        tokio::select! {
            r = rx.changed() => if r.is_err() { break },
            _ = tokio::time::sleep_until(end) => break,
        }
    }
    mgr.shutdown().await;
}
