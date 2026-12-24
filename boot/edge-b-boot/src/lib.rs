//! The Poly Edge B series' flash layout, A/B boot state, boot images, and
//! mtd0's boot headers.
//! The boot state is a U-Boot redundant environment in the `bootenv`
//! partition; the bare-metal loader reads the state to pick a kernel slot,
//! and the updater on Linux writes the state to install into a slot.  The
//! code shared with other loaders is in `odp_boot_slots`, which this crate
//! re-exports at the old paths with the Edge B's additions.  Allocates
//! only with the feature `alloc`, for [`store::Record`], and with `scan`,
//! for the models of the boot code's reads ([`scan`]).

#![cfg_attr(not(any(feature = "std", test)), no_std)]

#[cfg(any(feature = "alloc", test))]
extern crate alloc;

#[cfg(any(feature = "scan", test))]
pub mod bch;
pub mod image;
pub mod layout;
pub mod mtd0;
pub mod nand;
pub mod policy;
#[cfg(any(feature = "scan", test))]
pub mod scan;
pub mod store;

pub use odp_boot_slots::{download, env, partition::Partition};

pub use env::{Env, Full};
pub use policy::{Decision, Mode, Slot, SlotPartition, Target, decide};
pub use store::{Loaded, SaveError, load, next_block, save};
