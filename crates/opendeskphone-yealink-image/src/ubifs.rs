//! The UBIFS of stock's `rfs` block, which only the boot loader and the
//! kernel of the same releases read as shipped: decoding to plain UBIFS.
//!
//! `rfs` is a UBI image.  The volume `rootfs` begins with the superblock
//! node, whose magic tells the form:
//!
//! | Magic | Releases | Form |
//! | --- | --- | --- |
//! | `31 18 10 06` | | Plain UBIFS |
//! | `37 26 90 05` | 84 series, 96.85.0.5, 96.86.0.5 | The superblock alone is ciphered |
//! | `38 26 90 05` | 96.86.0.20 and later | Inode, data, and directory entry nodes are ciphered too: [`Decoder`] |
//!
//! In the last form, AES-256-ECB covers the whole 16-byte blocks of a
//! node's ciphered part, and a byte stream the rest.  The superblock is
//! ciphered after its magic.  The other nodes keep their first bytes, up to
//! 48 bytes past the common header, in the clear.  The nodes' CRCs are those
//! of the plain nodes.

use ::aes::Aes256;
use ::aes::cipher::{BlockCipherDecrypt, KeyInit};
use crc::{CRC_32_JAMCRC, Crc};

use crate::cypher::hex;
use crate::rom::Error;

pub const MAGIC_PLAIN: [u8; 4] = [0x31, 0x18, 0x10, 0x06];
pub const MAGIC_SUPERBLOCK: [u8; 4] = [0x37, 0x26, 0x90, 0x05];
pub const MAGIC_NODES: [u8; 4] = [0x38, 0x26, 0x90, 0x05];

/// The keys that the releases use.  One firmware file fits every phone, so
/// they are no secret.
const KEYS: [[u8; 32]; 2] = [
    hex(b"a8405e2f2083daabeb506cfec903ef1c8df62130dff4f0e92a7f11076c953628"),
    hex(b"ce1b6b9fadc563182f9b36e3b615f1a70a04c2f634f517890a3c670898ff1409"),
];

const CRC: Crc<u32> = Crc::<u32>::new(&CRC_32_JAMCRC);
/// The superblock node's length.
const SUPERBLOCK: usize = 0x1000;
/// The common header of a node.
const NODE_HEADER: usize = 24;

/// Decodes the logical erase blocks of a volume in order.
#[derive(Default)]
pub struct Decoder {
    aes: Option<Aes256>,
}

impl Decoder {
    pub fn new() -> Decoder {
        Decoder::default()
    }

    /// Decodes the nodes of the logical erase block `leb`, in place.  Every
    /// ciphered node must decode to a node that passes its CRC.  The volume's
    /// first block, with the superblock, comes first.
    pub fn leb(&mut self, leb: &mut [u8]) -> Result<(), Error> {
        let mut at = 0;
        if leb.starts_with(&MAGIC_NODES) && leb.len() >= SUPERBLOCK {
            at = match self.superblock(&mut leb[..SUPERBLOCK]) {
                true => SUPERBLOCK,
                false => 0,
            };
        }
        while at + NODE_HEADER <= leb.len() {
            let magic = &leb[at..at + 4];
            let ciphered = magic == MAGIC_NODES;
            if !ciphered && magic != MAGIC_PLAIN {
                at += 8;
                continue;
            }
            let bad = |what| Error::Ubifs { at, what };
            let len = u32::from_le_bytes(leb[at + 16..at + 20].try_into().unwrap()) as usize;
            let node = at
                .checked_add(len)
                .and_then(|end| leb.get_mut(at..end))
                .filter(|n| n.len() >= NODE_HEADER)
                .ok_or(bad("a node's length"))?;
            if ciphered {
                let clear = match node[20] {
                    0 => 0xa0,
                    1 => 0x30,
                    2 => 0x38,
                    _ => return Err(bad("the type of a ciphered node")),
                };
                let aes = self
                    .aes
                    .as_ref()
                    .ok_or(bad("no superblock before a node"))?;
                node[..4].copy_from_slice(&MAGIC_PLAIN);
                decipher(aes, node.get_mut(clear..).ok_or(bad("a node's length"))?);
                if !crc_ok(node) {
                    return Err(bad("a decoded node fails its CRC"));
                }
            }
            at += len.next_multiple_of(8);
        }
        Ok(())
    }

