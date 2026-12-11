//! The global allocator: TLSF over `__heap_start..__heap_end`.

use embedded_alloc::TlsfHeap;

#[global_allocator]
static HEAP: TlsfHeap = TlsfHeap::empty();

unsafe extern "C" {
    static __heap_start: u8;
    static __heap_end: u8;
}

pub(crate) unsafe fn init() {
    unsafe { HEAP.init(&raw const __heap_start as usize, size()) };
}

/// The heap's size in bytes.  Bytes in use are `size() - free()`:
/// `TlsfHeap::used` in embedded-alloc 0.7.0 borrows the heap's RefCell twice
/// and panics.
pub fn size() -> usize {
    &raw const __heap_end as usize - &raw const __heap_start as usize
}

pub fn free() -> usize {
    HEAP.free()
}
