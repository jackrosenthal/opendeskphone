//! Installing a `.rom` on a Yealink T5 that runs the stock firmware, as
//! root.  Two programs do that, and share this library:
//!
//! - `odp-t5x-install`, the `version` block of the file, which stock's
//!   updater starts with the file to install.
//! - `odp-t5x-migrate`, which the installer starts on stock 96.86.0.20 and
//!   later, whose updater refuses the file.
//!
//! Stock passes a file in RAM, and restarts the phone when the program ends.
//! From version 96.85 on, stock can also pass a FIFO, and write the file into
//! the FIFO during the upload.  When the program ends too early, stock shows
//! an error and restarts the phone.  Once stock has written the whole file,
//! the program has to restart the phone.

pub mod holders;
pub mod kenv;
pub mod logger;
pub mod phone;
pub mod rom;

use std::io::Read;
use std::os::linux::fs::MetadataExt;
use std::path::{Path, PathBuf};

use opendeskphone_hal::Mtd;
use opendeskphone_hal::phone::PhoneMtd;
use opendeskphone_state::UpdatePhase;
use opendeskphone_update::t5x::{FromStock, firmware, install_from_stock};

/// Where this program keeps its files, in stock's RAM.
pub const WORK_DIR: &str = "/tmp/odp-install";
/// Stock's volume `config`, with the VID headers where stock has them.
const CONFIG: (&str, &str, u32) = ("cfg", "config", 2048);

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
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        Ok(())
    }
}

/// An installation's input and its reports.
pub struct Install<'a> {
    /// The `.rom`, read once and in order.
    pub rom: &'a mut dyn Read,
    /// Only read and check the file, which stays as it is.
    pub dry_run: bool,
    /// The file comes through stock's FIFO, and is whole only with stock's
    /// end record.
    pub fifo: bool,
    /// Gets each phase of the installation as it starts.
    pub phase: &'a mut dyn FnMut(UpdatePhase),
}

/// How an installation ended.
pub struct Installed {
    /// The version that the file installs.
    pub version: String,
    /// Whether the whole file was read: for a file through a FIFO, that is
    /// known only at its end record.
    pub read_all: bool,
}

/// Installs the `.rom` into the bank that stock does not run from, and
/// selects that bank on trial.  The program also keeps a copy of `userenv`,
/// the radios' firmware files, and a log in `/config/opendeskphone`, when
/// the volume `config` mounts.
pub fn install(job: Install<'_>) -> Result<Installed, Error> {
    let Install {
        rom,
        dry_run,
        fifo,
        phase,
    } = job;
    let mut mtd = PhoneMtd::with_nodes(&Path::new(WORK_DIR).join("dev"))?;
    let config = match dry_run {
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

    let cmdline = std::fs::read_to_string("/proc/cmdline")?;
    let mut read_all = false;
    let mut step = None;
    let result = install_from_stock(
        &mut mtd,
        rom,
        FromStock {
            cmdline: &cmdline,
            config: config.as_ref().map(|c| c.dir.as_path()),
            before_save: &mut |env| {
                kenv::set(env);
                Ok(())
            },
            fallback: &kenv::get,
            dry_run,
            fifo,
            phase: &mut |new| {
                read_all |= matches!(new, UpdatePhase::Verifying { .. });
                if step.replace(std::mem::discriminant(&new)) != Some(std::mem::discriminant(&new))
                {
                    log::info!("{new:?}");
                }
                phase(new);
            },
        },
    );
    match &result {
        Ok(version) if dry_run => log::info!("Open Desk Phone {version}, not installed"),
        Ok(version) => log::info!("Open Desk Phone {version} starts at the next restart"),
        Err(e) => log::error!("{e}"),
    }
    if let Some(config) = config
        && let Err(e) = config.release(&mut mtd)
    {
        log::warn!("{} stays in use: {e}", CONFIG.1);
    }
    Ok(Installed {
        version: result?,
        read_all,
    })
}
