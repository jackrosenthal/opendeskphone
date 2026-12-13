//! The boot flow of a board that boots from NOR flash.
//!
//! boot0 starts the newest good A/B slot ([`odp_smol_image::slot`]), else
//! the golden image, else waits for a golden image over XMODEM on the
//! console, writes the image to flash, and starts it.  Holding Ctrl-C on
//! the console enters recovery too.
//!
//! A board implements [`Hal`] and [`Board`], and calls [`run`] once RAM
//! works.

use core::ops::Range;

use embedded_storage::nor_flash::{MultiwriteNorFlash, ReadNorFlash};

use crate::Hal;

mod boot;
mod image;

pub use boot::{panic, run};
pub use image::{Golden, Payload};

/// A failed erase or program.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlashError {
    /// The flash chip is not one the board knows, so erase and program are
    /// off.
    UnknownChip,
    /// The operation failed at this flash offset.
    At(u32),
}

/// A board's flash layout and RAM, and what boot0 leaves to the board.
///
/// # Safety
///
/// `RAM`, `RECOVERY_BUF`, and `HEAP` name RAM that boot0's code, data, and
/// stack stay out of.
pub unsafe trait Board: Hal {
    /// Slots A and B by flash offset, each `SLOT_SIZE` long.
    const SLOTS: [u32; 2];
    const SLOT_SIZE: u32;
    /// The golden image's partition.
    const GOLDEN: u32;
    const GOLDEN_SIZE: u32;
    /// The RAM that images load into, by [`Board::load_address`].
    const RAM: Range<u32>;
    /// Where recovery receives an image of up to `GOLDEN_SIZE` bytes.
    const RECOVERY_BUF: u32;
    /// The heap of the LZMA decoder.
    const HEAP: Range<usize>;

    type Partition: ReadNorFlash + MultiwriteNorFlash;

    /// Runs once, right after the banner.
    fn init();
    fn partition(start: u32, len: u32) -> Self::Partition;
    /// `len` bytes of flash at `off`, memory-mapped.  Reads see the writes
    /// of [`Board::rewrite`] and of the partitions.
    fn flash(off: u32, len: u32) -> &'static [u8];
    /// Erases flash `start..end` and programs `data` at `start`.
    fn rewrite(start: u32, end: u32, data: &[u8]) -> Result<(), FlashError>;
    /// The key of the board's model, which a slot must carry to boot.
    fn board_key() -> u32;
    /// Checks the golden image at the start of `buf`.  The payload's load
    /// address is the image's, unchecked.
    fn golden(buf: &[u8]) -> Result<Golden<'_>, &'static str>;
    /// The address that the CPU writes an image's load address `load`
    /// through.
    fn load_address(load: u32) -> u32;
    /// Starts the image in RAM at `entry` with `a0` and `a1`.
    fn start(entry: u32, a0: u32, a1: u32) -> !;
    fn reset() -> !;
}
