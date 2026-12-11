//! Infineon (ADMtek) ADM5120 support: start code, exceptions, interrupts,
//! time, console, flash, the Ethernet switch, the external I/O bus, and a
//! worker thread for long computations.
//!
//! A board crate supplies the linker script (symbols below), wires pins,
//! and names its entry function with [`entry!`].  The linker script
//! defines `_stack_top`, `_gp`, `__bss_start`, `__bss_end`, `__heap_start`,
//! `__heap_end`, `__dma_start`, and `__dma_end`; the DMA region must be
//! at least [`switch::DMA_BYTES`] long.

#![no_std]
#![feature(asm_experimental_arch)]

extern crate alloc;

pub mod cache;
pub mod cp0;
mod cs;
pub mod entropy;
pub mod exception;
pub mod executor;
pub mod extio;
pub mod flash;
pub mod gpio;
pub mod heap;
pub mod intc;
pub mod panic;
mod regs;
pub mod reset;
mod start;
pub mod switch;
pub mod timer;
pub mod uart;
pub mod watchdog;
pub mod worker;

pub use executor::run_executor;

/// Names the board's entry function, `fn(a0: u32, a1: u32) -> !`, which the
/// start code calls with the boot loader's `a0` and `a1`, interrupts off,
/// caches clean, `.bss` cleared, and the switch DMA stopped.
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
