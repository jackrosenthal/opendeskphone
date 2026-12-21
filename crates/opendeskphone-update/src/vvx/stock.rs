//! Stock firmware files (`.sip.ld`, `bootblock.ld`, and `bootl1.ld`),
//! which return the phone to stock.  The whole file is held in memory and
//! checked before any write ([`sip::plan`], [`restore::check`]).  A slot
//! stages the file in the other slot's root volume for recovery; recovery
//! returns the phone to stock from an uploaded file:
//!
//! | Step | Action | If power is cut |
//! | --- | --- | --- |
//! | 1 | From a slot: save `odp_<t>=`, write the file into volume `rootfs_<t>`, and read it back | The running system boots |
//! | 2 | From a slot: save `odp_stock=<t> <size> <sha256> <other_model>` and `odp_recovery=1` | Recovery boots, and runs step 3 |
//! | 3 | In recovery, after step 2: remove `odp_stock`; refuse unless `MemAvailable` covers the file and a margin; read `rootfs_<t>` into memory, refuse unless its size and SHA-256 are the variable's, and check the file again | The confirmed slot boots, with the file staged |
//!
//! Recovery then returns the phone to stock ([`restore`]).  A dry run
//! refuses the return.

use std::io::Read;
use std::sync::Arc;

use opendeskphone_hal::Mtd;
use opendeskphone_state::{Bank, UpdatePhase};
use sha2::{Digest, Sha256};

use super::restore;
use super::sip::{self, Plan};
use crate::edge_b::StockSystem;
use crate::edge_b::stock::{self as stock_staging, STOCK};
use crate::error::{Result, UpdateError};
use crate::install::Options;
use crate::slots::package::{self, Written};
use crate::slots::state::BootState;
use crate::slots::{Pass, Running, Slot, UBI, bank, policy, rootfs};

/// The largest file taken, above the largest stock VVX file.
const FILE_MAX: u64 = 64 << 20;
/// Bytes per volume read and write.
const CHUNK: usize = 64 * 1024;

/// A stock firmware file staged for the return to stock.
#[derive(Clone)]
pub struct StockFile(Staging);

#[derive(Clone)]
enum Staging {
    /// In `slot`'s root volume, read back, for recovery.
    Slot {
        slot: Slot,
        written: Written,
        other_model: bool,
    },
    /// In recovery's memory.
    Held(Arc<Held>),
}

struct Held {
    file: Vec<u8>,
    plan: Plan,
}

impl StockFile {
    /// The slot whose root volume holds the file for recovery; `None` when
    /// recovery holds the file.
    pub fn slot(&self) -> Option<Bank> {
        match &self.0 {
            Staging::Slot { slot, .. } => Some(bank(*slot)),
            Staging::Held(_) => None,
        }
    }
}

impl std::fmt::Debug for StockFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0 {
            Staging::Slot { slot, written, .. } => f
                .debug_struct("StockFile")
                .field("slot", slot)
                .field("written", written)
                .finish(),
            Staging::Held(h) => f
                .debug_struct("StockFile")
                .field("held", &h.file.len())
                .field("plan", &h.plan)
                .finish(),
        }
    }
}

