//! Runs the network manager with Wi-Fi on a phone whose main role keeps
//! the real switch ports.  A bridge stands in for the LAN port.  Its one
//! port is a VLAN device on the PC jack, which must have no cable, so the
//! manager sees no link and turns to Wi-Fi after the grace period.  With
//! `--flap`, a VLAN device on the real LAN port is put into that bridge to
//! give the stand-in link, and taken out again.
//!
//! The manager replaces default routes, so the main role's are put back
//! on exit.  The passphrase is read from the first line of standard input.

use std::io::BufRead;
use std::time::Duration;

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
    /// Once Wi-Fi has an address, wait this many seconds, give the stand-in
    /// LAN port link, and take it away again once Ethernet is the uplink
    #[arg(long)]
    flap: Option<u64>,
    /// The real LAN port, for `--flap`
    #[arg(long, default_value = "lan")]
    lan: String,
    /// The real PC port, without a cable
    #[arg(long, default_value = "pc")]
    pc: String,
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

const STAND_IN: &str = "wtlan";
const LINK: &str = "wtlink";
const NO_LINK: &str = "wtpc";

fn summary(s: &NetState) -> String {
    let ssid = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    let wifi = match &s.wifi.status {
        WifiStatus::Disconnected => "disconnected".to_string(),
        WifiStatus::Connecting { ssid: n } => format!("connecting to {}", ssid(n)),
        WifiStatus::Connected { ssid: n, bssid, signal_dbm, freq_mhz } => {
            format!("connected to {} at {bssid}, {signal_dbm} dBm, {freq_mhz} MHz", ssid(n))
        }
        WifiStatus::Failed { ssid: n, failure } => format!("failed on {}: {failure:?}", ssid(n)),
    };
    let ipv4 = s.ipv4.as_ref().map(|v| format!("{}/{} via {:?}", v.address, v.prefix_len, v.gateways));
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
        std::io::stdin().lock().read_line(&mut line).expect("reading the passphrase");
        WifiSecurity::Wpa2Psk { passphrase: line.trim_end_matches(['\r', '\n']).to_string() }
    };

    let mut nl = Netlink::new().unwrap();
    let mut defaults = Vec::new();
    for v6 in [false, true] {
        let routes = nl.routes(v6).await.unwrap_or_default();
        defaults.extend(routes.into_iter().filter(|r| r.dst_len == 0 && r.table == 254 && r.gateway.is_some()));
    }
    for name in [LINK, NO_LINK, STAND_IN] {
        if let Ok(Some(l)) = nl.link_by_name(name).await {
            let _ = nl.del_link(l.index).await;
        }
    }
    nl.add_bridge(STAND_IN, &BridgeOpts::default()).await.expect("creating the stand-in LAN port");
    let br = nl.link_by_name(STAND_IN).await.unwrap().unwrap().index;
    let pc = nl.link_by_name(&args.pc).await.unwrap().expect("the PC port").index;
    nl.add_vlan(NO_LINK, pc, 3998, &[], &[]).await.unwrap();
    let no_link = nl.link_by_name(NO_LINK).await.unwrap().unwrap().index;
    nl.set_master(no_link, Some(br)).await.unwrap();
    nl.set_up(no_link, true).await.unwrap();

    let mut cfg = NetConfig::new("D80", "wifi-probe", None);
    cfg.ifaces = IfaceNames { conduit: None, lan: STAND_IN.into(), pc: None, bridge: "wtbr".into() };
    cfg.lldp.enabled = false;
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
            ipv4: Ipv4Config::Dhcp { arp_check: true, requested_ip: None },
        }],
    });
    let mgr = NetManager::start(cfg).unwrap();
    let mut rx = mgr.state();
    let start = tokio::time::Instant::now();
    let end = start + Duration::from_secs(args.seconds);
    let mut scanned = false;
    let mut last = String::new();
    let mut last_scan = Vec::new();
    // 0: waiting for a Wi-Fi address; 1: link given; 2: link taken away.
    let mut flap_stage = 0;
    let mut flap_at: Option<tokio::time::Instant> = None;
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
        if let Some(wait) = args.flap {
            match flap_stage {
                0 if s.uplink == Uplink::Wifi && s.ipv4.is_some() => {
                    flap_at = Some(tokio::time::Instant::now() + Duration::from_secs(wait));
                    flap_stage = 1;
                }
                2 if s.uplink == Uplink::Ethernet && s.lan.link => {
                    flap_at = Some(tokio::time::Instant::now() + Duration::from_secs(wait));
                    flap_stage = 3;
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
                if flap_stage == 1 {
                    println!("giving {STAND_IN} link");
                    let lan = nl.link_by_name(&args.lan).await.unwrap().expect("the LAN port").index;
                    nl.add_vlan(LINK, lan, 3999, &[], &[]).await.unwrap();
                    let link = nl.link_by_name(LINK).await.unwrap().unwrap().index;
                    nl.set_master(link, Some(br)).await.unwrap();
                    nl.set_up(link, true).await.unwrap();
                    flap_stage = 2;
                } else {
                    println!("taking {STAND_IN}'s link away");
                    if let Ok(Some(l)) = nl.link_by_name(LINK).await {
                        let _ = nl.del_link(l.index).await;
                    }
                    flap_stage = 4;
                }
            }
        }
    }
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
}
