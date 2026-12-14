//! The Poly Edge B series' flash layout, A/B boot state, boot images, and
//! mtd0's boot headers.
//! The boot state is a U-Boot redundant environment in the `bootenv`
//! partition; the bare-metal loader reads the state to pick a kernel slot,
//! and the updater on Linux writes the state to install into a slot.  No
//! allocation, except in the models of the boot code's reads ([`scan`]),
//! which need `std`.

#![cfg_attr(not(any(feature = "std", test)), no_std)]

#[cfg(any(feature = "std", test))]
pub mod bch;
pub mod env;
pub mod image;
pub mod layout;
pub mod mtd0;
pub mod nand;
pub mod policy;
#[cfg(any(feature = "std", test))]
pub mod scan;
pub mod store;

pub use env::{Env, Full};
pub use policy::{Decision, Mode, Slot, Target, decide};
pub use store::{Loaded, SaveError, load, next_block, save};
