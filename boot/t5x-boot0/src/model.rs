//! The models, by the hardware version that the microcontroller reports.

use core::fmt;

/// The bytes of the version, in the order that stock prints them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Version(pub [u8; 7]);

/// The microcontroller's answer for the one protocol that is known.
const PROTOCOL: u64 = 2;

impl Version {
    /// Parses the microcontroller's answer; `None` for another protocol.
    pub fn parse(answer: u64) -> Option<Version> {
        let [b7, b6, b5, b4, b3, b2, b1, b0] = answer.to_be_bytes();
        (answer >> 48 & 3 == PROTOCOL)
            .then(|| Version([b5, b4.rotate_left(4), b7 & 0xf | b6 & 0xf0, b3, b2, b1, b0]))
    }

    pub fn model(self) -> &'static Model {
        let bit = self.0[6] & 1 != 0;
        MODELS
            .iter()
            .find(|m| m.id == self.0[0] && m.bit.is_none_or(|b| b == bit))
            .unwrap_or(&UNKNOWN)
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [a, b, c, d, e, g, h] = self.0;
        write!(f, "{a}.{b}.{c}.{d}.{e}.{g}.{h}")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    T53,
    T53c,
    T54,
    T57,
    Unknown,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Model {
    pub id: u8,
    /// Bit 0 of the last number.
    bit: Option<bool>,
    pub family: Family,
    /// The recovery asks for the file `<name>.rom`, as does U-Boot's.
    pub name: &'static str,
    /// `fb=` for stock's kernel.
    pub fb: &'static str,
}

const fn model(
    id: u8,
    bit: Option<bool>,
    family: Family,
    name: &'static str,
    fb: &'static str,
) -> Model {
    Model {
        id,
        bit,
        family,
        name,
        fb,
    }
}

const FB_T53: &str = "0x2e00000:0xa000";
const FB_T54: &str = "0x2e40000:0x80000";
const FB_T57: &str = "0x7a12000:0x2ee000";

const MODELS: &[Model] = &[
    model(95, Some(false), Family::T53, "T53", FB_T53),
    model(95, Some(true), Family::T53, "T53W", FB_T53),
    model(96, Some(false), Family::T54, "T54W", FB_T54),
    model(96, Some(true), Family::T54, "T54", FB_T54),
    model(97, Some(false), Family::T57, "T57W", FB_T57),
    model(97, Some(true), Family::T57, "T57", FB_T57),
    model(142, None, Family::T53c, "T53C", "0x2e40000:0xa0000"),
];
const UNKNOWN: Model = model(0, None, Family::Unknown, "T5X", FB_T54);

/// A key's row and column in the matrix.
pub type Key = (u32, u32);

impl Family {
    pub const fn speaker_key(self) -> Option<Key> {
        match self {
            Family::T53 | Family::T53c => Some((1, 4)),
            Family::T54 => Some((0, 3)),
            Family::T57 => Some((3, 4)),
            Family::Unknown => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        // A T54W's answer.
        let version = Version::parse(0x0102_6000_0000_0000).unwrap();
        assert_eq!(std::format!("{version}"), "96.0.1.0.0.0.0");
        assert_eq!(version.model().name, "T54W");
        assert_eq!(Version::parse(0x0001_6000_0000_0000), None);
        assert_eq!(Version::parse(u64::MAX), None);

        let name = |id, last| Version([id, 0, 0, 0, 0, 0, last]).model().name;
        assert_eq!((name(96, 1), name(97, 2)), ("T54", "T57W"));
        assert_eq!((name(142, 1), name(66, 0)), ("T53C", "T5X"));
    }
}
