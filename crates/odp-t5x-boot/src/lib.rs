//! What Open Desk Phone's programs on the Yealink T5 series share: the two
//! banks that stock's U-Boot starts, the environment that selects one, the
//! kernel image that U-Boot loads from a bank, the models' device trees, and
//! the images of the partition `uboot`.  Only the feature `flash` accesses
//! flash.
//!
//! Without the feature `std`, [`block`], [`mark`], and [`Bank`] are left, and
//! with the feature `image` also what makes a bank.

#![cfg_attr(not(feature = "std"), no_std)]

#[cfg(feature = "image")]
extern crate alloc;

pub mod block;
#[cfg(feature = "image")]
mod board;
#[cfg(feature = "std")]
mod env;
#[cfg(feature = "flash")]
pub mod flash;
#[cfg(feature = "std")]
pub mod loader;
pub mod mark;
#[cfg(feature = "image")]
pub mod rootfs;
#[cfg(feature = "image")]
pub mod uimage;

#[cfg(feature = "std")]
use std::fmt;

use crc::{CRC_32_ISO_HDLC, Crc};

pub use block::{ENV_LEN, Form};
#[cfg(feature = "std")]
pub use board::board;
#[cfg(feature = "image")]
pub use board::{BOARDS, Board};
#[cfg(feature = "std")]
pub use env::{Trial, UserEnv, clear_bootmode, confirm, early_step, on_trial, restore, select};

static CRC32: Crc<u32> = Crc::<u32>::new(&CRC_32_ISO_HDLC);

/// The device name in the header of an Open Desk Phone `.rom`, which stock
/// does not read.
pub const ROM_DEVICE: &str = "ODP T5x";

/// A UBI device that U-Boot starts a system from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bank {
    /// `rfs`, slot A.
    One,
    /// `rfs2`, slot B.
    Two,
}

impl Bank {
    /// The bank that U-Boot started, from the `ubi.mtd=` that U-Boot puts
    /// in the kernel command line, for stock and Open Desk Phone alike.
    pub fn running(cmdline: &str) -> Option<Bank> {
        cmdline
            .split_ascii_whitespace()
            .find_map(|w| match w.strip_prefix("ubi.mtd=")? {
                "8" => Some(Bank::One),
                "17" => Some(Bank::Two),
                _ => None,
            })
    }

    /// The bank's MTD partition.
    pub const fn partition(self) -> &'static str {
        match self {
            Bank::One => "rfs",
            Bank::Two => "rfs2",
        }
    }

    pub const fn other(self) -> Bank {
        match self {
            Bank::One => Bank::Two,
            Bank::Two => Bank::One,
        }
    }
}

#[cfg(feature = "std")]
#[derive(Debug)]
pub enum Error {
    /// The environment's CRC does not match.
    Crc,
    /// No device tree is for a phone of this hardware version.
    Hardware(String),
    /// The input breaks its format, or exceeds a size limit.
    Invalid(String),
    Io(std::io::Error),
    Unsupported(&'static str),
}

#[cfg(feature = "std")]
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Crc => f.write_str("the environment's CRC does not match"),
            Error::Hardware(v) => write!(f, "no device tree is for the hardware version {v:?}"),
            Error::Invalid(m) => f.write_str(m),
            Error::Io(e) => write!(f, "{e}"),
            Error::Unsupported(what) => write!(f, "unsupported: {what}"),
        }
    }
}

#[cfg(feature = "std")]
impl std::error::Error for Error {}

#[cfg(feature = "std")]
impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn running_bank() {
        for (cmdline, bank) in [
            ("mem=62M@2M ubi.mtd=8 root=ubi0:rootfs ro", Some(Bank::One)),
            ("mem=62M@2M ubi.mtd=17 root=ubi0:rootfs ro", Some(Bank::Two)),
            ("ubi.mtd=1 root=ubi0:rootfs ro", None),
            ("root=ubi0:rootfs ro", None),
        ] {
            assert_eq!(Bank::running(cmdline), bank, "{cmdline}");
        }
    }
}
