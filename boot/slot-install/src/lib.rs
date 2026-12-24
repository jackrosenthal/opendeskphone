//! Installs an OTA package that lies in memory: [`Package::check`] checks
//! the whole file without the flash, and [`install`] writes the slot that is
//! not confirmed and sets the boot state, as the updater does.

#![no_std]

extern crate alloc;
#[cfg(test)]
extern crate std;

mod flash;
mod install;
mod package;
#[cfg(test)]
mod tests;

pub use flash::{Chip, NandMut};
pub use install::{Layout, Volume, change_env, install, read_volume, take_staged};
pub use package::{Package, Phone, check_start};

#[allow(clippy::all)]
mod proto {
    include!(concat!(env!("OUT_DIR"), "/opendeskphone.ota.v1.rs"));
}
