//! The phone's log, as both firmwares keep and serve it: a bounded
//! in-memory ring that the `log` backend feeds ([`LogRing`]), the
//! handling of `opendeskphone.v1.LogsService` over it ([`get_logs`] and
//! [`Tail`]), and remote syslog ([`syslog`]).  The firmware supplies the
//! clocks, the lock's `critical-section` implementation, and the
//! transports.

#![no_std]
#![allow(async_fn_in_trait)]

extern crate alloc;

mod ring;
mod service;
pub mod syslog;

pub use ring::{Level, LogEntry, LogRing};
pub use service::{Tail, get_logs};

/// The message types of `proto/opendeskphone/v1/logs.proto`.
#[allow(clippy::all, dead_code, unused_imports)]
pub mod pb {
    include!(concat!(env!("OUT_DIR"), "/opendeskphone.v1.rs"));
}
