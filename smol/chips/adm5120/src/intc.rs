//! The interrupt controller, on CPU line IP2.  Handlers run with
//! interrupts off and must only acknowledge or mask their source and wake
//! a task.

use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

use crate::{entropy, regs};

pub const UART0: u8 = 1;
pub const UART1: u8 = 2;
pub const INTX0: u8 = 4;
pub const INTX1: u8 = 5;
pub const SWITCH: u8 = 9;

const STATUS: usize = regs::INTC;
const RAW_STATUS: usize = regs::INTC + 0x04;
const ENABLE: usize = regs::INTC + 0x08;
const DISABLE: usize = regs::INTC + 0x0C;
const MODE: usize = regs::INTC + 0x14;
const SOURCE_SELECT: usize = regs::INTC + 0x20;
const LEVEL: usize = regs::INTC + 0x24;
const ALL: u32 = 0x3FF;

static HANDLERS: [AtomicUsize; 10] = [const { AtomicUsize::new(0) }; 10];
static ENABLED: AtomicU32 = AtomicU32::new(0);
// Bits 3 and 6-8 of LEVEL read as 1, so keep what was written.
static LEVEL_SHADOW: AtomicU32 = AtomicU32::new(0);

pub(crate) fn disable_all() {
    regs::write(DISABLE, ALL);
}

pub(crate) unsafe fn init() {
    disable_all();
    ENABLED.store(0, Ordering::Relaxed);
    // Every source to IRQ rather than FIQ.
    regs::write(MODE, 0);
    regs::write(SOURCE_SELECT, 0);
    regs::write(LEVEL, LEVEL_SHADOW.load(Ordering::Relaxed));
}

/// Sets the handler of `irq`.  The source stays masked until [`enable`].
pub fn set_handler(irq: u8, handler: fn()) {
    HANDLERS[irq as usize].store(handler as usize, Ordering::Release);
}

pub fn enable(irq: u8) {
    critical_section::with(|_| {
        ENABLED.fetch_or(1 << irq, Ordering::Relaxed);
        regs::write(ENABLE, 1 << irq);
    });
}

pub fn disable(irq: u8) {
    critical_section::with(|_| {
        regs::write(DISABLE, 1 << irq);
        ENABLED.fetch_and(!(1 << irq), Ordering::Relaxed);
    });
}

/// Selects active-low polarity for INTX0 or INTX1; other sources have no
/// polarity setting.
pub fn set_active_low(irq: u8, active_low: bool) {
    critical_section::with(|_| {
        let v = LEVEL_SHADOW.load(Ordering::Relaxed);
        let v = if active_low {
            v | 1 << irq
        } else {
            v & !(1 << irq)
        };
        LEVEL_SHADOW.store(v, Ordering::Relaxed);
        regs::write(LEVEL, v);
    });
}

/// Whether the source is asserted, masked or not.
pub fn is_asserted(irq: u8) -> bool {
    regs::read(RAW_STATUS) & 1 << irq != 0
}

pub(crate) fn isr() {
    entropy::sample();
    let mut pending = regs::read(STATUS) & ENABLED.load(Ordering::Relaxed) & ALL;
    while pending != 0 {
        let irq = pending.trailing_zeros();
        pending &= pending - 1;
        let h = HANDLERS[irq as usize].load(Ordering::Acquire);
        if h == 0 {
            disable(irq as u8);
        } else {
            let h: fn() = unsafe { core::mem::transmute(h) };
            h();
        }
    }
}
