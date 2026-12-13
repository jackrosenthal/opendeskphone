//! Runs the network manager with Wi-Fi on a phone whose main role keeps
//! the real switch ports.  A bridge stands in for the LAN port.  Its one
//! port is a VLAN device on the PC jack, which must have no cable, so the
//! manager sees no link and turns to Wi-Fi after the grace period.  With
//! `--flap`, a VLAN device on the real LAN port is put into that bridge to
//! give the stand-in link, and taken out again.  Frames on that VLAN reach
//! the real network only where it carries the VLAN.  With
//! `--ethernet-static`, Ethernet's address is its own gateway, so the
//! pinger's replies on Ethernet come from the phone itself.
//!
//! The manager replaces default routes, so the main role's are put back
//! on exit.  The main role's bridge and the Wi-Fi interface answer ARP only
//! for their own addresses while the probe runs, as the manager's
//! interfaces do.  The passphrase is read from the first line of standard
//! input.
//!
//! A pinger follows the uplink: it pings the gateway from the uplink's
//! address and interface every 20 ms, and reports each gap between
//! replies longer than 250 ms, and the gap before the first reply from a
//! new uplink.

use std::io::BufRead;
use std::net::Ipv4Addr;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use clap::Parser;
use opendeskphone_net::netlink::{BridgeOpts, Netlink};
use opendeskphone_net::*;

/// Join a Wi-Fi network through the network manager
#[derive(Parser)]
struct Args {
    /// The Wi-Fi interface
    #[arg(long, default_value = "wlan0")]
    iface: String,
    /// A file holding the SSID
    #[arg(long)]
    ssid_file: std::path::PathBuf,
    /// The network is open: read no passphrase
    #[arg(long)]
    open: bool,
    /// The network hides its SSID
    #[arg(long)]
    hidden: bool,
    /// Seconds to run
    #[arg(long, default_value_t = 90)]
    seconds: u64,
    /// Once Wi-Fi has an address, wait this many seconds and give the
    /// stand-in LAN port link; once Ethernet has the uplink, or after three
    /// times as long, wait again and take the link away; once Wi-Fi has the
    /// uplink, wait again and stop
    #[arg(long)]
    flap: Option<u64>,
    /// The real LAN port, for `--flap`
    #[arg(long, default_value = "lan")]
    lan: String,
    /// The VLAN on the real LAN port that gives the stand-in link
    #[arg(long, default_value_t = 3999)]
    link_vid: u16,
    /// Give Ethernet this static address and prefix length, and make the
    /// address its own gateway
    #[arg(long, value_parser = parse_prefix)]
    ethernet_static: Option<(Ipv4Addr, u8)>,
    /// The main role's bridge
    #[arg(long, default_value = "br0")]
    main_bridge: String,
    /// The real PC port, without a cable
    #[arg(long, default_value = "pc")]
    pc: String,
    /// Listen for LLDP-MED on the stand-in, which hears none: the Ethernet
    /// bring-up waits out the LLDP-MED discovery, as on a switch without it
    #[arg(long)]
    lldp: bool,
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

fn parse_prefix(s: &str) -> Result<(Ipv4Addr, u8), String> {
    let (a, l) = s.split_once('/').ok_or("expected ADDRESS/LENGTH")?;
    Ok((
        a.parse().map_err(|e| format!("{e}"))?,
        l.parse().map_err(|e| format!("{e}"))?,
    ))
}

const STAND_IN: &str = "wtlan";
/// Its MAC address, apart from the main role's.
const STAND_IN_MAC: MacAddr = MacAddr([0x02, 0x6f, 0x64, 0x70, 0x00, 0x01]);
const LINK: &str = "wtlink";
const NO_LINK: &str = "wtpc";

async fn give_link(nl: &mut Netlink, lan: &str, vid: u16, bridge: u32) -> std::io::Result<()> {
    let lan = nl
        .link_by_name(lan)
        .await?
        .ok_or(std::io::ErrorKind::NotFound)?
        .index;
    nl.add_vlan(LINK, lan, vid, &[], &[]).await?;
    let link = nl
        .link_by_name(LINK)
        .await?
        .ok_or(std::io::ErrorKind::NotFound)?
        .index;
    nl.set_master(link, Some(bridge)).await?;
    nl.set_up(link, true).await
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
        "uplink {:?} on {:?}, phase {:?}, lan link {}, ipv4 {}, dns {:?}, Wi-Fi {} (present {}, scanning {}, {} networks)",
        s.uplink,
        s.interface,
        s.phase,
        s.lan.link,
        ipv4.unwrap_or_else(|| "none".into()),
        s.dns,
        wifi,
        s.wifi.present,
        s.wifi.scanning,
        s.wifi.scan.len(),
    )
}

