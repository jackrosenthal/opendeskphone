//! The Yealink T5 series: `.rom` files into the bank that is not running,
//! under stock's U-Boot (`odp-t5x-boot`).  Slot A is the partition `rfs`,
//! and slot B `rfs2`.  [`crate::slots`] dispatches here for a system that
//! runs from [`Boot::Bank`], and the program that stock runs calls
//! [`install_from_stock`].
//!
//! U-Boot has no fallback for a bank that it cannot read, so an install
//! selects the running bank before the first erase, and the new bank only
//! after everything in the new bank reads back.

mod bank;
mod config;
mod env;
pub mod firmware;
mod package;
pub mod stock;
#[cfg(test)]
mod tests;
mod ubifs;

use std::io::Read;
use std::path::Path;

use odp_boot_slots::policy::{Decision, Mode, Target as Next};
use odp_boot_slots::{Env, Slot};
use odp_t5x_boot::{BOARDS, Bank, Trial, UserEnv, on_trial, select};
use opendeskphone_hal::Mtd;
use opendeskphone_ota::proto::Manifest;
use opendeskphone_state::{Store, TrialBoot, Update, UpdatePhase};
use opendeskphone_yealink_image::reader::RomReader;
use opendeskphone_yealink_image::{HEADER_LEN, Header, Kind};
use sha2::{Digest, Sha256};

use crate::error::{Result, UpdateError};
use crate::install::{Options, Staged, StockFile, Target};
use crate::slots::{self, Boot, PackageInfo, Pass, Running, SlotImage, SlotStatus, Status};
pub use config::format_config;
use env::{First, Saver};

/// Open Desk Phone's directory in stock's volume `config`.
pub const CONFIG_DIR: &str = "/config/opendeskphone";
/// The device tree's name of the board.
const BOARD: &str = "/proc/device-tree/yealink,board";

fn image_error(e: opendeskphone_yealink_image::Error) -> UpdateError {
    match e {
        opendeskphone_yealink_image::Error::Io(e) => e.into(),
        e => UpdateError::Image(e.to_string()),
    }
}

/// Whether `start`, a file's first bytes, begins a `.rom` that is not Open
/// Desk Phone's.
pub fn is_stock_file(start: &[u8]) -> bool {
    Header::parse(start, 0).is_ok_and(|h| is_stock(&h))
}

fn is_stock(header: &Header) -> bool {
    !header.device.is(odp_t5x_boot::ROM_DEVICE)
}

/// What a stock `.rom`'s header says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StockInfo {
    pub version: String,
    /// The bytes of the file's blocks.
    pub size: u32,
    /// Of the header, which has a checksum of its fields but none of the
    /// blocks.
    pub sha256: [u8; 32],
}

/// Reads the header of a stock `.rom` from the file's first bytes.  A file
/// that is not for `model` is an error.
pub fn stock_info(start: &[u8], model: &str) -> Result<StockInfo> {
    let header = Header::parse(start, 0).map_err(image_error)?;
    check_device(&header, model)?;
    Ok(StockInfo {
        version: header.version.to_string(),
        size: header.length,
        sha256: Sha256::digest(&start[..HEADER_LEN]).into(),
    })
}

/// As stock's updater checks the device ID.
fn check_device(header: &Header, model: &str) -> Result<()> {
    let ids = BOARDS.iter().filter(|b| b.model == model).map(|b| b.id);
    let mut fits = ids.map(|id| header.device_id == u32::from(id) || header.cids.contains(&id));
    match fits.any(|f| f) {
        true => Ok(()),
        false => Err(UpdateError::WrongModel {
            image: header.device.to_string(),
            phone: model.into(),
        }),
    }
}

const fn slot_of(bank: Bank) -> Slot {
    match bank {
        Bank::One => Slot::A,
        Bank::Two => Slot::B,
    }
}

const fn bank_of(slot: Slot) -> Bank {
    match slot {
        Slot::A => Bank::One,
        Slot::B => Bank::Two,
    }
}

