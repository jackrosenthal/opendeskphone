use crate::proto::{Image, Loader, Manifest, MigrationProgram, Partition, Version, Volume};
use crate::*;
use buffa::Message as _;
use sha2::{Digest, Sha256};
use std::io::{Cursor, Read, Write};
use std::ops::Range;
use zip::CompressionMethod::{self, Stored, Zstd};
use zip::ZipArchive;
use zip::write::SimpleFileOptions;

fn version() -> Version {
    Version {
        major: 3,
        minor: 4,
        patch: 0,
        ..Default::default()
    }
}

fn partition(name: &str) -> Target {
    Partition {
        name: name.into(),
        slotted: true,
        ..Default::default()
    }
    .into()
}

/// A manifest of partition images.
fn manifest(images: &[(&str, &[u8])]) -> Manifest {
    Manifest {
        images: images
            .iter()
            .map(|(entry, data)| Image {
                entry: (*entry).into(),
                size: data.len() as u64,
                sha256: Sha256::digest(data).to_vec(),
                target: Some(partition(entry)),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    }
}

/// A zip of entries, each compressed with its method.
fn zip(entries: &[(&str, CompressionMethod, &[u8])]) -> Vec<u8> {
    let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for &(name, method, data) in entries {
        let level = (method == Zstd).then_some(crate::write::LEVEL);
        let options = SimpleFileOptions::default()
            .compression_method(method)
            .compression_level(level);
        z.start_file(name, options).unwrap();
        z.write_all(data).unwrap();
    }
    z.finish().unwrap().into_inner()
}

/// A package of `m` and `rest`, each entry of `rest` zstd-compressed.
fn with_manifest(m: &Manifest, rest: &[(&str, &[u8])]) -> Vec<u8> {
    let m = m.encode_to_vec();
    let mut entries = vec![(MANIFEST_ENTRY, Stored, &m[..])];
    entries.extend(rest.iter().map(|&(name, data)| (name, Zstd, data)));
    zip(&entries)
}

/// Where entry `index`'s local header starts in `package`, and where its
/// data lies.
fn entry_at(package: &[u8], index: usize) -> (usize, Range<usize>) {
    let mut archive = ZipArchive::new(Cursor::new(package)).unwrap();
    let e = archive.by_index_raw(index).unwrap();
    let start = e.data_start().unwrap() as usize;
    let end = start + e.compressed_size() as usize;
    (e.header_start() as usize, start..end)
}

/// Keeps what it is handed, reading at most `limit` bytes of each image.
#[derive(Default)]
struct Collect {
    manifest: Option<Manifest>,
    images: Vec<Vec<u8>>,
    limit: Option<u64>,
}

impl Handler for Collect {
    fn manifest(&mut self, manifest: &Manifest) -> Result<(), Error> {
        self.manifest = Some(manifest.clone());
        Ok(())
    }

    fn image(&mut self, _: &Image, data: &mut ImageReader<'_>) -> Result<(), Error> {
        let mut image = Vec::new();
        data.take(self.limit.unwrap_or(u64::MAX))
            .read_to_end(&mut image)?;
        self.images.push(image);
        Ok(())
    }
}

fn read_all(package: &[u8]) -> Result<Vec<Vec<u8>>, Error> {
    let mut c = Collect::default();
    read(package, &mut c)?;
    Ok(c.images)
}

fn refusal(package: &[u8]) -> String {
    match read_all(package) {
        Err(Error::Invalid(m)) => m,
        Err(e) => panic!("refused, but not as invalid: {e}"),
        Ok(_) => panic!("not refused"),
    }
}

/// A reader that hands over at most 7 bytes a call.
struct Trickle<'a>(&'a [u8]);

impl Read for Trickle<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = buf.len().min(7).min(self.0.len());
        buf[..n].copy_from_slice(&self.0[..n]);
        self.0 = &self.0[n..];
        Ok(n)
    }
}

