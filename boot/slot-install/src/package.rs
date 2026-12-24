use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crc::{CRC_32_ISO_HDLC, Crc};
use femtopb::Message;
use odp_boot_recovery::Error;
use odp_boot_slots::image::{self, HEADER_LEN, Kind, Ram};
use rawzip::{CompressionMethod, ZipArchive, ZipSliceArchive};
use ruzstd::decoding::StreamingDecoder;
use ruzstd::io::Read;
use semver::Version;
use sha2::{Digest, Sha256};

use crate::proto::{Image, Manifest, image::Target};

const MANIFEST: &str = "manifest.binpb";
/// The start of a zip file.
const MAGIC: &[u8] = b"PK\x03\x04";
/// The largest window that a package's zstd uses.
const WINDOW: u64 = 1 << 20;
const CHUNK: usize = 64 * 1024;

/// What a package must fit.
pub struct Phone<'a> {
    pub model: &'a str,
    /// The board's variant, or empty.
    pub variant: &'a str,
    /// The version of the loader that starts the slots.
    pub loader: Version,
    pub ram: &'a Ram,
}

/// Checks the first packet of a file.
pub fn check_start(start: &[u8]) -> Result<(), Error> {
    match start.starts_with(MAGIC) {
        true => Ok(()),
        false => Err(Error::Format),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    Kernel,
    Rootfs,
    Loader,
    // The installation leaves these alone.
    Recovery,
    MigrationProgram,
}

/// A checked firmware package.
#[derive(Debug)]
pub struct Package<'a> {
    pub version: Version,
    pub(crate) kernel: Part<'a>,
    pub(crate) rootfs: Part<'a>,
    loader: Option<Part<'a>>,
}

/// An image of the package.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Part<'a> {
    name: &'a str,
    pub size: usize,
    pub sha256: &'a [u8],
    /// As the file has the image.
    data: &'a [u8],
    is_stored: bool,
}

impl<'a> Package<'a> {
    /// Checks every part of `file`, a whole package.  `tick` is called
    /// often, e.g., to feed a watchdog.
    pub fn check(
        file: &'a [u8],
        phone: &Phone<'_>,
        tick: &mut dyn FnMut(),
    ) -> Result<Package<'a>, Error> {
        check_start(file)?;
        // The directory is at the end.
        let zip = ZipArchive::from_slice(file).map_err(|_| Error::Truncated)?;
        let manifest = Manifest::decode(manifest(&zip, file)?).map_err(|_| invalid(MANIFEST))?;

        let mut models = Vec::new();
        for model in manifest.models.iter() {
            models.push(model.map_err(|_| invalid(MANIFEST))?.name);
        }
        if !models.contains(&phone.model) {
            return Err(Error::Model {
                expected: phone.model.into(),
                got: models.join(", "),
            });
        }
        if let Some(needed) = manifest.min_loader.as_ref().map(semver)
            && phone.loader < needed
        {
            let got = &phone.loader;
            let message = format!("Loader too old.  {needed} required, {got} installed.");
            return Err(Error::Other(message));
        }

        let mut images = Vec::new();
        for image in manifest.images.iter() {
            images.push(image.map_err(|_| invalid(MANIFEST))?);
        }
        let mut all: Vec<Part<'a>> = Vec::new();
        let mut parts: Vec<(Role, Part<'a>)> = Vec::new();
        for image in &images {
            let role = role(image)?;
            let part = Part::find(&zip, file, image)?;
            if all.iter().any(|p| p.name == part.name) {
                return Err(invalid(part.name));
            }
            all.push(part);
            if installs(&images, image, phone.variant) {
                if parts.iter().any(|(r, _)| *r == role) {
                    return Err(invalid(part.name));
                }
                parts.push((role, part));
            }
        }
        let find = |role, name: &str| {
            let part = parts.iter().find(|(r, _)| *r == role);
            part.map(|(_, p)| *p).ok_or(Error::Missing(name.into()))
        };
        let version = manifest.version.as_ref();
        let package = Package {
            version: semver(version.ok_or(Error::Missing("version".into()))?),
            kernel: find(Role::Kernel, "kernel")?,
            rootfs: find(Role::Rootfs, "rootfs")?,
            loader: find(Role::Loader, "loader").ok(),
        };
        for part in all {
            part.check(tick)?;
        }

        let kernel = &package.kernel;
        let mut head = vec![0; HEADER_LEN.min(kernel.size)];
        kernel.open()?.fill(&mut head)?;
        match image::check_header(phone.ram, &head, kernel.size as u64) {
            Ok((_, Kind::Kernel)) => Ok(package),
            _ => Err(invalid(kernel.name)),
        }
    }

    /// The loader, which [`crate::install`] leaves alone.
    pub fn loader(&self) -> Result<Option<Vec<u8>>, Error> {
        let Some(part) = &self.loader else {
            return Ok(None);
        };
        let mut image = vec![0; part.size];
        part.open()?.fill(&mut image)?;
        Ok(Some(image))
    }
}

fn invalid(part: &str) -> Error {
    Error::Invalid(part.into())
}

