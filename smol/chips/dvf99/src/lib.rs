//! DSP Group DVF99 support for a polled loader: clocks and resets, pins and
//! GPIO, the UART, a free-running timer, the watchdog, the keypad, SoC
//! reset, CP15 cache control, the MMU, the Ethernet clocks, the SPI
//! controller, the DVF9A, and the NAND flash controller.
//!
//! Interrupts stay off: every driver polls.  Each driver's `init` brings
//! the block up from any state, held in reset or left running: `init`
//! enables the block's clock, releases the block's reset, and programs
//! every register the driver relies on.  Each `shutdown` holds the block in
//! reset with the block's clock gated, the state a test of the preloader's
//! handoff starts from.
//!
//! The crate expects what the stock preloader sets up before jumping to the
//! loader in SDRAM: the PLLs, the core voltage, and SDRAM.  The board's
//! start code switches to SVC mode with IRQ and FIQ masked, sets the cache
//! state ([`cp15`]) before any stack exists, sets the stack, and clears
//! `.bss`.  The NAND controller takes CPU addresses as bus addresses, and
//! the CPU's caches do not see its DMA.  A program that turns on the data
//! cache ([`mmu`]) must map `.bss.dma` at its physical address, uncached.
//!
//! [`early::init`] brings up the timer and the console with the
//! preloader's clock rate, prints the banner, and starts the timer.  Call
//! [`early::init`] before the other drivers: the NAND controller and the watchdog time their waits with the timer, whose
//! ticks keep advancing even if the counter stops.  The UART bounds waits
//! by counting polls instead, so console output never stalls the loader.

#![no_std]

#[cfg(test)]
extern crate std;

mod ccu;
pub mod cmu;
#[cfg(target_arch = "arm")]
pub mod cp15;
#[cfg(target_arch = "arm")]
pub mod cpu;
#[cfg(all(target_arch = "arm", target_os = "none"))]
mod cs;
pub mod dvf9a;
pub mod early;
pub mod eth;
pub mod gpio;
pub mod keypad;
#[cfg(target_arch = "arm")]
pub mod mmu;
pub mod nand;
mod regs;
pub mod reset;
pub mod spi;
pub mod timer;
pub mod uart;
pub mod watchdog;
