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
//! is.  A loader package installs only from a confirmed slot.
//!
//! While a stock slot passes the stock check, `vvx-boot0` boots stock
//! ([`odp_vvx_boot::stock::check`]).  So an installation erases the first
//! sector of each such slot before any write when the loader's block
//! holds an ODP loader, and right after the loader write otherwise.
//!
//! A stock firmware file returns the phone to stock ([`stock`]).

mod chip;
mod ffs0;
mod loader;
mod restore;
mod sip;
pub(crate) mod stock;
#[cfg(test)]
mod tests;

use std::io::Read;

use odp_boot_slots::{Env, Slot};
use odp_vvx_boot::bootblock::BOOT_IMAGE_MAX;
use odp_vvx_boot::hwdesc::{self, Board, HwDesc};
use odp_vvx_boot::layout::{self as flash, BLOCK, LAYOUTS, LOADER, NAND_128M, NAND_256M, PAGE};
use odp_vvx_boot::ram::RAM;
use odp_vvx_boot::stock as stock_flash;
use opendeskphone_hal::Mtd;
use opendeskphone_state::UpdatePhase;

pub use sip::is_stock_file;

use crate::edge_b::StockSystem;
use crate::error::{Result, UpdateError};
use crate::install::{Options, Staged, StockFile, Target};
use crate::slots::{
    self, Boot, CarriedLoader, FlashLoader, Layout, LoaderHost, LoaderState, Pass, Platform,
    Running, Volume, package, same,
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
        mtd: &mut dyn Mtd,
        _: Option<&mut (dyn LoaderHost + '_)>,
        dry_run: bool,
    ) -> Result<()> {
        if !dry_run && loader::state(mtd)?.version.is_some() {
            self.leave_stock(mtd)?;
        }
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
        self.leave_stock(mtd)?;
        Ok(CarriedLoader::Written)
    }
}

impl Vvx {
    /// Erases the first sector of each stock slot that passes the stock
    /// check, which `vvx-boot0` would boot instead of ODP.
    fn leave_stock(&self, mtd: &mut dyn Mtd) -> Result<()> {
        let layout = match self.flash.blocks {
            b if b == NAND_256M.blocks => &stock_flash::VVX400,
            // The VVX 101's first halves lie where the VVX 201's slots start.
            _ => &stock_flash::VVX201,
        };
        let mut chip = chip::Chip::open(mtd, self.flash)?;
        let mut buf = vec![0; layout.kernels[0].size as usize];
        for (slot, erased) in stock_flash::Slot::BOTH
            .into_iter()
            .zip(stock_flash::leave(&mut chip, layout, &mut buf)?)
        {
            if erased {
                log::info!(
                    "firmware update: erased stock slot {}'s first sector, so that vvx-boot0 \
                     leaves stock mode",
                    slot.number()
                );
            }
        }
        Ok(())
    }
}

/// The loader in the loader's block, which the recovery system's beacon
/// reports as `bootblock=odp` or `bootblock=other`.
pub fn flash_loader(mtd: &mut dyn Mtd) -> Result<FlashLoader> {
    loader::state(mtd)
}

/// The stock slot that `vvx-boot0` boots in stock mode on `board`, if any
/// ([`stock_flash::find`]).
pub fn stock_slot(mtd: &mut dyn Mtd, board: &Board) -> Result<Option<stock_flash::Slot>> {
    let layout = restore::stock_layout(board);
    let mut chip = chip::Chip::open(mtd, board.layout)?;
    let mut buf = vec![0; layout.kernels[0].size as usize];
    Ok(stock_flash::find(&mut chip, layout, &mut buf, |_, _| ()).map(|(slot, _)| slot))
}

/// The hardware descriptor, from the `loader` and `factory` partitions,
/// whose blocks [`hwdesc::find`] counts from the start of the flash.  The
/// size of `factory`, which the loader sets by the chip's size, gives the
/// layout.
pub fn read_hwdesc(mtd: &mut dyn Mtd) -> Result<HwDesc> {
    let block = u64::from(BLOCK);
    let mut loader = mtd.open_read_only(LOADER.name)?;
    let mut factory = mtd.open_read_only(NAND_256M.factory.name)?;
    let size = factory.info().size;
    let layout = LAYOUTS
        .into_iter()
        .find(|l| u64::from(l.factory.size) == size)
        .ok_or_else(|| UpdateError::Layout(format!("{size} bytes of factory data")))?;
    let mut failed = None;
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
            let read = factory.read(offset, &mut page);
            read.map_err(|e| failed = Some(e)).ok()?;
            Some(page)
        },
        |b| bad.get(b as usize).copied().unwrap_or(true),
    )
    .map(|(_, desc)| desc)
    .ok_or_else(|| match failed {
        Some(e) => e.into(),
        None => UpdateError::Layout("no hardware descriptor".into()),
    })
}

/// The board that the phone's hardware descriptor names.
fn board(mtd: &mut dyn Mtd) -> Option<Board> {
    let desc = read_hwdesc(mtd)
        .inspect_err(|e| log::warn!("firmware update: {e}"))
        .ok()?;
    hwdesc::board(&desc.part, &desc.revision)
}

/// The variant of the phone's board, which picks among a package's images:
/// empty unless the hardware descriptor names a board with one.
pub fn variant(mtd: &mut dyn Mtd) -> &'static str {
    board(mtd).map_or("", |b| b.variant)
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
    sys: &StockSystem,
    host: Option<&mut (dyn LoaderHost + '_)>,
    phase: &mut dyn FnMut(UpdatePhase),
) -> Result<Staged> {
    let mut start = Vec::with_capacity(stock_flash::HEADER_MAX);
    (&mut reader)
        .take(stock_flash::HEADER_MAX as u64)
        .read_to_end(&mut start)?;
    if is_stock_file(&start) {
        let s = stock::stage(
            mtd,
            running,
            start.as_slice().chain(reader),
            pass,
            options,
            sys,
            phase,
        )?;
        return Ok(stock_staged(s));
    }
    let (phone, variant) = match board(mtd) {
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

fn stock_staged(s: stock::Staged) -> Staged {
    Staged {
        version: s.version,
        is_stock: true,
        target: Target::Stock(StockFile::Vvx(s.file)),
    }
}

/// Commits what [`stage`] staged for the model packages name `model`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn commit(
    model: &str,
    mtd: &mut dyn Mtd,
    running: &Running,
    version: &str,
    target: &Target,
    reverify: bool,
    sys: &StockSystem,
    host: Option<&mut (dyn LoaderHost + '_)>,
    phase: &mut dyn FnMut(UpdatePhase),
) -> Result<Target> {
    if let Target::Stock(StockFile::Vvx(file)) = target {
        stock::commit(mtd, running, file, reverify, sys, phase)?;
        return Ok(target.clone());
    }
    package::commit(
        platform(model)?,
        mtd,
        running,
        version,
        target,
        reverify,
        host,
        phase,
    )
}

/// In recovery, the stock firmware file that a slot staged, held in
/// memory for [`commit`]; `None` when no slot staged one.
pub(crate) fn take_staged(
    mtd: &mut dyn Mtd,
    options: &Options,
    sys: &StockSystem,
    phase: &mut dyn FnMut(UpdatePhase),
) -> Result<Option<Staged>> {
    Ok(stock::take_staged(mtd, options, sys, phase)?.map(stock_staged))
}
