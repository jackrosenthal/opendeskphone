//! odp-smol on the host: the application with simulated FXS lines, the
//! host's sockets, and flash in files.
//!
//! Commands on stdin, one per line, lines numbered from 1:
//! `offhook N`, `onhook N`, `flash N`, `dial N DIGITS` (`0-9*#A-D`),
//! `fax N` (the line hears a fax answer tone), `sleep SECONDS`, `quit`.
//! What the lines do is printed as `line N: ...`.
//!
//! `--console PATH` puts the developer console, and the log, on a
//! pseudo-terminal linked at PATH, e.g., for `picocom PATH`.

mod console;
mod flash;
mod fxs;
mod net;

use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::PathBuf;
use std::sync::mpsc;

use clap::Parser;
use embassy_executor::Executor;
use embassy_futures::block_on;
use embassy_time::Timer;
use odp_smol_app::{Country, Parts, Platform, RecoveryParts};
use odp_smol_image::slot::{self, Choice};
use odp_smol_nvram::{Nvram, proto};
use opendeskphone_config::store_records::ServerSource;
use opendeskphone_fxs::{FaxSignal, FxsEvent, Line};
use opendeskphone_ht5xx_image::{GOLDEN_SIZE, MODELS, Model, uimage};
use opendeskphone_platform::{Background, Board, NetError, NoStream, TlsConnector};

use console::PtyConsole;
use flash::FileFlash;
use fxs::SimFxs;
use net::HostNet;

#[derive(Parser)]
#[command(about = "odp-smol with simulated lines")]
struct Args {
    /// Directory for the flash partitions (created if missing).
    #[arg(long)]
    state: PathBuf,
    /// The host address the simulator uses; each simulator needs its own.
    #[arg(long, default_value = "127.0.0.2")]
    ip: Ipv4Addr,
    /// 12 hex digits.
    #[arg(long, default_value = "000b82000001", value_parser = parse_mac)]
    mac: [u8; 6],
    /// The FXS lines; by default, the model's FXS ports.
    #[arg(long)]
    lines: Option<u8>,
    /// The host port of the web UI's HTTP redirect (port 80).
    #[arg(long, default_value_t = 8080)]
    web_port: u16,
    /// The host port of the web UI (port 443).
    #[arg(long, default_value_t = 8443)]
    https_port: u16,
    /// The model: its FXS ports, and its name for DPMA.
    #[arg(long, default_value = "HT502", value_parser = parse_model)]
    model: &'static Model,
    /// The DPMA server, e.g., `sip:proxy@127.0.0.1:5060`; stored on the
    /// first start.
    #[arg(long)]
    dpma_server: Option<String>,
    /// Run the recovery image: the web UI without lines.
    #[arg(long)]
    recovery: bool,
    /// Start as boot0 does: run the newest good slot, counting the try of
    /// an unconfirmed one, else the recovery image.
    #[arg(long, conflicts_with = "recovery")]
    boot_slot: bool,
    /// Where to link the console's pseudo-terminal.
    #[arg(long)]
    console: Option<PathBuf>,
}

fn parse_model(s: &str) -> Result<&'static Model, String> {
    Model::from_name(s).ok_or_else(|| {
        let names: Vec<_> = MODELS.iter().map(|m| m.name).collect();
        format!("one of {}", names.join(", "))
    })
}

fn parse_mac(s: &str) -> Result<[u8; 6], String> {
    let s = s.replace(':', "");
    let mut mac = [0; 6];
    if s.len() != 12 {
        return Err("12 hex digits".into());
    }
    for (i, b) in mac.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).map_err(|e| e.to_string())?;
    }
    Ok(mac)
}

/// Slot images for this board ID install on the simulator only.
const BOARD_ID: u32 = 0x5157;
const VERSION: &str = env!("CARGO_PKG_VERSION");

struct SimBoard {
    mac: [u8; 6],
}

fn fill_random(buf: &mut [u8]) {
    getrandom::fill(buf).expect("the host has randomness");
}

