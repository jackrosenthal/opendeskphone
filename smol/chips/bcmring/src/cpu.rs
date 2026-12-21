//! Interrupt masks in the CPSR, and the jump to Linux.

use core::arch::asm;

use crate::cp15;

/// The CPSR's IRQ and FIQ mask bits.
pub const IRQ_FIQ: u32 = 0xC0;

pub fn cpsr() -> u32 {
    let v: u32;
    unsafe { asm!("mrs {}, cpsr", out(reg) v, options(nomem, nostack)) };
    v
}

/// Writes the CPSR's control field: mode, Thumb, and the interrupt masks.
///
/// # Safety
///
/// A mode change switches the stack pointer.
pub unsafe fn set_cpsr_control(v: u32) {
    unsafe { asm!("msr cpsr_c, {}", in(reg) v, options(nostack)) };
}

pub fn mask_interrupts() {
    unsafe { set_cpsr_control(cpsr() | IRQ_FIQ) };
}

/// Starts a Linux kernel image at `entry` with the ATAG list at `tags`,
/// as the ARM boot protocol asks: interrupts masked, the caches cleaned
/// and invalidated, the MMU and data cache off, `r0` = 0, `r1` =
/// `machine` (!0 for none), and `r2` = `tags`.
///
/// # Safety
///
/// The MMU and the data cache must be off, and `entry` and `tags` must be
/// a kernel and its tags in DDR.
pub unsafe fn boot_linux(entry: usize, machine: u32, tags: usize) -> ! {
    mask_interrupts();
    cp15::clean_invalidate_all();
    unsafe {
        asm!(
            "bx r3",
            in("r0") 0,
            in("r1") machine,
            in("r2") tags,
            in("r3") entry,
            options(noreturn, nostack),
        )
    }
}
