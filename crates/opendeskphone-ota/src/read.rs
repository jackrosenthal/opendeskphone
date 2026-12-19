use crate::proto::{Image, Manifest};
use crate::{Error, MANIFEST_ENTRY, check_manifest, invalid};
use buffa::Message as _;
use ruzstd::decoding::StreamingDecoder;
use sha2::{Digest, Sha256};
use std::io::{self, Read};
use zip::read::read_zipfile_from_stream;

/// What [`read()`] hands a package's contents to.
pub trait Handler {
    /// The manifest, checked, before any image.
    fn manifest(&mut self, manifest: &Manifest) -> Result<(), Error>;

    /// Each image, in the manifest's order.  The final read of `data`, the
    /// one that returns `Ok(0)`, fails unless the image has the manifest's
    /// size and SHA-256.  Bytes left unread are read and checked after this
    /// returns.
    fn image(&mut self, image: &Image, data: &mut ImageReader<'_>) -> Result<(), Error>;
}

/// Reads a package from `stream`, handing its manifest and then each image
/// to `handler`.  Returns once the whole package is read and checked: commit
/// what the images were written to only after an `Ok`.
///
/// Entries the manifest does not name are skipped between the manifest and
/// the first image, where a signature of the manifest may go; anywhere else,
/// they are refused.
pub fn read(mut stream: impl Read, handler: &mut impl Handler) -> Result<(), Error> {
    let manifest = read_manifest(&mut stream)?;
    handler.manifest(&manifest)?;

    let named = |name: &str| manifest.images.iter().any(|i| i.entry == name);
    let mut images = manifest.images.iter();
    let mut next = images.next();
    let mut started = false;
    while let Some(mut file) = read_zipfile_from_stream(&mut stream)? {
        let name = file.name()?.into_owned();
        let Some(image) = next else {
            return Err(invalid(format!("{name}: an entry after the last image")));
        };
        if name != image.entry {
            if !started && !named(&name) && name != MANIFEST_ENTRY {
                continue;
            }
            return Err(invalid(if named(&name) {
                format!("{name} comes where the manifest puts {}", image.entry)
            } else {
                format!("{name}: an entry the manifest does not name")
            }));
        }
        started = true;
        let mut frame = StreamingDecoder::new(&mut file)
            .map_err(|e| invalid(format!("{name}: not a zstd frame: {e}")))?;
        let mut data = ImageReader {
            file: &mut frame,
            image,
            out: 0,
            sha: Sha256::new(),
            verified: false,
            failed: false,
        };
        handler.image(image, &mut data)?;
        data.drain()?;
        next = images.next();
    }
    match next {
        Some(image) => Err(invalid(format!("the package ends before {}", image.entry))),
        None => Ok(()),
    }
}

/// Reads a package's manifest, its first entry, from the start of
/// `stream`, and checks it.
pub fn read_manifest(mut stream: impl Read) -> Result<Manifest, Error> {
    let mut first = read_zipfile_from_stream(&mut stream)?
        .ok_or_else(|| invalid("the package has no entries"))?;
    let name = first.name()?;
    if name != MANIFEST_ENTRY {
        return Err(invalid(format!(
            "the first entry is {name:?}, not {MANIFEST_ENTRY}"
        )));
    }
    let mut data = Vec::new();
    first.read_to_end(&mut data)?;
    let manifest = Manifest::decode_from_slice(&data)
        .map_err(|e| invalid(format!("{MANIFEST_ENTRY}: {e}")))?;
    check_manifest(&manifest)?;
    Ok(manifest)
}

/// One image's uncompressed bytes.
pub struct ImageReader<'a> {
    file: &'a mut dyn Read,
    image: &'a Image,
    out: u64,
    sha: Sha256,
    verified: bool,
    failed: bool,
}

impl ImageReader<'_> {
    fn drain(&mut self) -> Result<(), Error> {
        let mut sink = [0u8; 4096];
        while self.read_checked(&mut sink)? != 0 {}
        Ok(())
    }

    fn read_checked(&mut self, buf: &mut [u8]) -> Result<usize, Error> {
        if self.failed {
            return Err(invalid(format!("{}: a read failed", self.image.entry)));
        }
        let res = self.read_image(buf);
        self.failed = res.is_err();
        res
    }

    fn read_image(&mut self, buf: &mut [u8]) -> Result<usize, Error> {
        if self.verified || buf.is_empty() {
            return Ok(0);
        }
        let image = self.image;
        // One byte past the image's size, so that a longer one is noticed
        // without handing over its excess.
        let room = (image.size - self.out).saturating_add(1);
        let end = buf.len().min(usize::try_from(room).unwrap_or(usize::MAX));
        // The decoder reports a bad frame, and an error of the stream under it, as
        // ErrorKind::Other.
        let n = self
            .file
            .read(&mut buf[..end])
            .map_err(|e| invalid(format!("{}: {e}", image.entry)))?;
        self.out += n as u64;
        if self.out > image.size {
            return Err(invalid(format!(
                "{}: longer than the manifest's {} bytes",
                image.entry, image.size
            )));
        }
        if n > 0 {
            self.sha.update(&buf[..n]);
            return Ok(n);
        }
        if self.out != image.size {
            return Err(invalid(format!(
                "{}: {} bytes, not the manifest's {}",
                image.entry, self.out, image.size
            )));
        }
        if self.sha.finalize_reset()[..] != image.sha256[..] {
            return Err(invalid(format!(
                "{}: does not match the manifest's SHA-256",
                image.entry
            )));
        }
        self.verified = true;
        Ok(0)
    }
}

impl Read for ImageReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.read_checked(buf).map_err(|e| match e {
            Error::Io(e) => e,
            e => io::Error::new(io::ErrorKind::InvalidData, e),
        })
    }
}
