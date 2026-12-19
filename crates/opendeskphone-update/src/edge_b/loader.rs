//! Loader updates.  mtd0 holds two copies of the loader, front and back,
//! and the preloader's scan takes the first copy header it meets.  An
//! update writes the copy not in use, then switches copies with one
//! operation, the commit, which a power cut can leave half done:
//!
//! | Copy in use | Writes, in order | Commit |
//! | --- | --- | --- |
//! | Front | Erase the back header, write the back loader, write the back header | Erase the front header |
//! | Back | Write the front loader | Program the front header, page 0 first |
//!
//! The commit runs with the process held in memory and the watchdog fed,
//! after the `odp_mtd0` record that the repair at the next boot finishes a
//! cut commit by.  A front header that does not read back is programmed
//! again, up to 3 passes, before the block is erased under the `back`
//! record, which leaves the back copy in use.  From Back, a front header
//! block that does not read erased is erased first, under `back`.  Block 0
//! is never written, and no block is marked bad.

use std::io;

use odp_edge_b_boot::Env;
use odp_edge_b_boot::layout::{BLOCK, LOADER, Placement};
use odp_edge_b_boot::mtd0::{self, Block0, Header};
use odp_edge_b_boot::scan::{self, Snapshot, State};
use odp_edge_b_boot::store::{RECORD, Record};
use opendeskphone_hal::{Mtd, MtdPartition};
use semver::Version;

use super::Running;
use super::raw::{self, Image, TRIES};
use super::state::BootState;
use crate::error::{Result, UpdateError};

/// What a loader write needs from the process around it.
pub trait LoaderHost {
    /// Holds the process in memory and against the OOM killer, `SIGHUP`,
    /// `SIGTERM`, `SIGINT`, and `SIGPIPE` until [`LoaderHost::release`].
    fn hold(&mut self) -> io::Result<()>;
    fn release(&mut self);
    fn feed_watchdog(&mut self);
}

/// [`LoaderHost`] for a Linux process: `mlockall`, an OOM score of -1000,
/// and the four signals ignored, each put back on release.  `feed` feeds
/// the watchdog.
pub struct ProcessHost<F> {
    feed: F,
    saved: Option<Saved>,
}

struct Saved {
    oom: Option<String>,
    actions: Vec<(libc::c_int, libc::sigaction)>,
}

const OOM_SCORE: &str = "/proc/self/oom_score_adj";
const SIGNALS: [libc::c_int; 4] = [libc::SIGHUP, libc::SIGTERM, libc::SIGINT, libc::SIGPIPE];

impl<F: FnMut()> ProcessHost<F> {
    pub fn new(feed: F) -> Self {
        ProcessHost { feed, saved: None }
    }
}

impl<F: FnMut()> LoaderHost for ProcessHost<F> {
    fn hold(&mut self) -> io::Result<()> {
        // SAFETY: flags only.
        if unsafe { libc::mlockall(libc::MCL_CURRENT | libc::MCL_FUTURE) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let saved = self.saved.insert(Saved {
            oom: std::fs::read_to_string(OOM_SCORE).ok(),
            actions: Vec::new(),
        });
        let mut held = std::fs::write(OOM_SCORE, "-1000");
        for sig in SIGNALS {
            if held.is_err() {
                break;
            }
            // SAFETY: an all-zero `sigaction` is valid, and both pointers
            // are to live `sigaction`s.
            unsafe {
                let mut ignore: libc::sigaction = std::mem::zeroed();
                ignore.sa_sigaction = libc::SIG_IGN;
                let mut old: libc::sigaction = std::mem::zeroed();
                if libc::sigaction(sig, &ignore, &mut old) == 0 {
                    saved.actions.push((sig, old));
                } else {
                    held = Err(io::Error::last_os_error());
                }
            }
        }
        if held.is_err() {
            self.release();
        }
        held
    }

    fn release(&mut self) {
        let Some(saved) = self.saved.take() else {
            return;
        };
        for (sig, old) in saved.actions {
            // SAFETY: `old` is the action `sigaction` returned.
            unsafe { libc::sigaction(sig, &old, std::ptr::null_mut()) };
        }
        if let Some(oom) = saved.oom {
            let _ = std::fs::write(OOM_SCORE, oom.trim());
        }
        // SAFETY: no arguments.
        unsafe { libc::munlockall() };
    }

    fn feed_watchdog(&mut self) {
        (self.feed)()
    }
}

/// A loader update's copy, checked against the flash the update will
/// leave.
pub(crate) struct Prepared {
    placement: Placement,
    /// The copy in use.
    from: State,
    header: Vec<u8>,
    loader: Vec<u8>,
}

impl Prepared {
    /// The new copy's header block and loader block.
    fn blocks(&self) -> (u32, u32) {
        let p = &self.placement;
        match self.from {
            State::Front => (p.back_header, p.back_loader),
            _ => (p.front_header, p.front_loader),
        }
    }

