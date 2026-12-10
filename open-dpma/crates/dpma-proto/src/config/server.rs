//! The configuration of Open DPMA, package `opendeskphone.dpma.v1`
//! (`proto/opendeskphone/dpma/v1/server.proto`), which an administrator
//! writes in protobuf text format and [`parse`] reads.

#[allow(clippy::all, missing_docs)]
mod v1 {
    include!(concat!(env!("OUT_DIR"), "/opendeskphone.dpma.v1.rs"));
}
pub use v1::*;

use buffa::text::{ParseError, TextDecoder};
use buffa_descriptor::{DescriptorPool, FieldKind, MessageDescriptor, SingularKind};

static DESCRIPTORS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/server_descriptors.bin"));

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextError {
    pub line: u32,
    pub col: u32,
    pub message: String,
}

impl core::fmt::Display for TextError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            f,
            "line {}, column {}: {}",
            self.line, self.col, self.message
        )
    }
}

impl std::error::Error for TextError {}

/// Reads a text format [`ServerConfig`], refusing field names that the
/// schema does not have.
pub fn parse(text: &str) -> Result<ServerConfig, TextError> {
    let pool = DescriptorPool::decode(DESCRIPTORS).expect("the descriptors built in");
    let root = pool
        .message_by_name("opendeskphone.dpma.v1.ServerConfig")
        .expect("ServerConfig");
    let mut known = Known {
        pool: &pool,
        unknown: None,
    };
    // buffa 0.9's generated `merge_text` skips unknown names, so a pass over
    // the descriptors finds them first.
    known
        .message(&mut TextDecoder::new(text), root)
        .and_then(|()| buffa::text::decode_from_str(text))
        .map_err(|e| TextError {
            line: e.line,
            col: e.col,
            message: match known.unknown {
                Some(name) => format!("no field named {name}"),
                None => e.kind.to_string(),
            },
        })
}

/// Checks the field names of text format messages.
struct Known<'a> {
    pool: &'a DescriptorPool,
    unknown: Option<String>,
}

impl Known<'_> {
    fn message(
        &mut self,
        dec: &mut TextDecoder<'_>,
        m: &MessageDescriptor,
    ) -> Result<(), ParseError> {
        while let Some(name) = dec.read_field_name()? {
            // `field_by_name` also takes JSON names, which text format does not.
            let Some(f) = m.field_by_name(name).filter(|f| f.name() == name) else {
                self.unknown = Some(name.to_owned());
                return Err(dec.unknown_field());
            };
            match f.kind() {
                FieldKind::Singular(SingularKind::Message(i))
                | FieldKind::List(SingularKind::Message(i)) => {
                    let sub = self.pool.message(i);
                    dec.read_repeated_into(&mut Vec::new(), |d| {
                        d.merge_map_entry(|d| self.message(d, sub))
                    })?;
                }
                _ => dec.skip_value()?,
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_field_position() {
        let e = parse("general {\n  globalpin: \"1\"\n  color: 2\n}\n").unwrap_err();
        assert_eq!((e.line, e.col), (3, 3));
        assert_eq!(e.message, "no field named color");
    }

    #[test]
    fn json_name() {
        let e = parse("general { serviceDiscoveryEnabled: true }").unwrap_err();
        assert_eq!(e.message, "no field named serviceDiscoveryEnabled");
    }
}
