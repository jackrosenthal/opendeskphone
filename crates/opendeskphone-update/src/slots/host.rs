//! The process around a write the boot code depends on.

use std::io;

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

/// Runs `f` with the process held, and releases the process after.
pub(crate) fn held<T>(
    host: &mut dyn LoaderHost,
    f: impl FnOnce(&mut dyn LoaderHost) -> Result<T>,
) -> Result<T> {
    host.hold().map_err(|e| {
        UpdateError::Io(std::io::Error::new(
            e.kind(),
            format!("holding memory: {e}"),
        ))
    })?;
    let r = f(host);
    host.release();
    r
}
