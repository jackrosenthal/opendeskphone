//! The start of the Yealink T5 series' `uImage`, before the zImage.
//!
//! U-Boot starts the selected bank and never falls back.  So before the
//! kernel starts, the stub starts a pending trial of this bank in the
//! partition `userenv`: the trial is marked as started, and the other bank
//! is selected, so that any restart before the confirmation returns to the
//! other bank.  The stub also turns on the flash chip's ECC, and arms the SoC's watchdog, on every boot, so that
//! a hang ends in a restart.
//!
//! The stub never keeps the kernel from starting.  The early stage
//! (`odp-t5x-early`) starts a trial that the stub could not.
//!
//! Host builds are the tests.

#![cfg_attr(not(test), no_std, no_main)]

mod nand;
#[cfg(test)]
mod sim;
#[cfg(not(test))]
mod start;
mod trial;

/// The access to the SoC's registers.
trait Registers {
    fn read(&mut self, addr: usize) -> u32;
    fn write(&mut self, addr: usize, value: u32);
}
