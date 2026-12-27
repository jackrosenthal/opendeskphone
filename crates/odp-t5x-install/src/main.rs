//! `odp-t5x-install`: the `version` block of an Open Desk Phone `.rom`, which
//! stock's updater runs as root with the file to install.

use std::os::unix::fs::FileTypeExt;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use odp_t5x_install::{self, logger, phone, rom};

#[derive(Parser)]
#[command(
    version,
    about = "Installs an Open Desk Phone .rom from the stock firmware of a Yealink T5"
)]
struct Cli {
    /// The .rom file
    #[arg(short = 'e', value_name = "FILE")]
    file: PathBuf,
    /// Passed by stock, and ignored
    #[arg(short)]
    quiet: bool,
    /// Passed by stock, and ignored
    #[arg(short, value_name = "CHECK")]
    format: Option<String>,
    /// Passed by stock with a FIFO, and ignored
    #[arg(short = 'F')]
    fifo: bool,
    /// Only read and check the file, which stays as it is
    #[arg(long)]
    dry_run: bool,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    phone::close_inherited();
    logger::init();
    if !cli.dry_run {
        // Stock's program does the same: the keypad's watchdog restarts the
        // phone when stock's user interface is gone.
        for (path, value) in [
            ("/proc/keypad/watchdog", "0"),
            ("/proc/self/oom_score_adj", "-1000"),
        ] {
            if let Err(e) = std::fs::write(path, value) {
                log::warn!("{path}: {e}");
            }
        }
    }
    let fifo = std::fs::metadata(&cli.file).is_ok_and(|m| m.file_type().is_fifo());
    let result = rom::open(&cli.file, !cli.dry_run)
        .map_err(Box::<dyn std::error::Error>::from)
        .and_then(|mut file| {
            odp_t5x_install::install(odp_t5x_install::Install {
                rom: &mut file,
                dry_run: cli.dry_run,
                fifo,
                phase: &mut |_| {},
            })
        });
    if let Err(e) = &result {
        eprintln!("odp-t5x-install: {e}");
    }
    if fifo && result.as_ref().is_ok_and(|i| i.read_all) {
        phone::restart();
    }
    match result {
        Ok(_) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}
