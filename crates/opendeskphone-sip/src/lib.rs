//! Open Desk Phone SIP user agent.
//!
//! Built on `rsipstack`: its transports, transactions, and dialog layer
//! (`Registration`, INVITE dialogs, client subscription dialogs) do the
//! signaling.  This crate adds what a phone needs around them: failover
//! between registrars, SDP offer/answer, hold, transfer, session timers,
//! subscriptions, and out-of-dialog MESSAGE.
//!
//! # Core
//!
//! [`Ua`] builds without `std`.  Its primitives act on one call or account
//! at once, and [`Ua::next_event`] reports what happened; the application
//! decides what to do with calls.  [`Ua::run`] does the protocol work.
//!
//! # Phone
//!
//! With the `phone` feature, [`start`] runs the desk phone's call policy
//! over the core on tokio:
//!
//! ```ignore
//! let handle = opendeskphone_sip::start(store.clone(), config, media,
//! None).await?; // ... later, when the merged configuration or the address
//! changes: handle.reconfigure(new_config);
//! ```
//!
//! [`start`] binds the signaling socket, registers as the handler of
//! `opendeskphone_state::Domain::Calls`, and spawns its tasks on the current
//! tokio runtime (a `current_thread` runtime is enough).
//!
//! It owns `Accounts`, `Calls`, `Presence`, `Mwi`, `CallLog`, `Features`,
//! and in `Keys` the line keys, rapid-dial keys, and the message lamp.  It
//! emits `IncomingCall`, `CallEnded`, `DtmfReceived`, and `Message` events
//! and heartbeats as `opendeskphone_state::Subsystem::Sip`.

// Nested `if let` chains read better than `&&`-joined let-chains in the
// long protocol handlers here.
#![allow(
    clippy::collapsible_if,
    clippy::large_enum_variant,
    clippy::type_complexity
)]
#![no_std]

extern crate alloc;
#[cfg(feature = "tokio")]
extern crate std;

#[cfg(feature = "subscriptions")]
pub mod bodies;
mod caller;
mod calls;
pub mod config;
mod core;
mod jobs;
#[cfg(feature = "phone")]
mod phone;
mod reg;
#[cfg(feature = "subscriptions")]
mod subs;
mod t38;
pub mod transport;
mod ua;
pub mod util;

pub use opendeskphone_sip_core::call::{
    CallEvent, CallId, CallerInfo, EndCause, Media, MediaOffer, ServerEvent, SipError, T38Media,
    T38Redundancy,
};
pub use opendeskphone_sip_core::event::{Incoming, MessageSummary, UaEvent};
pub use opendeskphone_sip_core::{AccountId, Codec, SrtpMode, Transport};
pub use opendeskphone_sip_core::{sdp, timer};

pub use config::{
    AccountConfig, CodecPref, HostConfig, LentPorts, LocalCalls, TlsConfig, UaConfig, Watch,
};
#[cfg(feature = "phone")]
pub use phone::config::{ActivityLamps, BlfConfig, BlfLocation, EventAction, SipConfig};
#[cfg(feature = "phone")]
pub use phone::media::{MediaControl, MediaEvent, NullMedia, RingRequest};
#[cfg(feature = "phone")]
pub use phone::service::{SipHandle, SipMessages, start};
#[cfg(feature = "phone")]
pub use phone::{keys, media};
#[cfg(feature = "tls")]
pub use transport::tls;
#[cfg(feature = "tokio")]
pub use transport::tokio::{
    Detour, SocketMarker, StdRawMutex, Stream, set_detour, set_socket_marker,
};
pub use ua::{AccountStatus, CallStatus, Dial, Ua};

use ::core::net::SocketAddr;
use alloc::boxed::Box;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use rsipstack::transport::SipAddr;

/// An out-of-dialog MESSAGE to send (the DPMA transport).
#[derive(Clone, Debug, Default)]
pub struct OutMessage {
    /// Send as this account (its address and credentials).  `None` sends
    /// from the phone's own address.
    pub account: Option<AccountId>,
    /// Destination URI, e.g. `sip:proxy@pbx.example:5060;transport=tcp`.
    pub to: String,
    /// User part of From and Contact at the phone's own address; DPMA uses
    /// the MAC address.  Overrides the account's address.
    pub from_user: Option<String>,
    pub headers: Vec<(String, String)>,
    /// Empty means `text/plain`.
    pub content_type: String,
    pub body: Vec<u8>,
}

/// A MESSAGE that arrived.
#[derive(Clone, Debug)]
pub struct IncomingMessage {
    pub account: Option<AccountId>,
    pub from_uri: String,
    pub contact_uri: String,
    pub headers: Vec<(String, String)>,
    pub content_type: String,
    pub body: Vec<u8>,
}

impl IncomingMessage {
    /// Whether this is DPMA traffic: it has `X-Digium-AppServer-*` or
    /// `X-Event-Name` headers.
    pub fn is_app(&self) -> bool {
        self.headers.iter().any(|(k, _)| {
            k.to_ascii_lowercase().starts_with("x-digium-appserver")
                || k.eq_ignore_ascii_case("X-Event-Name")
        })
    }
}

/// MESSAGEs in both directions: the core [`Ua`], or a
/// handle on the task that runs it.
#[allow(async_fn_in_trait)]
pub trait MessageLink {
    /// Sends `msg` and waits for its final status code.
    async fn send(&self, msg: OutMessage) -> Result<u16, String>;
    /// The next MESSAGE that arrives; `None` once there are no more.
    async fn recv(&self) -> Option<IncomingMessage>;
}

impl<T: MessageLink + ?Sized> MessageLink for &T {
    async fn send(&self, msg: OutMessage) -> Result<u16, String> {
        T::send(self, msg).await
    }

    async fn recv(&self) -> Option<IncomingMessage> {
        T::recv(self).await
    }
}

/// Name resolution for signaling targets.  The integrator implements this over
/// `opendeskphone-net`'s resolver (which can follow NAPTR/SRV).
#[async_trait::async_trait]
pub trait Resolver: Send + Sync + 'static {
    /// The address to use for `host`.  `port` is what the configuration or
    /// URI said (the transport default when it said nothing).
    async fn resolve(
        &self,
        host: &str,
        port: u16,
        transport: Transport,
    ) -> Result<SocketAddr, String>;
}

pub(crate) struct StackResolver(Arc<dyn Resolver>);

#[async_trait::async_trait]
impl rsipstack::transport::transport_layer::DomainResolver for StackResolver {
    async fn resolve(&self, target: &SipAddr) -> rsipstack::Result<SipAddr> {
        let transport = match target.r#type {
            Some(rsipstack::sip::Transport::Tcp) => Transport::Tcp,
            Some(rsipstack::sip::Transport::Tls) => Transport::Tls,
            _ => Transport::Udp,
        };
        let default = if transport == Transport::Tls {
            5061
        } else {
            5060
        };
        let port = target
            .addr
            .port
            .as_ref()
            .map(|p| u16::from(*p))
            .unwrap_or(default);
        let host = target.addr.host.to_string();
        let addr = self
            .0
            .resolve(&host, port, transport)
            .await
            .map_err(rsipstack::Error::Error)?;
        Ok(SipAddr {
            r#type: target.r#type,
            addr: addr.into(),
        })
    }
}
