//! The phone's log: a bounded in-memory ring that the `log` backend feeds
//! ([`LogRing`]).  The firmware supplies the clocks and the lock's
//! `critical-section` implementation.

#![no_std]

extern crate alloc;

mod ring;

pub use ring::{Level, LogEntry, LogRing};