    /// Decodes the superblock with the key that fits; `false`, and `node` as
    /// it was, when neither does.
    fn superblock(&mut self, node: &mut [u8]) -> bool {
        for key in &KEYS {
            let aes = Aes256::new(key.into());
            let mut plain = node.to_vec();
            plain[..4].copy_from_slice(&MAGIC_PLAIN);
            decipher(&aes, &mut plain[4..]);
            if crc_ok(&plain) {
                node.copy_from_slice(&plain);
                self.aes = Some(aes);
                return true;
            }
        }
        false
    }
}

fn crc_ok(node: &[u8]) -> bool {
    CRC.checksum(&node[8..]).to_le_bytes() == node[4..8]
}

fn decipher(aes: &Aes256, data: &mut [u8]) {
    let (blocks, rest) = data.as_chunks_mut::<16>();
    for block in blocks {
        aes.decrypt_block(block.into());
    }
    let mut r = STREAM;
    for b in rest {
        let c = *b;
        *b ^= (r >> 8) as u8;
        r = next(r, c);
    }
}

/// The stream's state at the start of a node's rest.
const STREAM: u16 = 0xb5e2;

/// The state after the ciphertext byte `c`.
const fn next(r: u16, c: u8) -> u16 {
    r.wrapping_add(c as u16)
        .wrapping_mul(0x54b7)
        .wrapping_sub(0x235f)
}

/// Ciphers `node`, a plain node, from the byte `clear` on, as
/// [`Decoder::leb`] decodes.
#[cfg(any(test, feature = "testing"))]
pub fn cipher(key: usize, node: &[u8], clear: usize) -> alloc::vec::Vec<u8> {
    use ::aes::cipher::BlockCipherEncrypt;
    let mut out = node.to_vec();
    out[..4].copy_from_slice(&MAGIC_NODES);
    let (blocks, rest) = out[clear..].as_chunks_mut::<16>();
    let aes = Aes256::new((&KEYS[key]).into());
    for block in blocks {
        aes.encrypt_block(block.into());
    }
    let mut r = STREAM;
    for b in rest {
        *b ^= (r >> 8) as u8;
        r = next(r, *b);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use alloc::vec::Vec;

    fn node(kind: u8, len: usize) -> Vec<u8> {
        let mut n: Vec<u8> = (0..len).map(|i| (i * 7) as u8).collect();
        n[..4].copy_from_slice(&MAGIC_PLAIN);
        n[16..20].copy_from_slice(&(len as u32).to_le_bytes());
        n[20] = kind;
        let crc = CRC.checksum(&n[8..]);
        n[4..8].copy_from_slice(&crc.to_le_bytes());
        n
    }

    fn leb(nodes: &[Vec<u8>]) -> Vec<u8> {
        let mut out = vec![0xff; 0x4000];
        let mut at = 0;
        for n in nodes {
            out[at..at + n.len()].copy_from_slice(n);
            at += n.len().next_multiple_of(8);
        }
        out
    }

    #[test]
    fn nodes_decode_with_the_key_of_the_superblock() {
        let sb = node(6, SUPERBLOCK);
        let others = [node(0, 0xb3), node(1, 0x155), node(2, 0x45), node(9, 48)];
        for key in 0..KEYS.len() {
            let mut first = leb(&[cipher(key, &sb, 4)]);
            let mut second = leb(&[
                cipher(key, &others[0], 0xa0),
                cipher(key, &others[1], 0x30),
                cipher(key, &others[2], 0x38),
                others[3].clone(),
            ]);
            let mut decoder = Decoder::new();
            decoder.leb(&mut first).unwrap();
            decoder.leb(&mut second).unwrap();
            assert_eq!(first, leb(core::slice::from_ref(&sb)));
            assert_eq!(second, leb(&others));
        }
    }

    #[test]
    fn a_damaged_node_is_an_error() {
        let mut decoder = Decoder::new();
        decoder
            .leb(&mut leb(&[cipher(0, &node(6, SUPERBLOCK), 4)]))
            .unwrap();
        let mut data = cipher(0, &node(1, 0x155), 0x30);
        data[0x80] ^= 1;
        assert!(decoder.leb(&mut leb(&[data])).is_err());
        let mut long = node(1, 0x155);
        long[16..20].copy_from_slice(&0x8000u32.to_le_bytes());
        assert!(decoder.leb(&mut leb(&[long])).is_err());
    }
}
