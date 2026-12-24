//! The ciphers of a ROM: CYPHER3 ([`Cypher3`]), the AES of the ROM nested in
//! an `app` block ([`Aes`]), and the crypto type of the ROM header, which
//! selects one for everything after the header ([`Crypto`]).
//!
//! Each cipher is over positions, not over a buffer: CYPHER3 picks its key
//! byte by the position modulo 32 and the AES is ECB over 16-byte blocks, so
//! a long area can be ciphered in chunks, each with the offset of its first
//! byte.  That is what lets a phone stream a file through a ROM in constant
//! memory.

use crate::rom::Error;
use ::aes::cipher::{BlockCipherDecrypt, BlockCipherEncrypt, KeyInit};

/// A 32-byte key as 64 hex digits.
pub(crate) const fn hex(s: &[u8; 64]) -> [u8; 32] {
    let mut key = [0u8; 32];
    let mut i = 0;
    while i < 32 {
        let (hi, lo) = (s[2 * i] as char, s[2 * i + 1] as char);
        match (hi.to_digit(16), lo.to_digit(16)) {
            (Some(hi), Some(lo)) => key[i] = (hi * 16 + lo) as u8,
            _ => panic!("not hex digits"),
        }
        i += 1;
    }
    key
}

/// CYPHER3, the crypto type of every stock file ROM and the cipher of some
/// blocks.  Synacktiv published it with the format.
pub struct Cypher3;

impl Cypher3 {
    pub const XOR: [u8; 32] =
        hex(b"75A467AFD195CF5A7B871B33C147EBD6BEA73A03CEBCF02A749066B36B3E09CC");
    pub const ADD: [u8; 32] =
        hex(b"82180D326A92124E80172CE9A2F2222577AB49DFD5C70693699BF6415F615935");

    /// `c = ((p ^ XOR[i]) + ADD[i]) & 0xff`, where `i` is the byte's position
    /// modulo 32 and `at` the position of the first byte of `buf`.
    pub fn encrypt(buf: &mut [u8], at: usize) {
        let mut i = at % 32;
        for b in buf.iter_mut() {
            *b = (*b ^ Self::XOR[i]).wrapping_add(Self::ADD[i]);
            i += 1;
            if i == 32 {
                i = 0;
            }
        }
    }

    /// The inverse of [`Cypher3::encrypt`].
    pub fn decrypt(buf: &mut [u8], at: usize) {
        let mut i = at % 32;
        for b in buf.iter_mut() {
            *b = b.wrapping_sub(Self::ADD[i]) ^ Self::XOR[i];
            i += 1;
            if i == 32 {
                i = 0;
            }
        }
    }
}

/// The AES of crypto type 0x83, the ROM nested in the `app` block: AES-256
/// in ECB mode under a constant of the stock installer library.  The
/// library's AES loads its words little-endian into big-endian tables, so
/// every 32-bit word of the key, the ciphertext, and the plaintext is
/// byte-reversed against the standard.
pub struct Aes;

impl Aes {
    /// The library's constant, in the library's byte order.  One firmware
    /// file fits every phone, so it is no secret.
    pub const KEY: [u8; 32] =
        hex(b"e33c09d21846a49789e92d00fdbb985e9f8518dbfca5887572a2be445672cdee");
    const BLOCK: usize = 16;

    /// Ciphers `buf`, a run of whole 16-byte blocks, in place.
    pub fn encrypt(buf: &mut [u8]) -> Result<(), Error> {
        Self::run(buf, false)
    }

    /// The inverse of [`Aes::encrypt`].
    pub fn decrypt(buf: &mut [u8]) -> Result<(), Error> {
        Self::run(buf, true)
    }

    fn run(buf: &mut [u8], decrypt: bool) -> Result<(), Error> {
        if !buf.len().is_multiple_of(Self::BLOCK) {
            return Err(Error::AesBlocks {
                at: 0,
                len: buf.len(),
            });
        }
        let mut key = Self::KEY;
        swap_words(&mut key);
        let cipher = ::aes::Aes256::new(&key.into());
        for block in buf.as_chunks_mut::<{ Self::BLOCK }>().0 {
            swap_words(block);
            if decrypt {
                cipher.decrypt_block(block.into());
            } else {
                cipher.encrypt_block(block.into());
            }
            swap_words(block);
        }
        Ok(())
    }
}

/// Reverses the bytes of every 32-bit word of `buf`.
fn swap_words(buf: &mut [u8]) {
    for word in buf.as_chunks_mut::<4>().0 {
        word.reverse();
    }
}

/// The crypto type at 0x0c of the ROM header: what ciphers the blocks,
/// headers included.  The header itself is plaintext.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Crypto {
    None,
    Cypher3,
    /// 0x83.
    Aes,
}

impl Crypto {
    pub const fn from_u8(found: u8) -> Option<Crypto> {
        match found {
            0 => Some(Crypto::None),
            3 => Some(Crypto::Cypher3),
            0x83 => Some(Crypto::Aes),
            _ => None,
        }
    }

    pub const fn to_u8(self) -> u8 {
        match self {
            Crypto::None => 0,
            Crypto::Cypher3 => 3,
            Crypto::Aes => 0x83,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Crypto::None => "none",
            Crypto::Cypher3 => "CYPHER3",
            Crypto::Aes => "AES-256",
        }
    }

    /// Ciphers `buf`, which starts `at` bytes into the area the crypto type
    /// covers.  Under the AES, `at` and the length must be multiples of 16.
    pub fn encrypt(self, buf: &mut [u8], at: usize) -> Result<(), Error> {
        match self {
            Crypto::None => Ok(()),
            Crypto::Cypher3 => {
                Cypher3::encrypt(buf, at);
                Ok(())
            }
            Crypto::Aes => self.aes(buf, at, Aes::encrypt),
        }
    }

