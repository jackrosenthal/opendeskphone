//! T.38 fax relay (ITU-T T.38 with UDPTL) for a gateway whose telephone
//! side is a fax modem data pump: V.21 channel 2 for T.30 control, and
//! V.27ter, V.29, or V.17 for training and image data.
//!
//! [`Gateway`] is a state machine without I/O.  The caller feeds it the
//! pump's events ([`Gateway::on_pump`]), the datagrams from the peer
//! ([`Gateway::on_datagram`]), and the modulator's requests for data
//! ([`Gateway::modulator_data`]), and carries out what it asks
//! ([`Gateway::command`], [`Gateway::datagram`]).  Times are milliseconds
//! of any monotonic clock.
//!
//! The gateway frames and checks HDLC itself, so the pump moves raw bits.
//! It reads DCS and CFR to know the modulation and ECM of the image data,
//! clears V.8 from DIS and DTC, and drops modulations faster than the
//! session's `T38MaxBitRate` from them.  Rate management is
//! `transferredTCF`: TCF crosses as non-ECM data.

#![no_std]

extern crate alloc;

mod gateway;
mod hdlc;
pub mod ifp;
mod t30;
pub mod udptl;

pub use gateway::{Command, Config, Gateway, PumpEvent};
pub use ifp::Modulation;
