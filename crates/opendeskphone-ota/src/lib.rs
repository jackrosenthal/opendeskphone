//! The Open Desk Phone OTA package: a zip file whose first entry,
//! [`MANIFEST_ENTRY`], is a stored [`proto::Manifest`], and whose other
//! entries are the manifest's images, in its order, each with its sizes in
//! its local header and no data descriptor.  The writer compresses each
//! image with zstd (zip's method 93) and a window of 1 MiB; the reader takes
//! zstd with a window of at most 1 MiB, or stored.
//!
//! - [`write()`] builds a package from images in memory (feature `write`).
//! - [`manifest()`] builds a manifest alone, for the Yealink T5 series' `.rom`
//!   files (feature `write`).
//! - [`read()`] reads one from a stream, never holding a whole image, and
//!   checks each image's size, SHA-256, and CRC-32 as its bytes pass.
//! - [`read_manifest()`] reads only the manifest, from a package's start.
//!
//! Neither checks models, versions, or slots: those belong to the device
//! updater.

mod read;
#[cfg(test)]
mod tests;
#[cfg(feature = "write")]
mod write;

/// The generated manifest types.
#[allow(clippy::all)]
pub mod proto {
    include!(concat!(env!("OUT_DIR"), "/opendeskphone.ota.v1.rs"));
}

pub use proto::image::Target;
pub use read::{Handler, ImageReader, decode_manifest, read, read_manifest};
#[cfg(feature = "write")]
pub use write::{Input, manifest, write};

use std::collections::HashSet;
use std::fmt;
use std::io;

pub const MANIFEST_ENTRY: &str = "manifest.binpb";

/// Why a package could not be built or read.
#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    /// The package or its manifest breaks the format, or an image does not
    /// match the manifest.
    Invalid(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "{e}"),
            Error::Invalid(m) => write!(f, "bad OTA package: {m}"),
        }
    }
}

impl std::error::Error for Error {}

/// An [`ImageReader`] reports an [`Error::Invalid`], and the zip crate a
/// bad CRC, as an [`io::ErrorKind::InvalidData`] error; both convert to
/// [`Error::Invalid`].
impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        if e.get_ref().is_some_and(|inner| inner.is::<Error>()) {
            return *e.into_inner().unwrap().downcast::<Error>().unwrap();
        }
        match e.kind() {
            io::ErrorKind::InvalidData => Error::Invalid(e.to_string()),
            io::ErrorKind::UnexpectedEof => invalid("the package is cut short"),
            _ => Error::Io(e),
        }
    }
}

impl From<zip::result::ZipError> for Error {
    fn from(e: zip::result::ZipError) -> Self {
        match e {
            zip::result::ZipError::Io(e) => e.into(),
            e => Error::Invalid(e.to_string()),
        }
    }
}

fn invalid(message: impl Into<String>) -> Error {
    Error::Invalid(message.into())
}

/// The checks a manifest must pass, on both sides: every image names a
/// distinct entry other than the manifest, carries a SHA-256, and has a
/// target this crate knows.
fn check_manifest(m: &proto::Manifest) -> Result<(), Error> {
    let mut entries = HashSet::new();
    for image in &m.images {
        let entry = &image.entry;
        if entry.is_empty() || entry == MANIFEST_ENTRY {
            return Err(invalid(format!("an image's entry is named {entry:?}")));
        }
        if !entries.insert(entry.as_str()) {
            return Err(invalid(format!("two images are named {entry:?}")));
        }
        if image.sha256.len() != 32 {
            return Err(invalid(format!("{entry}: the SHA-256 is not 32 bytes")));
        }
        if image.target.is_none() {
            return Err(invalid(format!(
                "{entry}: the target is one this reader does not know"
            )));
        }
    }
    Ok(())
}
