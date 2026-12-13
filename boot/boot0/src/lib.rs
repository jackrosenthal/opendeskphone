//! The board-independent part of boot0, odp-smol's first stage.
//!
//! boot0 starts the newest good A/B slot ([`odp_smol_image::slot`]), else
//! the golden image, else waits for a golden image over XMODEM on the
//! console, writes the image to flash, and starts it.  Holding Ctrl-C on
//! the console enters recovery too.  boot0 polls: interrupts stay off.
//!
//! A board implements [`Hal`] and [`Board`], and calls [`run`] once RAM
//! works.

#![no_std]

#[cfg(test)]
extern crate std;

use core::ops::Range;
use core::sync::atomic::{AtomicU32, Ordering};

use embedded_storage::nor_flash::{MultiwriteNorFlash, ReadNorFlash};

mod boot;
mod image;
pub mod xmodem;

pub use boot::{panic, run};
pub use image::{Golden, Payload};

static LAST_FEED: AtomicU32 = AtomicU32::new(0);

/// The console, a free-running counter, and the watchdog, all polled.
pub trait Hal {
    /// Counts up, wrapping at `u32::MAX`.
    fn ticks() -> u32;
    fn ticks_per_ms() -> u32;
    /// One watchdog feed.
    fn feed_watchdog();
    /// Writes a byte to the console, waiting for room.
    fn putc(c: u8);
    fn try_getc() -> Option<u8>;

    fn since(start: u32) -> u32 {
        Self::ticks().wrapping_sub(start)
    }

    /// Feeds the watchdog when the last feed is 50 ms old; cheap enough for
    /// any loop.
    fn poll_watchdog() {
        if Self::since(LAST_FEED.load(Ordering::Relaxed)) >= 50 * Self::ticks_per_ms() {
            Self::feed_watchdog();
            LAST_FEED.store(Self::ticks(), Ordering::Relaxed);
        }
    }

    fn delay_ms(ms: u32) {
        let start = Self::ticks();
        while Self::since(start) < ms * Self::ticks_per_ms() {
            Self::poll_watchdog();
        }
    }

    /// Writes `s`, with `\n` as `\r\n`.
    fn puts(s: &str) {
        for b in s.bytes() {
            if b == b'\n' {
                Self::putc(b'\r');
            }
            Self::putc(b);
        }
    }

    fn put_dec(mut v: u32) {
        let mut buf = [0u8; 10];
        let mut i = buf.len();
        loop {
            i -= 1;
            buf[i] = b'0' + (v % 10) as u8;
            v /= 10;
            if v == 0 {
                break;
            }
        }
        buf[i..].iter().for_each(|&c| Self::putc(c));
    }

    fn put_hex(v: u32) {
        Self::puts("0x");
        for i in (0..8).rev() {
            Self::putc(b"0123456789abcdef"[(v >> (4 * i)) as usize & 0xF]);
        }
    }
}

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
