//! Small helpers: random tokens, header lookup, and name-addr/URI parsing.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use rsipstack::sip::{Header, Headers};

pub use opendeskphone_sip_core::uri::{NameAddr, SipUri, percent_decode, percent_encode};

/// Fills `buf` from the random source the integrator installed with
/// `rsipstack::platform::rng::set_fill_fn` (with `embassy`), else the
/// system's (with `tokio`).
pub(crate) fn fill(buf: &mut [u8]) -> Result<(), ()> {
    #[cfg(feature = "embassy")]
    if rsipstack::platform::rng::try_fill(buf) {
        return Ok(());
    }
    #[cfg(feature = "tokio")]
    if getrandom::fill(buf).is_ok() {
        return Ok(());
    }
    Err(())
}

pub(crate) fn random_u32() -> u32 {
    let mut b = [0u8; 4];
    noise(&mut b);
    u32::from_le_bytes(b)
}

/// Random bytes; without a random source, a sequence that is unique
/// within a boot, which is all that tags and branches need.
fn noise(buf: &mut [u8]) {
    use core::sync::atomic::{AtomicU32, Ordering};
    // 32 bits: the MIPS32 boards have no 64-bit atomics.
    static STATE: AtomicU32 = AtomicU32::new(0x9e37_79b9);
    if fill(buf).is_ok() {
        return;
    }
    for b in buf.iter_mut() {
        let mut x = STATE.fetch_add(0x9e37_79b9, Ordering::Relaxed);
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        *b = x as u8;
    }
}

/// `n` random lowercase alphanumerics.
pub fn token(n: usize) -> String {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut buf = vec![0u8; n];
    noise(&mut buf);
    buf.iter()
        .map(|b| ALPHABET[(*b as usize) % ALPHABET.len()] as char)
        .collect()
}

/// The value of the first header called `name` (case-insensitive; the
/// stack has already expanded compact forms it knows).
pub fn header<'a>(headers: &'a Headers, name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|h| h.name().eq_ignore_ascii_case(name))
        .map(|h| h.value())
}

/// Every value of the headers called `name`, in order.
pub fn headers_all<'a>(headers: &'a Headers, name: &str) -> Vec<&'a str> {
    headers
        .iter()
        .filter(|h| h.name().eq_ignore_ascii_case(name))
        .map(|h| h.value())
        .collect()
}

/// `(name, value)` of every header, for callers outside the stack.
pub fn header_pairs(headers: &Headers) -> Vec<(String, String)> {
    headers
        .iter()
        .map(|h: &Header| (h.name().to_string(), h.value().to_string()))
        .collect()
}

/// `s` as a JSON string literal.
pub fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
