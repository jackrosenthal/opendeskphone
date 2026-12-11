//! Cache maintenance by address.

use core::arch::asm;

use crate::cp0;

fn line(shift: u32) -> usize {
    match (cp0::config1() >> shift) & 7 {
        0 => 0,
        l => 2 << l,
    }
}

fn each_line(start: usize, len: usize, line: usize, mut f: impl FnMut(usize)) {
    if line == 0 || len == 0 {
        return;
    }
    let mut a = start & !(line - 1);
    while a < start + len {
        f(a);
        a += line;
    }
}

/// Writes back and invalidates the data cache lines of a KSEG0 range.
pub fn flush_dcache(start: usize, len: usize) {
    each_line(start, len, line(10), |a| unsafe {
        asm!("cache 0x15, 0({0})", in(reg) a, options(nostack));
    });
    unsafe { asm!("sync", options(nostack)) };
}

/// Invalidates the data cache lines of a KSEG0 range without writeback.
pub fn invalidate_dcache(start: usize, len: usize) {
    each_line(start, len, line(10), |a| unsafe {
        asm!("cache 0x11, 0({0})", in(reg) a, options(nostack));
    });
}

/// Invalidates the instruction cache lines of a KSEG0 range.
pub fn invalidate_icache(start: usize, len: usize) {
    each_line(start, len, line(19), |a| unsafe {
        asm!("cache 0x10, 0({0})", in(reg) a, options(nostack));
    });
}

/// Makes code written to a KSEG0 range visible to instruction fetch.
pub fn sync_icache(start: usize, len: usize) {
    flush_dcache(start, len);
    invalidate_icache(start, len);
}
