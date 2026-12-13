use crate::proto::{Image, Manifest, Model, Version};
use crate::{Error, MANIFEST_ENTRY, Target, check_manifest};
use buffa::Message as _;
use sha2::{Digest, Sha256};
use std::io::{Seek, Write};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, ZipWriter};

/// One image of a package.
pub struct Input<'a> {
    /// The zip entry's name, e.g., `kernel.uimage`.
    pub entry: &'a str,
    pub target: Target,
    pub data: &'a [u8],
}

/// Writes a package of `images`, in their order.
pub fn write(
    out: impl Write + Seek,
    models: &[&str],
    version: Version,
    min_loader: Option<Version>,
    images: &[Input],
) -> Result<(), Error> {
    let manifest = Manifest {
        models: models
            .iter()
            .map(|&name| Model {
                name: name.into(),
                ..Default::default()
            })
            .collect(),
        version: buffa::MessageField::some(version),
        min_loader: min_loader
            .map(buffa::MessageField::some)
            .unwrap_or_default(),
        images: images
            .iter()
            .map(|i| Image {
                entry: i.entry.into(),
                size: i.data.len() as u64,
                sha256: Sha256::digest(i.data).to_vec(),
                target: Some(i.target.clone()),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    };
    check_manifest(&manifest)?;

    // A fixed date, so that the same images make the same package.
    let stored = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Stored)
        .last_modified_time(DateTime::default())
        .unix_permissions(0o644);
    let mut zip = ZipWriter::new(out);
    zip.start_file(MANIFEST_ENTRY, stored)?;
    zip.write_all(&manifest.encode_to_vec())?;
    for i in images {
        zip.start_file(i.entry, stored)?;
        let mut zstd = zstd::stream::Encoder::new(&mut zip, 19)?;
        // The phone's decoder holds a whole window, and level 19 alone
        // picks 8 MiB.
        zstd.window_log(20)?;
        zstd.write_all(i.data)?;
        zstd.finish()?;
    }
    zip.finish()?;
    Ok(())
}
