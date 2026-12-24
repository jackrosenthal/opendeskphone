//! The NAND flash, for the crates that read and write the slots.

use odp_boot_recovery::Error as Message;
use odp_boot_slot_install::{Layout, NandMut, Volume};
use odp_boot_slots::nand::{Nand as Slots, PAGE_LEN};
use odp_boot0::Hal;
use odp_edge_b_boot::Env;
use odp_edge_b_boot::layout::{self, BLOCK, FACTORY, FLASH_SIZE, MFD_MODEL, MFD_MODEL_LEN, PAGE};
use odp_edge_b_boot::store::Record;
use odp_edge_b_stock::repair;
use odp_smol_dvf99::nand::{self, Error, Geometry, Nand};

use crate::console::{EdgeB, say};
use crate::stock;

const GEOMETRY: Geometry = Geometry {
    pages_per_block: BLOCK / PAGE,
    blocks: FLASH_SIZE / BLOCK,
};
/// Of the manufacturing data.
const MFD_MAC: usize = 0x100;

pub const LAYOUT: Layout = Layout {
    kernels: [layout::KERNEL_A, layout::KERNEL_B],
    kernel_max: layout::IMAGE_MAX,
    ubi: layout::UBI,
    volumes: [
        volume(layout::ROOTFS_A),
        volume(layout::ROOTFS_B),
        volume(layout::DATA),
    ],
    reserve: 20,
    bootenv: layout::BOOTENV,
};

const fn volume(volume: layout::Volume) -> Volume {
    Volume {
        name: volume.name,
        blocks: volume.lebs,
    }
}

pub struct Chip(Nand);

/// From the manufacturing data.
pub struct Identity {
    model: [u8; MFD_MODEL_LEN],
    pub mac: [u8; 6],
}

impl Identity {
    /// The model's code at the factory, e.g., `MJ1P`.
    pub fn code(&self) -> &str {
        let end = self.model.iter().position(|b| !b.is_ascii_alphanumeric());
        let code = &self.model[..end.unwrap_or(MFD_MODEL_LEN)];
        core::str::from_utf8(code).unwrap_or_default()
    }
}

impl Chip {
    pub fn open() -> Option<Chip> {
        match Nand::init() {
            Ok(nand) if nand.geometry() == GEOMETRY => Some(Chip(nand)),
            Ok(nand) => {
                say!("NAND: unexpected geometry {:?}\n", nand.geometry());
                None
            }
            Err(e) => {
                say!("NAND: {e:?}\n");
                None
            }
        }
    }

    /// Reads a page without ECC: the data, then the spare bytes.
    pub fn read_raw(
        &mut self,
        page: u32,
        raw: &mut [u8; nand::PAGE + nand::OOB],
    ) -> Result<(), Error> {
        EdgeB::poll_watchdog();
        self.0.read_raw(page, raw)
    }

    pub fn identity(&mut self) -> Option<Identity> {
        let mut page = [0; PAGE_LEN];
        let first = FACTORY.offset / PAGE;
        if let Err(e) = self.read_page(first, &mut page) {
            say!("manufacturing data: {e:?}\n");
            return None;
        }
        let model = MFD_MODEL as usize;
        Some(Identity {
            model: page[model..model + MFD_MODEL_LEN].try_into().ok()?,
            mac: page[MFD_MAC..MFD_MAC + 6].try_into().ok()?,
        })
    }
}

impl Slots for Chip {
    type Error = Error;

    fn is_bad(&mut self, block: u32) -> Result<bool, Error> {
        self.0.is_bad(block)
    }

    fn read_page(&mut self, page: u32, buf: &mut [u8; PAGE_LEN]) -> Result<(), Error> {
        EdgeB::poll_watchdog();
        self.0.read_page(page, buf, None).map(|_| ())
    }

    fn program_page(&mut self, page: u32, data: &[u8; PAGE_LEN]) -> Result<(), Error> {
        EdgeB::poll_watchdog();
        self.0.program_page(page, data, None)
    }

    fn erase_block(&mut self, block: u32) -> Result<(), Error> {
        EdgeB::poll_watchdog();
        self.0.erase_block(block)
    }
}

impl NandMut for Chip {
    fn mark_bad(&mut self, block: u32) -> Result<(), Error> {
        say!("block {block} fails\n");
        self.0.mark_bad(block)
    }

    fn answered(error: &Error) -> bool {
        matches!(
            error,
            Error::Uncorrectable | Error::Failed | Error::WriteProtected
        )
    }

    /// Finishes a write of block 0 that was cut, and ends a return to stock,
    /// which must not go on with the new firmware's flash.
    fn settle(&mut self, env: &mut Env) -> Result<(), Message> {
        let record = Record::get(env).flatten();
        if !matches!(record, Some(Record::Flip { .. } | Record::Return { .. })) {
            return Ok(());
        }
        let settled = repair::settle(&mut stock::Flash(self), false);
        settled.map_err(|e| stock::message(e, layout::LOADER.name))?;
        *env = stock::env(self);
        Ok(())
    }
}
