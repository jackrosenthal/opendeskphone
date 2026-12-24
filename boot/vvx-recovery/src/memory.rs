//! The memory map, in the DDR that the loader leaves free.

use core::mem::MaybeUninit;
use core::ops::Range;

use embedded_alloc::LlffHeap;
use odp_smol_bcmring::mmu::{self, Map, Table};
use odp_smol_bcmring::switch;
use odp_vvx_boot::ram;

/// The program is at the start of the kernel RAM.
pub const STACK_TOP: u32 = ram::KERNEL_RAM.end;
/// Larger than any firmware file.
const FILE: Range<usize> = 0x0600_0000..0x0b00_0000;
const SCRATCH: Range<usize> = FILE.end..0x0d00_0000;
const HEAP: Range<usize> = SCRATCH.end..0x0f00_0000;
const DMA: usize = HEAP.end;
const FRAME: usize = 0x0f10_0000;
const FRAME_END: usize = 0x0f20_0000;
const TABLE: usize = FRAME_END;
/// A word for the next start: the loader leaves the DDR as is.
pub const NOTE: usize = 0x0f21_0000;

const _: () = assert!(FILE.start >= ram::BUFFER.end as usize);
const _: () = assert!(NOTE < ram::LOG as usize);
const _: () = assert!(size_of::<switch::Memory>() <= FRAME - DMA);

#[global_allocator]
static ALLOCATOR: LlffHeap = LlffHeap::empty();

pub struct Memory {
    pub file: &'static mut [u8],
    /// For a kernel slot of stock's.
    pub scratch: &'static mut [u8],
    /// For [`switch::Switch::start`].
    pub dma: *mut switch::Memory,
    /// For the LCD controller, as RGB565, and not cached.
    pub frame: &'static mut [MaybeUninit<u16>],
}

/// Turns the data cache on, and gives the memory out.
///
/// # Safety
///
/// Call this once, before any allocation.
pub unsafe fn init() -> Memory {
    let map = Map {
        cached: ram::KERNEL_RAM.start as usize..HEAP.end,
        uncached: DMA..FRAME_END + (1 << 20),
    };
    // SAFETY: the ranges are apart from each other, and only this program
    // runs.
    unsafe {
        mmu::enable(TABLE as *mut Table, &map);
        ALLOCATOR.init(HEAP.start, HEAP.len());
        Memory {
            file: core::slice::from_raw_parts_mut(FILE.start as *mut u8, FILE.len()),
            scratch: core::slice::from_raw_parts_mut(SCRATCH.start as *mut u8, SCRATCH.len()),
            dma: DMA as *mut switch::Memory,
            frame: core::slice::from_raw_parts_mut(
                FRAME as *mut MaybeUninit<u16>,
                (FRAME_END - FRAME) / 2,
            ),
        }
    }
}
