//! The MMU, with a flat map of 1 MiB sections, and the data cache.
//!
//! The loader runs without both.  Registers stay strongly ordered, as they
//! are without the MMU.

use core::arch::asm;
use core::ops::Range;

use crate::cp15;

const SECTION: usize = 1 << 20;
const ENTRIES: usize = 4096;

/// A section that the CPU may read and write in any mode.
const DESCRIPTOR: u32 = 3 << 10 | 1 << 1;
const CACHED: u32 = 1 << 3 | 1 << 2;
const UNCACHED: u32 = 1 << 12;
/// Not executable, which also keeps the CPU from fetching ahead there.
const REGISTERS: u32 = 1 << 4;

/// The control register's ARMv6 format of the table.
const EXTENDED: u32 = 1 << 23;

#[repr(C, align(16384))]
pub struct Table([u32; ENTRIES]);

/// The regions of an address map; all else is registers.
pub struct Map {
    /// Normal memory with the write-back cache.
    pub cached: Range<usize>,
    /// Normal memory without a cache, for DMA; may lie in `cached`.
    pub uncached: Range<usize>,
}

/// Turns the MMU and the data cache on.
///
/// # Safety
///
/// `table` must be memory that only the MMU uses until [`disable`], and the
/// ranges, in whole sections, must be DDR.
pub unsafe fn enable(table: *mut Table, map: &Map) {
    for i in 0..ENTRIES {
        let at = i * SECTION;
        let kind = if map.uncached.contains(&at) {
            UNCACHED
        } else if map.cached.contains(&at) {
            CACHED
        } else {
            REGISTERS
        };
        // SAFETY: the caller gives the table's memory.
        unsafe { (&raw mut (*table).0[i]).write_volatile((at as u32) | DESCRIPTOR | kind) };
    }
    cp15::clean_invalidate_all();
    // SAFETY: the map is flat, so that addresses keep their meaning.
    unsafe {
        cp15::set_translation_table(table as u32);
        cp15::set_control(cp15::control() | EXTENDED);
        cp15::set_control(cp15::control() | cp15::MMU | cp15::DCACHE);
    }
    cp15::dsb();
}

/// Writes the data cache back, and turns the cache and the MMU off.
pub fn disable() {
    // SAFETY: the map is flat.  No memory access comes between the clean
    // and the change, so that no dirty line stays behind.
    unsafe {
        asm!(
            "mrc p15, 0, {control}, c1, c0, 0",
            "bic {control}, {control}, {on}",
            "mcr p15, 0, {zero}, c7, c14, 0",
            "mcr p15, 0, {zero}, c7, c10, 4",
            "mcr p15, 0, {control}, c1, c0, 0",
            "mcr p15, 0, {zero}, c7, c5, 4",
            control = out(reg) _,
            on = in(reg) cp15::MMU | cp15::DCACHE,
            zero = in(reg) 0,
            options(nostack),
        )
    };
    cp15::clean_invalidate_all();
}
