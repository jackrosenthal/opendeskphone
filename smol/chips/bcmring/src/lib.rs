//! Broadcom BCMRING (BCM11186 and kin) support for a polled loader: chip
//! control (PLL2, the reset cause, the chip soft reset), GPIO and the pad
//! multiplexer, the PL011 UARTs, an SP804 timer, the SP805 watchdog, the
//! keypad controller, the NAND controller with its BCH-8 engine, SPI, the
//! LCD controller and the parallel interface for displays, the Ethernet
//! switch, and the ARM1176's MMU and caches.
//!
//! Interrupts stay off: every driver polls.  Each driver's `init` brings
//! the block up from any state: `init` opens the block's bus gate,
//! releases the block's soft reset, and programs every register the driver
//! relies on, writing chip control only where the block was down.  The
//! loader may start after `BootL1` or from a running Linux, through the
//! RAM-boot stub.
//!
//! The crate expects what `BootL1` sets up before the jump to 0x4010: PLL1
//! at 2 GHz, the bus clocks, and the DDR, with address 0 in DDR.  The
//! crate never touches PLL1, the DDR controller, ARAM, or VRAM.  The start
//! code switches to SVC mode with IRQ and FIQ masked, keeps the MMU and
//! the data cache off ([`cp15`]), sets the stack, and clears `.bss`.
//!
//! The order to start the drivers in:
//!
//! 1. [`early::init`]: the timer and UART A, then the banner.  Every later
//!    wait counts the timer's ticks, which keep advancing even if the
//!    counter stops.  The UART bounds waits by counting polls instead, so
//!    console output never stalls the loader.
//! 2. [`watchdog::start`].
//! 3. [`chipc::sticky`] and [`chipc::clear_watchdog_reset`].
//! 4. [`chipc::enable_pll2`].
//! 5. [`gpio::init`], then [`keypad::init`], which waits until the keys'
//!    states settle.
//! 6. [`nand::Nand::init`].
//!
//! [`cpu::boot_linux`] cleans and invalidates the caches and starts a
//! kernel; [`chipc::soft_reset`] resets the chip.

#![no_std]

#[cfg(test)]
extern crate std;

pub mod chipc;
#[cfg(target_arch = "arm")]
pub mod cp15;
#[cfg(target_arch = "arm")]
pub mod cpu;
#[cfg(all(target_arch = "arm", target_os = "none"))]
mod cs;
pub mod early;
pub mod gpio;
pub mod keypad;
pub mod lcd;
#[cfg(target_arch = "arm")]
pub mod mmu;
pub mod nand;
pub mod pif;
mod regs;
pub mod spi;
pub mod switch;
pub mod timer;
pub mod uart;
pub mod watchdog;
