//! A software model of the BCH-8 code of Linux's `lib/bch.c` with m = 13,
//! t = 8, the field polynomial 0x201B, and `swap_bits` off, which is how
//! the BCMRING kernels lay out ECC: data bits enter most significant bit
//! first, the 104-bit remainder is stored big endian, and an error
//! location is byte × 8 + bit, counting bits from the least significant,
//! with the ECC bytes after the data.

use std::vec;
use std::vec::Vec;

const POLY: u32 = 0x201B;
const N: usize = 8191;
const T: usize = 8;
const ECC_BITS: usize = 13 * T;
const MASK: u128 = (1 << ECC_BITS) - 1;

pub struct Bch {
    exp: Vec<u16>,
    log: Vec<u16>,
    generator: u128,
}

impl Bch {
    pub fn new() -> Bch {
        let mut exp = vec![0u16; 2 * N];
        let mut log = vec![0u16; N + 1];
        let mut x = 1u32;
        for i in 0..N {
            exp[i] = x as u16;
            exp[i + N] = x as u16;
            log[x as usize] = i as u16;
            x <<= 1;
            if x & 1 << 13 != 0 {
                x ^= POLY;
            }
        }
        let mut bch = Bch {
            exp,
            log,
            generator: 1,
        };
        bch.generator = (0..T)
            .map(|i| bch.minimal_polynomial(2 * i + 1))
            .fold(1, clmul);
        bch
    }

    fn alpha_pow(&self, e: usize) -> u16 {
        self.exp[e % N]
    }

    fn mul(&self, a: u16, b: u16) -> u16 {
        if a == 0 || b == 0 {
            return 0;
        }
        self.exp[self.log[a as usize] as usize + self.log[b as usize] as usize]
    }

    fn div(&self, a: u16, b: u16) -> u16 {
        if a == 0 {
            return 0;
        }
        self.exp[self.log[a as usize] as usize + N - self.log[b as usize] as usize]
    }

    /// The minimal polynomial of a^`i` over GF(2), bit k the coefficient of
    /// x^k: the product of x + a^e over the conjugates e = i 2^j.
    fn minimal_polynomial(&self, i: usize) -> u128 {
        let mut conjugates = vec![i % N];
        loop {
            let e = conjugates.last().unwrap() * 2 % N;
            if e == conjugates[0] {
                break;
            }
            conjugates.push(e);
        }
        let mut poly = vec![1u16];
        for e in conjugates {
            let root = self.alpha_pow(e);
            let mut next = vec![0u16; poly.len() + 1];
            for (k, &c) in poly.iter().enumerate() {
                next[k + 1] ^= c;
                next[k] ^= self.mul(c, root);
            }
            poly = next;
        }
        poly.iter().enumerate().fold(0, |m, (k, &c)| {
            assert!(c <= 1, "coefficient outside GF(2)");
            m | (c as u128) << k
        })
    }

    pub fn generator(&self) -> u128 {
        self.generator
    }

    /// The remainder of `msg` x^104 divided by the generator.
    pub fn remainder(&self, msg: &[u8]) -> u128 {
        let g = self.generator & MASK;
        bits(msg).fold(0, |r, b| {
            let feedback = (r >> (ECC_BITS - 1) & 1 != 0) != b;
            (r << 1 & MASK) ^ if feedback { g } else { 0 }
        })
    }

    pub fn encode(&self, msg: &[u8]) -> [u8; 13] {
        self.remainder(msg).to_be_bytes()[3..].try_into().unwrap()
    }

    /// The error locations of a received step, or `None` when the step has
    /// more errors than the code corrects.
    pub fn decode(&self, msg: &[u8], ecc: &[u8; 13]) -> Option<Vec<u32>> {
        let len = (msg.len() + ecc.len()) * 8;
        let degrees: Vec<usize> = bits(msg)
            .chain(bits(ecc))
            .enumerate()
            .filter(|&(_, b)| b)
            .map(|(p, _)| len - 1 - p)
            .collect();
        let syndromes: Vec<u16> = (1..=2 * T)
            .map(|i| degrees.iter().fold(0, |s, &d| s ^ self.alpha_pow(i * d)))
            .collect();
        if syndromes.iter().all(|&s| s == 0) {
            return Some(Vec::new());
        }
        let locator = self.berlekamp_massey(&syndromes);
        let errors = locator.len() - 1;
        let locations: Vec<u32> = (0..len)
            .filter(|&d| {
                let x = self.alpha_pow(N - d % N);
                locator.iter().rev().fold(0, |acc, &c| self.mul(acc, x) ^ c) == 0
            })
            .map(|d| {
                let p = len - 1 - d;
                (p / 8 * 8 + 7 - p % 8) as u32
            })
            .collect();
        (errors <= T && locations.len() == errors).then_some(locations)
    }

    /// The error locator polynomial, lowest coefficient first.
    fn berlekamp_massey(&self, s: &[u16]) -> Vec<u16> {
        let mut c = vec![1u16];
        let mut b = vec![1u16];
        let (mut l, mut m, mut last) = (0, 1, 1u16);
        for n in 0..s.len() {
            let d = (1..=l).fold(s[n], |d, i| {
                d ^ self.mul(c.get(i).copied().unwrap_or(0), s[n - i])
            });
            if d == 0 {
                m += 1;
                continue;
            }
            let scale = self.div(d, last);
            let mut next = c.clone();
            next.resize(next.len().max(b.len() + m), 0);
            for (i, &bi) in b.iter().enumerate() {
                next[i + m] ^= self.mul(scale, bi);
            }
            if 2 * l <= n {
                l = n + 1 - l;
                b = c;
                last = d;
                m = 1;
            } else {
                m += 1;
            }
            c = next;
        }
        c.resize(l + 1, 0);
        c
    }
}

/// The bits of `msg`, most significant first.
fn bits(msg: &[u8]) -> impl Iterator<Item = bool> + '_ {
    msg.iter()
        .flat_map(|b| (0..8).rev().map(move |i| b >> i & 1 != 0))
}

/// Carry-less product: multiplication of polynomials over GF(2).
fn clmul(a: u128, b: u128) -> u128 {
    (0..128)
        .filter(|i| b >> i & 1 != 0)
        .fold(0, |r, i| r ^ a << i)
}
