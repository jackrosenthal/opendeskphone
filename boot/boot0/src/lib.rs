//! The board-independent parts of odp-smol's first stages: the polled
//! console and timer ([`Hal`]), the Ctrl-C window that asks for recovery
//! ([`window`]), the keys that do ([`held`]), an XMODEM receiver ([`xmodem`]), and legacy U-Boot images
//! ([`uimage`]).  First stages poll: interrupts stay off.
//!
//! With the `nor` feature, [`nor`] holds the boot flow of a board that
//! boots from NOR flash.

#![no_std]

#[cfg(test)]
extern crate std;

use core::sync::atomic::{AtomicU32, Ordering};

mod keys;
#[cfg(feature = "nor")]
pub mod nor;
pub mod uimage;
mod window;
pub mod xmodem;

pub use keys::held;
pub use window::{CtrlC, window};

static LAST_FEED: AtomicU32 = AtomicU32::new(0);

/// The console, a free-running counter, and the watchdog, all polled.
pub trait Hal {
    /// Counts up, wrapping at `u32::MAX`.
    fn ticks() -> u32;
    fn ticks_per_ms() -> u32;
    /// One watchdog feed.
    fn feed_watchdog();
    /// Writes a byte to the console.  Returns after a bounded wait, and may
    /// drop the byte when the console stays busy.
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
