//! What can go wrong, with the message for the display.

use alloc::string::String;
use core::fmt;
use core::net::Ipv4Addr;

use odp_boot_ubi::{NoAnswer, WriteError};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// This server is silent, and another one is next.
    NoAnswer(Ipv4Addr),
    TftpTimeout,
    FileNotFound(String),
    /// The server gave up, with this error code.
    TftpError(u16),
    BadPacket,
    /// The file is something other than firmware.
    Format,
    Truncated,
    /// Of this part of the file.
    Checksum(String),
    /// This part of the file is missing.
    Missing(String),
    /// This part of the file does not hold what it should.
    Invalid(String),
    /// The model of the phone, and the one of the file.
    Model {
        expected: String,
        got: String,
    },
    /// The hardware version of the phone.
    UnknownModel(String),
    /// In bytes.
    TooLarge {
        limit: usize,
        got: usize,
    },
    FlashTimeout,
    /// The same after the first change of the flash.
    WriteTimeout,
    FlashWrite {
        block: u32,
    },
    /// The good blocks do not suffice.
    BadBlocks {
        needed: u32,
        good: u32,
    },
    /// What was written does not load.
    Verify,
    /// The message of an error that only some loaders have.
    Other(String),
}

impl Error {
    /// Whether another try would fail too, and wear out the flash.
    pub fn is_final(&self) -> bool {
        matches!(
            self,
            Error::WriteTimeout
                | Error::FlashWrite { .. }
                | Error::BadBlocks { .. }
                | Error::Verify
        )
    }

    /// Whether the server is at fault, and not the file or the phone.
    pub(crate) fn is_servers(&self) -> bool {
        matches!(
            self,
            Error::NoAnswer(_)
                | Error::TftpTimeout
                | Error::FileNotFound(_)
                | Error::TftpError(_)
                | Error::BadPacket
        )
    }

    /// The error, when the flash has already changed.
    pub fn after_change(self) -> Error {
        match self {
            Error::FlashTimeout => Error::WriteTimeout,
            e => e,
        }
    }

    /// For data of `got` bytes.
    pub fn from_write(error: WriteError<Error>, got: usize) -> Error {
        match error {
            WriteError::NoAnswer => Error::FlashTimeout,
            WriteError::NoRoom { needed, good } => Error::BadBlocks { needed, good },
            WriteError::Failing { block } => Error::FlashWrite { block },
            WriteError::Read(_) => Error::Verify,
            WriteError::TooLarge { limit } => Error::TooLarge { limit, got },
            WriteError::Source(e) => e,
        }
    }
}

impl From<NoAnswer> for Error {
    fn from(_: NoAnswer) -> Error {
        Error::FlashTimeout
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NoAnswer(server) => write!(f, "No answer from {server}"),
            Error::TftpTimeout => f.write_str("TFTP timeout"),
            Error::FileNotFound(file) => write!(f, "File not found: {file}"),
            Error::TftpError(code) => write!(f, "TFTP error {code}"),
            Error::BadPacket => f.write_str("Invalid TFTP packet"),
            Error::Format => f.write_str("Unknown file format"),
            Error::Truncated => f.write_str("File truncated"),
            Error::Checksum(part) => write!(f, "Checksum mismatch: {part}"),
            Error::Missing(part) => write!(f, "Missing from file: {part}"),
            Error::Invalid(part) => write!(f, "Invalid data: {part}"),
            Error::Model { expected, got } => {
                write!(f, "Incorrect model.  Expected {expected}, got {got}.")
            }
            Error::UnknownModel(version) => write!(f, "Unknown model.  Hardware {version}."),
            Error::TooLarge { limit, got } => {
                write!(f, "Image too large.  Limit {limit}, got {got}.")
            }
            Error::FlashTimeout | Error::WriteTimeout => f.write_str("Flash timeout"),
            Error::FlashWrite { block } => write!(f, "Flash write failed at block {block}"),
            Error::BadBlocks { needed, good } => {
                write!(
                    f,
                    "Not enough good blocks.  {needed} required, {good} available."
                )
            }
            Error::Verify => f.write_str("Flash verification failed"),
            Error::Other(message) => f.write_str(message),
        }
    }
}
