//! Grandstream update files and bundles (`<stem>fw.bin`), and the models
//! of the HT5xx family ([`MODELS`]) that install them.
//!
//! An update file is a 32-byte [`ImageHeader`] and a body, each encrypted
//! with AES-128-CBC in independent 32-byte chunks (the IV is reset for
//! every chunk).  A final chunk shorter than 32 bytes stays plaintext.  The
//! header's key is derived from [`FW_KEY`]; the body's key is the second
//! half of the plaintext header.  The stock installer writes the body at
//! the start of the partition and the plaintext header as the partition's
//! last 32 bytes.
//!
//! A bundle is a 916-byte table of up to 12 named files, then the files
//! back to back.

use aes::Aes128;
use alloc::string::String;
use alloc::vec::Vec;
use cbc::cipher::block_padding::NoPadding;
use cbc::cipher::{BlockModeDecrypt, BlockModeEncrypt, KeyIvInit};

/// The stock firmware key: the `nokey` default of `prov_dec`.
pub const FW_KEY: &str = "37d6ae8bc920374649426438bde35493";
pub const FW_IV: &[u8; 16] = b"Grandstream Inc.";
pub const SIGNATURE: u32 = 0x64A9_5B73;
pub const HEADER_LEN: usize = 32;

/// Image IDs: the `Id` an image must carry for its partition.
pub const ID_BOOT: u16 = 11;
pub const ID_CORE: u16 = 12;
pub const ID_BASE: u16 = 13;
pub const ID_PROG: u16 = 14;
pub const ID_EXTRA: u16 = 19;

/// The kind of a telephone port.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Port {
    /// For a telephone.
    Fxs,
    /// For a telephone line.
    Fxo,
}

/// A model of the HT5xx family: Grandstream's analog telephone adapters
/// and gateways that share the HT502's board, flash layout, and firmware
/// file format.
#[derive(Debug, PartialEq, Eq)]
pub struct Model {
    /// As Grandstream and the DPMA user agent name the model.
    pub name: &'static str,
    /// The model key: in each update file's header, and in the factory
    /// record.
    pub key: u16,
    /// The firmware file is `<stem>fw.bin`, and its entries
    /// `<stem><partition>a.bin`.
    pub stem: &'static str,
    /// The factory record's part number, eight characters, `x` matching
    /// any character.
    pub part_number: &'static str,
    pub vinetic_chips: u8,
    /// Port *n* is channel *n* % 2 of VINETIC chip *n* / 2.
    pub ports: &'static [Port],
    /// Whether a relay can hand the first FXS port to the telephone line
    /// when the adapter has no power or no service.
    pub lifeline: bool,
}

pub const MODELS: [Model; 4] = [
    Model {
        name: "HT502",
        key: 0xFF32,
        stem: "ht502",
        part_number: "961xx006",
        vinetic_chips: 1,
        ports: &[Port::Fxs; 2],
        lifeline: false,
    },
    Model {
        name: "HT503",
        key: 0xFF33,
        stem: "ht503",
        part_number: "961xx007",
        vinetic_chips: 1,
        ports: &[Port::Fxs, Port::Fxo],
        lifeline: true,
    },
    Model {
        name: "GXW4004",
        key: 0xFF40,
        stem: "gxw4004",
        part_number: "966xx004",
        vinetic_chips: 2,
        ports: &[Port::Fxs; 4],
        lifeline: true,
    },
    Model {
        name: "GXW4008",
        key: 0xFF41,
        stem: "gxw4008",
        part_number: "966xx001",
        vinetic_chips: 4,
        ports: &[Port::Fxs; 8],
        lifeline: true,
    },
];

pub const HT502: &Model = &MODELS[0];
pub const HT503: &Model = &MODELS[1];
pub const GXW4004: &Model = &MODELS[2];
pub const GXW4008: &Model = &MODELS[3];

