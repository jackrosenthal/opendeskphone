//! The stock firmware file that a slot's root volume holds for recovery: the
//! boot state's `odp_stock`, such as `b 48022936 <SHA-256 in hex> 0`, for
//! the slot, the file's size and hash, and whether the file may be for
//! another model.

use core::fmt;

use crate::Slot;
use crate::download::hash;

pub const VARIABLE: &str = "odp_stock";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Staged {
    pub slot: Slot,
    pub size: u32,
    pub sha256: [u8; 32],
    pub other_model: bool,
}

impl Staged {
    /// `None` for a value of any other form.
    pub fn parse(value: &[u8]) -> Option<Staged> {
        let mut words = core::str::from_utf8(value).ok()?.split(' ');
        let staged = Staged {
            slot: match words.next()? {
                "a" => Slot::A,
                "b" => Slot::B,
                _ => return None,
            },
            size: words.next()?.parse().ok()?,
            sha256: hash(words.next()?)?,
            other_model: match words.next()? {
                "0" => false,
                "1" => true,
                _ => return None,
            },
        };
        words.next().is_none().then_some(staged)
    }
}

/// The value that [`Staged::parse`] reads.
impl fmt::Display for Staged {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {} ", self.slot.name(), self.size)?;
        self.sha256.iter().try_for_each(|b| write!(f, "{b:02x}"))?;
        write!(f, " {}", u8::from(self.other_model))
    }
}

#[cfg(test)]
mod tests {
    use std::string::ToString;

    use super::*;

    #[test]
    fn reads_what_it_writes() {
        let staged = Staged {
            slot: Slot::B,
            size: 48_022_936,
            sha256: core::array::from_fn(|i| i as u8 * 7),
            other_model: true,
        };
        let text = staged.to_string();
        assert!(text.starts_with("b 48022936 00070e"), "{text}");
        assert_eq!(Staged::parse(text.as_bytes()), Some(staged));
        for bad in [
            "",
            &text[2..],
            &text[..text.len() - 2],
            &(text.clone() + " 1"),
        ] {
            assert_eq!(Staged::parse(bad.as_bytes()), None, "{bad}");
        }
    }
}
