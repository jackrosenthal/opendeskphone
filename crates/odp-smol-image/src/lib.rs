//! Board-independent firmware images for odp-smol: the A/B slot format,
//! the choice of the slot to boot, and the updater that installs a slot.
//!
//! The board supplies its ID, a number that a slot must carry to boot on
//! the board, and its slots as NOR flash partitions.  Selection and
//! confirmation are blocking (they run before an executor exists); the
//! updater is async, so a board's flash driver may yield during an erase.

#![no_std]

#[cfg(feature = "alloc")]
extern crate alloc;
#[cfg(any(test, feature = "std"))]
extern crate std;

#[cfg(any(test, feature = "mock"))]
pub mod mock;
pub mod slot;
mod updater;

pub use updater::{Checked, UpdateError, Updater};

pub(crate) const CRC32: crc::Crc<u32> = crc::Crc::<u32>::new(&crc::CRC_32_ISO_HDLC);
