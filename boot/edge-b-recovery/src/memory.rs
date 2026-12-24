//! The memory map: two banks of 32 MiB, whose rests are one range for the
//! file.

use core::cell::UnsafeCell;
use core::ops::Range;

use embedded_alloc::LlffHeap;
use odp_boot_dwmac::MEMORY_LEN;
use odp_smol_dvf99::mmu::{SECTION, Table};

const BANK_0: usize = 0xc800_0000;
/// The program, and what DMA reaches: see link.x.
const PROGRAM: usize = 0xcc00_0000;
const DMA: usize = 0xcc10_0000;
const HEAP: Range<usize> = 0xcc20_0000..0xccf0_0000;
const STACK: Range<usize> = HEAP.end..0xcd00_0000;
pub const STACK_TOP: usize = STACK.end;
/// The rest of bank 1.
const REST: Range<usize> = STACK.end..0xce00_0000;
/// A word for the next start, below the loader's RAM log.
pub const NOTE: usize = 0xc9f0_0000;

/// The file, at addresses without RAM: bank 0 up to the note, then the rest
/// of bank 1.
const FILE: usize = 0x8000_0000;
const FILE_SPLIT: usize = FILE + (NOTE - BANK_0);
const FILE_END: usize = FILE_SPLIT + (REST.end - REST.start);

/// The registers of every block in use, and the bootrom, whose version the
/// NAND driver reads.
const REGISTERS: Range<usize> = 0x0500_0000..0x0710_0000;
const BOOTROM: Range<usize> = 0..SECTION;

#[repr(C, align(64))]
struct Shared<T>(UnsafeCell<T>);

// SAFETY: only `init` and the Ethernet controller use the contents.
unsafe impl<T> Sync for Shared<T> {}

#[unsafe(link_section = ".bss.dma")]
static ETHERNET: Shared<[u8; MEMORY_LEN]> = Shared(UnsafeCell::new([0; MEMORY_LEN]));
#[unsafe(link_section = ".bss.dma")]
static TABLE: Shared<Table> = Shared(UnsafeCell::new(Table::new()));

#[global_allocator]
static ALLOCATOR: LlffHeap = LlffHeap::empty();

/// Memory for the Ethernet controller alone.
pub fn ethernet() -> usize {
    ETHERNET.0.get() as usize
}

/// Turns the caches on, and returns the memory for the file.
///
/// # Safety
///
/// Call this once, before any allocation, and after the last use of the
/// loader's memory in bank 0.
pub unsafe fn init() -> &'static mut [u8] {
    let same = |range: &Range<usize>| (range.clone(), range.start);
    // SAFETY: nobody else uses the table, the ranges are apart from each
    // other, and only this program runs.
    unsafe {
        let table = &mut *TABLE.0.get();
        for ((range, to), is_cached) in [
            (same(&BOOTROM), false),
            (same(&REGISTERS), false),
            (same(&(PROGRAM..DMA)), true),
            (same(&(DMA..HEAP.start)), false),
            (same(&(HEAP.start..STACK.end)), true),
            (same(&(NOTE..NOTE + SECTION)), false),
            ((FILE..FILE_SPLIT, BANK_0), true),
            ((FILE_SPLIT..FILE_END, REST.start), true),
        ] {
            table.map(range, to, is_cached);
        }
        (*TABLE.0.get()).enable();
        ALLOCATOR.init(HEAP.start, HEAP.len());
        core::slice::from_raw_parts_mut(FILE as *mut u8, FILE_END - FILE)
    }
}