fn semver(v: &crate::proto::Version<'_>) -> Version {
    Version::new(v.major.into(), v.minor.into(), v.patch.into())
}

/// The file's first entry.
fn manifest<'a>(zip: &ZipSliceArchive<&'a [u8]>, file: &'a [u8]) -> Result<&'a [u8], Error> {
    let mut entries = zip.entries();
    let entry = entries.next_entry().map_err(|_| invalid("directory"))?;
    let entry = entry.filter(|e| e.file_path().as_ref() == MANIFEST.as_bytes());
    let entry = entry.ok_or(Error::Missing(MANIFEST.into()))?;
    if entry.compression_method() != CompressionMethod::STORE {
        return Err(invalid(MANIFEST));
    }
    let data = content(zip, file, entry.wayfinder())?;
    if Crc::<u32>::new(&CRC_32_ISO_HDLC).checksum(data) != entry.crc32() {
        return Err(Error::Checksum(MANIFEST.into()));
    }
    Ok(data)
}

fn content<'a>(
    zip: &ZipSliceArchive<&'a [u8]>,
    file: &'a [u8],
    entry: rawzip::ZipArchiveEntryWayfinder,
) -> Result<&'a [u8], Error> {
    let bad = || invalid("directory");
    let entry = zip.get_entry(entry).map_err(|_| bad())?;
    let (start, end) = entry.compressed_data_range();
    file.get(start as usize..end as usize).ok_or_else(bad)
}

fn role(image: &Image<'_>) -> Result<Role, Error> {
    match &image.target {
        Some(Target::Partition(p)) if p.name == "kernel" && p.slotted => Ok(Role::Kernel),
        Some(Target::Partition(p)) if p.name == "recovery" && !p.slotted => Ok(Role::Recovery),
        Some(Target::Volume(v)) if v.name == "rootfs" && v.slotted => Ok(Role::Rootfs),
        Some(Target::Loader(_)) => Ok(Role::Loader),
        Some(Target::MigrationProgram(_)) => Ok(Role::MigrationProgram),
        _ => Err(invalid(image.entry)),
    }
}

/// Whether `image`, of `images`, is for a board of `variant`: the image of
/// a partition for the variant takes the place of the one without a
/// variant.
fn installs(images: &[Image<'_>], image: &Image<'_>, variant: &str) -> bool {
    let Some(Target::Partition(p)) = &image.target else {
        return true;
    };
    if !p.variant.is_empty() {
        return p.variant == variant;
    }
    variant.is_empty()
        || !images.iter().any(|i| {
            matches!(&i.target, Some(Target::Partition(q))
                if q.name == p.name && q.slotted == p.slotted && q.variant == variant)
        })
}

impl<'a> Part<'a> {
    fn find(
        zip: &ZipSliceArchive<&'a [u8]>,
        file: &'a [u8],
        image: &Image<'a>,
    ) -> Result<Part<'a>, Error> {
        let mut entries = zip.entries();
        while let Some(entry) = entries.next_entry().map_err(|_| invalid("directory"))? {
            if entry.file_path().as_ref() != image.entry.as_bytes() {
                continue;
            }
            let method = entry.compression_method();
            if ![CompressionMethod::STORE, CompressionMethod::ZSTD].contains(&method) {
                return Err(invalid(image.entry));
            }
            return Ok(Part {
                name: image.entry,
                size: usize::try_from(image.size).map_err(|_| invalid(image.entry))?,
                sha256: image.sha256,
                data: content(zip, file, entry.wayfinder())?,
                is_stored: method == CompressionMethod::STORE,
            });
        }
        Err(Error::Missing(image.entry.into()))
    }

    fn check(&self, tick: &mut dyn FnMut()) -> Result<(), Error> {
        let mut reader = self.open()?;
        let mut hash = Sha256::new();
        let mut chunk = vec![0; CHUNK];
        let mut left = self.size;
        while left > 0 {
            let now = &mut chunk[..CHUNK.min(left)];
            reader.fill(now)?;
            hash.update(&*now);
            left -= now.len();
            tick();
        }
        if !reader.is_at_end() || hash.finalize()[..] != *self.sha256 {
            return Err(Error::Checksum(self.name.into()));
        }
        Ok(())
    }

    pub fn open(&self) -> Result<Reader<'a>, Error> {
        let source: Box<dyn Read + 'a> = match self.is_stored {
            true => Box::new(self.data),
            false => Box::new(
                StreamingDecoder::new_with_max_window_size(self.data, WINDOW)
                    .map_err(|_| Error::Checksum(self.name.into()))?,
            ),
        };
        Ok(Reader {
            source,
            name: self.name.into(),
        })
    }
}

/// The content of a [`Part`].
pub(crate) struct Reader<'a> {
    source: Box<dyn Read + 'a>,
    name: String,
}

impl Reader<'_> {
    pub fn fill(&mut self, out: &mut [u8]) -> Result<(), Error> {
        let result = self.source.read_exact(out);
        result.map_err(|_| Error::Checksum(self.name.clone()))
    }

    fn is_at_end(&mut self) -> bool {
        matches!(self.source.read(&mut [0]), Ok(0))
    }
}
