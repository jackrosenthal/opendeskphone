//! The Yealink T5 series' loader, in the place of stock's U-Boot: starts the
//! kernel of a bank, Open Desk Phone's or stock's.  When the selected bank
//! does not load, the loader starts the other one.  The speakerphone key,
//! or two banks that do not load, start the recovery, which installs a
//! `.rom` file from a TFTP server in the selected bank.
//!
//! The guard (`guard/main.rs`) starts the loader, and starts stock's U-Boot
//! after a failure.  Under the guard, the SoC's watchdog runs, which stock
//! never feeds, so the loader leaves a bank with stock to U-Boot.  If only
//! the bank that is not selected holds a good stock, U-Boot would stop, so
//! the loader restarts without the watchdog, and starts that bank.
//!
//! Only the recovery writes the flash, and only a bank.  A trial of a bank is
//! the entry stub's job (`t5x-stub`).
//!
//! Host builds are the tests.

#![cfg_attr(target_os = "none", no_std, no_main)]
#![cfg_attr(not(target_os = "none"), allow(dead_code))]

extern crate alloc;

mod bank;
mod firmware;
mod linux;
mod model;
mod ubifs;

#[cfg(target_os = "none")]
mod phone;
#[cfg(test)]
mod tests;

#[cfg(not(target_os = "none"))]
fn main() {}
