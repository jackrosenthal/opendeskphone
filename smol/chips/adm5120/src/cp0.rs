//! Coprocessor 0 access.  The 4Kc is MIPS32 Release 1, so hazards are
//! cleared with `ssnop` and the interrupt enable is a Status write (no
//! `di`/`ei`).

use core::arch::asm;

macro_rules! mfc0 {
    ($reg:literal, $sel:literal) => {{
        let v: u32;
        unsafe {
            asm!(
                ".set push",
                ".set noat",
                concat!("mfc0 {0}, $", $reg, ", ", $sel),
                ".set pop",
                out(reg) v,
                options(nomem, nostack),
            )
        };
        v
    }};
}

macro_rules! mtc0 {
    ($reg:literal, $sel:literal, $v:expr) => {
        unsafe {
            asm!(
                ".set push",
                ".set noat",
                concat!("mtc0 {0}, $", $reg, ", ", $sel),
                "ssnop",
                "ssnop",
                "ssnop",
                ".set pop",
                in(reg) $v,
                options(nostack),
            )
        }
    };
}

pub const STATUS_IE: u32 = 1 << 0;
pub const STATUS_EXL: u32 = 1 << 1;
pub const STATUS_ERL: u32 = 1 << 2;
pub const STATUS_BEV: u32 = 1 << 22;
pub const STATUS_CU0: u32 = 1 << 28;
/// Status.IM bit of CPU interrupt line `n`.
pub const fn status_im(n: u32) -> u32 {
    1 << (8 + n)
}

#[inline(always)]
pub fn status() -> u32 {
    mfc0!(12, 0)
}
/// # Safety
///
/// Changes the interrupt enable, mask, and mode.
#[inline(always)]
pub unsafe fn set_status(v: u32) {
    mtc0!(12, 0, v)
}
#[inline(always)]
pub fn cause() -> u32 {
    mfc0!(13, 0)
}
#[inline(always)]
pub fn set_cause(v: u32) {
    mtc0!(13, 0, v)
}
#[inline(always)]
pub fn count() -> u32 {
    mfc0!(9, 0)
}
#[inline(always)]
pub fn set_compare(v: u32) {
    mtc0!(11, 0, v)
}
#[inline(always)]
pub fn config() -> u32 {
    mfc0!(16, 0)
}
#[inline(always)]
pub fn config1() -> u32 {
    mfc0!(16, 1)
}
#[inline(always)]
pub fn prid() -> u32 {
    mfc0!(15, 0)
}

/// Sets Status.IE.
///
/// # Safety
///
/// Interrupt handlers must be ready.
pub unsafe fn enable_interrupts() {
    unsafe { set_status(status() | STATUS_IE) };
}

pub fn interrupts_enabled() -> bool {
    status() & STATUS_IE != 0
}

/// Sleeps until an interrupt is pending.
#[inline(always)]
pub fn wait() {
    unsafe { asm!("wait", options(nomem, nostack)) };
}