impl Model {
    pub fn from_key(key: u16) -> Option<&'static Model> {
        MODELS.iter().find(|m| m.key == key)
    }

    /// The model named `name`, in any case.
    pub fn from_name(name: &str) -> Option<&'static Model> {
        MODELS.iter().find(|m| m.name.eq_ignore_ascii_case(name))
    }

    /// The model whose part number starts `part_number`.
    pub fn from_part_number(part_number: &[u8]) -> Option<&'static Model> {
        MODELS.iter().find(|m| {
            part_number.len() >= m.part_number.len()
                && m.part_number
                    .bytes()
                    .zip(part_number)
                    .all(|(p, &c)| p == b'x' || p == c)
        })
    }

    /// `<stem>fw.bin`.
    pub fn file_name(&self) -> String {
        alloc::format!("{}fw.bin", self.stem)
    }

    pub fn fxs_ports(&self) -> usize {
        self.ports.iter().filter(|&&p| p == Port::Fxs).count()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Short,
    Signature(u32),
    /// The body's word sum, which must be 0 with the header's checksum.
    Checksum {
        sum: u16,
        checksum: u16,
    },
    BundleTooManyFiles,
    BundleName,
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Error::Short => f.write_str("file is truncated"),
            Error::Signature(s) => write!(f, "bad signature {s:#010x} (wrong key?)"),
            Error::Checksum { sum, checksum } => {
                write!(
                    f,
                    "body checksum mismatch: sum {sum:#06x}, header {checksum:#06x}"
                )
            }
            Error::BundleTooManyFiles => write!(f, "a bundle holds at most {BUNDLE_FILES} files"),
            Error::BundleName => f.write_str("bundle file name is not ASCII or too long"),
        }
    }
}

/// `ImageHeader` of the GPL kernel's `include/provision.h`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageHeader {
    pub signature: u32,
    /// Four bytes, most significant first.  odp-smol's files carry the
    /// version as a slot header encodes it.
    pub version: u32,
    /// The partition's size.
    pub size: u32,
    /// The body's length.
    pub size_used: u32,
    pub id: u16,
    pub checksum: u16,
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub model_key: u16,
    pub fw_ver_mask: u16,
    pub reserved: u16,
}

impl ImageHeader {
    pub fn to_bytes(&self) -> [u8; HEADER_LEN] {
        let mut b = [0; HEADER_LEN];
        b[0..4].copy_from_slice(&self.signature.to_le_bytes());
        b[4..8].copy_from_slice(&self.version.to_le_bytes());
        b[8..12].copy_from_slice(&self.size.to_le_bytes());
        b[12..16].copy_from_slice(&self.size_used.to_le_bytes());
        let halves = [
            self.id,
            self.checksum,
            self.year,
            u16::from_be_bytes([self.month, self.day]),
            u16::from_be_bytes([self.hour, self.minute]),
            self.model_key,
            self.fw_ver_mask,
            self.reserved,
        ];
        for (i, h) in halves.into_iter().enumerate() {
            b[16 + 2 * i..18 + 2 * i].copy_from_slice(&h.to_le_bytes());
        }
        b
    }

    pub fn from_bytes(b: &[u8; HEADER_LEN]) -> Self {
        let w = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        let h = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]);
        Self {
            signature: w(0),
            version: w(4),
            size: w(8),
            size_used: w(12),
            id: h(16),
            checksum: h(18),
            year: h(20),
            month: b[23],
            day: b[22],
            hour: b[25],
            minute: b[24],
            model_key: h(26),
            fw_ver_mask: h(28),
            reserved: h(30),
        }
    }

    /// The key of the body: the header's last 16 bytes, byte pairs swapped.
    fn body_key(&self) -> [u8; 16] {
        let b = self.to_bytes();
        let mut k = [0; 16];
        for i in (0..16).step_by(2) {
            k[i] = b[16 + i + 1];
            k[i + 1] = b[16 + i];
        }
        k
    }
}

/// The 16-bit word sum of `body` (little-endian words; an odd last byte
/// counts as the low byte of a word).
pub fn word_sum(body: &[u8]) -> u16 {
    body.chunks(2).fold(0u16, |s, w| {
        s.wrapping_add(u16::from_le_bytes([w[0], *w.get(1).unwrap_or(&0)]))
    })
}

/// The header checksum of `body`: makes the word sum of both 0.
pub fn checksum(body: &[u8]) -> u16 {
    word_sum(body).wrapping_neg()
}

