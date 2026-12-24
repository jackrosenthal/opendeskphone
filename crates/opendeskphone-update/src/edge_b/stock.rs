//! Stock firmware files, which return the phone to stock.  A slot stages
//! a file in the other slot's root volume for recovery; recovery holds an
//! uploaded file in memory:
//!
//! | Step | Action | If power is cut |
//! | --- | --- | --- |
//! | 1 | Check the file as the bytes arrive, and mtd0 as the return's check would find it: before the first byte, and with the file's U-Boot at the end.  From a slot: save `odp_<t>=`, write the file into volume `rootfs_<t>`, and read it back.  In recovery: refuse unless `MemAvailable` covers the file and [`MARGIN`], and keep the file in memory | The running system boots |
//! | 2 | From a slot: save `odp_stock=<t> <size> <sha256> <other_model>` and `odp_recovery=1` | Recovery boots, and runs step 3 |
//! | 3 | In recovery, after step 2: remove `odp_stock`; refuse unless `MemAvailable` covers the file and [`MARGIN`]; read `rootfs_<t>` into memory, and refuse unless its size and SHA-256 are the variable's; check the file as in step 1, past the model check when `<other_model>` is 1 | The confirmed slot boots, with the file staged |
//!
//! Recovery then returns the phone to stock ([`restore`]).  A dry run
//! refuses the return, which erases `ubi`.
//!
//! The model check takes the boot part's preloader, and the boot part is
//! the file's last.  So a slot holds a file that it reads once in memory
//! until every check passes, and only then saves `odp_<t>=`, which keeps
//! the slot for a refused file.  When `MemAvailable` does not cover the
//! file and [`MARGIN`], the slot writes the file as the bytes arrive.

use std::io::{self, Read};
use std::path::PathBuf;
use std::sync::Arc;

use odp_edge_b_boot::layout::UBI;
use odp_edge_b_boot::{Slot, policy};
use opendeskphone_hal::Mtd;
use opendeskphone_state::{Bank, Model, UpdatePhase};
use procfs_core::{FromRead, Meminfo};
use sha2::{Digest, Sha256};

use super::chip::Chip;
use super::package::{self, Written};
use super::state::BootState;
use super::ubi::rootfs;
use super::{LoaderHost, Pass, Running, bank};
use crate::error::{Result, UpdateError};
use crate::flash;
use crate::install::Options;
use odp_edge_b_stock::file::{self as stockfw, Checked, HEADER_LEN, Kind, Reader};
use odp_edge_b_stock::restore::{self, Phase, Stock};
use odp_edge_b_stock::{self as shared, ubi};

/// The boot state's variable for a file a slot staged.
pub(crate) const STOCK: &str = "odp_stock";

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
    checked: Checked,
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
            Staging::Slot {
                slot,
                written,
                other_model,
            } => f
                .debug_struct("StockFile")
                .field("slot", slot)
                .field("written", written)
                .field("other_model", other_model)
                .finish(),
            Staging::Held(h) => f
                .debug_struct("StockFile")
                .field("held", &h.file.len())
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

/// A stock file read and checked: its version, whether the boot part's
/// preloader is the phone's, and where the file is.
pub(crate) struct Staged {
    pub version: String,
    pub same_model: bool,
    pub file: StockFile,
}

