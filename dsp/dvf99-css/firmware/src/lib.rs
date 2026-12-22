//! What every CSS image shares: the vectors and the reset path, the blocks'
//! registers, the shared region, and the frame interrupt.
//!
//! An image links with `-Tlink.x`, which build.rs puts on the linker's
//! search path, and defines three symbols for the vectors:
//!
//! - `extern "C" fn main() -> !`, which calls [`run`], whose loop runs
//!   between frame interrupts.
//! - `extern "C" fn fiq()`, the frame interrupt, which starts with
//!   [`frame`].
//! - `extern "C" fn fault(code: u32, address: u32) -> !`, for exceptions,
//!   with a [`dvf99_css_shm::fault`] code and the faulting instruction's
//!   address.  The panic handler calls `fault` too.

#![no_std]

pub mod hw;
mod start;

use core::cell::UnsafeCell;
use core::panic::PanicInfo;
use core::ptr;
use dvf99_css_audio::{Engine, Hardware, Region};
use dvf99_css_shm::{BOOT_OFFSET, Boot, Control};

/// State for the frame interrupt or for the main loop.
pub struct Global<T>(UnsafeCell<T>);

// SAFETY: one core, and each value is the FIQ handler's, which `main` gives
// up before unmasking the FIQ, or the main loop's.
unsafe impl<T> Sync for Global<T> {}

impl<T> Global<T> {
    pub const fn new(value: T) -> Global<T> {
        Global(UnsafeCell::new(value))
    }

    /// # Safety
    ///
    /// No other reference to the value may be live.
    #[allow(clippy::mut_from_ref)]
    pub unsafe fn get(&self) -> &mut T {
        // SAFETY: the caller's.
        unsafe { &mut *self.0.get() }
    }
}

// SAFETY: an empty region.
static SHM: Global<Region> = Global::new(unsafe { Region::new(ptr::null_mut(), 0) });

/// The frame interrupt's priority; the only line enabled.
const FRAME_PRIORITY: u32 = 1;

/// The shared region the loader wrote into the boot block.
fn shared_region() -> Region {
    // SAFETY: the loader wrote the boot block before releasing the core.
    let boot = unsafe { ptr::read_volatile(BOOT_OFFSET as *const Boot) };
    let size = if boot.base % 4 == 0 { boot.size } else { 0 };
    // SAFETY: the host reserves the region for the firmware.
    unsafe { Region::new(boot.base as *mut u8, size as usize) }
}

/// Finds the shared region, calls `init` with the interrupts masked,
/// publishes the control block, and then serves frame interrupts forever,
/// calling `work` with the region after each until `work` returns false.
pub fn run(init: impl FnOnce(&mut Region), mut work: impl FnMut(&mut Region) -> bool) -> ! {
    // SAFETY: the FIQ is masked.
    let shm = unsafe { SHM.get() };
    *shm = shared_region();
    let mut main = shared_region();
    hw::plicu::init();
    hw::timer2::start();
    init(shm);
    hw::bmp::start(&hw::bmp::FRAME);
    Engine::publish(shm);
    hw::plicu::route_fiq(hw::plicu::FRAME, FRAME_PRIORITY);
    hw::enable_fiq();
    loop {
        while work(&mut main) {}
        // Work that a frame interrupt leaves after `work` returns waits
        // for the next one.
        hw::wait_for_interrupt();
    }
}

/// Acknowledges the frame interrupt, and returns the shared region.
///
/// # Safety
///
/// Only `fiq` calls this, once per interrupt, and drops the region before
/// returning.
pub unsafe fn frame() -> &'static mut Region {
    hw::plicu::clear(hw::plicu::FRAME);
    // SAFETY: the FIQ handler alone touches the region once `run` unmasks
    // the FIQ, and the FIQ does not nest.
    unsafe { SHM.get() }
}

/// Masks the interrupts, records a fault in the control block, and rings
/// the host's doorbell.
pub fn report_fault(code: u32, address: u32) {
    hw::disable_interrupts();
    // The interrupted code never resumes, so its view of the region is
    // dead.
    let mut shm = shared_region();
    dvf99_css_audio::fault(&mut shm, code, address);
    let frames = shm.read(core::mem::offset_of!(Control, frames));
    hw::Board.doorbell(frames);
}

/// Waits for interrupts forever.
pub fn halt() -> ! {
    loop {
        hw::wait_for_interrupt();
    }
}

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    unsafe extern "C" {
        fn fault(code: u32, address: u32) -> !;
    }
    // SAFETY: the image defines `fault`.
    unsafe { fault(dvf99_css_shm::fault::PANIC, 0) }
}
