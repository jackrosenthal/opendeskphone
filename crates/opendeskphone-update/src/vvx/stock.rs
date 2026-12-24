//! Stock firmware files (`.sip.ld`, `bootblock.ld`, and `bootl1.ld`),
//! which return the phone to stock.  The whole file is held in memory and
//! checked before any write ([`odp_vvx_stock::plan`] and
//! [`odp_vvx_stock::check`]).  A slot stages the file in the other slot's
//! root volume for the loader's recovery, which returns the phone to stock:
//!
//! | Step | Action | If power is cut |
//! | --- | --- | --- |
//! | 1 | Save `odp_<t>=`, write the file into volume `rootfs_<t>`, and read it back | The running system boots |
//! | 2 | Save [`staged::VARIABLE`] and `odp_recovery=1` | Recovery starts, and returns the phone |

use std::io::Read;

use odp_boot_slots::staged::Staged as Record;
use odp_vvx_stock::{self as stock, Phone, Plan};
use opendeskphone_hal::Mtd;
use opendeskphone_state::{Bank, UpdatePhase};
use sha2::{Digest, Sha256};

use super::chip::Chip;
use crate::error::{Result, UpdateError};
use crate::install::Options;
use crate::slots::package::{self, Written};
use crate::slots::state::BootState;
use crate::slots::{Pass, Running, Slot, bank, policy, rootfs};

/// The largest file taken, above the largest stock VVX file.
const FILE_MAX: u64 = 64 << 20;
/// Bytes per volume write.
const CHUNK: usize = 64 * 1024;

/// A stock firmware file that passed the checks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StockFile(Option<InSlot>);

/// In `slot`'s root volume, read back, for recovery.
#[derive(Clone, Debug, PartialEq, Eq)]
struct InSlot {
    slot: Slot,
    written: Written,
    other_model: bool,
}

impl StockFile {
    /// The slot whose root volume holds the file for recovery; `None` for
    /// a file that was only checked.
    pub fn slot(&self) -> Option<Bank> {
        self.0.as_ref().map(|s| bank(s.slot))
    }
}

/// A stock file read and checked.
pub(crate) struct Staged {
    pub version: String,
    pub file: StockFile,
}

/// The file's checks, before any write.
fn checked(mtd: &mut dyn Mtd, file: &[u8], other_model: bool) -> Result<Plan> {
    let desc = super::read_hwdesc(mtd)
        .map_err(|e| UpdateError::Refused(format!("the hardware descriptor does not read: {e}")))?;
    let phone = Phone::new(&desc).ok_or_else(|| {
        UpdateError::Refused(format!(
            "part number {} revision {} is no VVX that Open Desk Phone knows",
            desc.part.as_str(),
            desc.revision.as_str()
        ))
    })?;
    let plan = stock::plan(file, &phone.compat, phone.stock, other_model)?;
    let mut chip = Chip::open(mtd, phone.flash)?;
    stock::check(&mut chip, &phone, file, &plan).map_err(|e| match e {
        stock::Error::Refusal(why) => why.into(),
        stock::Error::Nand(e) => e,
    })?;
    if !plan.forced.is_empty() {
        log::warn!(
            "return to stock: the file does not fit the phone's {}; forced",
            plan.forced.join(", ")
        );
    }
    Ok(plan)
}

impl From<stock::Refusal> for UpdateError {
    fn from(why: stock::Refusal) -> UpdateError {
        let text = why.to_string();
        match why {
            stock::Refusal::Image(_) => UpdateError::Image(text),
            stock::Refusal::Model(_) | stock::Refusal::Refused(_) => UpdateError::Refused(text),
            stock::Refusal::Layout(_) => UpdateError::Layout(text),
        }
    }
}

