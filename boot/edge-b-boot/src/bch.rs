//! A software model of the DVF99 NAND controller's BCH engine: the
//! narrow-sense binary BCH code over GF(2^13) with the field polynomial
//! x^13 + x^4 + x^3 + x + 1 that corrects 4 errors, with 52 ECC bits.
//!
//! Codeword bits run from a step's first data byte, least significant bit
//! first, down to the ECC: the first data bit is the highest degree and the
//! last ECC bit degree 0.  ECC bit `j` (degree 51 - `j`) is bit `j % 8` of
//! ECC byte `j / 8`.  An error code is the degree of the bit in error.

use alloc::vec;
use alloc::vec::Vec;

const POLY: u32 = 0x201B;
const N: usize = 8191;
const T: usize = 4;
const ECC_BITS: usize = 13 * T;
const ECC_MASK: u64 = (1 << ECC_BITS) - 1;

pub struct Bch {
    exp: [u16; 2 * N],
    log: [u16; N + 1],
    generator: u64,
    /// The remainder's change for each value of its top byte, after the
    /// byte's bits are reversed to the order they enter.
    shift8: [u64; 256],
}

impl Bch {
    pub const fn new() -> Bch {
        let mut exp = [0; 2 * N];
        let mut log = [0; N + 1];
        let mut x = 1;
        let mut i = 0;
        while i < N {
            exp[i] = x as u16;
            exp[i + N] = x as u16;
            log[x as usize] = i as u16;
            x <<= 1;
            if x & 1 << 13 != 0 {
                x ^= POLY;
            }
            i += 1;
        }
        let mut generator = 1;
        let mut i = 1;
        while i < 2 * T {
            generator = clmul(generator, minimal_polynomial(&exp, &log, i));
            i += 2;
        }
        let g = generator & ECC_MASK;
        let mut shift8 = [0; 256];
        let mut top = 0;
        while top < 256 {
            let mut r = (top as u64) << (ECC_BITS - 8);
            let mut bit = 0;
            while bit < 8 {
                let feedback = r >> (ECC_BITS - 1) & 1 != 0;
                r = (r << 1 & ECC_MASK) ^ if feedback { g } else { 0 };
                bit += 1;
            }
            shift8[top] = r;
            top += 1;
        }
        Bch {
            exp,
            log,
            generator,
            shift8,
        }
    }

    pub fn alpha_pow(&self, e: usize) -> u16 {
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

    pub fn pow(&self, a: u16, n: usize) -> u16 {
        (0..n).fold(1, |r, _| self.mul(r, a))
    }

    pub fn generator(&self) -> u64 {
        self.generator
    }

    fn bits(msg: &[u8]) -> impl Iterator<Item = bool> + '_ {
        msg.iter()
            .flat_map(|b| (0..8).map(move |i| b >> i & 1 != 0))
    }

    pub fn encode(&self, msg: &[u8]) -> [u8; 7] {
        let mut r = 0u64;
        for &b in msg {
            let top = (r >> (ECC_BITS - 8)) as u8 ^ b.reverse_bits();
            r = (r << 8 & ECC_MASK) ^ self.shift8[top as usize];
        }
        let mut ecc = [0u8; 7];
        for j in 0..ECC_BITS {
            if r >> (ECC_BITS - 1 - j) & 1 != 0 {
                ecc[j / 8] |= 1 << (j % 8);
            }
        }
        ecc
    }

    /// The error codes for a received step, or `None` when the step has more
    /// errors than the code corrects.
    pub fn decode(&self, msg: &[u8], ecc: &[u8; 7]) -> Option<Vec<u32>> {
        let len = msg.len() * 8 + ECC_BITS;
        let ecc_bits = (0..ECC_BITS).map(|j| ecc[j / 8] >> (j % 8) & 1 != 0);
        let degrees: Vec<usize> = Self::bits(msg)
            .chain(ecc_bits)
            .enumerate()
            .filter(|&(_, b)| b)
            .map(|(k, _)| len - 1 - k)
            .collect();
        let syndromes: Vec<u16> = (1..=2 * T)
            .map(|i| degrees.iter().fold(0, |s, &d| s ^ self.alpha_pow(i * d)))
            .collect();
        if syndromes.iter().all(|&s| s == 0) {
            return Some(Vec::new());
        }
        let locator = self.berlekamp_massey(&syndromes);
        let errors = locator.len() - 1;
        let codes: Vec<u32> = (0..len)
            .filter(|&d| {
                let x = self.alpha_pow(N - d % N);
                locator.iter().rev().fold(0, |acc, &c| self.mul(acc, x) ^ c) == 0
            })
            .map(|d| d as u32)
            .collect();
        (errors <= T && codes.len() == errors).then_some(codes)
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

impl Default for Bch {
    fn default() -> Self {
        Self::new()
    }
}

/// The minimal polynomial of a^`i` over GF(2), bit k the coefficient of x^k:
/// the product of x + a^e over the conjugates e = i 2^j.
const fn minimal_polynomial(exp: &[u16; 2 * N], log: &[u16; N + 1], i: usize) -> u64 {
    let mut poly = [0u16; 14];
    poly[0] = 1;
    let mut e = i;
    loop {
        let mut k = poly.len() - 1;
        loop {
            let scaled = match poly[k] {
                0 => 0,
                c => exp[log[c as usize] as usize + e],
            };
            let below = if k == 0 { 0 } else { poly[k - 1] };
            poly[k] = scaled ^ below;
            if k == 0 {
                break;
            }
            k -= 1;
        }
        e = e * 2 % N;
        if e == i {
            break;
        }
    }
    let mut bits = 0;
    let mut k = 0;
    while k < poly.len() {
        assert!(poly[k] <= 1, "coefficient outside GF(2)");
        bits |= (poly[k] as u64) << k;
        k += 1;
    }
    bits
}

/// Carry-less product: multiplication of polynomials over GF(2).
const fn clmul(a: u64, b: u64) -> u64 {
    let mut r = 0;
    let mut i = 0;
    while i < 64 {
        if b >> i & 1 != 0 {
            r ^= a << i;
        }
        i += 1;
    }
    r
}
