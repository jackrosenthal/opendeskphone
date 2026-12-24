use crate::proto::{Image, Manifest};
use crate::{Error, MANIFEST_ENTRY, check_manifest, invalid};
use buffa::Message as _;
use ruzstd::decoding::StreamingDecoder;
use sha2::{Digest, Sha256};
use std::cell::Cell;
use std::io::{self, Read};
use zip::CompressionMethod;
use zip::read::read_zipfile_from_stream;

/// The largest zstd window an image may use: the phone's decoder holds a
/// whole window.
const MAX_WINDOW: u64 = 1 << 20;

/// What [`read()`] hands a package's contents to.
pub trait Handler {
    /// The manifest, checked, before any image.
    fn manifest(&mut self, manifest: &Manifest) -> Result<(), Error>;

    /// Each image, in the manifest's order.  The final read of `data`, the
    /// one that returns `Ok(0)`, fails unless the image has the manifest's
    /// size and SHA-256 and the zip entry's CRC-32.  Bytes left unread are
    /// read and checked after this returns.
    fn image(&mut self, image: &Image, data: &mut ImageReader<'_>) -> Result<(), Error>;
}

/// Reads a package from `stream`, handing its manifest and then each image
/// to `handler`.  Returns once the whole package is read and checked: commit
/// what the images were written to only after an `Ok`.
///
/// Entries the manifest does not name are skipped between the manifest and
/// the first image, where a signature of the manifest may go; anywhere else,
/// they are refused.
pub fn read(stream: impl Read, handler: &mut impl Handler) -> Result<(), Error> {
    let held = Cell::new(false);
    let mut stream = Gate {
        inner: stream,
        held: &held,
    };
    let manifest = read_manifest(&mut stream)?;
    handler.manifest(&manifest)?;

    let named = |name: &str| manifest.images.iter().any(|i| i.entry == name);
    let mut images = manifest.images.iter();
    let mut next = images.next();
    let mut started = false;
    loop {
        let Some(file) = read_zipfile_from_stream(&mut stream)? else {
            break;
        };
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
        let (method, compressed, crc32) =
            (file.compression(), file.compressed_size(), file.crc32());
        // zip decodes zstd only with libzstd, which is C code, and has no raw
        // reader for a streamed entry.  A ZipFile dropped while the stream is
        // held skips none of its data, which is then read here.
        held.set(true);
        drop(file);
        held.set(false);

        let mut raw = (&mut stream).take(compressed);
        let mut frame;
        let file: &mut dyn Read = match method {
            CompressionMethod::Stored => &mut raw,
            m if m == CompressionMethod::ZSTD => {
                frame = StreamingDecoder::new_with_max_window_size(&mut raw, MAX_WINDOW)
                    .map_err(|e| invalid(format!("{name}: zstd: {e}")))?;
                &mut frame
            }
            m => {
                return Err(invalid(format!(
                    "{name}: compression method {m}, which this reader does not decode"
                )));
            }
        };
        let mut data = ImageReader {
            file,
            image,
            crc32,
            out: 0,
            sha: Sha256::new(),
            crc: crc32fast::Hasher::new(),
            verified: false,
            failed: false,
        };
        handler.image(image, &mut data)?;
        data.drain()?;
        if raw.limit() != 0 {
            return Err(invalid(format!(
                "{name}: the entry's data continues past the image"
            )));
        }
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
    // A build with zip's zstd would read a compressed manifest that the
    // phone's cannot.
    if first.compression() != CompressionMethod::Stored {
        return Err(invalid(format!("{MANIFEST_ENTRY} is not stored")));
    }
    let mut data = Vec::new();
    first.read_to_end(&mut data)?;
    decode_manifest(&data)
}

/// Decodes and checks a manifest that is not in a package, such as a
/// `.rom`'s.
pub fn decode_manifest(data: &[u8]) -> Result<Manifest, Error> {
    let manifest =
        Manifest::decode_from_slice(data).map_err(|e| invalid(format!("{MANIFEST_ENTRY}: {e}")))?;
    check_manifest(&manifest)?;
    Ok(manifest)
}

/// The package stream, which reads as ended while `held` is set.
struct Gate<'a, R> {
    inner: R,
    held: &'a Cell<bool>,
}

impl<R: Read> Read for Gate<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.held.get() {
            return Ok(0);
        }
        self.inner.read(buf)
    }
}

/// One image's uncompressed bytes.
pub struct ImageReader<'a> {
    file: &'a mut dyn Read,
    image: &'a Image,
    /// The zip entry's CRC-32.
    crc32: u32,
    out: u64,
    sha: Sha256,
    crc: crc32fast::Hasher,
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
            self.crc.update(&buf[..n]);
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
        if self.crc.clone().finalize() != self.crc32 {
            return Err(invalid(format!(
                "{}: does not match the zip entry's CRC-32",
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
