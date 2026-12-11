//! The Connect protocol's framing, for the binary (protobuf) codec the
//! frontend uses.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::{Code, Error};

/// Unary requests and responses.
pub const UNARY: &str = "application/proto";
/// Streaming requests and responses: enveloped messages.
pub const STREAM: &str = "application/connect+proto";
/// The end-of-stream envelope's flag.
pub const END_STREAM: u8 = 0x02;

/// One enveloped message: flags, big-endian length, data.
pub fn envelope(flags: u8, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + data.len());
    out.push(flags);
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(data);
    out
}

/// The message of a streaming request's body: its one envelope.
pub fn unenvelope(body: &[u8]) -> Result<&[u8], Error> {
    let bad = || Error::invalid("The request is not one enveloped message.");
    if body.len() < 5 || body[0] & !1 != 0 {
        return Err(bad());
    }
    if body[0] & 1 != 0 {
        return Err(Error::new(
            Code::Unimplemented,
            "Compressed messages are not supported.",
        ));
    }
    let len = u32::from_be_bytes(body[1..5].try_into().unwrap()) as usize;
    body.get(5..5 + len)
        .filter(|m| 5 + m.len() == body.len())
        .ok_or_else(bad)
}

/// The end-of-stream message: `{}`, or the error that ended the stream.
pub fn end_stream(error: Option<&Error>) -> Vec<u8> {
    let json = match error {
        None => String::from("{}"),
        Some(e) => format!("{{\"error\":{}}}", e.json()),
    };
    envelope(END_STREAM, json.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envelopes() {
        let e = envelope(0, b"abc");
        assert_eq!(unenvelope(&e).unwrap(), b"abc");
        assert!(unenvelope(&e[..6]).is_err());
        assert!(unenvelope(&envelope(1, b"abc")).is_err());
        let mut long = e.clone();
        long.push(0);
        assert!(unenvelope(&long).is_err());
        assert_eq!(&end_stream(None)[5..], b"{}");
    }
}
