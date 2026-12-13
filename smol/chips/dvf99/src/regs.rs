//! Register addresses and volatile access.

use core::ptr::{read_volatile, write_volatile};

pub const GPIO: usize = 0x0500_0000;
pub const SYSCFG: usize = 0x0520_0000;
pub const CMU: usize = 0x0530_0000;
pub const NFC: usize = 0x0540_0000;
pub const WDT: usize = 0x0570_0000;
pub const TIMER1: usize = 0x0580_0000;
pub const UART1: usize = 0x05A0_0000;
pub const UART2: usize = 0x05B0_0000;
pub const CCU0: usize = 0x0700_0000;

#[inline(always)]
pub fn read(addr: usize) -> u32 {
    unsafe { read_volatile(addr as *const u32) }
}

#[inline(always)]
pub fn write(addr: usize, value: u32) {
    unsafe { write_volatile(addr as *mut u32, value) }
}

#[inline(always)]
pub fn modify(addr: usize, f: impl FnOnce(u32) -> u32) {
    write(addr, f(read(addr)));
}

#[inline(always)]
pub fn read16(addr: usize) -> u16 {
    unsafe { read_volatile(addr as *const u16) }
}

#[inline(always)]
pub fn write16(addr: usize, value: u16) {
    unsafe { write_volatile(addr as *mut u16, value) }
}
