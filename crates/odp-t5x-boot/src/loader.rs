//! Images for the partition `uboot` in the form the miniloader takes:
//! stock's U-Boot, and Open Desk Phone's loader with its guard in front.
//! The miniloader starts the first image of the partition whose hash is
//! right, at [`LOAD`].

use core::ops::Range;

use sha2::{Digest, Sha256};

/// One erase block of the partition, to which an image is written whole, so
/// that a power cut leaves the image either erased or complete.
pub const BLOCK: usize = 128 * 1024;
/// The partition has eight blocks.
pub const BLOCKS: usize = 8;
pub const SIZE: usize = BLOCKS * BLOCK;
/// The NAND page, the unit of a write.
pub const PAGE: usize = 2048;
/// The out-of-band bytes of a page.
pub const OOB: usize = 64;
/// An image's header fills the first page.
pub const HEADER: usize = 0x800;
/// Where the miniloader copies an image, and starts it.
pub const LOAD: u32 = 0x0060_0000;

const TAG: &[u8] = b"LOADER";
/// Where Open Desk Phone's images have a mark, which the guard skips when
/// it looks for stock's U-Boot.
const OWN: Range<usize> = 8..12;
const OWN_MARK: &[u8] = b"ODP\0";
/// The load address and the body's length, which the hash covers.
const ADDRESS: Range<usize> = 16..20;
const LENGTH: Range<usize> = 20..24;
/// The hash's length, which the hash covers too.
const HASH_LEN: Range<usize> = 28..32;
const HASH: Range<usize> = 32..64;

/// What the first 64 bytes of an image say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    /// The bytes the body takes, after the header.
    body: usize,
    own: bool,
}

impl Header {
    /// The header of Open Desk Phone's image with `body` after it.
    pub fn build(body: &[u8]) -> [u8; HEADER] {
        let [address, size, hash_len] = [LOAD, body.len() as u32, 32].map(|w: u32| w.to_le_bytes());
        let hash = Sha256::new()
            .chain_update(body)
            .chain_update(address)
            .chain_update(size)
            .chain_update(hash_len)
            .finalize();
        // The CRC at bytes 24 to 28: the miniloader also takes a body with a
        // wrong hash when that CRC fits.  Zero would fit a body that reads
        // as zeros.
        let no_crc = [0xff; 4];
        let mut header = [
            b"LOADER  ODP\0".as_slice(),
            &[0; 4],
            &address,
            &size,
            &no_crc,
            &hash_len,
            &hash,
        ]
        .concat();
        header.resize(HEADER, 0);
        header.try_into().unwrap()
    }

    /// The header at the start of `image`, if the miniloader could start the
    /// image: nothing checks the body here.
    pub fn parse(image: &[u8]) -> Option<Header> {
        let h = image.get(..64)?;
        let word = |Range { start, end }| u32::from_le_bytes(h[start..end].try_into().unwrap());
        let body = word(LENGTH) as usize;
        (h.starts_with(TAG)
            && word(ADDRESS) == LOAD
            && word(HASH_LEN) == 32
            && body.is_multiple_of(4)
            && body <= SIZE - HEADER)
            .then(|| Header {
                body,
                own: h[OWN] == *OWN_MARK,
            })
    }

    /// The image's length: the header and the body.
    pub fn image_len(self) -> usize {
        HEADER + self.body
    }

    pub fn is_own(self) -> bool {
        self.own
    }

    /// Whether the image in `bytes`, [`Self::image_len`] bytes from its
    /// start, has the hash that its header names.
    pub fn check(self, bytes: &[u8]) -> bool {
        let Some(image) = bytes.get(..self.image_len()) else {
            return false;
        };
        let hash = Sha256::new()
            .chain_update(&image[HEADER..])
            .chain_update(&image[ADDRESS.start..LENGTH.end])
            .chain_update(&image[HASH_LEN])
            .finalize();
        hash[..] == image[HASH]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i * 7 + i / 251) as u8).collect()
    }

    #[test]
    fn an_image_passes_its_own_check() {
        for len in [0, 4, PAGE, 0x1fd0c] {
            let body = body(len);
            let image = [Header::build(&body).as_slice(), &body].concat();
            let header = Header::parse(&image).unwrap();
            assert_eq!((header.image_len(), header.is_own()), (HEADER + len, true));
            assert!(header.check(&image), "{len}");
        }
    }

    #[test]
    fn what_the_miniloader_refuses() {
        let body = body(5000);
        let mut image = [Header::build(&body).as_slice(), &body].concat();
        assert!(Header::parse(&image[..63]).is_none());
        let mut stock = image.clone();
        stock[8..12].fill(0);
        assert_eq!(Header::parse(&stock).map(Header::is_own), Some(false));
        for (at, bytes, why) in [
            (0, [0u8; 6].as_slice(), "another tag"),
            (
                16,
                0x600000u32.wrapping_add(4).to_le_bytes().as_slice(),
                "another address",
            ),
            (20, 3u32.to_le_bytes().as_slice(), "a body of three bytes"),
            (
                20,
                ((SIZE + 4) as u32).to_le_bytes().as_slice(),
                "a body past the partition",
            ),
            (28, 64u32.to_le_bytes().as_slice(), "another hash"),
        ] {
            let mut other = image.clone();
            other[at..at + bytes.len()].copy_from_slice(bytes);
            assert_eq!(Header::parse(&other), None, "{why}");
        }
        image[HEADER + 40] ^= 1;
        assert!(
            !Header::parse(&image).unwrap().check(&image),
            "a damaged body"
        );
        assert!(
            !Header::parse(&image).unwrap().check(&image[..HEADER + 40]),
            "a cut image"
        );
    }
}
