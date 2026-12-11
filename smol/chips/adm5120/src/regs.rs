//! KSEG1 register addresses and volatile access.

use core::ptr::{read_volatile, write_volatile};

pub const SWITCH: usize = 0xB200_0000;
pub const INTC: usize = 0xB220_0000;
pub const UART0: usize = 0xB260_0000;
pub const MPMC: usize = 0xB100_0000;

pub const CODE: usize = SWITCH;
pub const SOFT_RESET: usize = SWITCH + 0x04;
pub const MEMCTRL: usize = SWITCH + 0x1C;
pub const GPIO_CONF0: usize = SWITCH + 0xB8;
pub const GPIO_CONF2: usize = SWITCH + 0xBC;

#[inline(always)]
pub fn read(addr: usize) -> u32 {
    unsafe { read_volatile(addr as *const u32) }
}

#[inline(always)]
pub fn write(addr: usize, value: u32) {
    unsafe { write_volatile(addr as *mut u32, value) }
}

/// Read-modify-write; the caller holds a critical section when the
/// register is shared with an interrupt handler.
#[inline(always)]
pub fn modify(addr: usize, f: impl FnOnce(u32) -> u32) {
    write(addr, f(read(addr)));
}

/// CPU clock in MHz, from the clock select field of the CODE register.
pub fn cpu_mhz() -> u32 {
    [175, 200, 225, 250][((read(CODE) >> 20) & 3) as usize]
}
