//! The device tree for a phone.

#[cfg(feature = "std")]
use crate::Error;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Board {
    /// The first number of the hardware version.
    pub id: u8,
    /// Bit 0 of the seventh number, which picks the model within an ID.
    pub bit: bool,
    pub model: &'static str,
    /// The device tree's name: its `yealink,board`, and `<name>` in the
    /// `.rom` block `dtb-<name>`.
    pub dtb: &'static str,
}

const fn row(id: u8, bit: bool, model: &'static str, dtb: &'static str) -> Board {
    Board {
        id,
        bit,
        model,
        dtb,
    }
}

pub const BOARDS: &[Board] = &[
    row(95, false, "T53", "t53"),
    row(95, true, "T53W", "t53w"),
    row(96, false, "T54W", "t54w"),
    row(96, true, "T54", "t54"),
    row(97, false, "T57W", "t57w"),
    row(97, true, "T57", "t57"),
    row(142, false, "T53C", "t53c"),
];

/// The board of the phone whose stock kernel command line has
/// `hwversion=<hwversion>`, such as `96.0.1.0.0.0.0`.  Only an ID that
/// [`BOARDS`] lacks is an error.
#[cfg(feature = "std")]
pub fn board(hwversion: &str) -> Result<&'static Board, Error> {
    let number = |i| hwversion.split('.').nth(i)?.parse::<u8>().ok();
    let bit = number(6).is_some_and(|n| n & 1 != 0);
    let of_id = || BOARDS.iter().filter(|b| Some(b.id) == number(0));
    of_id()
        .find(|b| b.bit == bit)
        .or_else(|| of_id().next())
        .ok_or_else(|| Error::Hardware(hwversion.into()))
}

#[cfg(all(test, feature = "std"))]
mod tests {
    use super::*;

    #[test]
    fn boards() {
        for (version, model) in [
            ("95.0.0.0.0.0.0", "T53"),
            ("95.0.0.0.0.0.1", "T53W"),
            ("96.0.1.0.0.0.0", "T54W"),
            ("96.0.1.0.0.0.1", "T54"),
            ("97.0.0.0.0.0.0", "T57W"),
            ("97.0.0.0.0.0.1", "T57"),
            ("142.0.0.0.0.0.1", "T53C"),
            // Other bits and fields do not matter.
            ("96.7.x.0.0.0.2", "T54W"),
            ("96", "T54W"),
        ] {
            assert_eq!(board(version).unwrap().model, model, "{version}");
        }
        for version in ["", "66.0.0.0.0.0.0", "x.0.1.0.0.0.0"] {
            assert!(board(version).is_err(), "{version}");
        }
    }
}
