//! The Poly Edge B series' flash layout, A/B boot state, and boot images.
//! The boot state is a U-Boot redundant environment in the `bootenv`
//! partition; the bare-metal loader reads the state to pick a kernel slot,
//! and the updater on Linux writes the state to install into a slot.  No
//! allocation.

#![cfg_attr(not(feature = "std"), no_std)]

pub mod env;
pub mod image;
pub mod layout;
pub mod nand;
pub mod policy;
pub mod store;

pub use env::{Env, Full};
pub use policy::{Decision, Mode, Slot, Target, decide};
pub use store::{Loaded, SaveError, load, save};
