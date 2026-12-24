//! The MMU with 1 MiB sections, and the caches, for a program that runs
//! after the loader.

use core::arch::asm;
use core::ops::Range;

use crate::cp15::{self, DCACHE, ICACHE, MMU};

pub const SECTION: usize = 1 << 20;

/// The ARMv5 translation table.
#[repr(C, align(16384))]
pub struct Table([u32; 4096]);

/// A section with full access, in domain 0.
const ENTRY: u32 = 3 << 10 | 1 << 4 | 2;
/// Write-back.
const CACHED: u32 = 3 << 2;

impl Table {
    pub const fn new() -> Table {
        Table([0; 4096])
    }

    /// Maps `virt` to the physical addresses from `phys` on.  All of them
    /// are multiples of [`SECTION`].
    pub fn map(&mut self, virt: Range<usize>, phys: usize, cached: bool) {
        let attributes = if cached { ENTRY | CACHED } else { ENTRY };
        for (i, section) in (virt.start / SECTION..virt.end / SECTION).enumerate() {
            self.0[section] = (phys + i * SECTION) as u32 | attributes;
        }
    }

    /// Turns the MMU and both caches on.
    ///
    /// # Safety
    ///
    /// The MMU and the data cache are off.  The table maps the program, the
    /// table, the stack, and the registers in use at their physical
    /// addresses, and what DMA reaches without the cache.
    pub unsafe fn enable(&'static self) {
        cp15::invalidate_caches();
        // SAFETY: by the caller's promise, the addresses in use stay valid.
        unsafe {
            asm!(
                "mcr p15, 0, {zero}, c7, c10, 4",
                "mcr p15, 0, {table}, c2, c0, 0",
                "mcr p15, 0, {domains}, c3, c0, 0",
                "mcr p15, 0, {zero}, c8, c7, 0",
                table = in(reg) self.0.as_ptr(),
                domains = in(reg) 1,
                zero = in(reg) 0,
                options(nostack),
            );
            cp15::set_control(cp15::control() | MMU | DCACHE | ICACHE);
        }
    }
}

impl Default for Table {
    fn default() -> Table {
        Table::new()
    }
}

/// Writes the data cache back and turns the MMU and both caches off.
///
/// # Safety
///
/// The addresses in use are physical ones.
pub unsafe fn disable() {
    // SAFETY: the cache is clean when it goes off, since the loop and the
    // write that follow store to no memory.
    unsafe {
        let control = cp15::control() & !(MMU | DCACHE | ICACHE);
        asm!(
            "2: mrc p15, 0, APSR_nzcv, c7, c14, 3",
            "bne 2b",
            "mcr p15, 0, {zero}, c7, c10, 4",
            "mcr p15, 0, {control}, c1, c0, 0",
            "nop",
            "nop",
            "mcr p15, 0, {zero}, c7, c7, 0",
            "mcr p15, 0, {zero}, c8, c7, 0",
            control = in(reg) control,
            zero = in(reg) 0,
            options(nostack),
        );
    }
}

/// The memory barrier of `core::sync::atomic::fence`, for which the
/// compiler has no instruction on this CPU.
#[unsafe(no_mangle)]
extern "C" fn __sync_synchronize() {
    // SAFETY: drains the write buffer.
    unsafe { asm!("mcr p15, 0, {}, c7, c10, 4", in(reg) 0, options(nostack)) };
}
