//! Stock firmware files, which return the phone to stock.  A slot stages
//! a file in the other slot's root volume, and the loader's recovery
//! program returns the phone to stock with the file:
//!
//! | Step | Action | If power is cut |
//! | --- | --- | --- |
//! | 1 | Check the file as the bytes arrive, and mtd0 as the return's check would find it: before the first byte, and with the file's U-Boot at the end.  Save `odp_<t>=`, write the file into volume `rootfs_<t>`, and read it back | The running system boots |
//! | 2 | Save `odp_stock` ([`staged::Staged`]) and `odp_recovery=1` | Recovery boots, and returns the phone to stock |
//!
//! The model check takes the boot part's preloader, and the boot part is
//! the file's last.  So a slot holds a file that it reads once in memory
//! until every check passes, and only then saves `odp_<t>=`, which keeps
//! the slot for a refused file.  When `MemAvailable` does not cover the
//! file and [`MARGIN`], the slot writes the file as the bytes arrive.

use std::io::{self, Read};
use std::path::PathBuf;

use odp_boot_slots::staged;
use odp_edge_b_boot::{Slot, policy};
use opendeskphone_hal::Mtd;
use opendeskphone_state::{Bank, Model, UpdatePhase};
use procfs_core::{FromRead, Meminfo};
use sha2::{Digest, Sha256};

use super::chip::Chip;
use super::package::{self, Written};
use super::state::BootState;
use super::ubi::rootfs;
use super::{Pass, Running, bank};
use crate::error::{Result, UpdateError};
use crate::flash;
use crate::install::Options;
use odp_edge_b_stock::file::{Checked, HEADER_LEN, Reader};
use odp_edge_b_stock::restore::{self, Stock};
use odp_edge_b_stock::ubi;

/// The boot state's variable for a file a slot staged.
pub(crate) const STOCK: &str = staged::VARIABLE;

/// The memory the return takes besides the file: the inflate state, the
/// logical erase block buffers, and UBI's attaches.
pub(crate) const MARGIN: u64 = 4 << 20;

/// Bytes per read and volume write.
const CHUNK: usize = 64 * 1024;

/// What the return takes of the system.
#[derive(Clone, Debug)]
pub(crate) struct System {
    /// The bytes of memory available, as `/proc/meminfo`'s `MemAvailable`.
    pub mem_available: fn() -> Result<u64>,
    /// Where a VVX mounts `ffs0`.
    pub scratch: PathBuf,
}

impl Default for System {
    /// Recovery mounts a tmpfs on `/tmp`.
    fn default() -> System {
        System {
            mem_available,
            scratch: "/tmp/scratch".into(),
        }
    }
}

fn mem_available() -> Result<u64> {
    let info = Meminfo::from_file("/proc/meminfo")
        .map_err(|e| UpdateError::Io(io::Error::other(e.to_string())))?;
    info.mem_available
        .ok_or_else(|| UpdateError::Io(io::Error::other("/proc/meminfo lacks MemAvailable")))
}

/// A stock firmware file in `slot`'s root volume, read back, for recovery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StockFile {
    slot: Slot,
    written: Written,
    other_model: bool,
}

impl StockFile {
    /// The slot whose root volume holds the file.
    pub fn slot(&self) -> Bank {
        bank(self.slot)
    }
}

/// A stock file read and checked: its version, whether the boot part's
/// preloader is the phone's, and where the file is.
pub(crate) struct Staged {
    pub version: String,
    pub same_model: bool,
    pub file: StockFile,
}

/// Step 1, on a file whose first bytes [`super::is_stock_file`] takes.  With
/// [`Pass::Check`], a slot's file is checked and left out of flash.
#[allow(clippy::too_many_arguments)]
pub(crate) fn stage(
    mtd: &mut dyn Mtd,
    running: &Running,
    model: Model,
    mut reader: impl Read,
    pass: Pass,
    options: &Options,
    sys: &System,
    phase: &mut dyn FnMut(UpdatePhase),
) -> Result<Staged> {
    if running.boot.slot().is_none() {
        return Err(UpdateError::Refused(
            "only a slot stages a stock firmware file".into(),
        ));
    }
    let device = restore::check(&mut Chip::open(mtd, None)?, None)?;
    let mut check = Reader::new(device, model.name(), options.allow_other_model);
    let mut head = vec![0; HEADER_LEN];
    reader.read_exact(&mut head)?;
    check.feed(&head)?;
    let header = check.header().expect("a header that passed").clone();
    let size = u64::from(header.file_size);
    let mut sha = Sha256::new();
    sha.update(&head);
    let mut buf = vec![0; CHUNK];
    let mut done = head.len() as u64;
    let mut state = BootState::open(mtd)?;
    let mut env = state.env();
    let slot = package::target(running, &env)?;
    let name = rootfs(slot).name;
    let mut vol = mtd.ubi_volume(name)?;
    if size > vol.info().size {
        return Err(UpdateError::Layout(format!(
            "the stock firmware file is {size} bytes; slot {} holds {}",
            slot.name(),
            vol.info().size
        )));
    }
    let hold = pass == Pass::Once && holds(size, slot, sys);
    let stream = pass != Pass::Check && !hold;
    let mut held = Vec::new();
    if hold {
        held.reserve_exact(size as usize);
        held.extend_from_slice(&head);
        phase(UpdatePhase::Receiving { percent: 0 });
    }
    if stream {
        policy::invalidate(&mut env, slot);
        state.save(&env)?;
        phase(UpdatePhase::WritingRootfs { percent: 0 });
        vol.start_update(size)?;
        vol.write(&head)?;
    }
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        check.feed(&buf[..n])?;
        sha.update(&buf[..n]);
        done += n as u64;
        let percent = flash::percent(done, size);
        if hold {
            held.extend_from_slice(&buf[..n]);
            phase(UpdatePhase::Receiving { percent });
        } else if stream {
            vol.write(&buf[..n])?;
            phase(UpdatePhase::WritingRootfs { percent });
        }
    }
    drop(vol);
    let written = Written {
        name: name.into(),
        volume: true,
        size,
        sha256: sha.finalize().to_vec(),
    };
    let checked = finish(mtd, check)?;
    if hold {
        policy::invalidate(&mut env, slot);
        state.save(&env)?;
        phase(UpdatePhase::WritingRootfs { percent: 0 });
        let mut vol = mtd.ubi_volume(name)?;
        vol.start_update(size)?;
        let mut done = 0;
        for chunk in held.chunks(CHUNK) {
            vol.write(chunk)?;
            done += chunk.len() as u64;
            phase(UpdatePhase::WritingRootfs {
                percent: flash::percent(done, size),
            });
        }
    }
    drop(held);
    if pass != Pass::Check {
        package::verify(mtd, std::slice::from_ref(&written), phase)?;
    }
    let file = Staged {
        version: header.version,
        same_model: checked.same_model,
        file: StockFile {
            slot,
            written,
            other_model: options.allow_other_model,
        },
    };
    log::info!(
        "firmware update: stock firmware {} for {}, in slot {:?} for recovery",
        file.version,
        match file.same_model {
            true => model.name(),
            false => "another model",
        },
        file.file.slot()
    );
    Ok(file)
}

