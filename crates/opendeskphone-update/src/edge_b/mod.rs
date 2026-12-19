//! The Poly Edge B series: OTA packages into kernel slot A or B, loader
//! packages into the loader copy not in use, and the boot state that
//! `edge-b-boot0` reads from `bootenv` (`odp-edge-b-boot`).
//! [`crate::Updater`] takes this path on an Edge B model, and refuses to
//! update an Edge B whose kernel the loader did not start ([`running`]);
//! FirmwareService's banks A and B are slots A and B.
//!
//! A firmware package, and the state the loader sees after each step:
//!
//! | Step | Action | If power is cut |
//! | --- | --- | --- |
//! | 1 | Check the manifest: the model, every target, every size, and `min_loader`, against the package's loader when it carries one; from a slot, refuse while `odp_slot` is on trial; settle block 0 under a remaining `return` or `flip` record, and refuse unless the boot code loads a loader copy; from recovery or an XMODEM boot, attach `ubi`, formatting it unless it holds the layout's volumes | The running slot boots; the `flip` repair finishes a cut write of block 0 |
//! | 2 | Pick slot t | The running slot boots |
//! | 3 | Check each image as it arrives.  Before the first write to `kernel_t` or `rootfs_t`, save `odp_<t>=`.  Write the kernel to `kernel_t`, the root file system to volume `rootfs_t` in one volume update, and `recovery` from a confirmed slot when its bytes differ; check the package's loader against mtd0 unless the boot code loads it already | The running slot boots |
//! | 4 | Read each image back and compare its SHA-256 | The running slot boots |
//! | 5 | Write the package's loader into the copy not in use, and switch copies ([`write_loader`]) | The running slot boots, under the old or the new loader |
//! | 6 | Save `odp_<t>=<version>`, `odp_slot=t`, `upgrade_available=1`, and `bootcount=0` | Slot t boots on trial |
//!
//! [`confirm`] ends the trial once Open Desk Phone is healthy; the loader
//! rolls back a trial that does not confirm.  A dry run
//! ([`crate::install::Options::dry_run`]) leaves out the root file system,
//! UBI, and the loader.  Phones skip a package's migration program.

mod boot;
mod loader;
mod package;
mod raw;
mod repair;
mod restore;
mod state;
mod stock;
mod stock_ubi;
pub(crate) mod stockfw;
#[cfg(test)]
mod tests;
mod ubi;
mod ubootenv;

use std::io::Read;

use odp_edge_b_boot::layout::{BLOCK, PAGE};
use odp_edge_b_boot::mtd0::Block0;
use odp_edge_b_boot::scan::{RAW, Snapshot};
pub use odp_edge_b_boot::{Slot, policy};
use opendeskphone_hal::Mtd;
use opendeskphone_state::{Bank, Family, Model, UpdatePhase};
use semver::Version;

pub use boot::{Boot, NVMEM_DEVICES, Running, loader_log};
pub use loader::{LoaderHost, ProcessHost, write_loader};
pub use package::{CarriedLoader, PackageInfo, SlotImage, Written};
pub use repair::{Repaired, repair_mtd0};
pub use state::{SlotStatus, Status, confirm, repair, request_recovery, seed_state, status};
pub use stock::StockFile;
pub(crate) use stock::System as StockSystem;
pub use stockfw::StockInfo;

use crate::error::{Result, UpdateError};
use crate::install::{Options, Staged, Target};
use package::Package;
use state::BootState;

/// How the loader started the running kernel, on an Edge B model: `None` on
/// any other model, and when the kernel command line has no loader
/// arguments.
pub fn running(model: Model, cmdline: &str) -> Option<Running> {
    match model.family() {
        Family::EdgeB => Running::from_cmdline(cmdline),
        _ => None,
    }
}

/// Whether the recovery runs dry: `odp.recovery=dry-run` is a word of the
/// kernel command line, or of `odp_args` in the boot state, which the
/// loader passes only to a slot's kernel.
pub fn recovery_dry_run(mtd: &mut dyn Mtd, cmdline: &str) -> bool {
    const FLAG: &str = "odp.recovery=dry-run";
    cmdline.split_ascii_whitespace().any(|w| w == FLAG)
        || BootState::open(mtd).is_ok_and(|s| {
            s.env()
                .get("odp_args")
                .unwrap_or_default()
                .split(u8::is_ascii_whitespace)
                .any(|w| w == FLAG.as_bytes())
        })
}

