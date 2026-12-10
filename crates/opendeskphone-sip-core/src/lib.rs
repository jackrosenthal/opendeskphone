//! The types of a SIP user agent that the rest of the firmware shares:
//! accounts, codecs, and the identity and end of a call.

#![no_std]

extern crate alloc;

mod account;
pub mod call;
mod codec;

pub use account::{AccountId, Transport};
pub use codec::Codec;
