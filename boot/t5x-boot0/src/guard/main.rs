//! The first stage in front of the loader.  The miniloader starts any image
//! whose hash is right, again and again, even when the image hangs.  So the
//! guard arms the SoC's watchdog before the loader runs, and after a failed
//! start, the guard starts the copy of stock's U-Boot in the partition
//! `uboot`.  Once armed, the watchdog only stops with a
//! restart, and stock never feeds the watchdog, so U-Boot starts without.
//!
//! The guard depends on as little as possible: every wait ends without a
//! timer, and only the clocks of the miniloader are in use.
//!
//! Host builds are the tests.

#![cfg_attr(target_os = "none", no_std, no_main)]
#![cfg_attr(not(target_os = "none"), allow(dead_code))]

#[path = "../phone/flash.rs"]
#[cfg(target_os = "none")]
#[allow(dead_code)]
mod flash;
#[cfg(target_os = "none")]
mod start;
mod uboot;

#[cfg(target_os = "none")]
use start::{Phone, soc};

/// For `odp-boot-ubi` and `odp-t5x-boot`, which allocate only in functions that
/// the guard does not use.
#[cfg(target_os = "none")]
mod heap {
    use core::alloc::{GlobalAlloc, Layout};

    struct NoHeap;

    #[global_allocator]
    static HEAP: NoHeap = NoHeap;

    // SAFETY: gives no memory.
    unsafe impl GlobalAlloc for NoHeap {
        unsafe fn alloc(&self, _: Layout) -> *mut u8 {
            core::ptr::null_mut()
        }
        unsafe fn dealloc(&self, _: *mut u8, _: Layout) {}
    }
}

#[cfg(not(target_os = "none"))]
fn main() {}
