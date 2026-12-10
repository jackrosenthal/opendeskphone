//! The settings format on the wire.  An Open Desk Phone device names the
//! formats it reads in `X-Digium-AppServer-Config-Format`
//! ([`crate::headers::CONFIG_FORMAT`]) on its TokenRequest, VerifyRequest,
//! ConfigRequest, and FileRequest; a server that knows one of them answers
//! a ConfigRequest with an encoded [`PhoneConfig`], and a FileRequest for a
//! contact list with an encoded [`ContactList`], and names the format in
//! the same header of its reply.  A reply without that header is in the
//! stock firmware's XML, which these devices do not read.

use super::*;
use crate::framing::EMPTY_BODY;
use crate::headers as h;
use crate::message::{Incoming, Request};
use alloc::vec::Vec;
use buffa::Message;

/// Package `opendeskphone.config.v1`.
pub const V1: &str = "opendeskphone.config.v1";

/// The formats this crate reads and writes, best first.
pub const FORMATS: &[&str] = &[V1];

/// Why a reply carries no settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WireError {
    /// The server answered with this message error, e.g., -192 for a
    /// token it does not accept.
    Refused(i32),
    /// The reply names no format this crate reads: the server does not
    /// serve Open Desk Phone settings (a Digium server, or an older Open
    /// DPMA).
    NotServed,
    /// The body is not a message of the format.
    Undecodable(buffa::DecodeError),
}

impl core::fmt::Display for WireError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            WireError::Refused(code) => write!(f, "the server refused the request: error {code}"),
            WireError::NotServed => {
                f.write_str("the server does not serve Open Desk Phone configuration")
            }
            WireError::Undecodable(e) => write!(f, "the configuration is not readable: {e}"),
        }
    }
}

#[cfg(feature = "std")]
impl std::error::Error for WireError {}

/// Names the formats this crate reads on `request`.
pub fn advertise(request: &mut Request) {
    request
        .headers
        .push((h::CONFIG_FORMAT.into(), FORMATS.join(",").into_bytes()));
}

/// The format a server answers in: the first one of a request's
/// `X-Digium-AppServer-Config-Format` that this crate writes.  `None`:
/// the request names none, so the reply is the stock firmware's XML.
pub fn choose(header: &[u8]) -> Option<&'static str> {
    header.split(|c| *c == b',').find_map(|offer| {
        let offer = offer.trim_ascii();
        FORMATS.iter().copied().find(|f| f.as_bytes() == offer)
    })
}

/// The format of a reply's body, from the header the server echoes.
pub fn served(reply: &Incoming) -> Result<&'static str, WireError> {
    if reply.error != 0 {
        return Err(WireError::Refused(reply.error));
    }
    let echoed = reply.first.header(h::CONFIG_FORMAT).unwrap_or_default();
    FORMATS
        .iter()
        .copied()
        .find(|f| f.as_bytes() == echoed.trim_ascii())
        .ok_or(WireError::NotServed)
}

fn decode<M: Message>(reply: &Incoming) -> Result<M, WireError> {
    served(reply)?;
    // A server sends this text for a body with no bytes, which is what an
    // empty message encodes to.
    let body = if reply.body == EMPTY_BODY.as_bytes() {
        &[][..]
    } else {
        &reply.body[..]
    };
    M::decode_from_slice(body).map_err(WireError::Undecodable)
}

/// The settings in a ConfigResponse.
pub fn decode_phone_config(reply: &Incoming) -> Result<PhoneConfig, WireError> {
    decode(reply)
}

/// The contact list in a FileResponse.
pub fn decode_contact_list(reply: &Incoming) -> Result<ContactList, WireError> {
    decode(reply)
}

/// The body of a ConfigResponse.
pub fn encode_phone_config(config: &PhoneConfig) -> Vec<u8> {
    config.encode_to_vec()
}

/// The body of a FileResponse for a contact list.
pub fn encode_contact_list(list: &ContactList) -> Vec<u8> {
    list.encode_to_vec()
}