/// What the pinger pings: the gateway, from the uplink's address on its
/// interface.
#[derive(Clone, PartialEq, Eq)]
struct Target {
    iface: String,
    src: Ipv4Addr,
    gateway: Ipv4Addr,
}

impl Target {
    fn of(s: &NetState) -> Option<Self> {
        let v4 = s.ipv4.as_ref()?;
        Some(Self {
            iface: s.interface.clone(),
            src: v4.address,
            gateway: *v4.gateways.first()?,
        })
    }
}

fn open_icmp(t: &Target) -> std::io::Result<OwnedFd> {
    // SAFETY: plain socket calls on a descriptor owned here.
    unsafe {
        let fd = libc::socket(
            libc::AF_INET,
            libc::SOCK_RAW | libc::SOCK_CLOEXEC,
            libc::IPPROTO_ICMP,
        );
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let fd = OwnedFd::from_raw_fd(fd);
        let raw = fd.as_raw_fd();
        let name = t.iface.as_bytes();
        if libc::setsockopt(
            raw,
            libc::SOL_SOCKET,
            libc::SO_BINDTODEVICE,
            name.as_ptr().cast(),
            name.len() as u32,
        ) < 0
        {
            return Err(std::io::Error::last_os_error());
        }
        let tv = libc::timeval {
            tv_sec: 0,
            tv_usec: 5000,
        };
        libc::setsockopt(
            raw,
            libc::SOL_SOCKET,
            libc::SO_RCVTIMEO,
            (&tv as *const libc::timeval).cast(),
            size_of::<libc::timeval>() as u32,
        );
        let sa = sockaddr(t.src);
        if libc::bind(
            raw,
            (&sa as *const libc::sockaddr_in).cast(),
            size_of::<libc::sockaddr_in>() as u32,
        ) < 0
        {
            return Err(std::io::Error::last_os_error());
        }
        Ok(fd)
    }
}

fn sockaddr(a: Ipv4Addr) -> libc::sockaddr_in {
    libc::sockaddr_in {
        sin_family: libc::AF_INET as libc::sa_family_t,
        sin_port: 0,
        sin_addr: libc::in_addr {
            s_addr: u32::from(a).to_be(),
        },
        sin_zero: [0; 8],
    }
}

