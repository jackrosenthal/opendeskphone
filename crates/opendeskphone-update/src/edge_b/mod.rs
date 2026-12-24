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

mod chip;
mod loader;
pub(crate) mod stock;
#[cfg(test)]
mod tests;
mod ubi;

use std::io::Read;

use odp_edge_b_boot::layout::{
    BLOCK, BOOTENV, DATA, KERNEL_A, KERNEL_B, RECOVERY, ROOTFS_A, ROOTFS_B, UBI,
};
use odp_edge_b_boot::mtd0::Block0;
use odp_edge_b_boot::{Env, image};
pub use odp_edge_b_boot::{Slot, policy};
use odp_edge_b_stock::{file as stockfw, raw, repair as mtd0_repair};
pub use odp_edge_b_stock::{file::StockInfo, repair::Repaired};
use opendeskphone_hal::Mtd;
use opendeskphone_state::{Family, Model, UpdatePhase};

pub use crate::slots::{
    Boot, CarriedLoader, LoaderHost, NVMEM_DEVICES, PackageInfo, ProcessHost, Running, SlotImage,
    SlotStatus, Status, Written, bank, confirm, loader_log, package_info, recovery_dry_run, repair,
    request_recovery, roll_back, running_image, seed_state, slot,
};
use chip::Chip;
pub use loader::write_loader;
pub(crate) use stock::System as StockSystem;

use crate::error::Result;
// The tests' `use super::*` takes these.
use crate::install::{Options, Staged, StockFile, Target};
pub(crate) use crate::slots::Pass;
use crate::slots::{self, Layout, LoaderState, Platform, Volume, package, same, state};
#[cfg(test)]
use {crate::error::UpdateError, opendeskphone_state::Bank};

/// The Edge B as a [`Platform`]: a block 0 settled first, and two loader
/// copies in mtd0.
pub(crate) struct EdgeB;

const fn volume(v: odp_edge_b_boot::layout::Volume) -> Volume {
    Volume {
        id: v.id,
        name: v.name,
        bytes: v.bytes(),
        is_static: v.is_static,
    }
}

pub(crate) static LAYOUT: Layout = Layout {
    ram: image::RAM,
    volumes: [volume(ROOTFS_A), volume(ROOTFS_B), volume(DATA)],
    kernel_max: None,
    recovery_max: None,
    loader_max: BLOCK as u64,
};

const _: () = assert!(
    same(BOOTENV.name, slots::BOOTENV)
        && same(RECOVERY.name, slots::RECOVERY)
        && same(UBI.name, slots::UBI)
        && same(KERNEL_A.name, Slot::A.kernel_name())
        && same(KERNEL_B.name, Slot::B.kernel_name())
        && same(ROOTFS_A.name, slots::rootfs(Slot::A))
        && same(ROOTFS_B.name, slots::rootfs(Slot::B))
);

impl Platform for EdgeB {
    fn layout(&self) -> &'static Layout {
        &LAYOUT
    }

    fn settle(
        &self,
        mtd: &mut dyn Mtd,
        host: Option<&mut (dyn LoaderHost + '_)>,
        dry_run: bool,
    ) -> Result<()> {
        Ok(mtd0_repair::settle(&mut Chip::open(mtd, host)?, dry_run)?)
    }

    /// Every install writes the package's loader at the commit, whatever
    /// system runs: a cut write leaves the boot code loading the old or the
    /// new copy, and the repair at the next start finishes the switch.
    fn loader_state(&self, _: &mut dyn Mtd, _: &Running, _: &Env) -> Result<LoaderState> {
        Ok(LoaderState::AtCommit)
    }

    fn in_use(&self, mtd: &mut dyn Mtd, loader: &[u8]) -> Result<bool> {
        loader::in_use(mtd, loader)
    }

    fn plan(&self, mtd: &mut dyn Mtd, env: &Env, loader: &[u8]) -> Result<()> {
        loader::plan(mtd, env, loader).map(drop)
    }

    fn write(&self, mtd: &mut dyn Mtd, loader: &[u8], host: &mut dyn LoaderHost) -> Result<()> {
        write_loader(mtd, loader, host)
    }
}

/// How the loader started the running kernel, on an Edge B model: `None` on
/// any other model, and when the kernel command line has no loader
/// arguments.
pub fn running(model: Model, cmdline: &str) -> Option<Running> {
    match model.family() {
        Family::EdgeB => Running::from_cmdline(cmdline),
        _ => None,
    }
}

/// The boot state and the slots as `edge-b-boot0` checks them.
pub fn status(mtd: &mut dyn Mtd) -> Result<Status> {
    slots::family_status(slots::SlotFamily::EdgeB, mtd)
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
    package::stage(
        &EdgeB,
        mtd,
        running,
        model.name(),
        "",
        reader,
        pass != Pass::Check,
        options,
        host,
        phase,
    )
}

/// Whether `start`, a file's first bytes, begins as an Edge B stock
/// firmware file.
pub fn is_stock_file(start: &[u8]) -> bool {
    stockfw::is_stock(start)
}

/// What the header at `start`, a stock firmware file's first bytes, says;
/// an error unless `start` holds a whole header that passes its checks.
pub fn stock_info(start: &[u8]) -> Result<StockInfo> {
    Ok(stockfw::info(start)?)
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
        target: Target::Stock(StockFile::EdgeB(s.file)),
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
    host: Option<&mut (dyn LoaderHost + '_)>,
    phase: &mut dyn FnMut(UpdatePhase),
) -> Result<Target> {
    if let Target::Stock(StockFile::EdgeB(file)) = target {
        stock::commit(mtd, running, file, reverify, host, phase)?;
        return Ok(target.clone());
    }
    package::commit(&EdgeB, mtd, running, version, target, reverify, host, phase)
}

/// What block 0 holds, as the boot ROM reads the block.
pub fn block0(mtd: &mut dyn Mtd) -> Result<Block0> {
    Ok(raw::snapshot(&mut Chip::open(mtd, None)?)?.block0())
}

/// Finishes the mtd0 write sequence that the `odp_mtd0` record names.
pub fn repair_mtd0(mtd: &mut dyn Mtd, host: &mut dyn LoaderHost) -> Result<Repaired> {
    Ok(mtd0_repair::repair_mtd0(&mut Chip::open(mtd, Some(host))?)?)
}