/// The phone's factory settings, from the partition `env`.  Callers keep the
/// values out of the log: the settings hold the phone's serial numbers and
/// certificate.
pub fn factory_settings(mtd: &mut dyn Mtd) -> Result<UserEnv> {
    odp_t5x_boot::flash::load(mtd.open_read_only("env")?.as_mut())?
        .ok_or_else(|| UpdateError::Layout("env is corrupt".into()))
}

/// The bank that runs, from U-Boot's kernel arguments.
pub(crate) fn running(cmdline: &str) -> Option<Running> {
    Some(Running {
        boot: Boot::Bank(slot_of(Bank::running(cmdline)?)),
        loader: None,
        rollback: None,
        bootenv_ro: false,
    })
}

/// Runs `f` with what saves `userenv` on a system that runs Open Desk Phone.
fn with_saver<T>(f: impl FnOnce(&mut Saver<'_>) -> T) -> T {
    let dir = Path::new(CONFIG_DIR);
    f(&mut Saver {
        config: dir.is_dir().then_some(dir),
        before_save: &mut |_| Ok(()),
        fallback: &|| None,
    })
}

enum Firmware {
    Stock,
    OpenDeskPhone(Manifest),
}

impl Firmware {
    fn version(&self) -> String {
        match self {
            Firmware::Stock => "stock".into(),
            Firmware::OpenDeskPhone(manifest) => package::version(manifest),
        }
    }
}

/// The firmware in `bank`, and why U-Boot would not start the bank.  An
/// install completes a bank with the manifest, or with stock's superblock.
fn inspect(mtd: &mut dyn Mtd, bank: Bank) -> (Option<Firmware>, std::result::Result<(), String>) {
    let part = bank.partition();
    match mtd.open_read_only(part).map_err(UpdateError::from) {
        Ok(mut p) => match stock::is_stock_bank(p.as_mut()) {
            Ok(true) => return (Some(Firmware::Stock), Ok(())),
            Ok(false) => {}
            Err(e) => return (None, Err(e.to_string())),
        },
        Err(e) => return (None, Err(e.to_string())),
    }
    match bank::manifest(mtd, part) {
        Ok(manifest) => (
            Some(Firmware::OpenDeskPhone(manifest)),
            bank::check_kernel(mtd, part).map_err(|e| e.to_string()),
        ),
        Err(e) => (None, Err(e.to_string())),
    }
}

pub(crate) fn status(mtd: &mut dyn Mtd) -> Result<Status> {
    let env = env::load(mtd).ok();
    let slots = [Slot::A, Slot::B].map(|slot| {
        let (firmware, kernel) = inspect(mtd, bank_of(slot));
        SlotStatus {
            slot,
            version: firmware.map(|f| f.version()),
            kernel,
        }
    });
    let trial = match env.as_ref().map(UserEnv::trial) {
        Some(Trial::Pending(bank) | Trial::Tried(bank)) => Some(slot_of(bank)),
        _ => None,
    };
    let next = slot_of(env.as_ref().map_or(Bank::One, env::selected));
    let once = trial == Some(next);
    Ok(Status {
        valid: env.is_some(),
        slots,
        next: Decision {
            target: Next::Slot(next),
            mode: if once { Mode::Trial } else { Mode::Good },
            bootcount: once.into(),
            rollback: None,
            env: Env::default(),
            save: false,
        },
        trial,
        loader: None,
    })
}

/// As [`slots::confirm`].
pub(crate) fn confirm(mtd: &mut dyn Mtd, running: Slot) -> Result<bool> {
    with_saver(|saver| confirm_with(mtd, bank_of(running), saver))
}

fn confirm_with(mtd: &mut dyn Mtd, running: Bank, saver: &mut Saver<'_>) -> Result<bool> {
    let ended = on_trial(&saver.load(mtd, running)?, running);
    saver.update(mtd, running, First::Flash, |env| {
        if let Some(next) = odp_t5x_boot::confirm(env, running) {
            *env = next;
        }
    })?;
    if ended {
        log::info!(
            "firmware update: slot {} confirmed",
            slot_of(running).name()
        );
    }
    Ok(ended)
}

/// As [`slots::roll_back`], or gives up an update that did not start yet, and
/// keeps the running slot.  Open Desk Phone in the other bank starts on
/// trial, unless the running bank is on trial, and the other bank therefore
/// the one that worked before.
pub(crate) fn roll_back(mtd: &mut dyn Mtd, running: Slot) -> Result<Slot> {
    let (from, to) = (bank_of(running), bank_of(running).other());
    let pending = |saver: &mut Saver<'_>, mtd: &mut dyn Mtd| {
        Ok::<_, UpdateError>(saver.load(mtd, from)?.trial() == Trial::Pending(to))
    };
    if with_saver(|saver| pending(saver, mtd))? {
        with_saver(|saver| saver.settle(mtd, from))?;
        return Ok(running);
    }
    let refused = |why: String| {
        let slot = slot_of(to).name();
        UpdateError::Refused(format!("slot {slot} does not start: {why}"))
    };
    let (firmware, kernel) = inspect(mtd, to);
    kernel.map_err(refused)?;
    let mut trial = false;
    if let Some(Firmware::OpenDeskPhone(manifest)) = firmware {
        let root = package::slot_image(&manifest)?;
        bank::check_root(mtd, to.partition(), &root).map_err(|e| refused(e.to_string()))?;
        trial = true;
    }
    with_saver(|saver| {
        saver.update(mtd, from, First::Copy, |env| {
            let trial = trial && !on_trial(env, from);
            select(env, to, trial);
        })
    })?;
    Ok(slot_of(to))
}

