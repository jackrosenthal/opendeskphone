//! `odp-t5x-migrate`: run as root on a Yealink T5's stock firmware by the
//! script that the installer starts
//! ([interface](odp_t5x_migrate#interface)).

mod http;
mod linux;
mod steps;
mod system;
#[cfg(test)]
mod tests;
mod uboot;

use std::fs::{File, OpenOptions};
use std::os::fd::AsRawFd;
use std::process::ExitCode;

use clap::Parser;
use odp_t5x_install::logger;
use odp_t5x_migrate::protocol::{Status, Step};
use sha2::{Digest, Sha256};

use crate::system::{Installer, System};

#[derive(Parser)]
#[command(
    version,
    about = "Moves this Yealink T5 from its stock firmware to Open Desk Phone's boot loader and firmware"
)]
struct Cli {
    /// The installer's URL for this visit, ending in `/`.
    #[arg(long)]
    installer: String,
    /// The model the installer expects, such as T54W.
    #[arg(long)]
    model: String,
    /// This program's SHA-256, in hex: stock's BusyBox has no tool that checks a download.
    #[arg(long)]
    sha256: String,
    /// Go on when the phone is another model of the series.
    #[arg(long)]
    force: bool,
}

/// The script that starts this program makes the file, and no second script
/// runs while a program holds it.  The file goes when the program ends.
const LOCK: &str = "/tmp/odp-migrate.lock";

/// The open file, whose lock lasts while the descriptor is open.
struct Lock(#[allow(dead_code)] File);

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(LOCK);
    }
}

/// Keeps running when the shell that started it and its session end, and
/// when the phone runs short of memory.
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

fn lock() -> Result<Lock, String> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(LOCK)
        .map_err(|e| format!("{LOCK}: {e}"))?;
    // SAFETY: flock on an open descriptor.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err("another migration runs on this phone".into());
    }
    Ok(Lock(file))
}

/// Whether this program is the one the installer sent, whole.
fn self_check(expected: &str) -> Result<(), String> {
    let program = std::fs::read("/proc/self/exe").map_err(|e| format!("/proc/self/exe: {e}"))?;
    let sha = hex::encode(Sha256::digest(program));
    (sha.eq_ignore_ascii_case(expected.trim()))
        .then_some(())
        .ok_or_else(|| format!("this program is not what the installer sent: SHA-256 {sha}"))
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    detach();
    logger::init();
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
    if let Err(e) = self_check(&cli.sha256) {
        return refuse(&mut installer, e);
    }
    let mut system = match linux::Linux::new() {
        Ok(system) => system,
        Err(why) => return refuse(&mut installer, why),
    };
    let args = steps::Args {
        model: &cli.model,
        force: cli.force,
        pace: std::time::Duration::from_secs(1),
    };
    match steps::migrate(&mut system, &mut installer, &args) {
        Ok(false) => ExitCode::SUCCESS,
        Ok(true) => {
            drop(_lock);
            system.restart();
            ExitCode::SUCCESS
        }
        Err(failure) => {
            eprintln!("{}: {}", failure.step.name(), failure.why);
            ExitCode::FAILURE
        }
    }
}