/// The key of the header, from [`FW_KEY`]: swap each pair of hex digits;
/// in each group of four, a digit followed by a letter is raised by 2
/// (mod 16); then decode the hex.
pub fn header_key(fw_key: &str) -> [u8; 16] {
    fn val(c: u8) -> u8 {
        (c as char).to_digit(16).unwrap() as u8
    }
    let mut r: [u8; 32] = fw_key.as_bytes().try_into().expect("32 hex digits");
    for p in r.chunks_mut(2) {
        p.swap(0, 1);
    }
    for g in r.chunks_mut(4) {
        for j in 0..3 {
            if g[j + 1] >= b'a' {
                g[j] = b"0123456789abcdef"[((val(g[j]) + 2) & 0xF) as usize];
            }
        }
    }
    core::array::from_fn(|i| val(r[2 * i]) << 4 | val(r[2 * i + 1]))
}

fn crypt(key: &[u8; 16], buf: &mut [u8], encrypt: bool) {
    for chunk in buf.as_chunks_mut::<32>().0 {
        if encrypt {
            cbc::Encryptor::<Aes128>::new(key.into(), FW_IV.into())
                .encrypt_padded::<NoPadding>(chunk, 32)
                .unwrap();
        } else {
            cbc::Decryptor::<Aes128>::new(key.into(), FW_IV.into())
                .decrypt_padded::<NoPadding>(chunk)
                .unwrap();
        }
    }
}

/// An update file: the encrypted header, then the encrypted body.  The
/// header is written as given; [`checksum`] gives its checksum.
pub fn encrypt_file(header: &ImageHeader, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER_LEN + body.len());
    out.extend_from_slice(&header.to_bytes());
    crypt(&header_key(FW_KEY), &mut out, true);
    out.extend_from_slice(body);
    crypt(&header.body_key(), &mut out[HEADER_LEN..], true);
    out
}

/// Decrypts an update file and checks its signature and body checksum.
/// The body is everything after the header; the checksum covers its first
/// `size_used` bytes.
pub fn decrypt_file(file: &[u8]) -> Result<(ImageHeader, Vec<u8>), Error> {
    let mut head: [u8; HEADER_LEN] = file
        .get(..HEADER_LEN)
        .ok_or(Error::Short)?
        .try_into()
        .unwrap();
    crypt(&header_key(FW_KEY), &mut head, false);
    let header = ImageHeader::from_bytes(&head);
    if header.signature != SIGNATURE {
        return Err(Error::Signature(header.signature));
    }
    let mut body = file[HEADER_LEN..].to_vec();
    crypt(&header.body_key(), &mut body, false);
    let used = body.get(..header.size_used as usize).ok_or(Error::Short)?;
    let sum = word_sum(used);
    if sum.wrapping_add(header.checksum) != 0 {
        return Err(Error::Checksum {
            sum,
            checksum: header.checksum,
        });
    }
    Ok((header, body))
}

pub const BUNDLE_FILES: usize = 12;
const NAME_LEN: usize = 64;
pub const BUNDLE_HEADER_LEN: usize = 4 + BUNDLE_FILES * (NAME_LEN + 12);

/// One file of a bundle, at its index in the table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BundleEntry<'a> {
    pub index: usize,
    pub name: String,
    pub version: u32,
    /// The body's length (`Actual_Size`).
    pub actual_size: u32,
    /// The whole update file.
    pub data: &'a [u8],
}

/// A bundle of update files.  Each file goes at its `index`; its
/// `Actual_Size` and `Version` come from its header.  Files are stored in
/// index order, the order in which the stock installer processes them.
pub fn pack_bundle(files: &[(usize, &str, &[u8])]) -> Result<Vec<u8>, Error> {
    let mut table = [None; BUNDLE_FILES];
    for &(index, name, data) in files {
        let slot = table.get_mut(index).ok_or(Error::BundleTooManyFiles)?;
        if !name.is_ascii() || name.len() >= NAME_LEN || name.is_empty() {
            return Err(Error::BundleName);
        }
        *slot = Some((name, data));
    }
    let mut out = alloc::vec![0u8; BUNDLE_HEADER_LEN];
    let sizes = 4 + BUNDLE_FILES * NAME_LEN;
    for (i, e) in table.iter().enumerate() {
        let Some((name, data)) = e else { continue };
        let (version, actual) = if data.is_empty() {
            (0, 0)
        } else {
            let (h, _) = decrypt_file(data)?;
            (h.version, h.size_used)
        };
        out[4 + i * NAME_LEN..][..name.len()].copy_from_slice(name.as_bytes());
        for (k, v) in [data.len() as u32, actual, version].into_iter().enumerate() {
            let o = sizes + (k * BUNDLE_FILES + i) * 4;
            out[o..o + 4].copy_from_slice(&v.to_le_bytes());
        }
    }
    for (_, data) in table.iter().flatten() {
        out.extend_from_slice(data);
    }
    Ok(out)
}

