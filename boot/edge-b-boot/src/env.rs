//! One copy of a U-Boot redundant environment, as U-Boot and libubootenv
//! write the copy on little-endian ARM.
//!
//! A copy is [`COPY_LEN`] bytes: the CRC-32 (IEEE) of the data area as a
//! little-endian `u32`, a flags byte, and the [`DATA_LEN`]-byte data area.
//! The data area holds `key=value` entries, each ending in NUL, then an
//! empty entry, then zero padding; the CRC covers all of the data area.

use core::fmt;
use core::ops::Range;
use crc::{CRC_32_ISO_HDLC, Crc};

/// One page.
pub const COPY_LEN: usize = 2048;
pub const DATA_LEN: usize = COPY_LEN - HEADER;

const HEADER: usize = 5;
const CRC: Crc<u32> = Crc::<u32>::new(&CRC_32_ISO_HDLC);

/// An environment, in fixed storage.  An absent key and an empty value mean
/// the same.  Keys keep the position where they were first set.
#[derive(Clone, PartialEq, Eq)]
pub struct Env {
    /// The data area: entries in `..len`, zeros after.
    data: [u8; DATA_LEN],
    len: usize,
}

/// The entry does not fit in the data area.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Full;

impl fmt::Display for Full {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the environment is full")
    }
}

#[cfg(feature = "std")]
impl std::error::Error for Full {}

impl Env {
    pub const fn new() -> Self {
        Self {
            data: [0; DATA_LEN],
            len: 0,
        }
    }

    pub fn get(&self, key: &str) -> Option<&[u8]> {
        self.find(key.as_bytes()).map(|(_, v)| v)
    }

    /// Sets `key` to `value`; an empty `value` removes `key`.  On [`Full`],
    /// the environment is unchanged.
    ///
    /// # Panics
    ///
    /// When `key` is empty or contains `=` or NUL, or `value` contains NUL.
    pub fn set(&mut self, key: &str, value: &[u8]) -> Result<(), Full> {
        assert!(
            !key.is_empty() && !key.contains(['=', '\0']) && !value.contains(&0),
            "invalid environment entry"
        );
        self.put(key.as_bytes(), value)
    }

    pub fn remove(&mut self, key: &str) {
        if let Some((r, _)) = self.find(key.as_bytes()) {
            self.splice(r, 0);
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = (&[u8], &[u8])> {
        self.entries().map(|(_, k, v)| (k, v))
    }

    /// Decodes a copy; `None` when the CRC does not match, as on an erased
    /// page.  Returns the environment and the flags byte.  Entries without
    /// `=` are skipped, and a later entry for a key replaces an earlier one.
    pub fn decode(copy: &[u8; COPY_LEN]) -> Option<(Env, u8)> {
        let data = &copy[HEADER..];
        if CRC.checksum(data).to_le_bytes() != copy[..4] {
            return None;
        }
        let mut env = Env::new();
        for e in data.split(|&b| b == 0).take_while(|e| !e.is_empty()) {
            if let Some(i) = e.iter().position(|&b| b == b'=')
                && i > 0
            {
                let _ = env.put(&e[..i], &e[i + 1..]);
            }
        }
        Some((env, copy[4]))
    }

    pub fn encode(&self, flags: u8) -> [u8; COPY_LEN] {
        let mut copy = [0; COPY_LEN];
        copy[..4].copy_from_slice(&CRC.checksum(&self.data).to_le_bytes());
        copy[4] = flags;
        copy[HEADER..].copy_from_slice(&self.data);
        copy
    }

    /// Each entry's byte range, its NUL included, key, and value.
    fn entries(&self) -> impl Iterator<Item = (Range<usize>, &[u8], &[u8])> {
        let mut start = 0;
        self.data[..self.len]
            .split_inclusive(|&b| b == 0)
            .map(move |e| {
                let r = start..start + e.len();
                start = r.end;
                let i = e.iter().position(|&b| b == b'=').unwrap_or(0);
                (r, &e[..i], &e[i + 1..e.len() - 1])
            })
    }

    fn find(&self, key: &[u8]) -> Option<(Range<usize>, &[u8])> {
        self.entries()
            .find(|(_, k, _)| *k == key)
            .map(|(r, _, v)| (r, v))
    }

    /// `set` for a valid, possibly non-UTF-8 key.
    fn put(&mut self, key: &[u8], value: &[u8]) -> Result<(), Full> {
        let found = self.find(key);
        if found.as_ref().is_some_and(|(_, v)| *v == value) {
            return Ok(());
        }
        let r = found.map_or(self.len..self.len, |(r, _)| r);
        let n = match value.len() {
            0 => 0,
            len => key.len() + len + 2,
        };
        // The data area keeps a byte for the empty entry that ends it.
        if self.len - r.len() + n >= DATA_LEN {
            return Err(Full);
        }
        let start = r.start;
        self.splice(r, n);
        let entry = key.iter().chain(b"=").chain(value).chain(b"\0");
        for (d, s) in self.data[start..start + n].iter_mut().zip(entry) {
            *d = *s;
        }
        Ok(())
    }

    /// Resizes the bytes in `r` to `n`, moving the entries after them.
    fn splice(&mut self, r: Range<usize>, n: usize) {
        let len = self.len - r.len() + n;
        self.data.copy_within(r.end..self.len, r.start + n);
        if len < self.len {
            self.data[len..self.len].fill(0);
        }
        self.len = len;
    }
}

impl Default for Env {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for Env {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        struct Bytes<'a>(&'a [u8]);
        impl fmt::Debug for Bytes<'_> {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "\"{}\"", self.0.escape_ascii())
            }
        }
        f.debug_map()
            .entries(self.iter().map(|(k, v)| (Bytes(k), Bytes(v))))
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> Env {
        let mut env = Env::new();
        for (k, v) in pairs {
            env.set(k, v.as_bytes()).unwrap();
        }
        env
    }

