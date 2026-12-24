//! The return of a Poly Edge B phone to stock firmware, from a stock
//! firmware file in memory, and the writes of mtd0 that Open Desk Phone
//! shares with the return.  The recovery program and the updater on Linux
//! each implement [`Chip`].

#![cfg_attr(not(any(feature = "testing", test)), no_std)]

extern crate alloc;

mod chip;
mod error;
pub mod file;
pub mod raw;
pub mod repair;
pub mod restore;
pub mod ubi;
pub mod ubootenv;

pub use chip::{Chip, held};
pub use error::{Error, Result};
