//! `odp-edge-b-migrate`: run as root on a Poly Edge B's stock firmware by
//! the script [`odp_edge_b_migrate::script::payload`] makes, which gives the
//! arguments.

mod http;
mod linux;
mod route;
mod steps;
mod stock;
mod system;
mod window;

#[cfg(test)]
mod tests;

use std::fs::File;
use std::os::fd::AsRawFd;
use std::process::ExitCode;

use clap::Parser;
use odp_edge_b_migrate::protocol::{Status, Step};
use odp_edge_b_migrate::script::Package;
use opendeskphone_state::{Family, Model};

use crate::system::Installer;

#[derive(Parser)]
#[command(
    version,
    about = "Moves this Poly Edge B from its stock firmware to Open Desk Phone's boot loader and \
             recovery program"
)]
struct Cli {
    /// The installer's URL for this visit, ending in `/`.
    #[arg(long)]
    installer: String,
    /// The model the installer expects.
    #[arg(long, value_parser = edge_b_model)]
    model: Model,
    /// edge-b-boot0's SHA-256, in hex.
    #[arg(long, value_parser = sha256)]
    loader_sha256: [u8; 32],
    /// The recovery program's SHA-256, in hex.
    #[arg(long, value_parser = sha256)]
    recovery_sha256: [u8; 32],
    /// Go on when the phone's manufacturing data or command line names
    /// another model than --model, or names no Poly Edge B model.
    #[arg(long)]
    force: bool,
    /// The run after the flip's phase 1, which checks the loader's front
    /// copy and arms phase 2.
    #[arg(long)]
    after_spare: bool,
    /// The package for the recovery program, `<server>:<port>/<size>/<SHA-256>`.
    #[arg(long)]
    package: Option<Package>,
}

fn edge_b_model(name: &str) -> Result<Model, String> {
    name.parse::<Model>()
        .ok()
        .filter(|m| m.family() == Family::EdgeB)
        .ok_or_else(|| format!("{name} is not a Poly Edge B model"))
}

fn sha256(text: &str) -> Result<[u8; 32], String> {
    let mut sha = [0; 32];
    hex::decode_to_slice(text, &mut sha).map_err(|e| format!("{text}: {e}"))?;
    Ok(sha)
}

/// One migration at a time on a phone.
const LOCK: &str = "/tmp/odp-edge-b-migrate.lock";

/// Keeps running when the script's shell and its session end, and when
/// the phone runs short of memory.
fn detach() {
    // SAFETY: plain system calls with no pointers.
    unsafe {
        libc::setsid();
        libc::signal(libc::SIGHUP, libc::SIG_IGN);
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
    if let Err(e) = std::fs::write("/proc/self/oom_score_adj", "-1000") {
        eprintln!("oom_score_adj: {e}");
    }
}

fn lock() -> Result<File, String> {
    let file = File::create(LOCK).map_err(|e| format!("{LOCK}: {e}"))?;
    // SAFETY: flock on an open descriptor.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err("another migration runs on this phone".into());
    }
    Ok(file)
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    detach();
    let mut installer = http::Http::new(cli.installer);
    let refuse = |installer: &mut http::Http, why: String| {
        eprintln!("{why}");
        let status = Status::Failed {
            step: Step::Check,
            why,
        };
        if let Err(e) = installer.report(&status) {
            eprintln!("reporting to the installer: {e}");
        }
        ExitCode::FAILURE
    };
    let _lock = match lock() {
        Ok(lock) => lock,
        Err(why) => return refuse(&mut installer, why),
    };
    let mut system = match linux::Linux::new() {
        Ok(system) => system,
        Err(e) => return refuse(&mut installer, format!("the flash: {e}")),
    };
    let args = steps::Args {
        model: cli.model,
        loader_sha256: cli.loader_sha256,
        recovery_sha256: cli.recovery_sha256,
        force: cli.force,
        after_spare: cli.after_spare,
        package: cli.package,
    };
    match steps::migrate(&mut system, &mut installer, &args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(failure) => {
            eprintln!("{}: {}", failure.step.name(), failure.why);
            ExitCode::FAILURE
        }
    }
}