/// The file's last checks: its end, then mtd0's check with its U-Boot.
fn finish(mtd: &mut dyn Mtd, check: Reader) -> Result<Checked> {
    let checked = check.finish()?;
    let chip = &mut Chip::open(mtd, None)?;
    restore::check(chip, Some(&stock(&checked)))?;
    ubi::check(chip, &checked)?;
    Ok(checked)
}

fn stock(checked: &Checked) -> Stock<'_> {
    Stock {
        uboot: checked.boot.uboot(),
        load: checked.boot.load(),
    }
}

/// Whether a slot holds a file of `size` bytes in memory until the file's
/// checks pass, rather than writing the file into `slot` as it arrives.
fn holds(size: u64, slot: Slot, sys: &System) -> bool {
    let holds = match (sys.mem_available)() {
        Ok(free) => {
            log::info!("return to stock: {free} bytes of memory available for a {size}-byte file");
            free >= size + MARGIN
        }
        Err(e) => {
            log::warn!("return to stock: MemAvailable: {e}");
            false
        }
    };
    match holds {
        true => log::info!("return to stock: holding the file in memory until its checks pass"),
        false => log::info!(
            "return to stock: writing the file into slot {} as it arrives",
            slot.name()
        ),
    }
    holds
}

/// Refuses unless `MemAvailable` covers `size` bytes and [`MARGIN`].
pub(crate) fn room(size: u64, sys: &System) -> Result<()> {
    let free = (sys.mem_available)()?;
    log::info!("return to stock: {free} bytes of memory available for a {size}-byte file");
    if free < size + MARGIN {
        return Err(UpdateError::Refused(format!(
            "the return to stock needs {} bytes of memory; {free} are available",
            size + MARGIN
        )));
    }
    Ok(())
}

pub(crate) fn log_mem(sys: &System, when: &str) {
    match (sys.mem_available)() {
        Ok(free) => log::info!("return to stock: {free} bytes of memory available {when}"),
        Err(e) => log::warn!("return to stock: MemAvailable: {e}"),
    }
}

/// Step 2, after a read-back with `reverify`.
pub(crate) fn commit(
    mtd: &mut dyn Mtd,
    running: &Running,
    file: &StockFile,
    reverify: bool,
    phase: &mut dyn FnMut(UpdatePhase),
) -> Result<()> {
    let StockFile {
        slot,
        written,
        other_model,
    } = file;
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
    let value = staged::Staged {
        slot,
        size: written.size as u32,
        sha256: written.sha256[..].try_into().expect("a SHA-256"),
        other_model: *other_model,
    };
    let full = |_| UpdateError::Layout("the boot state is full".into());
    policy::request_return(&mut env, value.to_string().as_bytes()).map_err(full)?;
    state.save(&env)?;
    log::info!(
        "firmware update: recovery returns the phone to stock at the next restart, from slot {}",
        slot.name()
    );
    Ok(())
}

/// `odp_stock`'s value: the slot, the file's size and SHA-256, and whether
/// the file may be for another model.
pub(crate) fn parse(value: &str) -> Option<(Slot, u64, &str, bool)> {
    let mut words = value.split(' ');
    let slot = match words.next()? {
        "a" => Slot::A,
        "b" => Slot::B,
        _ => return None,
    };
    let size = words.next()?.parse().ok()?;
    let sha256 = words.next()?;
    let other_model = match words.next()? {
        "0" => false,
        "1" => true,
        _ => return None,
    };
    words
        .next()
        .is_none()
        .then_some((slot, size, sha256, other_model))
}