/// Step 1, on a file whose first bytes [`stockfw::is_stock`] takes.  With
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
    if options.dry_run {
        return Err(UpdateError::Refused(
            "a dry run leaves UBI alone, which the return to stock erases".into(),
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
    let file = match running.boot.slot() {
        Some(_) => {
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
            Staged {
                version: header.version,
                same_model: checked.same_model,
                file: StockFile(Staging::Slot {
                    slot,
                    written,
                    other_model: options.allow_other_model,
                }),
            }
        }
        None => {
            room(size, sys)?;
            let mut file = Vec::with_capacity(size as usize);
            file.extend_from_slice(&head);
            phase(UpdatePhase::Receiving { percent: 0 });
            loop {
                let n = reader.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                check.feed(&buf[..n])?;
                file.extend_from_slice(&buf[..n]);
                phase(UpdatePhase::Receiving {
                    percent: flash::percent(file.len() as u64, size),
                });
            }
            let checked = finish(mtd, check)?;
            log_mem(sys, "with the stock firmware file in memory");
            Staged {
                version: header.version,
                same_model: checked.same_model,
                file: StockFile(Staging::Held(Arc::new(Held { file, checked }))),
            }
        }
    };
    log::info!(
        "firmware update: stock firmware {} for {}{}",
        file.version,
        match file.same_model {
            true => model.name(),
            false => "another model",
        },
        match file.file.slot() {
            Some(slot) => format!(", in slot {slot:?} for recovery"),
            None => String::new(),
        }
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

/// Step 2 for a slot's file, after a read-back with `reverify`; in
/// recovery, the return.
pub(crate) fn commit(
    mtd: &mut dyn Mtd,
    running: &Running,
    file: &StockFile,
    reverify: bool,
    host: Option<&mut (dyn LoaderHost + '_)>,
    phase: &mut dyn FnMut(UpdatePhase),
) -> Result<()> {
    let (slot, written, other_model) = match &file.0 {
        Staging::Slot {
            slot,
            written,
            other_model,
        } => (*slot, written, *other_model),
        Staging::Held(held) => {
            let host = host.ok_or_else(|| {
                UpdateError::Refused("the return to stock needs the watchdog's feeder".into())
            })?;
            return run(mtd, &held.file, &held.checked, host, phase);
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
    model: Model,
    options: &Options,
    sys: &System,
    phase: &mut dyn FnMut(UpdatePhase),
) -> Result<Option<Staged>> {
    let mut state = BootState::open(mtd)?;
    let mut env = state.env();
    let Some(value) = env.get(STOCK).map(<[u8]>::to_vec) else {
        return Ok(None);
    };
    if options.dry_run {
        return Err(UpdateError::Refused(
            "a dry run leaves UBI alone, which the return to stock erases".into(),
        ));
    }
    env.remove(STOCK);
    state.save(&env)?;
    let value = String::from_utf8_lossy(&value);
    let (slot, size, sha256, other_model) =
        parse(&value).ok_or_else(|| UpdateError::Refused(format!("{STOCK} reads {value:?}")))?;
    room(size, sys)?;
    phase(UpdatePhase::Checking);
    mtd.ubi_attach(UBI.name)?;
    let name = rootfs(slot).name;
    let mut vol = mtd.ubi_volume(name)?;
    let mut file = vec![0; size as usize];
    for (i, chunk) in file.chunks_mut(CHUNK).enumerate() {
        vol.read((i * CHUNK) as u64, chunk)?;
    }
    drop(vol);
    log_mem(sys, "with the stock firmware file in memory");
    if hex::encode(Sha256::digest(&file)) != sha256 {
        return Err(UpdateError::Verify(format!(
            "{name} does not read back as staged"
        )));
    }
    let device = restore::check(&mut Chip::open(mtd, None)?, None)?;
    let mut check = Reader::new(device, model.name(), other_model);
    check.feed(&file)?;
    let checked = check.finish()?;
    Ok(Some(Staged {
        version: checked.header.version.clone(),
        same_model: checked.same_model,
        file: StockFile(Staging::Held(Arc::new(Held { file, checked }))),
    }))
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

/// The return with `file`, which `checked` describes.
fn run(
    mtd: &mut dyn Mtd,
    file: &[u8],
    checked: &Checked,
    host: &mut dyn LoaderHost,
    phase: &mut dyn FnMut(UpdatePhase),
) -> Result<()> {
    mtd.ubi_detach(UBI.name)?;
    let parts = stockfw::File::new(file, &checked.header);
    let ubi = |chip: &mut dyn shared::Chip, phase: &mut dyn FnMut(Phase)| {
        ubi::write(
            chip,
            parts.payload(Kind::Rootfs),
            checked.rootfs.lebs(),
            parts.payload(Kind::Obifs),
            &mut |percent| phase(Phase::Ubi { percent }),
        )
    };
    let mut phase = |p| {
        phase(match p {
            Phase::Checking => UpdatePhase::Checking,
            Phase::Uboot { percent } => UpdatePhase::WritingKernel {
                percent: percent as u8,
            },
            Phase::Ubi { percent } => UpdatePhase::WritingRootfs {
                percent: percent as u8,
            },
            Phase::Finishing => UpdatePhase::Committing,
        })
    };
    let done = restore::restore_stock(
        &mut Chip::open(mtd, Some(host))?,
        &stock(checked),
        ubi,
        &mut phase,
    );
    done.map_err(|e| match slots_gone(mtd) {
        true => UpdateError::Io(io::Error::other(format!(
            "{e}; Open Desk Phone is removed, and recovery waits for an upload"
        ))),
        false => e.into(),
    })?;
    log::info!(
        "return to stock: done with {}; stock boots at the next restart",
        checked.header.version
    );
    Ok(())
}

/// Whether neither slot holds firmware.
fn slots_gone(mtd: &mut dyn Mtd) -> bool {
    BootState::open(mtd).is_ok_and(|s| {
        let env = s.env();
        [Slot::A, Slot::B]
            .into_iter()
            .all(|slot| policy::version(&env, slot).is_none())
    })
}
