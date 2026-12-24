//! The check of a downloaded file, and the installation.

use alloc::string::{String, ToString};

use odp_boot_recovery::Error;
use odp_boot_slot_install::{self as slot_install, Layout, Package, Phone, Volume};
use odp_boot_slots::Slot;
use odp_boot_slots::staged::Staged;
use odp_smol_bcmring::watchdog;
use odp_vvx_boot::hwdesc::{Board, HwDesc};
use odp_vvx_boot::loader;
use odp_vvx_boot::ram::RAM;
use odp_vvx_stock::{self as stock, Refusal};
use semver::Version;
use sha2::{Digest, Sha256};

use crate::console::say;
use crate::flash::{Chip, loader_error};
use crate::model::MODEL;

const CHUNK: usize = 1 << 20;

/// Refuses a file of another size or hash.
pub fn check_hash(file: &[u8], size: u32, sha256: &[u8; 32]) -> Result<(), Error> {
    let mut hash = Sha256::new();
    for chunk in file.chunks(CHUNK) {
        watchdog::feed();
        hash.update(chunk);
    }
    if file.len() != size as usize || hash.finalize()[..] != *sha256 {
        return Err(Error::Checksum("file".into()));
    }
    Ok(())
}

/// Installs a firmware package for the recovery's model.  `board` is the
/// phone's, if the hardware descriptor names one.
pub fn package(
    chip: &mut Chip,
    board: Option<&Board>,
    file: &[u8],
    progress: impl FnMut(u32),
) -> Result<(), Error> {
    let found = loader::find(chip).map_err(loader_error)?;
    let version = match found.id {
        Some(id) => Version::new(id.major.into(), id.minor.into(), id.patch.into()),
        // The package's loader comes first.
        None => Version::new(u64::MAX, 0, 0),
    };
    let phone = Phone {
        model: MODEL.name,
        variant: board.map_or("", |b| b.variant),
        loader: version,
        ram: &RAM,
    };
    let package = Package::check(file, &phone, &mut watchdog::feed)?;
    chip.loader = None;
    if found.id.is_none() {
        let image = package.loader()?;
        let image = image.ok_or_else(|| Error::Missing("loader".into()))?;
        let env = chip.env();
        chip.loader = Some(loader::plan(chip, &env, &image).map_err(loader_error)?);
    }
    let slot = slot_install::install(chip, &package, &layout(), progress)?;
    let version: String = package.version.to_string();
    say!("slot {}: {version}\n", slot.name());
    Ok(())
}

/// Where a stock firmware file comes from.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// From the network: takes no file that writes a boot loader alone.
    Tftp,
    /// From the updater of a slot, with the choices there.
    Staged { other_model: bool },
}

/// Returns the phone to stock.
pub fn stock(
    chip: &mut Chip,
    desc: Option<&HwDesc>,
    file: &[u8],
    origin: Origin,
    progress: impl FnMut(u32),
) -> Result<(), Error> {
    let unknown = || Error::UnknownModel(desc.map_or("", |d| d.part.as_str()).into());
    let phone = desc.and_then(stock::Phone::new).ok_or_else(unknown)?;
    let other_model = origin == Origin::Staged { other_model: true };
    let plan = stock::plan(file, &phone.compat, phone.stock, other_model).map_err(refusal)?;
    if origin == Origin::Tftp && !plan.writes_stock_system() {
        return Err(Error::Missing("BootRom".into()));
    }
    watchdog::feed();
    stock::check(chip, &phone, file, &plan).map_err(|e| match e {
        stock::Error::Refusal(why) => refusal(why),
        stock::Error::Nand(_) => Error::FlashTimeout,
    })?;
    stock::check_application(chip, &phone, file, &plan, &mut watchdog::feed)?;
    stock::restore(chip, &phone, file, &plan, progress)?;
    say!("stock: {}\n", plan.version);
    Ok(())
}

fn refusal(why: Refusal) -> Error {
    say!("{why}\n");
    match why {
        Refusal::Image(_) => Error::Invalid(MODEL.files[1].into()),
        why => Error::Other(why.to_string()),
    }
}

/// Reads the stock firmware file that a slot holds into `memory`.
pub fn read_staged<'a>(
    chip: &mut Chip,
    staged: &Staged,
    memory: &'a mut [u8],
) -> Result<&'a [u8], Error> {
    let (limit, got) = (memory.len(), staged.size as usize);
    let file = memory
        .get_mut(..got)
        .ok_or(Error::TooLarge { limit, got })?;
    let layout = MODEL.layout;
    slot_install::read_volume(chip, layout.ubi, layout.rootfs(staged.slot).name, file)?;
    check_hash(file, staged.size, &staged.sha256)?;
    Ok(file)
}

fn layout() -> Layout {
    let l = MODEL.layout;
    Layout {
        kernels: [l.kernel(Slot::A), l.kernel(Slot::B)],
        kernel_max: l.image_max(),
        ubi: l.ubi,
        volumes: l.volumes().map(|v| Volume {
            name: v.name,
            blocks: v.lebs,
        }),
        reserve: l.ubi_reserve(),
        bootenv: l.bootenv,
    }
}