/// As [`slots::seed_state`].
pub(crate) fn seed_state(store: &Store, mtd: &mut dyn Mtd, running: Slot) {
    let bank = bank_of(running);
    let env = with_saver(|saver| saver.load(mtd, bank));
    let trial = match env.as_ref().map(UserEnv::trial) {
        Ok(_) if env.as_ref().is_ok_and(|e| on_trial(e, bank)) => {
            TrialBoot::Pending { boots_left: 0 }
        }
        Ok(Trial::Tried(b)) => TrialBoot::RolledBack {
            reason: format!("slot {} did not come up", slot_of(b).name()),
        },
        _ => TrialBoot::None,
    };
    store.update::<Update, _>(|u| {
        u.running_bank = Some(slots::bank(running));
        u.trial = trial;
    });
}

/// The kernel and root file system that the running bank's
/// `/manifest.binpb` names.
pub(crate) fn running_image(mtd: &mut dyn Mtd, running: Slot) -> Result<SlotImage> {
    package::slot_image(&bank::manifest(mtd, bank_of(running).partition())?)
}

/// How many bytes of a `.rom` come before the manifest's block, from the
/// first two headers, `start`.
pub fn manifest_offset(start: &[u8]) -> usize {
    let first = RomReader::new(start).and_then(|mut rom| rom.next_block());
    match first {
        Ok(Some(b)) if b.kind == Kind::TOOL => HEADER_LEN + b.total as usize,
        _ => HEADER_LEN,
    }
}

/// What the manifest at `start`, a `.rom`'s first bytes, says.
pub(crate) fn package_info(start: &[u8]) -> Result<PackageInfo> {
    let mut rom = RomReader::new(start).map_err(image_error)?;
    if is_stock(rom.header()) {
        return Err(UpdateError::Image("a stock file has no manifest".into()));
    }
    package::info(&package::manifest(&mut rom)?.0)
}

