//! The Polycom VVX series' boot formats under Open Desk Phone: the flash
//! layout, `BootL1`'s bad block rule, the loader's boot image and element,
//! the hardware descriptor, the memory map, and stock's partitions and
//! kernel slots.  The writers' builders need `alloc`, and the boot models
//! ([`sim`]) need `std`.

#![cfg_attr(not(any(feature = "std", test)), no_std)]

#[cfg(any(feature = "alloc", test))]
extern crate alloc;

pub mod bbm;
pub mod bootblock;
pub mod compat;
#[cfg(any(feature = "std", test))]
pub mod elf;
pub mod hwdesc;
pub mod layout;
#[cfg(any(feature = "alloc", test))]
pub mod loader;
pub mod ram;
#[cfg(any(feature = "std", test))]
pub mod sim;
pub mod stock;
