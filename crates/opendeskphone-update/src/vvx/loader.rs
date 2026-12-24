//! The loader in flash ([`odp_vvx_boot::loader`]), through the `loader`
//! partition.

use odp_boot_slots::Env;
use odp_boot_slots::nand::{Nand, PAGE_LEN};
use odp_vvx_boot::bootblock::LoaderId;
use odp_vvx_boot::layout::{BLOCK, LOADER, PAGE};
use odp_vvx_boot::loader::{self, Error, Plan, RECORD};
use opendeskphone_hal::{Mtd, MtdPartition};
use semver::Version;

use crate::error::{Result, UpdateError};
use crate::slots::host::held;
use crate::slots::state::BootState;
use crate::slots::{FlashLoader, LoaderHost};

struct LoaderPart(Box<dyn MtdPartition>);

impl LoaderPart {
    fn open(mtd: &mut dyn Mtd) -> Result<LoaderPart> {
        let part = mtd.open(LOADER.name)?;
        let i = part.info();
        if (i.erase_size, i.write_size) != (BLOCK, PAGE) || i.size < u64::from(LOADER.size) {
            return Err(UpdateError::Layout(format!(
                "{}: {} bytes in blocks of {} and pages of {}, not the VVX's",
                i.name, i.size, i.erase_size, i.write_size
            )));
        }
        Ok(LoaderPart(part))
    }
}

/// Where `block`, a block of the whole flash, starts in `loader`.
fn offset(block: u32) -> u64 {
    u64::from(block * BLOCK - LOADER.offset)
}

fn page_offset(page: u32) -> u64 {
    u64::from(page * PAGE - LOADER.offset)
}

impl Nand for LoaderPart {
    type Error = UpdateError;

    fn is_bad(&mut self, block: u32) -> Result<bool> {
        Ok(self.0.is_bad(offset(block))?)
    }

    fn read_page(&mut self, page: u32, buf: &mut [u8; PAGE_LEN]) -> Result<()> {
        Ok(self.0.read(page_offset(page), buf)?)
    }

    fn program_page(&mut self, page: u32, data: &[u8; PAGE_LEN]) -> Result<()> {
        Ok(self.0.write(page_offset(page), data)?)
    }

    fn erase_block(&mut self, block: u32) -> Result<()> {
        Ok(self.0.erase(offset(block))?)
    }
}

impl From<Error<UpdateError>> for UpdateError {
    fn from(e: Error<UpdateError>) -> UpdateError {
        match e {
            Error::Nand(e) => e,
            Error::Image(_) | Error::NoId => UpdateError::Image(format!("the loader: {e}")),
            Error::NoBlock => UpdateError::Refused(format!(
                "every block of {} is bad; the loader has no block",
                LOADER.name
            )),
            Error::Moved { .. } => {
                UpdateError::Refused(format!("{e}; the loader in flash is left as is"))
            }
            Error::Conventions(_) => UpdateError::Refused(format!(
                "the loader's block is left as is, since {e}; set the element constants in \
                 odp_vvx_boot::bootblock from the BootBlock element in mtd0-boot.bin, the mtd0 \
                 boot dump in the phone's backup, then rebuild and install again"
            )),
            Error::Damaged => UpdateError::Verify(format!(
                "{e}: keep the phone powered and install the package again; once the phone \
                 restarts, it needs JTAG on J204"
            )),
        }
    }
}

pub(crate) fn state(mtd: &mut dyn Mtd) -> Result<FlashLoader> {
    let found = loader::find(&mut LoaderPart::open(mtd)?)?;
    let version = |id: LoaderId| Version::new(id.major.into(), id.minor.into(), id.patch.into());
    Ok(FlashLoader {
        block: found.block,
        version: found.id.map(version),
    })
}

/// Whether the loader's block starts with the element of `loader`.
pub(crate) fn in_use(mtd: &mut dyn Mtd, loader: &[u8]) -> Result<bool> {
    match loader::plan(&mut LoaderPart::open(mtd)?, &Env::default(), loader) {
        Ok(plan) => Ok(plan.in_use),
        Err(Error::Image(_) | Error::NoId | Error::Conventions(_)) => Ok(false),
        Err(e) => Err(e.into()),
    }
}

pub(crate) fn plan(mtd: &mut dyn Mtd, env: &Env, loader: &[u8]) -> Result<Plan> {
    Ok(loader::plan(&mut LoaderPart::open(mtd)?, env, loader)?)
}

/// Writes `loader` into the loader's block, unless the block starts with
/// its element already, and records the block in the boot state.
pub(crate) fn write(mtd: &mut dyn Mtd, loader: &[u8], host: &mut dyn LoaderHost) -> Result<()> {
    let env = BootState::open(mtd)?.env();
    let plan = plan(mtd, &env, loader)?;
    if plan.in_use {
        log::info!(
            "{}: block {} holds the loader already",
            LOADER.name,
            plan.block
        );
    } else {
        let mut part = LoaderPart::open(mtd)?;
        held(host, |host| {
            host.feed_watchdog();
            Ok(plan.write(&mut part)?)
        })?;
        log::info!("{}: block {} holds the new loader", LOADER.name, plan.block);
    }
    let mut state = BootState::open(mtd)?;
    let old = state.env();
    let mut env = old.clone();
    plan.record(&mut env)
        .map_err(|e| UpdateError::Layout(format!("the boot state: {e}")))?;
    if env.get(RECORD) != old.get(RECORD) {
        state.save(&env)?;
    }
    Ok(())
}
