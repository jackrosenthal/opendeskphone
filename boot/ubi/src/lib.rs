//! UBI devices, for the loaders: reading a volume ([`Volume`]), making a
//! device ([`format`]), and replacing the content of a volume ([`replace`]).

#![no_std]

extern crate alloc;
#[cfg(test)]
extern crate std;

mod chip;
mod read;
#[cfg(test)]
mod tests;
mod write;

pub use chip::{BLOCK_PAGES, Flash, NoAnswer, PAGE, Program};
pub use read::{
    CRC, Error, Kind, LAYOUT_VOLUME, LEB, Volume, VolumeInfo, be32, counter, lists, volumes,
};
pub use write::{Error as WriteError, Image, NewVolume, PEB, format, headers, replace, table};
