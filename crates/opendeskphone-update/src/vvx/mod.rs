//! The Polycom VVX series: OTA packages into kernel slot A or B, and the
//! loader, `vvx-boot0`, in the first good block of `loader`
//! (`odp-vvx-boot`).  [`crate::Updater`] takes this path on a VVX model, as
//! on the Edge B ([`crate::edge_b`]), except for the loader:
//!
//! | Running system | Block holds an ODP loader | Block holds another loader |
//! | --- | --- | --- |
//! | A confirmed slot, or recovery | The package's loader at the commit, after the slot reads back and before the boot state | The package's loader first, before any write of the slot or UBI; a package without a loader is refused |
//! | An XMODEM boot | The loader in flash stays | Refused |
//!
//! A slot on trial installs no package, and a dry run leaves the loader as
//! is.  A loader package installs only from a confirmed slot.  Stock
//! firmware files (`.sip.ld`) are refused.

mod loader;
#[cfg(test)]
mod tests;

use std::io::Read;

use odp_boot_slots::{Env, Slot};
use odp_vvx_boot::bootblock::BOOT_IMAGE_MAX;
use odp_vvx_boot::hwdesc::{self, Board, HwDesc};
use odp_vvx_boot::layout::{self as flash, BLOCK, LAYOUTS, LOADER, NAND_128M, NAND_256M, PAGE};
use odp_vvx_boot::ram::RAM;
use odp_vvx_boot::stock::{self, Element};
use opendeskphone_hal::Mtd;
use opendeskphone_state::UpdatePhase;

use crate::error::{Result, UpdateError};
use crate::install::{Options, Staged};
use crate::slots::{
    self, Boot, FlashLoader, Layout, LoaderHost, LoaderState, Pass, Platform, Running, Volume,
    package, same,
};

/// A VVX of one flash layout.
pub(crate) struct Vvx {
    flash: &'static flash::Layout,
    layout: &'static Layout,
}

const fn volume(v: flash::Volume) -> Volume {
    Volume {
        id: v.id,
        name: v.name,
        bytes: v.bytes(),
        is_static: v.is_static,
    }
}

const fn layout(l: &flash::Layout) -> Layout {
    let [a, b, data] = l.volumes();
    Layout {
        ram: RAM,
        volumes: [volume(a), volume(b), volume(data)],
        kernel_max: Some(l.image_max() as u64),
        recovery_max: Some(l.recovery_image_max() as u64),
        loader_max: BOOT_IMAGE_MAX as u64,
    }
}

const fn names(l: &flash::Layout) -> bool {
    same(l.bootenv.name, slots::BOOTENV)
        && same(l.recovery.name, slots::RECOVERY)
        && same(l.ubi.name, slots::UBI)
        && same(l.kernel_a.name, Slot::A.kernel_name())
        && same(l.kernel_b.name, Slot::B.kernel_name())
        && same(l.rootfs(Slot::A).name, slots::rootfs(Slot::A))
        && same(l.rootfs(Slot::B).name, slots::rootfs(Slot::B))
}

static PLATFORMS: [Vvx; 2] = [
    Vvx {
        flash: &NAND_256M,
        layout: &const { layout(&NAND_256M) },
    },
    Vvx {
        flash: &NAND_128M,
        layout: &const { layout(&NAND_128M) },
    },
];

const _: () = {
    let mut i = 0;
    while i < LAYOUTS.len() {
        assert!(names(LAYOUTS[i]));
        i += 1;
    }
};

/// The platform of the model packages name `model`, by the model's flash
/// layout.
pub(crate) fn platform(model: &str) -> Result<&'static Vvx> {
    let layout = Board::named(model)
        .ok_or_else(|| UpdateError::Refused(format!("the {model} is no VVX")))?
        .layout;
    Ok(PLATFORMS
        .iter()
        .find(|p| p.flash == layout)
        .expect("a platform for each layout"))
}

impl Platform for Vvx {
    fn layout(&self) -> &'static Layout {
        self.layout
    }

    fn settle(
        &self,
        _: &mut dyn Mtd,
        _: Option<&mut (dyn LoaderHost + '_)>,
        _: bool,
    ) -> Result<()> {
        Ok(())
    }

    fn loader_state(&self, mtd: &mut dyn Mtd, running: &Running, env: &Env) -> Result<LoaderState> {
        let odp = loader::state(mtd)?.version.is_some();
        let writes = running.boot == Boot::Recovery || running.confirmed(env);
        match (odp, writes) {
            (true, true) => Ok(LoaderState::AtCommit),
            (true, false) => Ok(LoaderState::Never),
            (false, true) => Ok(LoaderState::First),
            (false, false) => Err(UpdateError::Refused(
                "the loader's block holds no Open Desk Phone loader, which only the recovery \
                 system or a confirmed slot writes"
                    .into(),
            )),
        }
    }

    fn in_use(&self, mtd: &mut dyn Mtd, loader: &[u8]) -> Result<bool> {
        loader::in_use(mtd, loader)
    }

    fn plan(&self, mtd: &mut dyn Mtd, env: &Env, loader: &[u8]) -> Result<()> {
        loader::plan(mtd, env, loader).map(drop)
    }

    fn write(&self, mtd: &mut dyn Mtd, loader: &[u8], host: &mut dyn LoaderHost) -> Result<()> {
        loader::write(mtd, loader, host)
    }
}