/// Step 1, on a file whose first bytes [`stock::is_stock_file`] takes.  With
/// [`Pass::Check`], the file is checked and left out of flash.
pub(crate) fn stage(
    mtd: &mut dyn Mtd,
    running: &Running,
    reader: impl Read,
    pass: Pass,
    options: &Options,
    phase: &mut dyn FnMut(UpdatePhase),
) -> Result<Staged> {
    if running.boot.slot().is_none() {
        return Err(UpdateError::Refused(
            "a stock firmware file installs from a slot, or over the recovery's TFTP".into(),
        ));
    }
    phase(UpdatePhase::Receiving { percent: 0 });
    let mut file = Vec::new();
    reader.take(FILE_MAX + 1).read_to_end(&mut file)?;
    if file.len() as u64 > FILE_MAX {
        return Err(UpdateError::Image(format!(
            "the stock firmware file is over {FILE_MAX} bytes"
        )));
    }
    phase(UpdatePhase::Checking);
    let plan = checked(mtd, &file, options.allow_other_model)?;
    let version = plan.version.clone();
    let file = match pass {
        Pass::Check => StockFile(None),
        _ => {
            let mut state = BootState::open(mtd)?;
            let mut env = state.env();
            let slot = package::target(running, &env)?;
            let name = rootfs(slot);
            let size = file.len() as u64;
            let mut vol = mtd.ubi_volume(name)?;
            if size > vol.info().size {
                return Err(UpdateError::Layout(format!(
                    "the stock firmware file is {size} bytes; slot {} holds {}.  Use the \
                     recovery's TFTP instead",
                    slot.name(),
                    vol.info().size
                )));
            }
            policy::invalidate(&mut env, slot);
            state.save(&env)?;
            phase(UpdatePhase::WritingRootfs { percent: 0 });
            vol.start_update(size)?;
            let mut done = 0;
            for chunk in file.chunks(CHUNK) {
                vol.write(chunk)?;
                done += chunk.len() as u64;
                phase(UpdatePhase::WritingRootfs {
                    percent: crate::flash::percent(done, size),
                });
            }
            drop(vol);
            let written = Written {
                name: name.into(),
                volume: true,
                size,
                sha256: Sha256::digest(&file).to_vec(),
            };
            package::verify(mtd, std::slice::from_ref(&written), phase)?;
            StockFile(Some(InSlot {
                slot,
                written,
                other_model: options.allow_other_model,
            }))
        }
    };
    log::info!(
        "firmware update: stock firmware {version}{}",
        match file.slot() {
            Some(slot) => format!(", in slot {slot:?} for recovery"),
            None => String::new(),
        }
    );
    Ok(Staged { version, file })
}

/// Step 2, after a read-back with `reverify`.
pub(crate) fn commit(
    mtd: &mut dyn Mtd,
    running: &Running,
    file: &StockFile,
    reverify: bool,
    phase: &mut dyn FnMut(UpdatePhase),
) -> Result<()> {
    let Some(InSlot {
        slot,
        written,
        other_model,
    }) = &file.0
    else {
        return Err(UpdateError::Refused(
            "the stock firmware file is not staged for recovery".into(),
        ));
    };
    let slot = *slot;
    if running.boot.slot() == Some(slot) {
        return Err(UpdateError::Refused(format!(
            "slot {} holds the running system",
            slot.name()
        )));
    }
    let mut state = BootState::open(mtd)?;
    let mut env = state.env();
    if package::target(running, &env)? != slot || policy::version(&env, slot).is_some() {
        return Err(UpdateError::Refused(format!(
            "the boot state changed since slot {} was written; upload the file again",
            slot.name()
        )));
    }
    if reverify {
        package::verify(mtd, std::slice::from_ref(written), phase)?;
    }
    phase(UpdatePhase::Committing);
    let record = Record {
        slot,
        size: written.size as u32,
        sha256: written.sha256[..].try_into().expect("a SHA-256"),
        other_model: *other_model,
    };
    let full = |_| UpdateError::Layout("the boot state is full".into());
    policy::request_return(&mut env, record.to_string().as_bytes()).map_err(full)?;
    state.save(&env)?;
    log::info!(
        "firmware update: recovery returns the phone to stock at the next restart, from slot {}",
        slot.name()
    );
    Ok(())
}
