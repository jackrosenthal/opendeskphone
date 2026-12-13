use crate::proto::{Image, Loader, Manifest, Partition, Version, Volume};
use crate::*;
use buffa::Message as _;
use sha2::{Digest, Sha256};
use std::io::{Cursor, Read, Write};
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

/// A zip of stored entries.
fn zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (name, data) in entries {
        z.start_file(*name, options).unwrap();
        z.write_all(data).unwrap();
    }
    z.finish().unwrap().into_inner()
}

/// A package of `m` and `rest`, each entry of `rest` a zstd frame.
fn with_manifest(m: &Manifest, rest: &[(&str, &[u8])]) -> Vec<u8> {
    let m = m.encode_to_vec();
    let frames: Vec<_> = rest
        .iter()
        .map(|(name, data)| (*name, zstd::bulk::compress(data, 3).unwrap()))
        .collect();
    let mut entries = vec![(MANIFEST_ENTRY, &m[..])];
    entries.extend(frames.iter().map(|(name, frame)| (*name, &frame[..])));
    zip(&entries)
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
    assert_eq!(c.images, [kernel, rootfs, Vec::new()]);
}

#[test]
fn the_manifest_comes_first_and_names_known_targets() {
    let m = manifest(&[("a", b"abc")]);
    assert!(refusal(&zip(&[("a", b"abc")])).contains("first entry is \"a\""));
    let m_bytes = m.encode_to_vec();
    let misplaced = zip(&[("a", b"abc"), (MANIFEST_ENTRY, &m_bytes)]);
    assert!(refusal(&misplaced).contains("first entry"));
    assert!(refusal(&zip(&[])).contains("no entries"));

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
    let frame = zstd::bulk::compress(&data, 3).unwrap();
    let mut corrupt = with_manifest(&m, &[("a", &data)]);
    let at = corrupt
        .windows(frame.len())
        .position(|w| w == frame)
        .unwrap();
    corrupt[at + frame.len() - 1] ^= 1;
    refusal(&corrupt);
    assert!(refusal(&zip(&[(MANIFEST_ENTRY, &m.encode_to_vec()), ("a", &data)])).contains("zstd"));
}
