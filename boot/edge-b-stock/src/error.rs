use alloc::string::String;
use core::fmt;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// Flash access failed.
    Chip(String),
    /// The file is malformed or corrupt.
    Image(String),
    /// The file is for another board than `phone`'s.
    WrongModel { phone: String },
    /// The flash layout is not the one that the operation needs.
    Layout(String),
    /// Data read back from flash differs from what was written.
    Verify(String),
    /// The operation makes no sense in the current state.
    Refused(String),
}

pub type Result<T, E = Error> = core::result::Result<T, E>;

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::WrongModel { phone } => {
                write!(f, "the file is for another board than the {phone}'s")
            }
            Error::Chip(m)
            | Error::Image(m)
            | Error::Layout(m)
            | Error::Verify(m)
            | Error::Refused(m) => f.write_str(m),
        }
    }
}

impl core::error::Error for Error {}