impl Background for SimBoard {
    async fn run<R: Send + 'static>(&self, f: impl FnOnce() -> R + Send + 'static) -> R {
        f()
    }
}

impl Board for SimBoard {
    fn mac(&self) -> [u8; 6] {
        self.mac
    }
    fn fill_random(&self, buf: &mut [u8]) {
        fill_random(buf)
    }
    fn reset_button(&self) -> bool {
        false
    }
    fn reboot(&self) -> ! {
        println!("reboot");
        std::process::exit(0)
    }
    fn blocking<R>(&self, f: impl FnOnce() -> R) -> R {
        f()
    }
}

impl Platform for SimBoard {
    fn countries(&self) -> &'static [Country] {
        &[Country {
            code: "usa",
            name: "United States",
        }]
    }
    fn set_static_ipv4(&self, config: Option<opendeskphone_platform::NetConfig>) {
        println!("static address {config:?}");
    }
}

/// SIP over TLS and https URLs fail on the simulator.
#[derive(Clone)]
struct SimTls;

impl TlsConnector for SimTls {
    type Stream = NoStream;
    async fn connect(&self, _: &str, _: SocketAddrV4) -> Result<NoStream, NetError> {
        Err(NetError::Refused)
    }
}

fn digit(c: char) -> Option<u8> {
    Some(match c {
        '0'..='9' => c as u8 - b'0',
        '*' => 10,
        '#' => 11,
        'A'..='D' => c as u8 - b'A' + 12,
        _ => return None,
    })
}

async fn command(fxs: &SimFxs, line: &str) {
    let words: Vec<&str> = line.split_whitespace().collect();
    let Some((&cmd, rest)) = words.split_first() else {
        return;
    };
    let n = rest
        .first()
        .and_then(|w| w.parse::<u8>().ok())
        .filter(|&n| n >= 1)
        .map(|n| Line(n - 1));
    match (cmd, n) {
        ("sleep", _) => {
            let secs: f64 = rest.first().and_then(|w| w.parse().ok()).unwrap_or(1.0);
            Timer::after_millis((secs * 1000.0) as u64).await;
        }
        ("quit", _) => std::process::exit(0),
        ("offhook", Some(l)) => fxs.inject(FxsEvent::OffHook(l)).await,
        ("onhook", Some(l)) => fxs.inject(FxsEvent::OnHook(l)).await,
        ("flash", Some(l)) => fxs.inject(FxsEvent::Flash(l)).await,
        ("fax", Some(l)) => fxs.inject(FxsEvent::Fax(l, FaxSignal::Ced)).await,
        ("dial", Some(l)) => {
            for d in rest.get(1).unwrap_or(&"").chars().filter_map(digit) {
                fxs.inject(FxsEvent::Digit(l, d)).await;
                Timer::after_millis(100).await;
            }
        }
        _ => eprintln!("unknown command: {line}"),
    }
}

#[embassy_executor::task]
async fn commands(fxs: &'static SimFxs, rx: mpsc::Receiver<String>) {
    loop {
        match rx.try_recv() {
            Ok(line) => command(fxs, &line).await,
            Err(mpsc::TryRecvError::Empty) => Timer::after_millis(10).await,
            // Stdin closed: keep running for the network.
            Err(mpsc::TryRecvError::Disconnected) => core::future::pending().await,
        }
    }
}

/// Keeps each record for the web UI, and prints what `RUST_LOG` selects.
struct WebLog(env_logger::Logger);

impl log::Log for WebLog {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }

    fn log(&self, record: &log::Record) {
        odp_smol_app::log_record(record);
        self.0.log(record);
    }

    fn flush(&self) {
        self.0.flush();
    }
}

