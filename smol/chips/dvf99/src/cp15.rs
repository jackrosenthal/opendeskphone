//! The ARM926EJ-S system control coprocessor: MMU and cache control.
//!
//! The loader runs with the MMU and the data cache off, so DMA needs no
//! cache maintenance, and with the instruction cache on.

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

/// Writes back and invalidates the whole data cache, then drains the write
/// buffer.
pub fn clean_invalidate_dcache() {
    unsafe {
        asm!(
            "1: mrc p15, 0, APSR_nzcv, c7, c14, 3",
            "bne 1b",
            "mcr p15, 0, {z}, c7, c10, 4",
            z = in(reg) 0,
            options(nostack),
        )
    };
}

pub fn invalidate_icache() {
    unsafe { asm!("mcr p15, 0, {}, c7, c5, 0", in(reg) 0, options(nostack)) };
}

pub fn invalidate_tlbs() {
    unsafe { asm!("mcr p15, 0, {}, c8, c7, 0", in(reg) 0, options(nostack)) };
}

/// Writes back the data cache, then turns the MMU and the data cache off
/// and invalidates the TLBs.
///
/// # Safety
///
/// The calling code's virtual and physical addresses must be equal.
pub unsafe fn disable_mmu_dcache() {
    clean_invalidate_dcache();
    unsafe { set_control(control() & !(MMU | DCACHE)) };
    invalidate_tlbs();
}

pub fn set_icache(on: bool) {
    if on {
        invalidate_icache();
        unsafe { set_control(control() | ICACHE) };
    } else {
        unsafe { set_control(control() & !ICACHE) };
        invalidate_icache();
    }
}

/// The loader's cache state from whatever the bootrom or the previous
/// loader left: MMU and data cache off, instruction cache invalidated and
/// on.
///
/// # Safety
///
/// As [`disable_mmu_dcache`].
pub unsafe fn init() {
    unsafe { disable_mmu_dcache() };
    set_icache(true);
}

/// The cache state that Linux's ARM boot protocol requires: data cache
/// written back and off, MMU off, and instruction cache invalidated, so
/// that the kernel's code comes from SDRAM rather than stale cache lines.
///
/// # Safety
///
/// As [`disable_mmu_dcache`].
pub unsafe fn prepare_for_linux() {
    unsafe { disable_mmu_dcache() };
    invalidate_icache();
}
