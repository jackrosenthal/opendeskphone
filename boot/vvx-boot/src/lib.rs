//! The Polycom VVX series' boot formats under Open Desk Phone: the flash
//! layout, `BootL1`'s bad block rule, the loader's boot image and element,
//! the hardware descriptor, the memory map, and stock's partitions and
//! kernel slots.  No allocation, except in the writers' builders and the
//! boot models ([`sim`]), which need `std`.

#![cfg_attr(not(any(feature = "std", test)), no_std)]

pub mod bbm;
pub mod bootblock;
pub mod compat;
pub mod hwdesc;
pub mod layout;
pub mod ram;
#[cfg(any(feature = "std", test))]
pub mod sim;
pub mod stock;
