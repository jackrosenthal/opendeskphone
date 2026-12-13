//! The ARM926EJ-S system control coprocessor: MMU and cache control.
//!
//! The board's start code sets the cache state before any stack exists:
//! data cache cleaned and off, MMU off, TLBs and instruction cache
//! invalidated, instruction cache on.  The loader leaves the data cache
//! off, so DMA needs no cache maintenance.

use core::arch::asm;

/// Control register bits.
pub const MMU: u32 = 1 << 0;
pub const DCACHE: u32 = 1 << 2;
pub const ICACHE: u32 = 1 << 12;

pub fn control() -> u32 {
    let v: u32;
    unsafe { asm!("mrc p15, 0, {}, c1, c0, 0", out(reg) v, options(nomem, nostack)) };
    v
}

/// # Safety
///
/// Turning the MMU or a cache on or off changes what memory accesses see.
pub unsafe fn set_control(v: u32) {
    unsafe { asm!("mcr p15, 0, {}, c1, c0, 0", in(reg) v, options(nostack)) };
}

/// Invalidates both caches, without writing anything back.
pub fn invalidate_caches() {
    unsafe { asm!("mcr p15, 0, {}, c7, c7, 0", in(reg) 0, options(nostack)) };
}

/// The cache state U-Boot hands Linux: instruction cache off, then both
/// caches invalidated.  The MMU and the data cache stay off, as the start
/// code left them.
///
/// # Safety
///
/// The data cache must be off since the start code ran, and the calling
/// code's virtual and physical addresses must be equal.
pub unsafe fn prepare_for_linux() {
    unsafe { set_control(control() & !ICACHE) };
    invalidate_caches();
}
