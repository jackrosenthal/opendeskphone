//! RSA public keys, and PKCS#1 v1.5 encryption of the common password to
//! a phone's key.

use crate::prelude::*;
use crate::{ProtoError, Result};
use core::ops::RangeInclusive;
use rsa::{BoxedUint, Pkcs1v15Encrypt, PublicKey};

/// An RSA public key (modulus and exponent, as decoded: any values).
#[derive(Clone, PartialEq, Eq)]
pub struct RsaKey {
    /// Big endian, without leading zeros.
    n: Vec<u8>,
    e: Vec<u8>,
}

impl core::fmt::Debug for RsaKey {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "RsaKey({} bits)", self.bits())
    }
}

impl RsaKey {
    /// A key from big-endian modulus and exponent octets (leading zeros
    /// allowed, as `BN_bin2bn` reads them).
    pub fn from_be_bytes(n: &[u8], e: &[u8]) -> RsaKey {
        RsaKey {
            n: trimmed(n),
            e: trimmed(e),
        }
    }

    /// The modulus, big endian, without leading zeros.
    pub fn n(&self) -> Vec<u8> {
        self.n.clone()
    }

    /// The public exponent, big endian, without leading zeros.
    pub fn e(&self) -> Vec<u8> {
        self.e.clone()
    }

    /// The length of the modulus in bits.
    pub fn bits(&self) -> usize {
        BoxedUint::from_be_slice_vartime(&self.n).bit_width_vartime() as usize
    }

    /// The modulus length in octets.
    pub fn size(&self) -> usize {
        self.bits().div_ceil(8)
    }

    /// The key as `rsa` takes it.  Fails when the values make no key, or
    /// the modulus has a size outside `bits`.
    pub(crate) fn public_key(&self, bits: RangeInclusive<usize>) -> rsa::Result<PublicKey> {
        let uint = BoxedUint::from_be_slice_vartime;
        PublicKey::new_with_size_limits(uint(&self.n), uint(&self.e), bits)
    }

    /// PKCS#1 v1.5 (type 2) encryption of `from`.  Fails when the key is
    /// unusable or `from` is too long for it.
    pub(crate) fn encrypt_pkcs1(&self, from: &[u8]) -> Result<Vec<u8>> {
        self.public_key(0..=usize::MAX)
            .and_then(|key| key.encrypt(&mut crate::crypto::Rng, Pkcs1v15Encrypt, from))
            .map_err(|e| ProtoError::Crypto(e.to_string()))
    }
}

fn trimmed(b: &[u8]) -> Vec<u8> {
    let skip = b.iter().take_while(|&&x| x == 0).count();
    b[skip..].to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unusable_keys_are_refused() {
        // Keys decoded from a certificate can have any values, and
        // encrypting to one must fail without panicking.
        for (n, e) in [
            (&[0x0b][..], &[0x11][..]),
            (&[0xc0; 64], &[1, 0, 1]),
            (&[][..], &[3][..]),
            (&[1][..], &[3][..]),
            (&[0xc1; 50], &[][..]),
        ] {
            let k = RsaKey::from_be_bytes(n, e);
            assert!(k.encrypt_pkcs1(b"x").is_err(), "{n:02x?} {e:02x?}");
        }
    }

    #[test]
    fn key_parts() {
        let k = RsaKey::from_be_bytes(&[0, 0, 1, 0], &[3]);
        assert_eq!((k.n(), k.e(), k.size()), (vec![1, 0], vec![3], 2));
    }
}
