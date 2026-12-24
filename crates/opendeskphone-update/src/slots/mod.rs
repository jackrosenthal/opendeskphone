//! Kernel slots A and B under an Open Desk Phone loader, on each family
//! that has them ([`SlotFamily`]).  The main firmware, DPMA, and the
//! recovery systems call these items; FirmwareService's banks A and B are
//! slots A and B.  [`crate::Updater`] installs OTA packages into a slot
//! through the family's platform: [`crate::edge_b`] or [`crate::vvx`].
//! The Yealink T5 series ([`crate::t5x`]) keeps stock's loader, and has a
//! boot state and file format of its own behind the same functions.
//!
//! The boot state is the same on every other family: the U-Boot redundant
//! environment in `bootenv` (`odp-boot-slots`), under the same partition
//! and volume names.

mod boot;
pub(crate) mod host;
pub(crate) mod package;
mod recovery;
pub(crate) mod state;
pub(crate) mod ubi;

use odp_boot_slots::Env;
use odp_boot_slots::image::Ram;
use opendeskphone_hal::Mtd;
use opendeskphone_state::{Bank, Family, Model};
use semver::Version;

pub use boot::{Boot, NVMEM_DEVICES, Running, loader_log};
pub use host::{LoaderHost, ProcessHost};
pub use odp_boot_slots::policy::{self, Slot};
pub use package::{CarriedLoader, PackageInfo, SlotImage, Written};
pub use recovery::refresh_recovery;
pub use state::{SlotStatus, Status, confirm, repair, request_recovery, seed_state};

use crate::error::{Result, UpdateError};
use state::BootState;

/// How a platform's `stage` reads its bytes, and whether it writes them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pass {
    /// Checks the bytes and writes nothing.
    Check,
    /// Writes bytes that a [`Pass::Check`] passed.
    Checked,
    /// Writes bytes that are read only once.
    Once,
}

/// The families with a firmware slot A and B.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlotFamily {
    /// The Poly Edge B series, under `edge-b-boot0`.
    EdgeB,
    /// The Polycom VVX series, under `vvx-boot0`.
    Vvx,
    /// The Yealink T5 series, under stock's U-Boot.
    T5x,
}

impl SlotFamily {
    pub fn of(model: Model) -> Option<SlotFamily> {
        match model.family() {
            Family::EdgeB => Some(SlotFamily::EdgeB),
            Family::Vvx => Some(SlotFamily::Vvx),
            Family::T5x => Some(SlotFamily::T5x),
            Family::Old | Family::New | Family::Touch | Family::Ata => None,
        }
    }
}

/// How the loader started the running kernel: `None` on a model without
/// slots, and when the kernel command line does not name a slot.
pub fn running(model: Model, cmdline: &str) -> Option<Running> {
    match SlotFamily::of(model)? {
        SlotFamily::EdgeB | SlotFamily::Vvx => Running::from_cmdline(cmdline),
        SlotFamily::T5x => crate::t5x::running(cmdline),
    }
}

/// The boot state, the slots as the loader checks them, and what the
/// loader starts next.
pub fn status(model: Model, mtd: &mut dyn Mtd) -> Result<Status> {
    family_status(no_slots(model)?, mtd)
}

pub(crate) fn family_status(family: SlotFamily, mtd: &mut dyn Mtd) -> Result<Status> {
    match family {
        SlotFamily::EdgeB => state::status(mtd, &crate::edge_b::EdgeB.layout().ram),
        SlotFamily::Vvx => {
            let mut st = state::status(mtd, &odp_vvx_boot::ram::RAM)?;
            st.loader = Some(crate::vvx::flash_loader(mtd)?);
            Ok(st)
        }
        SlotFamily::T5x => crate::t5x::status(mtd),
    }
}

fn no_slots(model: Model) -> Result<SlotFamily> {
    SlotFamily::of(model)
        .ok_or_else(|| UpdateError::Refused(format!("the {model} has no kernel slots")))
}

/// The loader in flash, on a family with one copy of the loader.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlashLoader {
    /// The block that holds the loader.
    pub block: u32,
    /// The Open Desk Phone loader's version; `None` for another loader,
    /// such as stock U-Boot, or a damaged one.
    pub version: Option<Version>,
}

