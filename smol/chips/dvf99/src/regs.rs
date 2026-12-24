//! Register addresses and volatile access.  Host tests record accesses in
//! [`trace`] instead.

pub const GPIO: usize = 0x0500_0000;
pub const KEYPAD: usize = 0x0500_02B0;
pub const SYSCFG: usize = 0x0520_0000;
pub const CMU: usize = 0x0530_0000;
pub const NFC: usize = 0x0540_0000;
pub const WDT: usize = 0x0570_0000;
pub const TIMER1: usize = 0x0580_0000;
pub const UART1: usize = 0x05A0_0000;
pub const UART2: usize = 0x05B0_0000;
pub const SPI2: usize = 0x05E0_0000;
pub const DAIF: usize = 0x0630_0000;
pub const CCU0: usize = 0x0700_0000;

#[cfg(not(test))]
mod access {
    use core::ptr::{read_volatile, write_volatile};

    #[inline(always)]
    pub fn read(addr: usize) -> u32 {
        unsafe { read_volatile(addr as *const u32) }
    }

    #[inline(always)]
    pub fn write(addr: usize, value: u32) {
        unsafe { write_volatile(addr as *mut u32, value) }
    }

    #[inline(always)]
    pub fn read16(addr: usize) -> u16 {
        unsafe { read_volatile(addr as *const u16) }
    }

    #[inline(always)]
    pub fn write16(addr: usize, value: u16) {
        unsafe { write_volatile(addr as *mut u16, value) }
    }
}

#[cfg(test)]
use trace as access;

pub use access::{read, read16, write, write16};

#[inline(always)]
pub fn modify(addr: usize, f: impl FnOnce(u32) -> u32) {
    write(addr, f(read(addr)));
}

/// A register file for host tests: reads return the last value written,
/// or the value [`trace::set`] gave, else 0, and every access is logged.
#[cfg(test)]
pub mod trace {
    use core::cell::RefCell;
    use std::collections::HashMap;
    use std::vec::Vec;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Access {
        Read(usize),
        Write(usize, u32),
    }

    #[derive(Default)]
    struct Regs {
        values: HashMap<usize, u32>,
        log: Vec<Access>,
    }

    std::thread_local! {
        static REGS: RefCell<Regs> = RefCell::default();
    }

    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Clears the log and the register values.  The guard keeps other
    /// tests from running drivers, whose state is global, meanwhile.
    pub fn reset() -> std::sync::MutexGuard<'static, ()> {
        let guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        REGS.set(Regs::default());
        guard
    }

    /// Sets a register's value without logging an access.
    pub fn set(addr: usize, value: u32) {
        REGS.with_borrow_mut(|r| r.values.insert(addr, value));
    }

    pub fn take_log() -> Vec<Access> {
        REGS.with_borrow_mut(|r| core::mem::take(&mut r.log))
    }

    pub fn read(addr: usize) -> u32 {
        REGS.with_borrow_mut(|r| {
            r.log.push(Access::Read(addr));
            r.values.get(&addr).copied().unwrap_or(0)
        })
    }

    pub fn write(addr: usize, value: u32) {
        REGS.with_borrow_mut(|r| {
            r.log.push(Access::Write(addr, value));
            r.values.insert(addr, value);
        })
    }

    pub fn read16(addr: usize) -> u16 {
        read(addr) as u16
    }

    pub fn write16(addr: usize, value: u16) {
        write(addr, value.into())
    }
}