    #[test]
    fn set_replaces_in_place_and_removes() {
        let mut e = env(&[("a", "1"), ("b", "2"), ("c", "3")]);
        e.set("b", b"22").unwrap();
        assert!(
            e.iter()
                .eq([(&b"a"[..], &b"1"[..]), (b"b", b"22"), (b"c", b"3")])
        );
        e.set("b", b"").unwrap();
        assert_eq!(e.get("b"), None);
        e.remove("a");
        e.remove("absent");
        assert_eq!(e, env(&[("c", "3")]));
    }

    #[test]
    fn round_trip() {
        let e = env(&[
            ("odp_slot", "b"),
            ("odp_args", "console=ttyS0,115200 quiet"),
        ]);
        assert_eq!(Env::decode(&e.encode(7)), Some((e, 7)));
        assert_eq!(Env::decode(&Env::new().encode(0)), Some((Env::new(), 0)));
    }

    #[test]
    fn decodes_a_known_layout() {
        let mut copy = [0; COPY_LEN];
        let data =
            b"bootcmd=run x\0odp_slot=a\0junk\0=nokey\0odp_slot=b\0gone=1\0gone=\0\0after=1\0";
        copy[5..5 + data.len()].copy_from_slice(data);
        let crc = Crc::<u32>::new(&CRC_32_ISO_HDLC).checksum(&copy[5..]);
        copy[..4].copy_from_slice(&crc.to_le_bytes());
        copy[4] = 42;
        let (e, flags) = Env::decode(&copy).unwrap();
        assert_eq!(flags, 42);
        assert_eq!(e, env(&[("bootcmd", "run x"), ("odp_slot", "b")]));
    }

    #[test]
    fn rejects_a_bad_crc() {
        let mut copy = env(&[("odp_slot", "b")]).encode(1);
        copy[5] ^= 1;
        assert_eq!(Env::decode(&copy), None);
    }

    #[test]
    fn rejects_an_erased_page() {
        assert_eq!(Env::decode(&[0xff; COPY_LEN]), None);
    }

    #[test]
    fn full() {
        // "k=", the value, and NUL fill the data area but for its last byte.
        let most = [b'x'; DATA_LEN - 4];
        let mut e = Env::new();
        e.set("k", &most).unwrap();
        let before = e.clone();
        assert_eq!(e.set("k", &[b'x'; DATA_LEN - 3]), Err(Full));
        assert_eq!(e.set("j", b"1"), Err(Full));
        assert_eq!(e, before);
        assert_eq!(Env::decode(&e.encode(0)), Some((before, 0)));
    }

    #[test]
    #[should_panic]
    fn rejects_a_key_with_equals() {
        let _ = Env::new().set("a=b", b"1");
    }
}