pub const fn bank(slot: Slot) -> Bank {
    match slot {
        Slot::A => Bank::A,
        Slot::B => Bank::B,
    }
}

pub const fn slot(bank: Bank) -> Slot {
    match bank {
        Bank::A => Slot::A,
        Bank::B => Slot::B,
    }
}

/// What the manifest at `start`, a firmware package's first bytes, says;
/// an error unless `start` holds a whole firmware package manifest.
pub fn package_info(start: &[u8]) -> Result<PackageInfo> {
    package::info(start)
}

/// The firmware in the running slot, read from flash; refused unless a
/// slot runs.
pub fn running_image(mtd: &mut dyn Mtd, running: &Running) -> Result<SlotImage> {
    let slot = running
        .boot
        .slot()
        .ok_or_else(|| UpdateError::Refused("the running system is not from a slot".into()))?;
    package::slot_image(mtd, slot)
}

/// How [`stage`] reads its bytes, and whether it writes them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pass {
    /// Checks the bytes and writes nothing.
    Check,
    /// Writes bytes that a [`Pass::Check`] passed.
    Checked,
    /// Writes bytes that are read only once.
    Once,
}

/// Reads a package and, unless `pass` is [`Pass::Check`], puts a firmware
/// package's images in their slot (steps 1 to 4), all but the root file
/// system with `options.dry_run`, and keeps its loader for [`commit`].  A
/// stock firmware file stages for the return to stock instead ([`stock`]).
#[allow(clippy::too_many_arguments)]
pub(crate) fn stage(
    mtd: &mut dyn Mtd,
    running: &Running,
    model: Model,
    mut reader: impl Read,
    pass: Pass,
    options: &Options,
    sys: &StockSystem,
    host: Option<&mut (dyn LoaderHost + '_)>,
    phase: &mut dyn FnMut(UpdatePhase),
) -> Result<Staged> {
    let mut start = Vec::with_capacity(stockfw::MAGIC.len());
    (&mut reader)
        .take(stockfw::MAGIC.len() as u64)
        .read_to_end(&mut start)?;
    let reader = start.as_slice().chain(reader);
    if stockfw::is_stock(&start) {
        let s = stock::stage(mtd, running, model, reader, pass, options, sys, phase)?;
        return Ok(stock_staged(s));
    }
    let (version, target) = match package::read(
        mtd,
        running,
        model.name(),
        reader,
        pass != Pass::Check,
        options,
        host,
        phase,
    )? {
        Package::Firmware {
            slot,
            version,
            written,
            loader,
        } => (
            version,
            Target::Slot {
                slot: bank(slot),
                written,
                loader,
            },
        ),
        Package::Loader { version, loader } => {
            let env = BootState::open(mtd)?.env();
            loader::prepare(mtd, running, &env, &version, &loader)?;
            (version.to_string(), Target::Loader { loader })
        }
    };
    Ok(Staged {
        version,
        is_stock: false,
        target,
    })
}

/// Whether `start`, a file's first bytes, begins as an Edge B stock
/// firmware file.
pub fn is_stock_file(start: &[u8]) -> bool {
    stockfw::is_stock(start)
}

/// What the header at `start`, a stock firmware file's first bytes, says;
/// an error unless `start` holds a whole header that passes its checks.
pub fn stock_info(start: &[u8]) -> Result<StockInfo> {
    stockfw::info(start)
}

/// In recovery, takes the stock firmware file a slot staged into memory,
/// for [`commit`], and removes the file's variable; `Ok(None)` when no slot
/// staged one.
pub(crate) fn take_staged(
    mtd: &mut dyn Mtd,
    model: Model,
    options: &Options,
    sys: &StockSystem,
    phase: &mut dyn FnMut(UpdatePhase),
) -> Result<Option<Staged>> {
    Ok(stock::take_staged(mtd, model, options, sys, phase)?.map(stock_staged))
}

fn stock_staged(s: stock::Staged) -> Staged {
    Staged {
        version: s.version,
        is_stock: true,
        target: Target::Stock(s.file),
    }
}

/// Commits what [`stage`] wrote (steps 5 and 6), or writes a loader
/// package's loader, or commits a stock firmware file ([`stock`]).  With
/// `reverify`, a slot is read back once more first.  Returns `target` as
/// committed.
#[allow(clippy::too_many_arguments)]
pub(crate) fn commit(
    mtd: &mut dyn Mtd,
    running: &Running,
    version: &str,
    target: &Target,
    reverify: bool,
    sys: &StockSystem,
    host: Option<&mut (dyn LoaderHost + '_)>,
    phase: &mut dyn FnMut(UpdatePhase),
) -> Result<Target> {
    if let Target::Stock(file) = target {
        stock::commit(mtd, running, file, reverify, sys, host, phase)?;
        return Ok(target.clone());
    }
    let env = BootState::open(mtd)?.env();
    match target {
        Target::Slot {
            slot: bank,
            written,
            loader,
        } => {
            let slot = slot(*bank);
            if running.boot.slot() == Some(slot) {
                return Err(UpdateError::Refused(format!(
                    "slot {} holds the running system",
                    slot.name()
                )));
            }
            if package::target(running, &env)? != slot || policy::version(&env, slot).is_some() {
                return Err(UpdateError::Refused(format!(
                    "the boot state changed since slot {} was written; upload the package again",
                    slot.name()
                )));
            }
            if reverify {
                package::verify(mtd, written, phase)?;
            }
            phase(UpdatePhase::Committing);
            let loader = match loader {
                Some(CarriedLoader::Pending(l)) => {
                    let host = host.ok_or_else(|| {
                        UpdateError::Refused(
                            "writing the package's loader needs the watchdog's feeder".into(),
                        )
                    })?;
                    Some(loader::install_carried(mtd, l, host)?)
                }
                l => l.clone(),
            };
            // The loader's write saves the boot state.
            let mut state = BootState::open(mtd)?;
            let mut env = state.env();
            policy::install(&mut env, slot, version.as_bytes())
                .map_err(|e| UpdateError::Layout(e.to_string()))?;
            state.save(&env)?;
            log::info!(
                "firmware update: slot {} holds {version} and boots on trial next",
                slot.name()
            );
            Ok(Target::Slot {
                slot: *bank,
                written: written.clone(),
                loader,
            })
        }
        Target::Loader { loader } => {
            let host = host.ok_or_else(|| {
                UpdateError::Refused("a loader write needs the watchdog's feeder".into())
            })?;
            let version = Version::parse(version)
                .map_err(|e| UpdateError::Image(format!("loader version {version}: {e}")))?;
            let prepared = loader::prepare(mtd, running, &env, &version, loader)?;
            phase(UpdatePhase::Committing);
            loader::write(mtd, &prepared, host)?;
            Ok(target.clone())
        }
        _ => Err(UpdateError::Refused(
            "the image is not staged for this phone".into(),
        )),
    }
}

/// What block 0 holds, as the boot ROM reads the block.
pub fn block0(mtd: &mut dyn Mtd) -> Result<Block0> {
    let mut part = raw::open(mtd)?;
    let mut data = vec![0; (BLOCK / PAGE) as usize * RAW];
    part.read_raw(0, &mut data)?;
    Ok(Snapshot::from_raw(&data).block0())
}

/// Gives up the running slot: boots the other slot, confirmed, at the next
/// restart.  Refused unless a slot runs and the other slot holds firmware.
pub fn roll_back(mtd: &mut dyn Mtd, running: &Running) -> Result<Slot> {
    let from = running
        .boot
        .slot()
        .ok_or_else(|| UpdateError::Refused("the running system is not from a slot".into()))?;
    let mut state = BootState::open(mtd)?;
    let mut env = state.env();
    if policy::version(&env, from.other()).is_none() {
        return Err(UpdateError::Refused(format!(
            "slot {} holds no firmware",
            from.other().name()
        )));
    }
    let to = policy::roll_back(&mut env, from);
    state.save(&env)?;
    Ok(to)
}
