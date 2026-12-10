//! The admin password's hash: `P1`, PBKDF2-HMAC-SHA256 rounds (u32
//! big-endian), a 16-byte salt, and the 32-byte derived key.  The hash is
//! an async function that yields to the executor between rounds; a caller
//! on a thread of its own runs it with `embassy_futures::block_on`.

use alloc::vec::Vec;

use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

use crate::constant_time_eq;

/// PBKDF2 rounds for new hashes: about half a second on a 175 MHz MIPS 4Kc.
const ITERATIONS: u32 = 10_000;
const TAG: &[u8; 2] = b"P1";
pub const SALT_LEN: usize = 16;
const HASH_LEN: usize = TAG.len() + 4 + SALT_LEN + 32;

/// PBKDF2-HMAC-SHA256 with one 32-byte output block.  The loop is here,
/// not in the `pbkdf2` crate, so that the executor runs other tasks
/// between rounds.
async fn pbkdf2(password: &[u8], salt: &[u8], iterations: u32) -> [u8; 32] {
    let prf = Hmac::<Sha256>::new_from_slice(password).expect("HMAC takes any key length");
    let mut mac = prf.clone();
    mac.update(salt);
    mac.update(&1u32.to_be_bytes());
    let mut u: [u8; 32] = mac.finalize().into_bytes().into();
    let mut t = u;
    for i in 1..iterations {
        let mut mac = prf.clone();
        mac.update(&u);
        u = mac.finalize().into_bytes().into();
        t.iter_mut().zip(u).for_each(|(t, u)| *t ^= u);
        if i % 128 == 0 {
            embassy_futures::yield_now().await;
        }
    }
    t
}

/// A new hash of `password`.
pub async fn hash(password: &str, salt: [u8; SALT_LEN]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HASH_LEN);
    out.extend_from_slice(TAG);
    out.extend_from_slice(&ITERATIONS.to_be_bytes());
    out.extend_from_slice(&salt);
    out.extend_from_slice(&pbkdf2(password.as_bytes(), &salt, ITERATIONS).await);
    out
}

/// Whether `stored` is a hash of this format.
pub fn is_hash(stored: &[u8]) -> bool {
    stored.len() == HASH_LEN && &stored[..2] == TAG
}

/// Whether `password` is the one `stored` hashes; false for a `stored`
/// that is not a hash.
pub async fn verify(password: &str, stored: &[u8]) -> bool {
    if !is_hash(stored) {
        return false;
    }
    let iterations = u32::from_be_bytes(stored[2..6].try_into().unwrap());
    let salt = &stored[6..6 + SALT_LEN];
    let key = pbkdf2(password.as_bytes(), salt, iterations).await;
    constant_time_eq(&key, &stored[6 + SALT_LEN..])
}

#[cfg(test)]
mod tests {
    use super::*;
    use embassy_futures::block_on;

    #[test]
    fn pbkdf2_vectors() {
        let one = block_on(pbkdf2(b"password", b"salt", 1));
        assert_eq!(one[..4], [0x12, 0x0f, 0xb6, 0xcf]);
        let many = block_on(pbkdf2(b"password", b"salt", 4096));
        assert_eq!(many[28..], [0xaa, 0x98, 0x13, 0x4a]);
    }

    #[test]
    fn verify_a_hash() {
        let h = block_on(hash("hunter2", [7; SALT_LEN]));
        assert!(block_on(verify("hunter2", &h)));
        assert!(!block_on(verify("hunter3", &h)));
        assert!(!block_on(verify("hunter2", &h[1..])));
    }
}