impl PartialEq for StockFile {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (
                Staging::Slot {
                    slot,
                    written,
                    other_model,
                },
                Staging::Slot {
                    slot: s,
                    written: w,
                    other_model: o,
                },
            ) => (slot, written, other_model) == (s, w, o),
            (Staging::Held(a), Staging::Held(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

impl Eq for StockFile {}

/// A stock file read and checked.
pub(crate) struct Staged {
    pub version: String,
    pub file: StockFile,
}

/// The file's checks, before any write.
fn checked(mtd: &mut dyn Mtd, file: &[u8], other_model: bool) -> Result<Plan> {
    let p = restore::phone(mtd)?;
    let plan = sip::plan(file, &p.phone, p.stock, other_model)?;
    restore::check(mtd, &p, file, &plan)?;
    if !plan.forced.is_empty() {
        log::warn!(
            "return to stock: the file does not fit the phone's {}; forced",
            plan.forced.join(", ")
        );
    }
    Ok(plan)
}

/// Step 1, on a file whose first bytes [`sip::is_stock_file`] takes.  With
/// [`Pass::Check`], the file is checked and left out of flash.
#[allow(clippy::too_many_arguments)]
pub(crate) fn stage(
    mtd: &mut dyn Mtd,
    running: &Running,
    reader: impl Read,
    pass: Pass,
    options: &Options,
    sys: &StockSystem,
    phase: &mut dyn FnMut(UpdatePhase),
) -> Result<Staged> {
    if options.dry_run {
        return Err(UpdateError::Refused(
            "a dry run leaves the flash alone, which the return to stock writes".into(),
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
    let file = match running.boot.slot() {
        Some(_) if pass == Pass::Check => StockFile(Staging::Held(Arc::new(Held { file, plan }))),
        Some(_) => {
            let mut state = BootState::open(mtd)?;
            let mut env = state.env();
            let slot = package::target(running, &env)?;
            let name = rootfs(slot);
            let size = file.len() as u64;
            let mut vol = mtd.ubi_volume(name)?;
            if size > vol.info().size {
                return Err(UpdateError::Layout(format!(
                    "the stock firmware file is {size} bytes; slot {} holds {}.  Upload the file to \
                     the recovery system instead",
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
            StockFile(Staging::Slot {
                slot,
                written,
                other_model: options.allow_other_model,
            })
        }
        None => {
            stock_staging::log_mem(sys, "with the stock firmware file in memory");
            StockFile(Staging::Held(Arc::new(Held { file, plan })))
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

/// Step 2 for a slot's file, after a read-back with `reverify`; in
/// recovery, the return.
pub(crate) fn commit(
    mtd: &mut dyn Mtd,
    running: &Running,
    file: &StockFile,
    reverify: bool,
    sys: &StockSystem,
    phase: &mut dyn FnMut(UpdatePhase),
) -> Result<()> {
    let (slot, written, other_model) = match &file.0 {
        Staging::Slot {
            slot,
            written,
            other_model,
        } => (*slot, written, *other_model),
        Staging::Held(held) => {
            if running.boot.slot().is_some() {
                return Err(UpdateError::Refused(
                    "the stock firmware file is not staged for recovery".into(),
                ));
            }
            let p = restore::phone(mtd)?;
            phase(UpdatePhase::Checking);
            restore::check(mtd, &p, &held.file, &held.plan)?;
            return restore::run(mtd, &p, &held.file, &held.plan, sys, phase);
        }
    };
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
    let value = format!(
        "{} {} {} {}",
        slot.name(),
        written.size,
        hex::encode(&written.sha256),
        u8::from(other_model)
    );
    let full = |_| UpdateError::Layout("the boot state is full".into());
    env.set(STOCK, value.as_bytes()).map_err(full)?;
    policy::request_recovery(&mut env).map_err(full)?;
    state.save(&env)?;
    log::info!(
        "firmware update: recovery returns the phone to stock at the next restart, from slot {}",
        slot.name()
    );
    Ok(())
}

/// Step 3, which holds the file in memory for [`commit`]; `Ok(None)` when
/// no slot staged a file.
pub(crate) fn take_staged(
    mtd: &mut dyn Mtd,
    options: &Options,
    sys: &StockSystem,
    phase: &mut dyn FnMut(UpdatePhase),
) -> Result<Option<Staged>> {
    let mut state = BootState::open(mtd)?;
    let mut env = state.env();
    let Some(value) = env.get(STOCK).map(<[u8]>::to_vec) else {
        return Ok(None);
    };
    if options.dry_run {
        return Err(UpdateError::Refused(
            "a dry run leaves the flash alone, which the return to stock writes".into(),
        ));
    }
    env.remove(STOCK);
    state.save(&env)?;
    let value = String::from_utf8_lossy(&value);
    let (slot, size, sha256, other_model) = stock_staging::parse(&value)
        .ok_or_else(|| UpdateError::Refused(format!("{STOCK} reads {value:?}")))?;
    stock_staging::room(size, sys)?;
    phase(UpdatePhase::Checking);
    mtd.ubi_attach(UBI)?;
    let name = rootfs(slot);
    let mut vol = mtd.ubi_volume(name)?;
    let mut file = vec![0; size as usize];
    for (i, chunk) in file.chunks_mut(CHUNK).enumerate() {
        vol.read((i * CHUNK) as u64, chunk)?;
    }
    drop(vol);
    stock_staging::log_mem(sys, "with the stock firmware file in memory");
    if hex::encode(Sha256::digest(&file)) != sha256 {
        return Err(UpdateError::Verify(format!(
            "{name} does not read back as staged"
        )));
    }
    let plan = checked(mtd, &file, other_model)?;
    Ok(Some(Staged {
        version: plan.version.clone(),
        file: StockFile(Staging::Held(Arc::new(Held { file, plan }))),
    }))
}
