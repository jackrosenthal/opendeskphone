//! Moving a Poly Edge B10, B20, or B30 from its stock firmware to Open Desk
//! Phone.  odp-installer gets a root shell on the stock firmware and has
//! the phone run [`script::payload`], which starts `odp-edge-b-migrate` on
//! the phone.  The program checks the phone, backs it up to the installer,
//! writes the recovery program and the boot state into the end of stock's
//! swap, and arms [`flip`]'s phase 1: at the next boot, stock U-Boot writes
//! the loader's front copy.  The installer runs the program again on stock,
//! which checks the copy and arms phase 2: at the next boot, stock U-Boot
//! writes block 0, and edge-b-boot0 boots the recovery program, which
//! installs a firmware package from the installer.
//!
//! This library is what the installer and the program share; the program
//! itself is the feature `tool`.

pub mod flip;
pub mod protocol;
pub mod script;
