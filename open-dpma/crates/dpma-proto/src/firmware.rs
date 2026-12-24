//! Firmware images: what one says it is, and what identifies it.
//!
//! An image is identified by four numbers, the CRCs and sizes of its two
//! components ([`ImageChecksum`]).  A phone records them for the image it
//! runs, and a server states them in each `<firmware>` entry, so that the
//! phone sees whether it already runs the image without fetching it.
//! [`Image::read`] reads them, for the phone and the server alike, from
//! any of three kinds of image.
//!
//! # `.eff` files: the D-series
//!
//! An `.eff` file is a 100-byte plaintext label (`<model> <version>`), then
//! OpenSSL "Salted__" AES-256-CBC ciphertext (key and IV from
//! `EVP_BytesToKey` with MD5, one round, over the passphrase that the
//! model's phones hold) of four 100-byte text fields followed by the update
//! itself.  A D40 thru D70's update starts with a 160-byte header that
//! carries the CRC and size of its two components, the kernel and the root
//! file system.  A D80's update is an Android OTA package, a zip archive;
//! Open Desk Phone's states the CRC and size of its boot image and root
//! file system image in its first file, the metadata, as
//! `opendeskphone-checksum=` and the text of [`ImageChecksum`].
//!
//! # `<stem>fw.bin`: the HT5xx family
//!
//! odp-smol's firmware for the Grandstream HT502, HT503, GXW4004, and
//! GXW4008 is a Grandstream bundle ([`grandstream`]) named after the model
//! ([`grandstream::MODELS`]), e.g., `ht502fw.bin`: a table of up to 12
//! named files, then the files.  Each file is a 32-byte header and a body,
//! encrypted with AES-128-CBC in 32-byte chunks.  The `core` file's body is the golden image; the `base`
//! file's body is the application's slot, which starts with odp-smol's slot
//! header.  In place of the kernel and the root file system, the components
//! are:
//!
//! - the golden image: the CRC-32 of the `core` file's body, as much of
//!   it as its header says is used, and that length; zeros when the
//!   bundle has no `core` file;
//! - the application: the CRC-32 and length of the slot's payload, as the
//!   slot header states them.
//!
//! odp-smol records the four numbers in the header of each slot it
//! installs.
//!
//! Grandstream's stock `<stem>fw.bin` fills the `boot` file, which
//! odp-smol's leaves empty.  Its components are the bodies of the `core`
//! file (the kernel) and the `base` file (the root file system), each as
//! much as its header says is used.  Its version is the `prog` file's, as
//! Grandstream numbers releases, e.g., `1.0.16.2`.
//!
//! The model is the one whose key the `base` file's header carries.
//!
//! The CRCs are CRC-32 (IEEE), with the final inversion.
//!
//! # `.rom` files: the Yealink T5 series
//!
//! A `.rom` file is a 128-byte header, then blocks, each with a 128-byte
//! header.  An Open Desk Phone file starts with the manifest, which only the
//! program that stock's updater runs can precede.  The manifest is a
//! protobuf message with the models, the version, and the SHA-256 and size
//! of each image.  The CRC of a component is the first four bytes of its
//! SHA-256, big-endian.
//!
//! A stock file names one model for the whole series, and no components.
//! The CRCs are the first eight bytes of the SHA-256 of the file's header,
//! and both sizes are the length of the blocks, as the header states it.
//!
//! Reading a `.rom` file needs the `server` feature.

/// The checksums and sizes that identify a firmware image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageChecksum {
    pub kernel_crc: u32,
    pub kernel_size: u32,
    pub rootfs_crc: u32,
    pub rootfs_size: u32,
}

/// The text form, as [`Display`](core::fmt::Display) writes it.
impl core::str::FromStr for ImageChecksum {
    type Err = ();