/// The loader in the loader's block, which the recovery system's beacon
/// reports as `bootblock=odp` or `bootblock=other`.
pub fn flash_loader(mtd: &mut dyn Mtd) -> Result<FlashLoader> {
    loader::state(mtd)
}

/// The hardware descriptor, from the `loader` and `factory` partitions,
/// whose blocks [`hwdesc::find`] counts from the start of the flash.  The
/// size of `factory`, which the loader sets by the chip's size, gives the
/// layout.
pub fn read_hwdesc(mtd: &mut dyn Mtd) -> Option<HwDesc> {
    let block = u64::from(BLOCK);
    let mut loader = mtd.open(LOADER.name).ok()?;
    let mut factory = mtd.open(NAND_256M.factory.name).ok()?;
    let size = factory.info().size;
    let layout = LAYOUTS
        .into_iter()
        .find(|l| u64::from(l.factory.size) == size)?;
    let (loader_first, factory_first) = (LOADER.offset / BLOCK, layout.factory.offset / BLOCK);
    // A block whose mark cannot be read counts as bad.
    let bad: Vec<bool> = (0..layout.hwdesc_search.end)
        .map(
            |b| match (b.checked_sub(factory_first), b.checked_sub(loader_first)) {
                (Some(i), _) => factory.is_bad(u64::from(i) * block).unwrap_or(true),
                (None, Some(i)) => loader.is_bad(u64::from(i) * block).unwrap_or(true),
                (None, None) => true,
            },
        )
        .collect();
    hwdesc::find(
        layout,
        |b| {
            let mut page = [0; PAGE as usize];
            let offset = u64::from(b.checked_sub(factory_first)?) * block;
            factory.read(offset, &mut page).ok()?;
            Some(page)
        },
        |b| bad.get(b as usize).copied().unwrap_or(true),
    )
    .map(|(_, desc)| desc)
}

/// The variant of the phone's board, which picks among a package's images:
/// empty unless the hardware descriptor names a board with one.
pub fn variant(mtd: &mut dyn Mtd) -> &'static str {
    read_hwdesc(mtd)
        .and_then(|d| hwdesc::board(&d.part, &d.revision))
        .map_or("", |b| b.variant)
}

/// Whether `start`, a file's first bytes, begins as a stock firmware file:
/// a `.sip.ld` element header whose checksum holds.
pub fn is_stock_file(start: &[u8]) -> bool {
    Element::parse(start).is_ok_and(|e| e.checksum().is_some())
}

/// Reads a package and, unless `pass` is [`Pass::Check`], puts a firmware
/// package's images in their slot, those of the board's variant among
/// them.  The package must name the model of the phone's hardware
/// descriptor, unless `options.allow_other_model`, which also takes
/// `model`, the running firmware's, for a descriptor that names no model.
#[allow(clippy::too_many_arguments)]
pub(crate) fn stage(
    mtd: &mut dyn Mtd,
    running: &Running,
    model: &'static str,
    mut reader: impl Read,
    pass: Pass,
    options: &Options,
    host: Option<&mut (dyn LoaderHost + '_)>,
    phase: &mut dyn FnMut(UpdatePhase),
) -> Result<Staged> {
    let mut start = Vec::with_capacity(stock::HEADER_MAX);
    (&mut reader)
        .take(stock::HEADER_MAX as u64)
        .read_to_end(&mut start)?;
    if is_stock_file(&start) {
        return Err(UpdateError::Refused(
            "a stock VVX firmware file (.sip.ld) does not install on Open Desk Phone".into(),
        ));
    }
    let (phone, variant) = match read_hwdesc(mtd).and_then(|d| hwdesc::board(&d.part, &d.revision))
    {
        Some(board) => (board.name, board.variant),
        None if options.allow_other_model => (model, ""),
        None => {
            return Err(UpdateError::Refused(
                "the hardware descriptor names no VVX model to check the package against".into(),
            ));
        }
    };
    package::stage(
        platform(model)?,
        mtd,
        running,
        phone,
        variant,
        start.as_slice().chain(reader),
        pass != Pass::Check,
        options,
        host,
        phase,
    )
}
