//! The return of a VVX to stock from a stock firmware file in memory:
//! [`plan`] and [`check`] change nothing, and [`restore`] writes.

#![no_std]

extern crate alloc;
#[cfg(any(test, feature = "testing"))]
extern crate std;

mod application;
mod file;
mod restore;
#[cfg(any(test, feature = "testing"))]
pub mod sample;
#[cfg(test)]
mod tests;

use alloc::string::String;
use core::fmt;

pub use application::{check as check_application, id2};
pub use file::{Plan, is_stock_file, len, plan};
pub use odp_vvx_boot::compat;
pub use restore::{Markers, Phone, check, restore, stock_layout};

/// Why a file cannot go on the phone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The file is damaged.
    Image(String),
    /// The file is for another model, by these keys of the file's metadata.
    Model(String),
    Refused(String),
    /// The flash lacks the room.
    Layout(String),
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refusal::Model(keys) => write!(f, "Incorrect model: {keys}"),
            Refusal::Image(why) | Refusal::Refused(why) | Refusal::Layout(why) => f.write_str(why),
        }
    }
}

/// Of [`check`].
#[derive(Debug)]
pub enum Error<E> {
    Refusal(Refusal),
    Nand(E),
}

impl<E> From<Refusal> for Error<E> {
    fn from(refusal: Refusal) -> Self {
        Error::Refusal(refusal)
    }
}