fn echo_request(id: u16, seq: u16) -> [u8; 16] {
    let mut p = [0u8; 16];
    p[0] = 8;
    p[4..6].copy_from_slice(&id.to_be_bytes());
    p[6..8].copy_from_slice(&seq.to_be_bytes());
    let mut sum: u32 = p
        .chunks(2)
        .map(|c| u16::from_be_bytes([c[0], c[1]]) as u32)
        .sum();
    while sum > 0xffff {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    p[2..4].copy_from_slice(&(!(sum as u16)).to_be_bytes());
    p
}

/// Ping until `stop`, and return the longest gap between replies.
fn pinger(target: Arc<Mutex<Option<Target>>>, stop: Arc<AtomicBool>, start: Instant) -> Duration {
    let id = std::process::id() as u16;
    let mut seq = 0u16;
    let mut cur: Option<(Target, OwnedFd)> = None;
    let mut next_send = Instant::now();
    let mut last_reply: Option<Instant> = None;
    let mut longest = Duration::ZERO;
    let mut buf = [0u8; 1500];
    let mut moved = false;
    while !stop.load(Ordering::Relaxed) {
        let want = target.lock().unwrap().clone();
        if want.as_ref() != cur.as_ref().map(|(t, _)| t) {
            moved = true;
            cur = want.and_then(|t| match open_icmp(&t) {
                Ok(fd) => Some((t, fd)),
                Err(e) => {
                    eprintln!("ping: opening a socket on {}: {e}", t.iface);
                    None
                }
            });
        }
        let Some((t, fd)) = &cur else {
            std::thread::sleep(Duration::from_millis(5));
            continue;
        };
        if Instant::now() >= next_send {
            seq = seq.wrapping_add(1);
            let p = echo_request(id, seq);
            let sa = sockaddr(t.gateway);
            // SAFETY: the buffers outlive the call.
            unsafe {
                libc::sendto(
                    fd.as_raw_fd(),
                    p.as_ptr().cast(),
                    p.len(),
                    0,
                    (&sa as *const libc::sockaddr_in).cast(),
                    size_of::<libc::sockaddr_in>() as u32,
                );
            }
            next_send = Instant::now() + Duration::from_millis(20);
        }
        // SAFETY: as above.
        let n = unsafe { libc::recv(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0) };
        if n < 20 {
            continue;
        }
        let p = &buf[..n as usize];
        let ihl = (p[0] & 0x0f) as usize * 4;
        let src = Ipv4Addr::new(p[12], p[13], p[14], p[15]);
        let Some(icmp) = p.get(ihl..ihl + 8) else {
            continue;
        };
        if icmp[0] != 0 || u16::from_be_bytes([icmp[4], icmp[5]]) != id || src != t.gateway {
            continue;
        }
        let now = Instant::now();
        if let Some(l) = last_reply {
            let gap = now - l;
            if gap > Duration::from_millis(250) || moved {
                println!(
                    "{:6.1}s ping: {} ms without a reply, ending on {} from {}",
                    start.elapsed().as_secs_f32(),
                    gap.as_millis(),
                    t.iface,
                    t.src
                );
            }
            longest = longest.max(gap);
        }
        last_reply = Some(now);
        moved = false;
    }
    longest
}

fn arp_sysctls(ifname: &str) -> Vec<(String, String)> {
    ["arp_ignore", "arp_announce"]
        .iter()
        .filter_map(|k| {
            let path = format!("/proc/sys/net/ipv4/conf/{ifname}/{k}");
            std::fs::read_to_string(&path)
                .ok()
                .map(|v| (path, v.trim().to_string()))
        })
        .collect()
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let args = Args::parse();
    log::set_logger(&Logger).unwrap();
    log::set_max_level(log::LevelFilter::Info);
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

    let mut nl = Netlink::new().unwrap();
    let mut defaults = Vec::new();
    for v6 in [false, true] {
        let routes = nl.routes(v6).await.unwrap_or_default();
        defaults.extend(
            routes
                .into_iter()
                .filter(|r| r.dst_len == 0 && r.table == 254 && r.gateway.is_some()),
        );
    }
    let saved_sysctls: Vec<_> = [&args.main_bridge, &args.iface]
        .iter()
        .flat_map(|i| arp_sysctls(i))
        .collect();
    for (path, _) in &saved_sysctls {
        let v = if path.ends_with("arp_ignore") {
            "1"
        } else {
            "2"
        };
        std::fs::write(path, v).expect("setting ARP sysctls");
    }
    for name in [LINK, NO_LINK, STAND_IN] {
        if let Ok(Some(l)) = nl.link_by_name(name).await {
            let _ = nl.del_link(l.index).await;
        }
    }
    nl.add_bridge(STAND_IN, &BridgeOpts::default())
        .await
        .expect("creating the stand-in LAN port");
    let br = nl.link_by_name(STAND_IN).await.unwrap().unwrap().index;
    nl.set_mac(br, STAND_IN_MAC).await.unwrap();
    let pc = nl
        .link_by_name(&args.pc)
        .await
        .unwrap()
        .expect("the PC port")
        .index;
    nl.add_vlan(NO_LINK, pc, 3998, &[], &[]).await.unwrap();
    let no_link = nl.link_by_name(NO_LINK).await.unwrap().unwrap().index;
    nl.set_master(no_link, Some(br)).await.unwrap();
    nl.set_up(no_link, true).await.unwrap();

    let mut cfg = NetConfig::new("D80", "wifi-probe", None);
    cfg.ifaces = IfaceNames {
        conduit: None,
        lan: STAND_IN.into(),
        pc: None,
        bridge: "wtbr".into(),
    };
    cfg.lldp.enabled = args.lldp;
    if args.lldp {
        cfg.vlan = VlanDiscovery::Lldp;
    }
    if let Some((address, prefix_len)) = args.ethernet_static {
        cfg.ipv4 = Ipv4Config::Static {
            address,
            prefix_len,
            gateways: vec![address],
            dns: Vec::new(),
            domain: None,
        };
    }
    cfg.ipv6 = Ipv6Config::Disabled;
    cfg.ntp.set_clock = false;
    cfg.wifi = Some(WifiConfig {
        iface: args.iface.clone(),
        adapter: None,
        ethernet_grace: DEFAULT_ETHERNET_GRACE,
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

    let target = Arc::new(Mutex::new(None));
    let stop = Arc::new(AtomicBool::new(false));
    let ping = {
        let (target, stop, start) = (target.clone(), stop.clone(), start.into_std());
        std::thread::spawn(move || pinger(target, stop, start))
    };

    let mut scanned = false;
    let mut last = String::new();
    let mut last_scan = Vec::new();
    let mut last_target = None;
    let mut moves = 0;
    // 0: waiting for a Wi-Fi address; 1: about to give link; 2: link
    // given; 3: Ethernet has the uplink; 4: link taken away; 5: about to
    // stop.
    let mut flap_stage = 0;
    let mut flap_at: Option<tokio::time::Instant> = None;
    loop {
        let s = rx.borrow_and_update().clone();
        let line = summary(&s);
        if line != last {
            println!("{:6.1}s {line}", start.elapsed().as_secs_f32());
            last = line;
        }
        let t = Target::of(&s);
        if t != last_target {
            if last_target.is_some() && t.is_some() {
                moves += 1;
            }
            *target.lock().unwrap() = t.clone();
            last_target = t;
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
        if let Some(wait) = args.flap {
            let after = Some(tokio::time::Instant::now() + Duration::from_secs(wait));
            match flap_stage {
                0 if s.uplink == Uplink::Wifi && s.ipv4.is_some() => {
                    (flap_at, flap_stage) = (after, 1)
                }
                2 if s.uplink == Uplink::Ethernet && s.ipv4.is_some() => {
                    (flap_at, flap_stage) = (after, 3)
                }
                4 if s.uplink == Uplink::Wifi && s.ipv4.is_some() => {
                    (flap_at, flap_stage) = (after, 5)
                }
                _ => {}
            }
        }
        let flap = async {
            match flap_at {
                Some(t) => tokio::time::sleep_until(t).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            r = rx.changed() => if r.is_err() { break },
            _ = tokio::time::sleep_until(end) => break,
            _ = flap => {
                flap_at = None;
                match flap_stage {
                    1 => {
                        println!("{:6.1}s giving {STAND_IN} link", start.elapsed().as_secs_f32());
                        if let Err(e) = give_link(&mut nl, &args.lan, args.link_vid, br).await {
                            println!("giving {STAND_IN} link: {e}");
                            break;
                        }
                        flap_stage = 2;
                        flap_at = Some(tokio::time::Instant::now() + Duration::from_secs(3 * args.flap.unwrap_or(0)));
                    }
                    2 | 3 => {
                        println!("{:6.1}s taking {STAND_IN}'s link away", start.elapsed().as_secs_f32());
                        if let Ok(Some(l)) = nl.link_by_name(LINK).await {
                            let _ = nl.del_link(l.index).await;
                        }
                        flap_stage = 4;
                    }
                    _ => break,
                }
            }
        }
    }
    stop.store(true, Ordering::Relaxed);
    let longest = ping.join().unwrap();
    println!(
        "{:6.1}s the address moved {moves} times; the longest gap between replies was {} ms",
        start.elapsed().as_secs_f32(),
        longest.as_millis()
    );
    mgr.shutdown().await;
    for name in [LINK, NO_LINK, STAND_IN] {
        if let Ok(Some(l)) = nl.link_by_name(name).await {
            let _ = nl.del_link(l.index).await;
        }
    }
    for r in defaults {
        if let (Some(gw), Some(oif)) = (r.gateway, r.oif)
            && let Err(e) = nl.route_add_default(oif, gw, r.metric, r.protocol).await
        {
            eprintln!("restoring the default route through {gw}: {e}");
        }
    }
    for (path, v) in saved_sysctls {
        if let Err(e) = std::fs::write(&path, v) {
            eprintln!("restoring {path}: {e}");
        }
    }
}
