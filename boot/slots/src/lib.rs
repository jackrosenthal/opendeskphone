//! The A/B boot state that Open Desk Phone's loaders share with the
//! updater: the U-Boot redundant environment in a `bootenv` partition, the
//! policy that picks a kernel slot from the environment, the reads and
//! checks of a slot's uImage, and the kernel command line.  No allocation.

#![cfg_attr(not(any(feature = "std", test)), no_std)]

pub mod cmdline;
pub mod download;
pub mod env;
pub mod image;
pub mod nand;
pub mod partition;
pub mod policy;
pub mod staged;
pub mod store;

pub use env::{Env, Full};
pub use partition::Partition;
pub use policy::{Decision, Mode, Slot, Target, decide};
pub use store::{Loaded, SaveError, load, next_block, save};
