//! The calls of a user agent as its application sees them: what the
//! application offers, and what happens to each call.

use alloc::string::String;
use alloc::vec::Vec;
use core::net::SocketAddr;

use crate::Codec;
use crate::sdp::SrtpKeys;

/// What the application brings to a call's media.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaOffer {
    /// Where RTP (and T.38 UDPTL, after a switch) arrives.  An unspecified
    /// address stands for the user agent's.
    pub local_rtp: SocketAddr,
    /// In preference order.
    pub codecs: Vec<Codec>,
    pub ptime_ms: u8,
    /// Accept a switch to T.38 fax, and allow asking for one.
    pub t38: bool,
}

/// Agreed audio media.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Media {
    pub remote_rtp: SocketAddr,
    pub codec: Codec,
    /// Payload type to send the codec with.
    pub tx_pt: u8,
    /// Payload type it arrives with.
    pub rx_pt: u8,
    pub telephone_event_tx_pt: Option<u8>,
    pub telephone_event_rx_pt: Option<u8>,
    /// The peer takes telephone event 120, North American Coin Deposit.
    pub coin_events: bool,
    pub ptime_ms: u8,
    /// G.729 Annex B is agreed.
    pub annexb: bool,
    /// iLBC runs with 30 ms frames, not 20 ms.
    pub ilbc_30ms: bool,
    /// We may send; false while either side holds the call.
    pub send: bool,
    /// The peer may send.
    pub recv: bool,
    pub srtp: Option<SrtpKeys>,
}

/// UDPTL error recovery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum T38Redundancy {
    None,
    Redundancy,
}

/// An agreed T.38 stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct T38Media {
    pub remote: SocketAddr,
    pub version: u8,
    pub max_bit_rate: u32,
    /// T38FaxMaxDatagram: the largest UDPTL packet the peer takes.
    pub max_datagram: u16,
    pub redundancy: T38Redundancy,
    /// `transferredTCF` rather than `localTCF`.
    pub transferred_tcf: bool,
}

/// Who is calling, for caller ID.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct CallerInfo {
    pub name: String,
    pub number: String,
    pub uri: String,
}

/// Identifies a call for its whole life; never reused within a boot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CallId(pub u32);

/// Why a call ended.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum EndCause {
    LocalHangup,
    RemoteHangup,
    /// We declined an incoming call.
    Rejected,
    /// The caller gave up, or the call was answered elsewhere.
    Canceled {
        answered_elsewhere: bool,
    },
    Busy,
    NoAnswer,
    /// Completed transfer, or an INVITE with Replaces took the call over.
    Transferred,
    /// SIP failure response.
    Failed {
        code: u16,
        reason: String,
    },
    /// Transport or media failure.
    Error(String),
}

/// An application event a request carried (`X-Event-Name` and its kin).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerEvent {
    pub name: String,
    pub kind: String,
    pub data: String,
    /// The request's method.
    pub method: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallEvent {
    /// 100 Trying to our INVITE.
    Proceeding,
    /// A provisional answer with a tag.  `media`: early media it set up;
    /// `early_media`: the call has early media now.
    Progress {
        media: Option<Media>,
        early_media: bool,
        name: String,
    },
    Answered {
        media: Media,
        name: String,
    },
    /// The media changed: hold, resume, a new codec, a new address, or
    /// back to audio after T.38.  `send` and `recv` already reflect our
    /// hold.
    Media(Media),
    /// The hold state after an offer and answer.
    Hold {
        local: bool,
        remote: bool,
    },
    /// The call switched to T.38 fax.
    T38(T38Media),
    /// The peer refused our switch to T.38 with this status (0: no
    /// response); the audio stays.
    T38Refused(u16),
    /// The INVITE was sent again, as a new dialog (a redirect, a 422, or
    /// a 488 to an optional SRTP offer).
    Redirected {
        sip_call_id: String,
    },
    Dtmf(char),
    Event(ServerEvent),
    /// The peer asks us to call `target` (REFER).  Place the call as one
    /// that follows this REFER, or report that it cannot be placed.
    Referred {
        target: String,
        replaces: Option<String>,
        referred_by: Option<String>,
    },
    /// A transfer we asked for failed with this status (0: no answer);
    /// the call stays up.  One that succeeds ends the call, and an
    /// attended transfer's consultation call, with
    /// [`EndCause::Transferred`].
    TransferFailed(u16),
    /// The call ended for a reason other than a primitive of ours.
    Ended(EndCause),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SipError {
    NoSuchAccount,
    NoSuchCall,
    /// The call is not in a state that allows the request.
    BadState,
    BadUri(String),
    /// The offer and our media have nothing in common.
    Media(String),
    Stack(String),
    /// No final response.
    Timeout,
}

/// What a final failure response to an INVITE says about the call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InviteFailure {
    /// 486 or 600.
    Busy,
    /// 408 or 480.
    NoAnswer,
    /// 487: our CANCEL took effect.
    Canceled,
    Other,
}

impl InviteFailure {
    pub fn of(status: u16) -> Self {
        match status {
            486 | 600 => InviteFailure::Busy,
            408 | 480 => InviteFailure::NoAnswer,
            487 => InviteFailure::Canceled,
            _ => InviteFailure::Other,
        }
    }
}
