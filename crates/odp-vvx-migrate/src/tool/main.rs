//! `odp-vvx-migrate`: run as root on a Polycom VVX's stock firmware by the
//! installer ([interface](odp_vvx_migrate#interface)).

mod flash;
mod http;
mod linux;
mod steps;
mod system;
mod tar;

#[cfg(test)]
mod tests;

use std::fs::File;
use std::os::fd::AsRawFd;
use std::process::ExitCode;

use clap::Parser;
use odp_vvx_migrate::protocol::{Package, Status, Step};
use odp_vvx_migrate::ramboot;

use crate::system::Installer;

/// The boards the program takes, by their Open Desk Phone names.
const MODELS: [&str; 16] = [
    "VVX101", "VVX150", "VVX201", "VVX250", "VVX300", "VVX301", "VVX310", "VVX311", "VVX350",
    "VVX400", "VVX401", "VVX410", "VVX411", "VVX450", "VVX500", "VVX600",
];

#[derive(Parser)]
#[command(
    version,
    about = "Moves this Polycom VVX from its stock firmware to Open Desk Phone's boot loader"
)]
struct Cli {
    /// The installer's URL for this visit, ending in `/`.
    #[arg(long)]
    installer: String,
    /// The model the installer expects.
    #[arg(long, value_parser = vvx_model)]
    model: &'static str,
    /// The loader's SHA-256, in hex.
    #[arg(long, value_parser = sha256)]
    loader_sha256: [u8; 32],
    /// The recovery program's SHA-256, in hex.
    #[arg(long, value_parser = sha256)]
    recovery_sha256: [u8; 32],
    /// Go on when the phone is another supported VVX model than --model.
    #[arg(long)]
    force: bool,
    /// The package for the recovery program, `<server>:<port>/<size>/<SHA-256>`.
    #[arg(long)]
    package: Option<Package>,
}

fn vvx_model(name: &str) -> Result<&'static str, String> {
    MODELS
        .into_iter()
        .find(|m| *m == name)
        .ok_or_else(|| format!("{name} is not one of {}", MODELS.join(", ")))
}

fn sha256(text: &str) -> Result<[u8; 32], String> {
    let mut sha = [0; 32];
    hex::decode_to_slice(text, &mut sha).map_err(|e| format!("{text}: {e}"))?;
    Ok(sha)
}

/// One migration at a time on a phone.
const LOCK: &str = "/tmp/odp-vvx-migrate.lock";

/// Keeps running when the installer's shell and its session end, and when
/// the phone runs short of memory.
fn detach() {
    // SAFETY: plain system calls with no pointers.
    unsafe {
        libc::setsid();
        libc::signal(libc::SIGHUP, libc::SIG_IGN);
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
    // 2.6.27 has `oom_adj`, not `oom_score_adj`.
    if let Err(e) = std::fs::write("/proc/self/oom_adj", "-17") {
        eprintln!("oom_adj: {e}");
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
            why: format!("{why}; flash unchanged"),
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
        package: cli.package,
        module: ramboot::MODULE.to_vec(),
    };
    match steps::migrate(&mut system, &mut installer, &args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(failure) => {
            eprintln!("{}: {}", failure.step.name(), failure.why);
            ExitCode::FAILURE
        }
    }
}