/// The named files of a bundle, in index order.
pub fn unpack_bundle(b: &[u8]) -> Result<Vec<BundleEntry<'_>>, Error> {
    let table = b.get(..BUNDLE_HEADER_LEN).ok_or(Error::Short)?;
    let sizes = 4 + BUNDLE_FILES * NAME_LEN;
    let word = |k: usize, i: usize| {
        let o = sizes + (k * BUNDLE_FILES + i) * 4;
        u32::from_le_bytes(table[o..o + 4].try_into().unwrap())
    };
    let mut off = BUNDLE_HEADER_LEN;
    let mut out = Vec::new();
    for i in 0..BUNDLE_FILES {
        let raw = &table[4 + i * NAME_LEN..4 + (i + 1) * NAME_LEN];
        let name = &raw[..raw.iter().position(|&c| c == 0).unwrap_or(NAME_LEN)];
        if name.is_empty() {
            continue;
        }
        let len = word(0, i) as usize;
        let data = b.get(off..off + len).ok_or(Error::Short)?;
        off += len;
        out.push(BundleEntry {
            index: i,
            name: String::from_utf8_lossy(name).into_owned(),
            version: word(2, i),
            actual_size: word(1, i),
            data,
        });
    }
    Ok(out)
}

/// Whether `head`, a file's first [`BUNDLE_HEADER_LEN`] + [`HEADER_LEN`]
/// bytes, starts a bundle: the first file after the table decrypts to a
/// header with the signature.
pub fn is_bundle(head: &[u8]) -> bool {
    let Some(h) = head.get(BUNDLE_HEADER_LEN..BUNDLE_HEADER_LEN + HEADER_LEN) else {
        return false;
    };
    let mut h: [u8; HEADER_LEN] = h.try_into().unwrap();
    crypt(&header_key(FW_KEY), &mut h, false);
    ImageHeader::from_bytes(&h).signature == SIGNATURE
}