#[test]
fn round_trip() {
    let kernel = b"kernel ".repeat(10_000);
    let rootfs: Vec<u8> = (0..50_000u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
        .collect();
    let volume = Target::from(Volume {
        name: "rootfs".into(),
        slotted: true,
        ..Default::default()
    });
    let mut package = Cursor::new(Vec::new());
    write(
        &mut package,
        &["B10", "B20"],
        version(),
        None,
        &[
            Input {
                entry: "kernel.uimage",
                target: partition("kernel"),
                data: &kernel,
            },
            Input {
                entry: "rootfs.squashfs",
                target: volume.clone(),
                data: &rootfs,
            },
            Input {
                entry: "empty",
                target: Loader::default().into(),
                data: b"",
            },
            Input {
                entry: "migrate",
                target: MigrationProgram::default().into(),
                data: b"program",
            },
        ],
    )
    .unwrap();
    let package = package.into_inner();

    let mut c = Collect::default();
    read(Trickle(&package), &mut c).unwrap();
    let m = c.manifest.unwrap();
    assert_eq!(m.models[1].name, "B20");
    assert_eq!((m.version.major, m.version.minor), (3, 4));
    assert_eq!(m.images[1].target, Some(volume));
    assert_eq!(
        c.images,
        [
            kernel.clone(),
            rootfs.clone(),
            Vec::new(),
            b"program".to_vec()
        ]
    );

    // zip's own reader extracts the images.
    let mut archive = ZipArchive::new(Cursor::new(&package)).unwrap();
    for (name, data) in [("kernel.uimage", kernel), ("rootfs.squashfs", rootfs)] {
        let mut e = archive.by_name(name).unwrap();
        assert_eq!(e.compression(), Zstd);
        let mut image = Vec::new();
        e.read_to_end(&mut image).unwrap();
        assert_eq!(image, data);
    }
}

#[test]
fn the_manifest_comes_first_stored_and_names_known_targets() {
    let m = manifest(&[("a", b"abc")]);
    assert!(refusal(&zip(&[("a", Stored, b"abc")])).contains("first entry is \"a\""));
    let m_bytes = m.encode_to_vec();
    let misplaced = zip(&[("a", Stored, b"abc"), (MANIFEST_ENTRY, Stored, &m_bytes)]);
    assert!(refusal(&misplaced).contains("first entry"));
    assert!(refusal(&zip(&[])).contains("no entries"));
    assert!(refusal(&zip(&[(MANIFEST_ENTRY, Zstd, &m_bytes)])).contains("not stored"));

    let mut unknown = m.clone();
    unknown.images[0].target = None;
    assert!(refusal(&with_manifest(&unknown, &[("a", b"abc")])).contains("not know"));
}

#[test]
fn entries_follow_the_manifest() {
    let m = manifest(&[("a", b"abc"), ("b", b"de")]);
    let a = ("a", &b"abc"[..]);
    let b = ("b", &b"de"[..]);
    let sig = ("manifest.sig", &b"signature"[..]);
    assert_eq!(
        read_all(&with_manifest(&m, &[sig, a, b])).unwrap(),
        [b"abc".to_vec(), b"de".to_vec()]
    );
    assert!(refusal(&with_manifest(&m, &[b, a])).contains("b comes where"));
    assert!(refusal(&with_manifest(&m, &[a, sig, b])).contains("does not name"));
    assert!(refusal(&with_manifest(&m, &[a, b, sig])).contains("after the last image"));
    assert!(refusal(&with_manifest(&m, &[a])).contains("ends before b"));
}

#[test]
fn images_match_the_manifest() {
    let data = b"0123456789".repeat(100);
    let mut m = manifest(&[("a", &data)]);
    m.images[0].sha256 = Sha256::digest(b"other").to_vec();
    let p = with_manifest(&m, &[("a", &data)]);
    assert!(refusal(&p).contains("SHA-256"));
    // An image the handler leaves unread is still checked.
    let mut skip = Collect {
        limit: Some(10),
        ..Default::default()
    };
    assert!(read(&p[..], &mut skip).is_err());

    m.images[0].size = 999;
    assert!(refusal(&with_manifest(&m, &[("a", &data)])).contains("longer than"));
    m.images[0].size = 1001;
    assert!(refusal(&with_manifest(&m, &[("a", &data)])).contains("not the manifest's"));

    let m = manifest(&[("a", &data)]);
    let p = with_manifest(&m, &[("a", &data)]);
    let (_, frame) = entry_at(&p, 1);
    let mut corrupt = p.clone();
    corrupt[frame.start] ^= 1;
    assert!(refusal(&corrupt).contains("zstd"));
    let mut corrupt = p.clone();
    corrupt[frame.end - 1] ^= 1;
    refusal(&corrupt);

    // A stored entry is the image itself.
    let stored = zip(&[
        (MANIFEST_ENTRY, Stored, &m.encode_to_vec()),
        ("a", Stored, &data),
    ]);
    assert_eq!(read_all(&stored).unwrap(), [data]);
}

#[test]
fn entries_are_checked_as_zip_entries() {
    let data = b"0123456789".repeat(100);
    let m = manifest(&[("a", &data)]);
    let m_bytes = m.encode_to_vec();

    // The local header's CRC-32, 14 bytes in.
    let mut p = with_manifest(&m, &[("a", &data)]);
    let (header, _) = entry_at(&p, 1);
    p[header + 14] ^= 1;
    assert!(refusal(&p).contains("CRC-32"));

    // A zstd frame with data after it: a stored entry of both, given zstd's
    // method (8 bytes in) and the image's CRC-32.
    let frame = {
        let p = with_manifest(&m, &[("a", &data)]);
        p[entry_at(&p, 1).1].to_vec()
    };
    let entry = [&frame[..], b"x"].concat();
    let mut p = zip(&[(MANIFEST_ENTRY, Stored, &m_bytes), ("a", Stored, &entry)]);
    let (header, _) = entry_at(&p, 1);
    p[header + 8..header + 10].copy_from_slice(&93u16.to_le_bytes());
    p[header + 14..header + 18].copy_from_slice(&crc32fast::hash(&data).to_le_bytes());
    assert!(refusal(&p).contains("continues past the image"));

    // A window over 1 MiB.
    let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
    z.start_file(MANIFEST_ENTRY, SimpleFileOptions::default())
        .unwrap();
    z.write_all(&m_bytes).unwrap();
    let level19 = SimpleFileOptions::default()
        .compression_method(Zstd)
        .compression_level(Some(19));
    z.start_file("a", level19).unwrap();
    z.write_all(&data).unwrap();
    let p = z.finish().unwrap().into_inner();
    assert!(refusal(&p).contains("window"));
}