/// What the manifest at `start`, the first bytes of a firmware package for
/// `model`, says for a board of `variant`, such as
/// [`crate::vvx::variant`]'s; an error unless `start` holds a whole firmware
/// package manifest.
pub fn package_info(model: Model, start: &[u8], variant: &str) -> Result<PackageInfo> {
    match no_slots(model)? {
        SlotFamily::EdgeB | SlotFamily::Vvx => package::info(start, variant),
        SlotFamily::T5x => crate::t5x::package_info(start),
    }
}

/// The firmware in the running slot, read from flash; refused unless a
/// slot runs.
pub fn running_image(mtd: &mut dyn Mtd, running: &Running) -> Result<SlotImage> {
    if let Boot::Bank(slot) = running.boot {
        return crate::t5x::running_image(mtd, slot);
    }
    let slot = running
        .boot
        .slot()
        .ok_or_else(|| UpdateError::Refused("the running system is not from a slot".into()))?;
    package::slot_image(mtd, slot)
}

/// Gives up the running slot: boots the other slot, confirmed, at the next
/// restart.  Refused unless a slot runs and the other slot holds firmware.
pub fn roll_back(mtd: &mut dyn Mtd, running: &Running) -> Result<Slot> {
    if let Boot::Bank(slot) = running.boot {
        return crate::t5x::roll_back(mtd, slot);
    }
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

pub(crate) const BOOTENV: &str = "bootenv";
pub(crate) const RECOVERY: &str = "recovery";
pub(crate) const UBI: &str = "ubi";

pub(crate) const fn rootfs(slot: Slot) -> &'static str {
    match slot {
        Slot::A => "rootfs_a",
        Slot::B => "rootfs_b",
    }
}

/// Whether two names are the same, at compile time.
pub(crate) const fn same(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// What a family's flash holds for an install.
pub(crate) struct Layout {
    /// Where the loader starts kernels, for the uImage checks.
    pub ram: Ram,
    /// `rootfs_a`, `rootfs_b`, then the data volume, in id order.
    pub volumes: [Volume; 3],
    /// The largest image for a kernel partition, below the partition's
    /// good blocks; `None` for no other limit.
    pub kernel_max: Option<u64>,
    /// As `kernel_max`, for `recovery`.
    pub recovery_max: Option<u64>,
    pub loader_max: u64,
}

impl Layout {
    pub fn rootfs(&self, slot: Slot) -> Volume {
        self.volumes[slot as usize]
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Volume {
    pub id: u32,
    pub name: &'static str,
    /// `None` for every block the other volumes leave.
    pub bytes: Option<u64>,
    pub is_static: bool,
}

/// When a firmware package's loader goes into flash.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LoaderState {
    /// At the commit, after the slot reads back and before the boot state.
    AtCommit,
    /// As the loader arrives, before any write of the slot or UBI; a
    /// package without a loader is refused.
    First,
    /// Never: the running system leaves the loader in flash as is.
    Never,
}

/// What the installation flow needs from a family, beyond the layout.
pub(crate) trait Platform: Sync {
    fn layout(&self) -> &'static Layout;

    /// Readies the flash for the first write of a package, which may need
    /// `host`; with `dry_run`, only refuses.
    fn settle(
        &self,
        mtd: &mut dyn Mtd,
        host: Option<&mut (dyn LoaderHost + '_)>,
        dry_run: bool,
    ) -> Result<()>;

    /// When a firmware package's loader goes into flash, with `running` on
    /// the phone; refused when no package may install.
    fn loader_state(&self, mtd: &mut dyn Mtd, running: &Running, env: &Env) -> Result<LoaderState>;

    /// Whether the boot code loads `loader` already.
    fn in_use(&self, mtd: &mut dyn Mtd, loader: &[u8]) -> Result<bool>;

    /// Refuses `loader` unless [`Platform::write`] would write the loader.
    fn plan(&self, mtd: &mut dyn Mtd, env: &Env, loader: &[u8]) -> Result<()>;

    /// Writes `loader` where the boot code loads the loader from.
    fn write(&self, mtd: &mut dyn Mtd, loader: &[u8], host: &mut dyn LoaderHost) -> Result<()>;

    /// Writes a firmware package's `loader` unless the boot code loads the
    /// loader already.
    fn install(
        &self,
        mtd: &mut dyn Mtd,
        loader: &[u8],
        host: &mut dyn LoaderHost,
    ) -> Result<CarriedLoader> {
        if self.in_use(mtd, loader)? {
            return Ok(CarriedLoader::Current);
        }
        self.write(mtd, loader, host)?;
        Ok(CarriedLoader::Written)
    }
}