/// What [`BundleReader::next`] found.
#[derive(Debug, PartialEq, Eq)]
pub enum Part<'a> {
    /// A file starts: its name in the table, and its header, whose
    /// signature checks out.
    File { name: &'a str, header: ImageHeader },
    /// The next bytes of the file's image: the first `size_used` bytes of
    /// the decrypted body.  The last part of a file comes only once the
    /// file's checksum checks out.
    Image(&'a [u8]),
}

/// Reads a bundle as it arrives, a chunk at a time, holding about 1 KiB.
pub struct BundleReader {
    table: [u8; BUNDLE_HEADER_LEN],
    /// Bytes of the table received.
    tabled: usize,
    /// The file being read, by table index.
    file: usize,
    /// Bytes of the file received.
    at: usize,
    header: ImageHeader,
    buf: [u8; HEADER_LEN],
    /// The word sum of the image so far, plus the header's checksum.
    sum: u16,
}

impl Default for BundleReader {
    fn default() -> Self {
        Self {
            table: [0; BUNDLE_HEADER_LEN],
            tabled: 0,
            file: 0,
            at: 0,
            header: ImageHeader::from_bytes(&[0; HEADER_LEN]),
            buf: [0; HEADER_LEN],
            sum: 0,
        }
    }
}

impl BundleReader {
    fn name(&self, i: usize) -> Result<&str, Error> {
        let raw = &self.table[4 + i * NAME_LEN..4 + (i + 1) * NAME_LEN];
        let name = &raw[..raw.iter().position(|&c| c == 0).unwrap_or(NAME_LEN)];
        core::str::from_utf8(name).map_err(|_| Error::BundleName)
    }

    /// File `i`'s length; 0 for a file without a name, as
    /// [`unpack_bundle`] has it.
    fn len(&self, i: usize) -> usize {
        if self.table[4 + i * NAME_LEN] == 0 {
            return 0;
        }
        let o = 4 + BUNDLE_FILES * NAME_LEN + i * 4;
        u32::from_le_bytes(self.table[o..o + 4].try_into().unwrap()) as usize
    }

    /// Whether the table, once read, names a file with a body whose name
    /// contains `keyword`, as the stock installer matches names.
    pub fn has_file(&self, keyword: &str) -> bool {
        self.tabled == BUNDLE_HEADER_LEN
            && (0..BUNDLE_FILES)
                .any(|i| self.len(i) > 0 && self.name(i).is_ok_and(|n| n.contains(keyword)))
    }

    /// Takes bytes from `input` and returns the next part, or `None` once
    /// `input` is used up.  Bytes after the last file are ignored.
    pub fn next(&mut self, input: &mut &[u8]) -> Result<Option<Part<'_>>, Error> {
        fn take(input: &mut &[u8], to: &mut [u8]) -> usize {
            let n = to.len().min(input.len());
            to[..n].copy_from_slice(&input[..n]);
            *input = &input[n..];
            n
        }
        if self.tabled < BUNDLE_HEADER_LEN {
            self.tabled += take(input, &mut self.table[self.tabled..]);
            if self.tabled < BUNDLE_HEADER_LEN {
                return Ok(None);
            }
        }
        loop {
            while self.file < BUNDLE_FILES && self.at == self.len(self.file) {
                self.file += 1;
                self.at = 0;
            }
            if self.file == BUNDLE_FILES {
                *input = &[];
                return Ok(None);
            }
            if input.is_empty() {
                return Ok(None);
            }
            let len = self.len(self.file);
            if self.at < HEADER_LEN {
                if len < HEADER_LEN {
                    return Err(Error::Short);
                }
                self.at += take(input, &mut self.buf[self.at..]);
                if self.at < HEADER_LEN {
                    return Ok(None);
                }
                crypt(&header_key(FW_KEY), &mut self.buf, false);
                let h = ImageHeader::from_bytes(&self.buf);
                if h.signature != SIGNATURE {
                    return Err(Error::Signature(h.signature));
                }
                if HEADER_LEN + h.size_used as usize > len {
                    return Err(Error::Short);
                }
                self.header = h;
                self.sum = h.checksum;
                self.check_end()?;
                return Ok(Some(Part::File {
                    name: self.name(self.file)?,
                    header: h,
                }));
            }
            // The body, in chunks of up to 32 bytes from its start.
            let body_at = self.at - HEADER_LEN;
            let start = body_at - body_at % HEADER_LEN;
            let chunk = (len - HEADER_LEN - start).min(HEADER_LEN);
            self.at += take(input, &mut self.buf[body_at - start..chunk]);
            if self.at - HEADER_LEN < start + chunk {
                return Ok(None);
            }
            crypt(&self.header.body_key(), &mut self.buf[..chunk], false);
            let used = (self.header.size_used as usize)
                .saturating_sub(start)
                .min(chunk);
            self.sum = self.sum.wrapping_add(word_sum(&self.buf[..used]));
            self.check_end()?;
            if used > 0 {
                return Ok(Some(Part::Image(&self.buf[..used])));
            }
        }
    }

    fn check_end(&self) -> Result<(), Error> {
        if self.at < self.len(self.file) || self.sum == 0 {
            return Ok(());
        }
        Err(Error::Checksum {
            sum: self.sum.wrapping_sub(self.header.checksum),
            checksum: self.header.checksum,
        })
    }

    /// Checks that the whole bundle arrived.
    pub fn finish(&mut self) -> Result<(), Error> {
        self.next(&mut &[][..])?;
        if self.tabled < BUNDLE_HEADER_LEN || self.file < BUNDLE_FILES {
            return Err(Error::Short);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_key_matches_reference() {
        // FW_KEY with each digit pair swapped is 736deab8 9c027364 94244683
        // db3e4539; raising each digit before a letter in its group of four
        // by 2 gives 738d0cb8 bc027364 94244683 fb5e4539.
        assert_eq!(
            header_key(FW_KEY),
            [
                0x73, 0x8d, 0x0c, 0xb8, 0xbc, 0x02, 0x73, 0x64, 0x94, 0x24, 0x46, 0x83, 0xfb, 0x5e,
                0x45, 0x39
            ]
        );
    }

    #[test]
    fn short_final_chunk_stays_plaintext() {
        let body: Vec<u8> = (0..70u8).collect();
        let h = ImageHeader {
            signature: SIGNATURE,
            version: 1,
            size: 0x1000,
            size_used: 70,
            id: ID_CORE,
            checksum: checksum(&body),
            year: 2026,
            month: 12,
            day: 6,
            hour: 12,
            minute: 34,
            model_key: 0xFF32,
            fw_ver_mask: 3,
            reserved: 0,
        };
        let file = encrypt_file(&h, &body);
        assert_eq!(&file[32 + 64..], &body[64..]);
        assert_ne!(&file[32..64], &body[..32]);
        assert_eq!(decrypt_file(&file).unwrap(), (h, body));
    }

    fn file(id: u16, body: &[u8], size_used: usize) -> Vec<u8> {
        let h = ImageHeader {
            signature: SIGNATURE,
            version: 1,
            size: 0x1000,
            size_used: size_used as u32,
            id,
            checksum: checksum(&body[..size_used]),
            year: 2026,
            month: 12,
            day: 6,
            hour: 12,
            minute: 34,
            model_key: 0xFF32,
            fw_ver_mask: 3,
            reserved: 0,
        };
        encrypt_file(&h, body)
    }

    /// The images of a bundle read `step` bytes at a time, by file name.
    fn read(bundle: &[u8], step: usize) -> Result<Vec<(String, Vec<u8>)>, Error> {
        let mut r = BundleReader::default();
        let mut out: Vec<(String, Vec<u8>)> = Vec::new();
        for mut chunk in bundle.chunks(step) {
            while let Some(part) = r.next(&mut chunk)? {
                match part {
                    Part::File { name, .. } => out.push((name.into(), Vec::new())),
                    Part::Image(b) => out.last_mut().unwrap().1.extend_from_slice(b),
                }
            }
        }
        r.finish()?;
        Ok(out)
    }

    #[test]
    fn bundle_reader_streams_images() {
        let core: Vec<u8> = (0..1001u32).map(|i| (i * 7) as u8).collect();
        let base: Vec<u8> = (0..300u32).map(|i| (i * 13) as u8).collect();
        let core_file = file(ID_CORE, &core, core.len());
        let base_file = file(ID_BASE, &base, 250);
        let b = pack_bundle(&[
            (0, "ht502boota.bin", &[]),
            (1, "ht502corea.bin", &core_file),
            (2, "ht502basea.bin", &base_file),
            (3, "ht502proga.bin", &file(ID_PROG, &[0xFF; 32], 32)),
        ])
        .unwrap();
        assert!(is_bundle(&b));
        assert!(!is_bundle(&core_file));
        for step in [1, 7, 32, 4096] {
            let images = read(&b, step).unwrap();
            let names: Vec<_> = images.iter().map(|(n, _)| n.as_str()).collect();
            assert_eq!(
                names,
                ["ht502corea.bin", "ht502basea.bin", "ht502proga.bin"]
            );
            assert_eq!(images[0].1, core);
            assert_eq!(images[1].1, base[..250]);
        }

        let mut bad = b.clone();
        let at = b.len() - 64 - base_file.len() + HEADER_LEN + 10;
        bad[at] ^= 1;
        assert!(matches!(read(&bad, 7), Err(Error::Checksum { .. })));
        assert_eq!(read(&b[..b.len() - 1], 7), Err(Error::Short));
    }

    #[test]
    fn models_by_part_number() {
        let key = |p: &[u8]| Model::from_part_number(p).map(|m| m.key);
        assert_eq!(key(b"96100006"), Some(0xFF32));
        assert_eq!(key(b"96123007A2\0\0"), Some(0xFF33));
        assert_eq!(key(b"96600001"), Some(0xFF41));
        assert_eq!(key(b"96600010"), None);
        assert_eq!(key(b"9660000"), None, "short");
    }
}
