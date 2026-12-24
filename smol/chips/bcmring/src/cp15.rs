//! The ARM1176 system control coprocessor: cache and TLB maintenance.
//!
//! `BootL1` leaves the MMU and the data cache off and the instruction
//! cache and branch prediction on; the loader keeps that state.

use core::arch::asm;

/// Control register bits.
pub const MMU: u32 = 1 << 0;
pub const ALIGN: u32 = 1 << 1;
pub const DCACHE: u32 = 1 << 2;
pub const BRANCH_PREDICT: u32 = 1 << 11;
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

/// Makes the table at `table` the only one, and every section's domain one
/// whose permissions the MMU checks.
///
/// # Safety
///
/// `table` must be a translation table.
pub unsafe fn set_translation_table(table: u32) {
    unsafe {
        asm!(
            "mcr p15, 0, {zero}, c2, c0, 2",
            "mcr p15, 0, {table}, c2, c0, 0",
            "mcr p15, 0, {client}, c3, c0, 0",
            zero = in(reg) 0,
            table = in(reg) table,
            client = in(reg) 1,
            options(nostack),
        )
    };
    invalidate_tlbs();
}

/// Writes the data cache back to memory and empties the data cache.
pub fn clean_invalidate_dcache() {
    unsafe { asm!("mcr p15, 0, {}, c7, c14, 0", in(reg) 0, options(nostack)) };
}

/// Empties the instruction cache, four times with interrupts masked and
/// eleven NOPs after, the workaround for ARM1176 erratum 411920.
pub fn invalidate_icache() {
    unsafe {
        asm!(
            "mrs {flags}, cpsr",
            "cpsid ifa",
            "mcr p15, 0, {zero}, c7, c5, 0",
            "mcr p15, 0, {zero}, c7, c5, 0",
            "mcr p15, 0, {zero}, c7, c5, 0",
            "mcr p15, 0, {zero}, c7, c5, 0",
            "msr cpsr_cx, {flags}",
            ".rept 11",
            "nop",
            ".endr",
            zero = in(reg) 0,
            flags = out(reg) _,
            options(nostack),
        )
    };
}

pub fn flush_branch_targets() {
    unsafe { asm!("mcr p15, 0, {}, c7, c5, 6", in(reg) 0, options(nostack)) };
}

pub fn invalidate_tlbs() {
    unsafe { asm!("mcr p15, 0, {}, c8, c7, 0", in(reg) 0, options(nostack)) };
}

/// Waits until every earlier memory access completes.
pub fn dsb() {
    unsafe { asm!("mcr p15, 0, {}, c7, c10, 4", in(reg) 0, options(nostack)) };
}

/// Cleans and invalidates the caches, the branch targets, and the TLBs
/// before a jump to code that the loader wrote.  The control register stays
/// as found.
pub fn clean_invalidate_all() {
    clean_invalidate_dcache();
    dsb();
    invalidate_icache();
    flush_branch_targets();
    invalidate_tlbs();
    dsb();
}
