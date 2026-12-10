//! A call's identity and how it ended.

use alloc::string::String;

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