    /// The `front` record for this copy, after `n` passes over the front
    /// header that followed the first.
    fn front_record(&self, n: u8) -> Record {
        Record::Front {
            size: self.loader.len() as u32,
            crc: Header::parse(&self.header).load_crc,
            n,
        }
    }

    fn to(&self) -> State {
        match self.from {
            State::Front => State::Back,
            _ => State::Front,
        }
    }

    /// `flash` after the update and its commit.
    fn applied(&self, flash: &Snapshot, written: bool) -> Snapshot {
        let mut f = flash.clone();
        let (header, loader) = self.blocks();
        if !written {
            for block in [header, loader] {
                f.erase(block);
            }
            f.write(loader * BLOCK, &self.loader);
        }
        match self.from {
            State::Front => {
                if !written {
                    f.write(header * BLOCK, &self.header);
                }
                f.erase(self.placement.front_header);
            }
            _ => {
                f.erase(header);
                f.write(header * BLOCK, &self.header);
            }
        }
        f
    }
}

/// Checks that `loader`, of loader package `version`, may replace the
/// installed loader, and builds the copy not in use.  Refused unless a
/// confirmed slot runs, out of trial; see [`plan`] for the rest.  A
/// firmware package's loader skips this rule ([`install_carried`]).
pub(crate) fn prepare(
    mtd: &mut dyn Mtd,
    running: &Running,
    env: &Env,
    version: &Version,
    loader: &[u8],
) -> Result<Prepared> {
    if !running.confirmed(env) {
        return Err(UpdateError::Refused(
            "a loader is written only from a confirmed slot, out of trial".into(),
        ));
    }
    let p = plan(mtd, env, loader)?;
    log::info!("loader {version}: the {:?} copy is in use", p.from);
    Ok(p)
}

/// Builds the copy not in use from `loader` and the header block of the
/// copy in use.  Refused when an `odp_mtd0` record remains, when mtd0's bad
/// blocks differ from the migration's, when block 0 holds neither H0 nor
/// erased pages, when the boot code loads neither copy, or when the flash
/// the update would leave does not boot the new copy, with block 0 as is
/// and erased.
pub(crate) fn plan(mtd: &mut dyn Mtd, env: &Env, loader: &[u8]) -> Result<Prepared> {
    let refused = |m: String| Err(UpdateError::Refused(m));
    if env.get(RECORD).is_some() {
        return refused(format!(
            "an earlier write of {} did not finish; the repair at the next start finishes it",
            LOADER.name
        ));
    }
    let mut part = raw::open(mtd)?;
    let flash = raw::snapshot(part.as_mut())?;
    let Some(placement) = flash.placement() else {
        return refused(format!(
            "{} lacks the good blocks for the loader's copies",
            LOADER.name
        ));
    };
    raw::same_marks(env, &placement)?;
    match flash.block0() {
        Block0::H0 | Block0::Erased => {}
        b => return refused(format!("block 0 holds {}, not H0", b.as_str())),
    }
    let p = &placement;
    let boot = scan::boot(&flash);
    let from = scan::state(&boot, p);
    let (chosen, header_block, loader_block) = match from {
        State::Front if !boot.hangs() => (p.front_header, p.back_header, p.back_loader),
        State::Back if !boot.hangs() => (p.back_header, p.front_header, p.front_loader),
        _ => return refused("the boot code loads neither of the loader's copies".into()),
    };
    let device = raw::device(&flash, chosen)?;
    let loader = mtd0::loader_image(loader)
        .map_err(|e| UpdateError::Image(format!("the loader: {e}")))?
        .to_vec();
    let header = raw::header(|out| {
        mtd0::copy_header(
            &device,
            p.meet(header_block),
            loader_block * BLOCK,
            &loader,
            out,
        )
    })?;
    let prepared = Prepared {
        placement,
        from,
        header,
        loader,
    };
    if !raw::boots(
        &prepared.applied(&flash, false),
        p,
        prepared.to(),
        &prepared.loader,
    ) {
        return refused("the boot code would not load the new loader".into());
    }
    Ok(prepared)
}

/// Writes the prepared copy, checks the flash, sets the record, and
/// commits.
pub(crate) fn write(mtd: &mut dyn Mtd, prep: &Prepared, host: &mut dyn LoaderHost) -> Result<()> {
    let mut part = raw::open(mtd)?;
    let (header, loader) = prep.blocks();
    let p = &prep.placement;
    if prep.from == State::Front {
        part.erase(u64::from(header * BLOCK))?;
    } else if !raw::snapshot(part.as_mut())?.is_erased(header) {
        log::warn!(
            "{}: block {header} does not read erased; erasing the block first",
            LOADER.name
        );
        let erased = raw::held(host, |host| {
            raw::record(mtd, Some(Record::Back))?;
            raw::erase(part.as_mut(), header, TRIES, host)
        })?;
        if !erased {
            return Err(UpdateError::Verify(format!(
                "block {header} does not read erased; the repair at the next start erases the block again"
            )));
        }
        raw::record(mtd, None)?;
    }
    raw::write_block(part.as_mut(), loader, &prep.loader, false, host)?;
    if prep.from == State::Front {
        raw::write_block(part.as_mut(), header, &prep.header, true, host)?;
    }
    let flash = raw::snapshot(part.as_mut())?;
    if !raw::boots(&prep.applied(&flash, true), p, prep.to(), &prep.loader) {
        return Err(UpdateError::Verify(
            "the new copy reads back, but the boot code would not load the loader".into(),
        ));
    }
    let done = raw::held(host, |host| {
        let record = match prep.from {
            State::Front => Record::Back,
            _ => prep.front_record(0),
        };
        raw::record(mtd, Some(record))?;
        commit(mtd, part.as_mut(), prep, host)
    })?;
    if done != Commit::Torn {
        raw::record(mtd, None)?;
    }
    match done {
        Commit::Done => {
            log::info!(
                "{}: the {:?} copy holds the new loader",
                LOADER.name,
                prep.to()
            );
            Ok(())
        }
        Commit::Kept => Err(UpdateError::Verify(format!(
            "the front header did not read back; the {:?} copy stays in use",
            prep.from
        ))),
        Commit::Torn => Err(UpdateError::Verify(format!(
            "block {} reads back neither written nor erased; the repair at the next start retries",
            p.front_header
        ))),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Commit {
    Done,
    /// The copy in use stays in use, as the flash reads back.
    Kept,
    Torn,
}

/// The commit.  From Front, the front header's erase, up to 1 + [`TRIES`]
/// times until the block reads erased; from Back, the front header's
/// program, then up to [`TRIES`] passes again from the first page that
/// does not read back, then up to [`TRIES`] erases under `back`.
fn commit(
    mtd: &mut dyn Mtd,
    part: &mut dyn MtdPartition,
    prep: &Prepared,
    host: &mut dyn LoaderHost,
) -> Result<Commit> {
    let block = prep.placement.front_header;
    if prep.from == State::Front {
        return Ok(match raw::erase(part, block, 1 + TRIES, host)? {
            true => Commit::Done,
            false => Commit::Torn,
        });
    }
    let image = Image {
        block,
        first: 0,
        data: &prep.header,
    };
    let mut n = 0;
    let record = |n| prep.front_record(n);
    if raw::complete(part, &image, 0, host)?
        || raw::again(
            mtd,
            part,
            &image,
            &mut n,
            raw::PASSES,
            record,
            raw::first_wrong,
            host,
        )?
    {
        return Ok(Commit::Done);
    }
    log::warn!(
        "{}: block {block} does not take the front header; erasing the block",
        LOADER.name
    );
    raw::record(mtd, Some(Record::Back))?;
    Ok(match raw::erase(part, block, TRIES, host)? {
        true => Commit::Kept,
        false => Commit::Torn,
    })
}

/// Whether the boot code loads `loader` already, with block 0 as it is and
/// with block 0 erased.
pub(crate) fn in_use(mtd: &mut dyn Mtd, loader: &[u8]) -> Result<bool> {
    let flash = raw::snapshot(raw::open(mtd)?.as_mut())?;
    let Some(p) = flash.placement() else {
        return Ok(false);
    };
    Ok(raw::loads(&flash, &p).is_some_and(|(state, _)| raw::boots(&flash, &p, state, loader)))
}

/// Writes `loader`, a firmware package's, as [`write_loader`] does, unless
/// the boot code loads it already.  Every install of the package writes
/// the loader, whatever system runs: a cut write leaves the boot code
/// loading the old or the new copy, and the repair at the next start
/// finishes the switch, from a slot or from the recovery system.
pub(crate) fn install_carried(
    mtd: &mut dyn Mtd,
    loader: &[u8],
    host: &mut dyn LoaderHost,
) -> Result<super::CarriedLoader> {
    if in_use(mtd, loader)? {
        return Ok(super::CarriedLoader::Current);
    }
    write_loader(mtd, loader, host)?;
    Ok(super::CarriedLoader::Written)
}

/// Writes `loader` into the loader copy not in use and switches copies,
/// as a loader package does, without the package's checks of the running
/// system.
pub fn write_loader(mtd: &mut dyn Mtd, loader: &[u8], host: &mut dyn LoaderHost) -> Result<()> {
    let env = BootState::open(mtd)?.env();
    let prepared = plan(mtd, &env, loader)?;
    write(mtd, &prepared, host)
}