/// Reads a `.rom` and, unless `pass` is [`Pass::Check`], writes the file's
/// system into the bank that is not running.  An Open Desk Phone file must
/// name `model`, unless `options.allow_other_model`.
pub(crate) fn stage(
    mtd: &mut dyn Mtd,
    running: &Running,
    model: &'static str,
    reader: impl Read,
    pass: Pass,
    options: &Options,
    phase: &mut dyn FnMut(UpdatePhase),
) -> Result<Staged> {
    let board = match std::fs::read_to_string(BOARD) {
        Ok(name) => name.trim_end_matches('\0').to_string(),
        Err(_) => BOARDS
            .iter()
            .find(|b| b.model == model)
            .map(|b| b.dtb.to_string())
            .ok_or_else(|| UpdateError::Refused(format!("no device tree for the {model}")))?,
    };
    let job = Job {
        running: running_bank(running)?,
        model,
        board: &board,
        any_model: options.allow_other_model,
        write: pass != Pass::Check,
    };
    if with_saver(|saver| saver.load(mtd, job.running)).is_ok_and(|e| on_trial(&e, job.running)) {
        return Err(UpdateError::Refused(format!(
            "slot {} is on trial, and the install would overwrite the slot to return to",
            slot_of(job.running).name()
        )));
    }
    let rom = RomReader::new(reader).map_err(image_error)?;
    with_saver(|saver| job.stage(mtd, rom, saver, phase))
}

fn running_bank(running: &Running) -> Result<Bank> {
    match running.boot {
        Boot::Bank(slot) => Ok(bank_of(slot)),
        _ => Err(UpdateError::Refused(
            "the running system is not from a bank".into(),
        )),
    }
}

struct Job<'a> {
    running: Bank,
    model: &'a str,
    /// The name of the device tree to install.
    board: &'a str,
    any_model: bool,
    write: bool,
}

impl Job<'_> {
    fn stage<R: Read>(
        &self,
        mtd: &mut dyn Mtd,
        mut rom: RomReader<R>,
        saver: &mut Saver<'_>,
        phase: &mut dyn FnMut(UpdatePhase),
    ) -> Result<Staged> {
        let to = self.running.other();
        let part = self.write.then_some(to.partition());
        let is_stock = is_stock(rom.header());
        let manifest = match is_stock {
            true => {
                if !self.any_model {
                    check_device(rom.header(), self.model)?;
                }
                None
            }
            false => {
                let manifest = package::manifest(&mut rom)?;
                let models = &manifest.0.models;
                if !self.any_model && !models.iter().any(|m| m.name == self.model) {
                    let names: Vec<_> = models.iter().map(|m| m.name.as_str()).collect();
                    return Err(UpdateError::WrongModel {
                        image: names.join(", "),
                        phone: self.model.into(),
                    });
                }
                Some(manifest)
            }
        };
        if self.write {
            saver.settle(mtd, self.running)?;
        }
        let slot = slot_of(to);
        let (version, target) = match manifest {
            Some(manifest) => {
                let written = package::read(mtd, rom, &manifest, self.board, part, phase)?;
                let target = Target::Slot {
                    slot: slots::bank(slot),
                    written,
                    loader: None,
                };
                (package::version(&manifest.0), target)
            }
            None => {
                let version = rom.header().version.to_string();
                let (len, sha256) = stock::read(mtd, rom, part, phase)?;
                let file = stock::StockFile { slot, len, sha256 };
                (version, Target::Stock(StockFile::T5x(file)))
            }
        };
        Ok(Staged {
            version,
            is_stock,
            target,
        })
    }
}

/// Selects the bank that [`stage`] wrote: on trial, or for good when
/// `staged` is stock firmware, which cannot confirm a trial.
pub(crate) fn commit(
    mtd: &mut dyn Mtd,
    running: &Running,
    staged: &Staged,
    reverify: bool,
    phase: &mut dyn FnMut(UpdatePhase),
) -> Result<Target> {
    let running = running_bank(running)?;
    if reverify {
        phase(UpdatePhase::Verifying { percent: 0 });
        let part = running.other().partition();
        match &staged.target {
            Target::Slot { written, .. } => bank::verify(mtd, part, written)?,
            Target::Stock(StockFile::T5x(f)) => stock::verify(mtd, part, f.len, f.sha256)?,
            _ => {}
        }
    }
    phase(UpdatePhase::Committing);
    with_saver(|saver| commit_with(mtd, running, staged, saver))
}

