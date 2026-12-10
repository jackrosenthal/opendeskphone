//! What a user agent reports to its application.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

use crate::AccountId;
use crate::call::{CallEvent, CallId, CallerInfo, ServerEvent};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UaEvent {
    /// A REGISTER went out for an account that is not registered.
    Registering {
        account: AccountId,
    },
    Registered {
        account: AccountId,
        /// With the alternate host.
        alternate: bool,
        /// Seconds the registrar granted.
        expires: u32,
    },
    /// The account registered with the other host than the last time.
    ServerChanged {
        account: AccountId,
        alternate: bool,
    },
    /// A registration attempt failed (`status` 0: no response); the next
    /// one goes to `alternate` after `retry_secs`.
    RegistrationFailed {
        account: AccountId,
        status: u16,
        reason: String,
        retry_secs: u32,
        alternate: bool,
    },
    /// A new call.  Ring, answer, reject, or redirect it.
    Incoming(Box<Incoming>),
    Call(CallId, CallEvent),
    /// A watched contact's subscription came up or went away.
    Watching {
        id: String,
        subscribed: bool,
    },
    /// The subscriptions of an account stopped.
    WatchesDropped {
        account: AccountId,
    },
    /// A NOTIFY about a watched contact.
    Presence {
        id: String,
        body: String,
        terminated: bool,
    },
    Mwi {
        account: AccountId,
        summary: MessageSummary,
    },
    /// The server asked for the configuration to be fetched again
    /// (`check-sync`).
    CheckSync,
}

/// A call that arrived.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Incoming {
    pub call: CallId,
    pub account: AccountId,
    pub sip_call_id: String,
    /// From P-Asserted-Identity, then Remote-Party-ID, then From.
    pub caller: CallerInfo,
    /// The From URI.
    pub peer: String,
    pub alert_info: String,
    pub call_info: String,
    /// The live call this one replaces (an INVITE with Replaces).  Once
    /// this call is answered, that one ends with
    /// [`crate::call::EndCause::Transferred`].
    pub replaces: Option<CallId>,
    pub headers: Vec<(String, String)>,
    pub event: Option<ServerEvent>,
}

/// An `application/simple-message-summary` body (RFC 3842).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MessageSummary {
    pub waiting: bool,
    pub account: String,
    pub new: u32,
    pub old: u32,
    pub urgent_new: u32,
    pub urgent_old: u32,
}