/// The golden partition, which a new state directory starts with a
/// placeholder uImage in, as an install over stock firmware leaves it.
fn golden(path: PathBuf) -> std::io::Result<FileFlash<65536>> {
    if !path.exists() {
        let image = uimage::wrap_lzma(b"odp-smol-sim", 0x2000, 0x8000_2000, "odp-smol-sim", 0);
        std::fs::write(&path, image)?;
    }
    FileFlash::open(path, GOLDEN_SIZE as usize)
}

fn main() -> std::io::Result<()> {
    let args = Args::parse();
    let console = args.console.as_deref().map(PtyConsole::open).transpose()?;
    let mut logger =
        env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"));
    if let Some(c) = &console {
        logger.target(env_logger::Target::Pipe(Box::new(c.log_target()?)));
    }
    let logger = logger.build();
    log::set_max_level(logger.filter());
    log::set_boxed_logger(Box::new(WebLog(logger))).expect("one logger");
    // The host is the real-time clock.
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    odp_smol_net::clock::set_unix_time(now.map_or(0, |d| d.as_micros() as u64));
    std::fs::create_dir_all(&args.state)?;
    let nvram_flash = FileFlash::<8192>::open(args.state.join("nvram.bin"), 6 * 8192)?;
    let mut slots = vec![
        FileFlash::<65536>::open(args.state.join("slot-a.bin"), 23 * 65536)?,
        FileFlash::<65536>::open(args.state.join("slot-b.bin"), 23 * 65536)?,
    ];
    let (running_slot, recovery) = match args.boot_slot {
        false => (None, args.recovery),
        true => match slot::choose(&mut slots, BOARD_ID, &mut || {}) {
            Choice::Slot { index, .. } => (Some(index), false),
            Choice::Golden => (None, true),
        },
    };
    let golden = golden(args.state.join("golden.bin"))?;
    let mut nvram =
        block_on(Nvram::mount(nvram_flash)).map_err(|e| std::io::Error::other(format!("{e:?}")))?;
    let mut state: proto::State = nvram.state().unwrap_or_default();
    state.boot_count += 1;
    let last_reboot_reason = std::mem::take(&mut state.reboot_reason);
    state.rng_seed = vec![0; 32];
    fill_random(&mut state.rng_seed);
    if block_on(nvram.store_state(&state)).is_err() {
        return Err(std::io::Error::other("the NVRAM cannot be written"));
    }
    let lines = args.lines.unwrap_or(args.model.fxs_ports() as u8);
    let mut store = block_on(odp_smol_app::open_settings(&mut nvram, lines, "usa"));
    if let Some(server) = &args.dpma_server
        && store.provisioning().is_none()
    {
        store.update_provisioning(|p| {
            p.server_url = server.clone();
            p.server_source = ServerSource::SERVER_SOURCE_LOCAL.into();
        });
    }

    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
    });

    let fxs: &'static SimFxs = Box::leak(Box::new(SimFxs::new(lines)));
    let net: &'static HostNet = Box::leak(Box::new(HostNet::new(
        args.ip,
        args.web_port,
        args.https_port,
    )));
    let board: &'static SimBoard = Box::leak(Box::new(SimBoard { mac: args.mac }));
    let model = args.model.name;
    let executor: &'static mut Executor = Box::leak(Box::new(Executor::new()));
    executor.run(move |spawner| {
        if recovery {
            return odp_smol_app::start_recovery(
                spawner,
                RecoveryParts {
                    net,
                    board,
                    fill_random,
                    store,
                    nvram,
                    slots,
                    golden,
                    stock: None,
                    running_slot,
                    board_id: BOARD_ID,
                    version: VERSION,
                    model,
                    console,
                    last_reboot_reason,
                },
            );
        }
        odp_smol_app::start(
            spawner,
            Parts {
                fxs,
                net,
                board,
                fill_random,
                tls: SimTls,
                store,
                nvram,
                slots,
                golden,
                stock: None,
                running_slot,
                board_id: BOARD_ID,
                version: VERSION,
                model,
                console,
                last_reboot_reason,
            },
        );
        spawner.spawn(commands(fxs, rx).unwrap());
    })
}
