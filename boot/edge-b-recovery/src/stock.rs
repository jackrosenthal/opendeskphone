//! The return to stock, from a stock firmware file in memory.

use alloc::format;
use alloc::string::String;

use odp_boot_recovery::Error;
use odp_boot_slot_install::{NandMut, change_env, read_volume};
use odp_boot_slots::nand::{Nand, PAGE_LEN};
use odp_boot_slots::policy;
use odp_boot_slots::staged::Staged;
use odp_boot0::Hal;
use odp_edge_b_boot::layout::{self, BLOCK, PAGE};
use odp_edge_b_boot::nand::Bootenv;
use odp_edge_b_boot::store::{self, Record};
use odp_edge_b_boot::{Env, Slot};
use odp_edge_b_stock::file::{self, Kind, Reader};
use odp_edge_b_stock::restore::{self, Phase, Stock};
use odp_edge_b_stock::{self as shared, repair, ubi};
use odp_smol_dvf99::nand;

use crate::console::{EdgeB, say};
use crate::flash::{Chip, LAYOUT};
use crate::hash;

/// The bytes between two feeds of the watchdog.
const CHUNK: usize = 1 << 20;

/// The flash for the crate that the updater shares.
pub struct Flash<'a>(pub &'a mut Chip);

fn chip_error(e: nand::Error) -> shared::Error {
    shared::Error::Chip(format!("{e:?}"))
}

impl shared::Chip for Flash<'_> {
    fn is_bad(&mut self, offset: u32) -> shared::Result<bool> {
        self.0.is_bad(offset / BLOCK).map_err(chip_error)
    }

    fn mark_bad(&mut self, offset: u32) -> shared::Result<()> {
        NandMut::mark_bad(self.0, offset / BLOCK).map_err(chip_error)
    }

    fn read(&mut self, offset: u32, buf: &mut [u8]) -> shared::Result<()> {
        for (page, buf) in (offset / PAGE..).zip(buf.as_chunks_mut().0) {
            self.0.read_page(page, buf).map_err(chip_error)?;
        }
        Ok(())
    }

    fn read_raw(&mut self, offset: u32, buf: &mut [u8]) -> shared::Result<()> {
        for (page, buf) in (offset / PAGE..).zip(buf.as_chunks_mut().0) {
            self.0.read_raw(page, buf).map_err(chip_error)?;
        }
        Ok(())
    }

    fn program(&mut self, offset: u32, data: &[u8]) -> shared::Result<()> {
        let mut page = [0xff; PAGE_LEN];
        page[..data.len()].copy_from_slice(data);
        self.0
            .program_page(offset / PAGE, &page)
            .map_err(chip_error)
    }

    fn erase(&mut self, offset: u32) -> shared::Result<()> {
        self.0.erase_block(offset / BLOCK).map_err(chip_error)
    }

    fn env(&mut self) -> shared::Result<Env> {
        Ok(env(self.0))
    }

    fn save(&mut self, env: &Env) -> shared::Result<()> {
        change_env(self.0, LAYOUT.bootenv, |state| *state = env.clone())
            .map_err(|e| shared::Error::Chip(format!("{}: {e}", LAYOUT.bootenv.name)))
    }

    fn feed_watchdog(&mut self) {
        EdgeB::poll_watchdog();
    }
}

pub fn env(chip: &mut Chip) -> Env {
    let env = store::load(&mut Bootenv(chip)).env;
    env.unwrap_or_else(policy::default_env)
}

/// The message for the display.
pub fn message(e: shared::Error, file: &str) -> Error {
    say!("{e}\n");
    match e {
        shared::Error::Chip(_) => Error::FlashTimeout,
        shared::Error::Image(_) => Error::Invalid(file.into()),
        shared::Error::WrongModel { phone } => {
            Error::Other(format!("Incorrect model.  Expected {phone}."))
        }
        shared::Error::Layout(_) => Error::Other("Not enough good blocks".into()),
        shared::Error::Verify(_) => Error::Verify,
        shared::Error::Refused(_) => Error::Other("Loader partition not usable".into()),
    }
}

/// Finishes the last step of a return to stock that lost power.  Returns
/// whether stock starts next.
pub fn resume(chip: &mut Chip) -> bool {
    if !matches!(Record::get(&env(chip)), Some(Some(Record::Return { .. }))) {
        return false;
    }
    match repair::repair_mtd0(&mut Flash(chip)) {
        Ok(_) => true,
        Err(e) => {
            say!("{e}\n");
            false
        }
    }
}

/// Whether a slot holds firmware.
pub fn has_slot(chip: &mut Chip) -> bool {
    let env = env(chip);
    let has = |slot| policy::version(&env, slot).is_some();
    has(Slot::A) || has(Slot::B)
}

/// Reads the file into `memory`.
pub fn read(chip: &mut Chip, staged: &Staged, memory: &mut [u8]) -> Result<usize, Error> {
    let (limit, got) = (memory.len(), staged.size as usize);
    let file = memory
        .get_mut(..got)
        .ok_or(Error::TooLarge { limit, got })?;
    let volume = LAYOUT.volumes[staged.slot as usize].name;
    read_volume(chip, layout::UBI, volume, file)?;
    match hash(file) == staged.sha256 {
        true => Ok(got),
        false => Err(Error::Checksum(volume.into())),
    }
}

/// Checks `file`, called `name`, and returns the phone to stock.  Stock
/// starts next.
pub fn restore(
    chip: &mut Chip,
    model: &'static str,
    (name, file): (&str, &[u8]),
    other_model: bool,
    progress: &mut dyn FnMut(u32),
) -> Result<(), Error> {
    let message = |e| message(e, name);
    let chip = &mut Flash(chip);
    let result = repair::repair_mtd0(chip)
        .and_then(|_| restore::check(chip, None))
        .and_then(|device| {
            let mut reader = Reader::new(device, model, other_model);
            for chunk in file.chunks(CHUNK) {
                reader.feed(chunk)?;
                EdgeB::poll_watchdog();
            }
            reader.finish()
        });
    let checked = result.map_err(message)?;
    let stock = Stock {
        uboot: checked.boot.uboot(),
        load: checked.boot.load(),
    };
    ubi::check(chip, &checked).map_err(message)?;
    say!("returning to stock {}\n", checked.header.version);
    let parts = file::File::new(file, &checked.header);
    let write = |chip: &mut dyn shared::Chip, phase: &mut dyn FnMut(Phase)| {
        ubi::write(
            chip,
            parts.payload(Kind::Rootfs),
            checked.rootfs.lebs(),
            parts.payload(Kind::Obifs),
            &mut |percent| phase(Phase::Ubi { percent }),
        )
    };
    let mut phase = |phase| {
        // The last percent is for the writes to the loader's partition.
        progress(match phase {
            Phase::Checking | Phase::Uboot { .. } => 0,
            Phase::Ubi { percent } => percent.min(99),
            Phase::Finishing => 99,
        })
    };
    restore::restore_stock(chip, &stock, write, &mut phase)
        .map_err(|e| message(e).after_change())?;
    progress(100);
    Ok(())
}

/// The name of the stock firmware file for `model`.
pub fn file_name(model: &str) -> String {
    format!("{model}.ld")
}
