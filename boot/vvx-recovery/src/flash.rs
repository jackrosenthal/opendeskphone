//! The NAND flash, for the crates that read and write the slots.

use alloc::format;
use alloc::vec::Vec;
use core::mem;

use odp_boot_recovery as shared;
use odp_boot_slot_install::NandMut;
use odp_boot_slots::nand::{self as slots, PAGE_LEN, PartFlash};
use odp_boot_slots::{Env, store};
use odp_smol_bcmring::nand::{Error, Nand};
use odp_smol_bcmring::watchdog;
use odp_vvx_boot::hwdesc::{self, HwDesc};
use odp_vvx_boot::layout::PAGES_PER_BLOCK;
use odp_vvx_boot::loader::{self, Plan};
use odp_vvx_boot::stock;
use odp_vvx_stock::Markers;

use crate::console::say;
use crate::model::MODEL;

/// The chip, with what the first write to a slot needs.
pub struct Chip {
    nand: Nand,
    /// The loader to write first, on a phone that starts stock's loader.
    pub loader: Option<Plan>,
    /// For a kernel slot of stock's.
    scratch: &'static mut [u8],
}

impl slots::Nand for Chip {
    type Error = Error;

    fn is_bad(&mut self, block: u32) -> Result<bool, Error> {
        self.nand.is_bad(block)
    }

    fn read_page(&mut self, page: u32, buf: &mut [u8; PAGE_LEN]) -> Result<(), Error> {
        watchdog::feed();
        self.nand.read_page(page, buf, None).map(|_| ())
    }

    fn program_page(&mut self, page: u32, data: &[u8; PAGE_LEN]) -> Result<(), Error> {
        self.nand.program_page(page, data, None)
    }

    fn erase_block(&mut self, block: u32) -> Result<(), Error> {
        watchdog::feed();
        self.nand.erase_block(block)
    }
}

impl NandMut for Chip {
    fn mark_bad(&mut self, block: u32) -> Result<(), Error> {
        self.nand.mark_bad(block)
    }

    fn answered(error: &Error) -> bool {
        matches!(error, Error::Uncorrectable | Error::Failed)
    }

    /// Makes the loader's block hold ODP's loader, and then stock's kernels
    /// ones that the loader does not start.
    fn settle(&mut self, env: &mut Env) -> Result<(), shared::Error> {
        if let Some(plan) = self.loader.take() {
            say!("writing the loader to block {}\n", plan.block);
            plan.write(self).map_err(loader_error)?;
            let full = |_| shared::Error::Invalid(MODEL.layout.bootenv.name.into());
            plan.record(env).map_err(full)?;
        }
        let scratch = mem::take(&mut self.scratch);
        let left = stock::leave(self, MODEL.stock, scratch);
        self.scratch = scratch;
        left.map(|_| ()).map_err(|_| shared::Error::FlashTimeout)
    }
}

impl Markers for Chip {
    fn markers(&mut self, block: u32) -> Result<[u8; 3], Error> {
        self.nand.markers(block)
    }
}

/// For the display.
pub fn loader_error(error: loader::Error<Error>) -> shared::Error {
    match error {
        loader::Error::Nand(_) => shared::Error::FlashTimeout,
        // The phone starts no more, but the next try may work.
        loader::Error::Damaged => {
            shared::Error::Other("Loader write failed.  Do not remove power.".into())
        }
        loader::Error::Image(_) | loader::Error::NoId => shared::Error::Invalid("loader".into()),
        e => shared::Error::Other(format!("Loader block: {e:?}")),
    }
}

impl Chip {
    pub fn new(scratch: &'static mut [u8]) -> Result<Chip, Error> {
        Ok(Chip {
            nand: Nand::init()?,
            loader: None,
            scratch,
        })
    }

    /// The boot state, or an empty one.
    pub fn env(&mut self) -> Env {
        let part = MODEL.layout.bootenv;
        let loaded = store::load(&mut PartFlash { nand: self, part });
        loaded.env.unwrap_or_default()
    }

    pub fn hwdesc(&mut self) -> Option<HwDesc> {
        let layout = MODEL.layout;
        // A block whose mark cannot be read counts as bad.
        let bad: Vec<bool> = (0..layout.hwdesc_search.end)
            .map(|b| self.nand.is_bad(b).unwrap_or(true))
            .collect();
        let read = |block| {
            let mut page = [0; PAGE_LEN];
            let read = self
                .nand
                .read_page(block * PAGES_PER_BLOCK, &mut page, None);
            read.ok().map(|_| page)
        };
        hwdesc::find(layout, read, |b| bad[b as usize]).map(|(_, desc)| desc)
    }
}
