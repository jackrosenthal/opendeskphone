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

/// Starts a Linux kernel image at `entry` with the device tree at `dtb`,
/// as the ARM boot protocol asks: interrupts masked, caches as
/// [`cp15::prepare_for_linux`] leaves them, `r0` = 0, `r1` = !0 (no machine
/// number), and `r2` = `dtb`.
///
/// # Safety
///
/// `entry` and `dtb` must be a kernel and a device tree in SDRAM, and the
/// code's virtual and physical addresses must be equal.
pub unsafe fn boot_linux(entry: usize, dtb: usize) -> ! {
    mask_interrupts();
    unsafe {
        cp15::prepare_for_linux();
        asm!(
            "bx r3",
            in("r0") 0,
            in("r1") !0u32,
            in("r2") dtb,
            in("r3") entry,
            options(noreturn, nostack),
        )
    }
}
