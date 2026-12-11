//! The parts of a SIP user agent that need no runtime: SDP offer/answer,
//! session timers, URI parsing, the codec list, and the calls and events
//! as an application sees them.  Shared by `opendeskphone-sip` and odp-smol.

#![no_std]
// Nested `if let` chains read better than `&&`-joined let-chains in the
// parsers here.
#![allow(clippy::collapsible_if)]

extern crate alloc;

mod account;
pub mod call;
mod codec;
pub mod event;
pub mod sdp;
pub mod timer;
pub mod uri;

pub use account::{AccountId, SrtpMode, Transport};
pub use codec::Codec;
