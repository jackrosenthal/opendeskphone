//! The `version` block of an Open Desk Phone `.rom`, which stock's updater
//! runs as root with the file to install.
//!
//! Stock passes a file in RAM, and restarts the phone when the program ends.
//! From version 96.85 on, stock can also pass a FIFO, and write the file into
//! the FIFO during the upload.  When the program ends too early, stock shows
//! an error and restarts the phone.  Once stock has written the whole file,
//! the program has to restart the phone.

mod holders;
mod kenv;
mod logger;
mod phone;
mod rom;

use std::os::linux::fs::MetadataExt;
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use clap::Parser;
use opendeskphone_hal::Mtd;
use opendeskphone_hal::phone::PhoneMtd;
use opendeskphone_state::UpdatePhase;
use opendeskphone_update::t5x::{FromStock, firmware, install_from_stock};

/// Files of this program, in stock's RAM.
const WORK_DIR: &str = "/tmp/odp-install";
/// Stock's volume `config`, with the VID headers where stock has them.
const CONFIG: (&str, &str, u32) = ("cfg", "config", 2048);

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

type Error = Box<dyn std::error::Error>;

/// The mounted volume `config`.
struct Config {
    mount: PathBuf,
    /// Open Desk Phone's directory.
    dir: PathBuf,
}

impl Config {
    fn mount(mtd: &mut dyn Mtd) -> Result<Config, Error> {
        let (partition, volume, vid_hdr_offset) = CONFIG;
        let mount = Path::new(WORK_DIR).join("config");
        std::fs::create_dir_all(&mount)?;
        mtd.ubi_attach_with(partition, vid_hdr_offset)?;
        mtd.ubifs_mount_on(partition, volume, &mount, "compr=lzo", false, None)?;
        let dir = mount.join("opendeskphone");
        if let Err(e) = std::fs::create_dir_all(&dir) {
            let _ = mtd.ubifs_unmount(&mount);
            return Err(e.into());
        }
        Ok(Config { mount, dir })
    }

    /// Unmounts the volume and detaches UBI, which succeeds once no program
    /// can write to the volume.  Stock restarts the phone without a clean
    /// shutdown, and a write that is cut off can cost a block of the flash.
    fn release(self, mtd: &mut dyn Mtd) -> Result<(), Error> {
        let dev = std::fs::metadata(&self.mount)?.st_dev();
        log::info!("holding {}: {:?}", CONFIG.1, holders::stop(dev));
        logger::close_file();
        mtd.ubifs_unmount(&self.mount)?;
        let mut tries = 0;
        while let Err(e) = mtd.ubi_detach(CONFIG.0) {
            let holders = holders::stop(dev);
            tries += 1;
            if tries == 20 {
                return Err(format!("{e}, held by {holders:?}").into());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Ok(())
    }
}

/// Sets `read_all` once the whole file was read.
fn install(cli: &Cli, fifo: bool, read_all: &mut bool) -> Result<(), Error> {
    let mut mtd = PhoneMtd::with_nodes(&Path::new(WORK_DIR).join("dev"))?;
    let config = match cli.dry_run {
        true => None,
        false => Config::mount(&mut mtd)
            .inspect_err(|e| log::warn!("going on without {}: {e}", CONFIG.1))
            .ok(),
    };
    if let Some(config) = &config {
        logger::to_file(&config.dir.join("install.log"));
        let saved = firmware::copy_from_stock(Path::new("/"), &config.dir.join("firmware"));
        if let Err(e) = saved {
            log::warn!("going on without all of the radios' firmware: {e}");
        }
    }

    let dir = config.as_ref().map(|c| c.dir.as_path());
    let result = write(cli, fifo, &mut mtd, dir, read_all);
    match &result {
        Ok(version) if cli.dry_run => log::info!("Open Desk Phone {version}, not installed"),
        Ok(version) => log::info!("Open Desk Phone {version} starts at the next restart"),
        Err(e) => log::error!("{e}"),
    }
    if let Some(config) = config
        && let Err(e) = config.release(&mut mtd)
    {
        log::warn!("{} stays in use: {e}", CONFIG.1);
    }
    result.map(drop)
}

fn write(
    cli: &Cli,
    fifo: bool,
    mtd: &mut dyn Mtd,
    config: Option<&Path>,
    read_all: &mut bool,
) -> Result<String, Error> {
    let cmdline = std::fs::read_to_string("/proc/cmdline")?;
    let rom =
        rom::open(&cli.file, !cli.dry_run).map_err(|e| format!("{}: {e}", cli.file.display()))?;
    let mut step = None;
    Ok(install_from_stock(
        mtd,
        rom,
        FromStock {
            cmdline: &cmdline,
            config,
            before_save: &mut |env| {
                kenv::set(env);
                Ok(())
            },
            fallback: &kenv::get,
            dry_run: cli.dry_run,
            fifo,
            phase: &mut |phase: UpdatePhase| {
                *read_all |= matches!(phase, UpdatePhase::Verifying { .. });
                let new = std::mem::discriminant(&phase);
                if step.replace(new) != Some(new) {
                    log::info!("{phase:?}");
                }
            },
        },
    )?)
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
    let mut read_all = false;
    let result = install(&cli, fifo, &mut read_all);
    if let Err(e) = &result {
        eprintln!("odp-t5x-install: {e}");
    }
    if fifo && read_all {
        phone::restart();
    }
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}