fn commit_with(
    mtd: &mut dyn Mtd,
    running: Bank,
    staged: &Staged,
    saver: &mut Saver<'_>,
) -> Result<Target> {
    let to = running.other();
    let slot = match &staged.target {
        Target::Slot { slot, .. } => *slot,
        Target::Stock(file) => file.slot().expect("a bank of stock's"),
        _ => slots::bank(slot_of(running)),
    };
    if slot != slots::bank(slot_of(to)) {
        return Err(UpdateError::Refused(
            "the image is not staged for the bank that is not running".into(),
        ));
    }
    saver.update(mtd, running, First::Copy, |env| {
        select(env, to, !staged.is_stock);
        if staged.is_stock {
            // Stock then rebuilds /config/etc from its root file system.
            env.set("NeedSync", Some("1"));
            env.set("BOOTMODE", None);
        }
    })?;
    Ok(staged.target.clone())
}

/// A phone that runs stock.
pub struct FromStock<'a> {
    /// The kernel command line, with the running bank and the hardware
    /// version.
    pub cmdline: &'a str,
    /// The directory for the copy of `userenv`, if the volume `config` is
    /// mounted.
    pub config: Option<&'a Path>,
    /// Called with an environment before the environment is written.
    pub before_save: &'a mut dyn FnMut(&UserEnv) -> Result<()>,
    /// Stock's copy of `userenv` in RAM, for when the ones in flash and in
    /// `config` are corrupt.
    pub fallback: &'a dyn Fn() -> Option<UserEnv>,
    /// Only read and check the file.
    pub dry_run: bool,
    /// The file comes through stock's FIFO, and is whole only with stock's end
    /// record.
    pub fifo: bool,
    /// Gets [`UpdatePhase::Verifying`] once the whole file was read.
    pub phase: &'a mut dyn FnMut(UpdatePhase),
}

/// Installs an Open Desk Phone `.rom`, which `reader` reads once and in
/// order, into the bank that stock does not run from, on trial.  Returns the
/// version.  The file may lack the block that stock's updater takes out.
pub fn install_from_stock(
    mtd: &mut dyn Mtd,
    reader: impl Read,
    phone: FromStock<'_>,
) -> Result<String> {
    let running = Bank::running(phone.cmdline).ok_or_else(|| {
        UpdateError::Layout("the kernel command line names no running bank".into())
    })?;
    let hwversion = phone
        .cmdline
        .split_ascii_whitespace()
        .find_map(|w| w.strip_prefix("hwversion="))
        .unwrap_or_default();
    let board = odp_t5x_boot::board(hwversion).map_err(|e| UpdateError::Layout(e.to_string()))?;
    log::info!("a {} that runs from {}", board.model, running.partition());
    let rom = RomReader::new(reader).map_err(image_error)?;
    let rom = match phone.fifo {
        true => rom.until_end_record(),
        false => rom.allow_missing_blocks(),
    };
    if is_stock(rom.header()) {
        return Err(UpdateError::Image("not an Open Desk Phone file".into()));
    }
    let job = Job {
        running,
        model: board.model,
        board: board.dtb,
        any_model: true,
        write: !phone.dry_run,
    };
    let mut saver = Saver {
        config: phone.config,
        before_save: phone.before_save,
        fallback: phone.fallback,
    };
    let staged = job.stage(mtd, rom, &mut saver, phone.phase)?;
    if !phone.dry_run {
        (phone.phase)(UpdatePhase::Committing);
        commit_with(mtd, running, &staged, &mut saver)?;
    }
    Ok(staged.version)
}
