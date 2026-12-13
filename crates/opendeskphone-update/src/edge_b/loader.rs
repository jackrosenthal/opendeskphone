//! The loader write: block 0 rebuilt from the device's header and
//! preloader and a loader package's loader.
//!
//! Block 0 has one copy, and the boot ROM finds no loader while the block
//! is erased or half programmed, so the write runs in as short a window as
//! the process can make: every buffer is filled first, memory is locked,
//! the OOM killer and the usual signals are held off, and the watchdog is
//! fed just before the erase.  The block is never skipped and never marked
//! bad.

use std::io;

use odp_edge_b_boot::layout::{BLOCK, LOADER};
use odp_edge_b_boot::{Env, block0, policy};
use opendeskphone_hal::{Mtd, MtdPartition};
use semver::Version;

use super::{Boot, Running};
use crate::error::{Result, UpdateError};

/// Writes of block 0 before the previous block 0 goes back.
const ATTEMPTS: usize = 3;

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

/// Block 0 as a loader package rebuilds it, and as it is now.
pub(crate) struct Prepared {
    image: Vec<u8>,
    previous: Vec<u8>,
}

/// Checks that `loader`, of loader package `version`, may replace the
/// installed loader, and builds block 0.  Refused unless a confirmed slot
/// runs, out of trial; and refused when the loader is installed already, or
/// block 0 is marked bad or fails its header or preloader CRC.
pub(crate) fn prepare(
    mtd: &mut dyn Mtd,
    running: &Running,
    env: &Env,
    version: &Version,
    loader: &[u8],
) -> Result<Prepared> {
    let refused = |m: String| Err(UpdateError::Refused(m));
    if !matches!(running.boot, Boot::Good(_)) || policy::on_trial(env) {
        return refused("a loader is written only from a confirmed slot, out of trial".into());
    }
    let mut part = mtd.open(LOADER.name)?;
    if part.info().erase_size != BLOCK {
        return Err(UpdateError::Layout(format!(
            "{}: blocks of {} bytes, not {BLOCK}",
            LOADER.name,
            part.info().erase_size
        )));
    }
    if part.is_bad(0)? {
        return refused("block 0 is marked bad".into());
    }
    let mut previous = vec![0; BLOCK as usize];
    part.read(0, &mut previous)?;
    if let Err(e) = block0::device(&previous) {
        return refused(format!("block 0: {e}"));
    }
    if block0::check(&previous).is_ok_and(|(_, installed)| installed == loader) {
        return refused(format!("loader {version} is installed already"));
    }
    let mut image = vec![0; BLOCK as usize];
    let n = block0::pack(&previous, loader, &mut image)
        .map_err(|e| UpdateError::Image(format!("the loader: {e}")))?;
    image.truncate(n);
    Ok(Prepared { image, previous })
}

/// Writes the prepared block 0: erases block 0, programs the pages that
/// hold the image, and reads them back, up to [`ATTEMPTS`] times; then
/// writes the previous block 0 back and fails.
pub(crate) fn write(mtd: &mut dyn Mtd, p: &Prepared, host: &mut dyn LoaderHost) -> Result<()> {
    let mut part = mtd.open(LOADER.name)?;
    let page = part.info().write_size.max(1) as usize;
    let used = p
        .previous
        .iter()
        .rposition(|&b| b != 0xff)
        .map_or(0, |i| i + 1)
        .next_multiple_of(page);
    let previous = &p.previous[..used];
    let mut back = vec![0; p.previous.len()];
    host.hold()
        .map_err(|e| UpdateError::Io(io::Error::new(e.kind(), format!("holding memory: {e}"))))?;
    let result = (|| {
        for attempt in 1..=ATTEMPTS {
            host.feed_watchdog();
            match program(part.as_mut(), &p.image, &mut back) {
                Ok(true) => return Ok(()),
                Ok(false) => log::warn!("{}: block 0 reads back wrong ({attempt})", LOADER.name),
                Err(e) => log::warn!("{}: block 0: {e} ({attempt})", LOADER.name),
            }
        }
        host.feed_watchdog();
        let restored = matches!(program(part.as_mut(), previous, &mut back), Ok(true));
        Err(UpdateError::Verify(format!(
            "block 0 did not read back after {ATTEMPTS} writes; {}",
            match restored {
                true => "the previous block 0 is back",
                false => "the previous block 0 did not read back either",
            }
        )))
    })();
    host.release();
    if result.is_ok() {
        log::info!("{}: block 0 written", LOADER.name);
    }
    result
}

/// Erases block 0, programs `data`, and reads `data`'s pages back.
fn program(part: &mut dyn MtdPartition, data: &[u8], back: &mut [u8]) -> Result<bool> {
    part.erase(0)?;
    if !data.is_empty() {
        part.write(0, data)?;
    }
    let back = &mut back[..data.len()];
    part.read(0, back)?;
    Ok(back == data)
}
