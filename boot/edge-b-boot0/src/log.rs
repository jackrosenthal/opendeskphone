//! The RAM log: console output kept in SDRAM outside the kernel's memory,
//! for Linux to read.  The log is text from its start, ends in a NUL, and
//! stops growing when full.

use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};

pub const BASE: usize = 0xC9FF_0000;
pub const LEN: usize = 0x1_0000;

static END: AtomicUsize = AtomicUsize::new(0);

pub fn init() {
    // SAFETY: the log's SDRAM is the loader's alone.
    unsafe { (BASE as *mut u8).write_volatile(0) };
}

pub fn push(c: u8) {
    let end = END.load(Relaxed);
    if end + 1 < LEN {
        let at = (BASE + end) as *mut u8;
        // SAFETY: as in `init`, and `end + 1` lies inside the log.
        unsafe {
            at.write_volatile(c);
            at.add(1).write_volatile(0);
        }
        END.store(end + 1, Relaxed);
    }
}
