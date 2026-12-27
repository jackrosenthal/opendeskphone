//! `odp-installer`: finds devices on the local network and installs Open
//! Desk Phone on them.

// Proto literals end in `..Default::default()` so that a new field needs
// no edit here.
#![allow(clippy::needless_update)]

mod batch;
mod d80;
#[cfg(test)]
mod demo;
mod digium;
mod discovery;
mod edge_b;
mod edge_b_migrate;
mod engine;
#[cfg(test)]
mod fake;
mod family;
mod grandstream;
mod image;
mod migrate;
#[cfg(test)]
mod mock_phone;
#[cfg(test)]
mod mock_vvx;
#[cfg(test)]
mod mock_yealink;
mod model;
mod neighbors;
mod odp;
mod recovery;
mod release;
mod serve;
mod t5x_migrate;
mod tui;
mod vvx;
mod vvx_install;
mod vvx_migrate;
mod yealink;

use std::path::PathBuf;
use std::time::Duration;

use anyhow::Context;
use clap::Parser;

use crate::engine::{Engine, SourceSpec};
use crate::family::Net;

#[derive(Parser)]
#[command(
    version,
    about = "Finds devices on the local network and installs Open Desk Phone on them"
)]
struct Args {
    /// Scan this IPv4 subnet, e.g., 192.0.2.0/24, instead of the local
    /// interfaces' subnets.  Repeatable.
    #[arg(long, value_parser = discovery::parse_subnet)]
    subnet: Vec<discovery::Subnet>,
    /// Probe this address: an IP address or host name, with a port or a
    /// URL scheme if the device's web server is not on the usual ports.
    /// Without --subnet, only these are probed.  Repeatable.
    #[arg(long)]
    address: Vec<String>,
    /// Install this release, e.g., v3.3.0, instead of the latest.
    #[arg(long, conflicts_with = "firmware")]
    release: Option<String>,
    /// Install this file instead of a release.  MODEL= names the model, for
    /// a file the installer cannot read.  Repeatable, one file per model.
    #[arg(long, value_name = "[MODEL=]FILE", value_parser = engine::parse_firmware)]
    firmware: Vec<(Option<String>, PathBuf)>,
    /// Install even when a model check fails: the image is for another
    /// model than the device, MODEL=FILE names another model than the
    /// file's, or a Poly Edge B's manufacturing data names another model or
    /// none.  Also reinstall a device that runs the image's version already.
    #[arg(long)]
    force: bool,
    /// Hosts probed at once.
    #[arg(long, default_value_t = 128)]
    concurrency: usize,
    /// How long a probe waits for a host, in milliseconds.
    #[arg(long, default_value_t = 800)]
    probe_timeout: u64,
    /// The log file; by default, installer.log in the cache directory.
    #[arg(long)]
    log: Option<PathBuf>,
    /// Run without the TUI: scan, print the devices found, and with
    /// --install, install on each.
    #[arg(long)]
    batch: bool,
    /// With --batch, install on every device found.
    #[arg(long, requires = "batch")]
    install: bool,
    /// With --batch, the password for devices that refuse the default.
    #[arg(
        long,
        env = "ODP_INSTALLER_PASSWORD",
        hide_env_values = true,
        requires = "batch"
    )]
    password: Option<String>,
}

fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let log = args
        .log
        .clone()
        .unwrap_or_else(|| release::cache_dir().join("installer.log"));
    init_log(&log)?;

    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(run(args, log))
}

async fn run(args: Args, log: PathBuf) -> anyhow::Result<()> {
    let source = if args.firmware.is_empty() {
        SourceSpec::Release(args.release.clone())
    } else {
        SourceSpec::Files(args.firmware.clone())
    };
    let mut engine = Engine::new(Net::new(Duration::from_millis(args.probe_timeout))?, source)?;
    engine.subnets = args.subnet.clone();
    engine.concurrency = args.concurrency;
    engine.force = args.force;
    for a in &args.address {
        engine.addresses.push(discovery::parse_target(a).await?);
    }
    if args.batch {
        batch::run(engine, args.install, args.password).await
    } else {
        tui::run(engine, log).await
    }
}

fn init_log(path: &std::path::Path) -> anyhow::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| format!("opening the log file {}", path.display()))?;
    env_logger::Builder::from_env(
        env_logger::Env::default()
            .default_filter_or("info,odp_installer=debug,hyper=info,reqwest=info,rustls=warn"),
    )
    .target(env_logger::Target::Pipe(Box::new(file)))
    .init();
    log::info!("odp-installer {}", env!("CARGO_PKG_VERSION"));
    Ok(())
}