    /// The inverse of [`Crypto::encrypt`].
    pub fn decrypt(self, buf: &mut [u8], at: usize) -> Result<(), Error> {
        match self {
            Crypto::None => Ok(()),
            Crypto::Cypher3 => {
                Cypher3::decrypt(buf, at);
                Ok(())
            }
            Crypto::Aes => self.aes(buf, at, Aes::decrypt),
        }
    }

    fn aes(
        self,
        buf: &mut [u8],
        at: usize,
        run: fn(&mut [u8]) -> Result<(), Error>,
    ) -> Result<(), Error> {
        if !at.is_multiple_of(16) {
            return Err(Error::AesBlocks { at, len: buf.len() });
        }
        run(buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec::Vec;

    /// The first 32 bytes after the header of the stock 96.87.0.20 file, and
    /// the block header they hold.
    const STOCK_CIPHER: [u8; 32] = [
        0x20, 0x53, 0x3e, 0x98, 0x3b, 0x27, 0xe1, 0x28, 0x21, 0x90, 0x2b, 0x2d, 0x63, 0x39, 0x0d,
        0xfc, 0x35, 0x52, 0x84, 0xe2, 0xa3, 0x82, 0x6d, 0xa5, 0xdd, 0x32, 0xe7, 0xb4, 0x3e, 0x94,
        0xa4, 0x0d,
    ];
    const STOCK_PLAIN: [u8; 32] = [
        0xeb, 0x9f, 0x56, 0xc9, 0x00, 0x00, 0x00, 0x80, 0xda, 0xfe, 0xe4, 0x77, 0x00, 0x00, 0x00,
        0x01, 0x00, 0x00, 0x01, 0x00, 0x00, 0x07, 0x97, 0x38, 0x00, 0x07, 0x97, 0xc0, 0xb4, 0x0d,
        0x42, 0x14,
    ];

    #[test]
    fn cypher3_vectors() {
        // Synacktiv's test vector.
        let mut buf = hex_16("f8bc74e13a27e1a8048f471c63390dfb");
        Cypher3::decrypt(&mut buf, 0);
        assert_eq!(buf, hex_16("0300000001000000ffff000000000000"));
        Cypher3::encrypt(&mut buf, 0);
        assert_eq!(buf, hex_16("f8bc74e13a27e1a8048f471c63390dfb"));

        let mut buf = STOCK_CIPHER;
        Cypher3::decrypt(&mut buf, 0);
        assert_eq!(buf, STOCK_PLAIN);
        Cypher3::encrypt(&mut buf, 0);
        assert_eq!(buf, STOCK_CIPHER);
    }

    #[test]
    fn cypher3_is_over_positions() {
        // The same 64 bytes, ciphered as one run and as two chunks with their
        // offsets.
        let plain: Vec<u8> = (0..64u32).map(|i| (i * 37 % 256) as u8).collect();
        let mut whole = plain.clone();
        Cypher3::encrypt(&mut whole, 0);
        let split = plain.clone();
        let (a, b) = split.split_at(20);
        let mut chunks = Vec::new();
        let mut first = a.to_vec();
        Cypher3::encrypt(&mut first, 0);
        chunks.extend_from_slice(&first);
        let mut second = b.to_vec();
        Cypher3::encrypt(&mut second, 20);
        chunks.extend_from_slice(&second);
        assert_eq!(whole, chunks);

        let mut back = whole.clone();
        Cypher3::decrypt(&mut back, 0);
        assert_eq!(back, plain);
    }

    fn hex_16(s: &str) -> [u8; 16] {
        let v: Vec<u8> = (0..16)
            .map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap())
            .collect();
        v.try_into().unwrap()
    }

    #[test]
    fn aes_vectors() {
        // The first ciphertext block of the stock 96.87.0.20 `app` block,
        // which holds the first block header of the nested ROM.
        let mut buf = hex_16("729d6729030826f56e9484871a9e83bc");
        Aes::decrypt(&mut buf).unwrap();
        assert_eq!(buf, hex_16("eb9f56c9000000804ebfa46500000001"));
        Aes::encrypt(&mut buf).unwrap();
        assert_eq!(buf, hex_16("729d6729030826f56e9484871a9e83bc"));
    }

    #[test]
    fn aes_takes_whole_blocks() {
        let mut buf = [0u8; 31];
        assert!(matches!(
            Aes::decrypt(&mut buf),
            Err(Error::AesBlocks { at: 0, len: 31 })
        ));
        let mut buf = [0u8; 48];
        Aes::encrypt(&mut buf).unwrap();
        Aes::decrypt(&mut buf).unwrap();
        assert_eq!(buf, [0u8; 48]);
        let mut short = [0u8; 15];
        assert!(matches!(
            Crypto::Aes.decrypt(&mut short, 0),
            Err(Error::AesBlocks { at: 0, len: 15 })
        ));
        let mut off = [0u8; 16];
        assert!(matches!(
            Crypto::Aes.encrypt(&mut off, 5),
            Err(Error::AesBlocks { at: 5, len: 16 })
        ));
    }

    #[test]
    fn crypto_types() {
        for (t, c) in [(0, Crypto::None), (3, Crypto::Cypher3), (0x83, Crypto::Aes)] {
            assert_eq!(Crypto::from_u8(t), Some(c));
            assert_eq!(c.to_u8(), t);
        }
        assert_eq!(Crypto::from_u8(4), None);
        assert_eq!(Crypto::from_u8(0x80), None);
        assert_eq!(Crypto::None.name(), "none");
    }
}