    fn from_str(text: &str) -> Result<Self, ()> {
        let mut f = text.trim().split('-');
        let mut next = || f.next().ok_or(());
        let sum = ImageChecksum {
            kernel_crc: u32::from_str_radix(next()?, 16).map_err(|_| ())?,
            kernel_size: next()?.parse().map_err(|_| ())?,
            rootfs_crc: u32::from_str_radix(next()?, 16).map_err(|_| ())?,
            rootfs_size: next()?.parse().map_err(|_| ())?,
        };
        if f.next().is_some() {
            return Err(());
        }
        Ok(sum)
    }
}

/// The value of a `<firmware>` entry's `checksum` attribute:
/// `<kernel CRC>-<kernel size>-<rootfs CRC>-<rootfs size>`, the CRCs as
/// eight lowercase hexadecimal digits and the sizes in decimal bytes.
impl core::fmt::Display for ImageChecksum {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            f,
            "{:08x}-{}-{:08x}-{}",
            self.kernel_crc, self.kernel_size, self.rootfs_crc, self.rootfs_size
        )
    }
}

#[cfg(feature = "std")]
mod eff;
pub mod grandstream;
pub mod ht5xx;
#[cfg(feature = "server")]
mod rom;

use alloc::string::String;

/// What the start of an image says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    /// The model, e.g., `D60` or `HT502`.
    pub model: String,
    /// The version, e.g., `3_1_0` in a D-series image's encrypted header,
    /// or `3.2.0` in an odp-smol image's slot header.
    pub version: String,
    pub checksum: ImageChecksum,
}

#[cfg(feature = "std")]
impl Image {
    /// Reads an image.  Of an `.eff` file, the first 676 bytes, and 512
    /// more of a D80's; of a `<stem>fw.bin`, the table and the files up to
    /// the golden image and the slot's header; of a `.rom` file, the headers
    /// and the manifest.
    pub fn read(mut file: impl std::io::Read) -> Result<Image, String> {
        let mut head = [0u8; eff::HEAD_LEN];
        file.read_exact(&mut head).map_err(cut_short)?;
        #[cfg(feature = "server")]
        if rom::is_rom(&head) {
            return rom::read(&head, file);
        }
        if eff::is_eff(&head) {
            eff::read(&head, file)
        } else {
            ht5xx::read(&head, file)
        }
    }
}

#[cfg(feature = "std")]
fn cut_short(e: std::io::Error) -> String {
    format!("firmware image is cut short: {e}")
}

/// The CRC of the D-series' updater: reflected CRC-32 (polynomial
/// 0xEDB88320) from 0xffffffff, without the final inversion.
#[cfg(feature = "std")]
fn crc(data: &[u8]) -> u32 {
    crc_update(0xffff_ffff, data)
}

/// [`crc`] continued from `c` over `data`.
fn crc_update(mut c: u32, data: &[u8]) -> u32 {
    for &b in data {
        c ^= u32::from(b);
        for _ in 0..8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
    }
    c
}

fn le32(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

#[cfg(all(test, feature = "std"))]
mod tests {
    use super::*;

    #[test]
    fn crc_is_the_updaters() {
        // CRC-32 of "123456789" is 0xcbf43926; without the final inversion
        // it is the complement.
        assert_eq!(crc(b"123456789"), !0xcbf4_3926);
    }

    #[test]
    fn formats_and_parses_the_attribute() {
        let sum = ImageChecksum {
            kernel_crc: 0x0a1b_2c3d,
            kernel_size: 1_500_000,
            rootfs_crc: 0xffff_ffff,
            rootfs_size: 39_321_600,
        };
        assert_eq!(sum.to_string(), "0a1b2c3d-1500000-ffffffff-39321600");
        assert_eq!(sum.to_string().parse(), Ok(sum));
        assert_eq!("0a1b2c3d-1-2".parse::<ImageChecksum>(), Err(()));
        assert_eq!("0a1b2c3d-1-2-3-4".parse::<ImageChecksum>(), Err(()));
    }
}
