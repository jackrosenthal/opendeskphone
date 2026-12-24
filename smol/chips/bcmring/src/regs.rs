//! Register addresses and volatile access.  Host tests record accesses in
//! [`trace`] instead.

pub const DMAC1: usize = 0x3030_0000;
pub const SWITCH: usize = 0x3040_0000;
pub const SWITCH_FIFO: usize = 0x3048_0000;
pub const SWITCH_WRAPPER: usize = 0x304A_0000;
pub const LCDC: usize = 0x3050_0000;
pub const PIF: usize = 0x3058_0000;
pub const CHIPC: usize = 0x8000_0000;
pub const UMI: usize = 0x8000_1000;
pub const NAND_IO: usize = 0x8000_1800;
pub const GPIO0: usize = 0x8000_4000;
pub const GPIO1: usize = 0x8000_4800;
pub const KEYPAD: usize = 0x8000_D000;
pub const UART_A: usize = 0x8001_2000;
pub const UART_B: usize = 0x8001_3000;
pub const SPI0: usize = 0x8001_5000;
pub const TIMER1: usize = 0x8001_7020;
pub const WDT: usize = 0x8001_7800;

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
    pub fn read8(addr: usize) -> u8 {
        unsafe { read_volatile(addr as *const u8) }
    }

    #[inline(always)]
    pub fn write8(addr: usize, value: u8) {
        unsafe { write_volatile(addr as *mut u8, value) }
    }
}

#[cfg(test)]
use trace as access;

pub use access::{read, read8, write, write8};

#[inline(always)]
pub fn modify(addr: usize, f: impl FnOnce(u32) -> u32) {
    write(addr, f(read(addr)));
}

/// Sets `mask` in a register, writing only when a bit is clear.
pub fn set_bits(addr: usize, mask: u32) {
    let v = read(addr);
    if v & mask != mask {
        write(addr, v | mask);
    }
}

/// Clears `mask` in a register, writing only when a bit is set.
pub fn clear_bits(addr: usize, mask: u32) {
    let v = read(addr);
    if v & mask != 0 {
        write(addr, v & !mask);
    }
}

/// A register file for host tests: reads return the next value
/// [`trace::queue`] gave, else the last value written or [`trace::set`],
/// else 0, and every access is logged.
#[cfg(test)]
pub mod trace {
    use core::cell::RefCell;
    use std::collections::{HashMap, VecDeque};
    use std::vec::Vec;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Access {
        Read(usize),
        Write(usize, u32),
    }

    #[derive(Default)]
    struct Regs {
        values: HashMap<usize, u32>,
        queues: HashMap<usize, VecDeque<u32>>,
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

    /// Values for the next reads of a register, ahead of its value.
    pub fn queue(addr: usize, values: impl IntoIterator<Item = u32>) {
        REGS.with_borrow_mut(|r| r.queues.entry(addr).or_default().extend(values));
    }

    pub fn take_log() -> Vec<Access> {
        REGS.with_borrow_mut(|r| core::mem::take(&mut r.log))
    }

    /// The writes of `log` to addresses in `range`.
    pub fn writes(log: &[Access], range: core::ops::Range<usize>) -> Vec<Access> {
        log.iter()
            .copied()
            .filter(|a| matches!(a, Access::Write(addr, _) if range.contains(addr)))
            .collect()
    }

    pub fn read(addr: usize) -> u32 {
        REGS.with_borrow_mut(|r| {
            r.log.push(Access::Read(addr));
            if let Some(v) = r.queues.get_mut(&addr).and_then(VecDeque::pop_front) {
                return v;
            }
            r.values.get(&addr).copied().unwrap_or(0)
        })
    }

    pub fn write(addr: usize, value: u32) {
        REGS.with_borrow_mut(|r| {
            r.log.push(Access::Write(addr, value));
            r.values.insert(addr, value);
        })
    }

    pub fn read8(addr: usize) -> u8 {
        read(addr) as u8
    }

    pub fn write8(addr: usize, value: u8) {
        write(addr, value.into())
    }
}
