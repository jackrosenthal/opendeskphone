//! Infineon (ADMtek) ADM5120 support: start code, exceptions, interrupts,
//! time, console, flash, the Ethernet switch, the external I/O bus, and a
//! worker thread for long computations.
//!
//! A board crate supplies the linker script (symbols below), wires pins,
//! and names its entry function with [`entry!`].  The linker script
//! defines `_stack_top`, `_gp`, `__bss_start`, `__bss_end`, `__heap_start`,
//! `__heap_end`, `__dma_start`, and `__dma_end`; the DMA region must be
//! at least [`switch::DMA_BYTES`] long.
//!
//! Without the feature `rt`, the crate leaves out the start code, the
//! exception vectors, the heap, the executor, and the worker thread, for a
//! first stage that brings its own start code and polls: see
//! [`uart::init_polled`], [`watchdog::release`], [`cache::flush_all`], and
//! [`reset::wait_for_reset`].

#![no_std]
#![feature(asm_experimental_arch)]
// Without the runtime, the interrupt handlers and the timer that would use
// much of the crate are left out.
#![cfg_attr(not(feature = "rt"), allow(dead_code))]

extern crate alloc;

pub mod cache;
pub mod cp0;
mod cs;
pub mod entropy;
#[cfg(feature = "rt")]
pub mod exception;
#[cfg(feature = "rt")]
pub mod executor;
pub mod extio;
pub mod flash;
pub mod gpio;
#[cfg(feature = "rt")]
pub mod heap;
pub mod intc;
pub mod panic;
mod regs;
pub mod reset;
#[cfg(feature = "rt")]
mod start;
pub mod switch;
pub mod timer;
pub mod uart;
pub mod watchdog;
#[cfg(feature = "rt")]
pub mod worker;

#[cfg(feature = "rt")]
pub use executor::run_executor;

/// Names the board's entry function, `fn(a0: u32, a1: u32) -> !`, which the
/// start code calls with the boot loader's `a0` and `a1`, interrupts off,
/// caches clean, `.bss` cleared, and the switch DMA stopped.
#[cfg(feature = "rt")]
#[macro_export]
macro_rules! entry {
    ($main:path) => {
        #[unsafe(no_mangle)]
        fn __adm5120_main(a0: u32, a1: u32) -> ! {
            let f: fn(u32, u32) -> ! = $main;
            f(a0, a1)
        }
    };
}

/// Platform initialization after the start code: exception vectors, interrupt
/// controller, 1 ms timer (which also starts the watchdog's liveness
/// rule), heap, and UART0 with the `log` backend.  Interrupts are enabled
/// on return.
///
/// # Safety
///
/// Call once, from the entry function.
#[cfg(feature = "rt")]
pub unsafe fn init(log_level: log::LevelFilter) {
    unsafe {
        exception::install();
        intc::init();
        heap::init();
        uart::init();
        timer::start();
        cp0::enable_interrupts();
    }
    uart::init_logger(log_level);
}

/// The SoC's product, revision, and clock, e.g., "ADM5120 rev 8 at 175
/// MHz".
pub fn soc_info() -> impl core::fmt::Display {
    struct Info(u32, u32);
    impl core::fmt::Display for Info {
        fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
            write!(
                f,
                "ADM{:04X} rev {} at {} MHz",
                self.0 & 0xFFFF,
                (self.0 >> 16) & 0xF,
                self.1
            )
        }
    }
    Info(regs::read(regs::CODE), regs::cpu_mhz())
}
