//! Stock's fixed-point FFTs, from the FNR module: a radix-4 complex FFT
//! and the split that turns it into a real one.  All arithmetic wraps as
//! stock's does.
//!
//! The forward transforms take M real samples and give the packed
//! spectrum of [`crate::spectra::Spectra`], with word 1 the negated
//! Nyquist bin; the inverses take that spectrum (and clobber it) and give
//! the samples, times M/2 at M = 256 and times 1 at M = 128.
//!
//! Stock's checks of its tables' size words (`fnr_s_Q30S_8` and
//! `fnr_s_Q30S_4_128`, both 128), which return early or pick a twiddle
//! stride, always take the same branch with stock's tables, so they are
//! left out.

use crate::tables::{C_TABLE_128, C_TABLE_256, RAD8, SPLIT_128, T_Q30S_4_128, T_Q30S_8};

/// A complex value: real, imaginary.
type C = [i32; 2];

/// Digit reversal of the first radix-4 or radix-8 pass: 4-bit reversal.
const BITREV4: [u8; 16] = [0, 8, 4, 12, 2, 10, 6, 14, 1, 9, 5, 13, 3, 11, 7, 15];

#[inline(always)]
fn hi(a: i32, b: i32) -> i32 {
    ((i64::from(a) * i64::from(b)) >> 32) as i32
}

/// `(a * b) >> 15`, the 64-bit product's bits 15 to 46.
#[inline(always)]
fn q15(a: i32, b: i32) -> i32 {
    ((i64::from(a) * i64::from(b)) >> 15) as i32
}

/// x e^(-jθ) / 4 for a twiddle (cos θ - sin θ, sin θ) in Q30, with stock's
/// three multiplies.  The real part is the high word of t2:t1 +
/// re (cos θ + sin θ), stock's `SMLAL` onto the other two products' high
/// words, carry included.
#[inline(always)]
fn rotate(re: i32, im: i32, t: C) -> C {
    let t1 = hi(im, t[0]);
    let t2 = hi(im.wrapping_sub(re), t[1]);
    let acc = ((i64::from(t2) << 32) | i64::from(t1 as u32))
        .wrapping_add(i64::from(re) * i64::from(t[0].wrapping_add(t[1] << 1)));
    [(acc >> 32) as i32, t2.wrapping_add(t1)]
}

#[inline(always)]
fn add(a: C, b: C) -> C {
    [a[0].wrapping_add(b[0]), a[1].wrapping_add(b[1])]
}

#[inline(always)]
fn sub(a: C, b: C) -> C {
    [a[0].wrapping_sub(b[0]), a[1].wrapping_sub(b[1])]
}

#[inline(always)]
fn shl(a: C, n: u32) -> C {
    [a[0] << n, a[1] << n]
}

#[inline(always)]
fn shr(a: C, n: u32) -> C {
    [a[0] >> n, a[1] >> n]
}

/// a - jb and a + jb.
#[inline(always)]
fn pm_j(a: C, b: C) -> (C, C) {
    (
        [a[0].wrapping_add(b[1]), a[1].wrapping_sub(b[0])],
        [a[0].wrapping_sub(b[1]), a[1].wrapping_add(b[0])],
    )
}

fn complex<const W: usize, const N: usize>(x: &[i32; W]) -> &[C; N] {
    x.as_chunks::<2>().0.try_into().unwrap()
}

fn complex_mut<const W: usize, const N: usize>(x: &mut [i32; W]) -> &mut [C; N] {
    x.as_chunks_mut::<2>().0.try_into().unwrap()
}

/// The 128-point complex FFT's first pass: radix 8, from `x` in digit
/// reversed order into `y`.
fn radix8_first(x: &[C; 128], y: &mut [C; 128]) {
    for (y, &r) in y.as_chunks_mut::<8>().0.iter_mut().zip(&BITREV4) {
        let r = usize::from(r) & 15;
        let (a, b, c, d) = (x[r + 16], x[r + 48], x[r + 80], x[r + 112]);
        let (ac, amc, bd, bmd) = (add(a, c), sub(a, c), add(b, d), sub(b, d));
        let o0 = add(ac, bd);
        let o2 = sub(ac, bd);
        let (p, q) = pm_j(amc, bmd);
        let o1 = [
            hi(p[0].wrapping_add(p[1]), RAD8),
            hi(p[1].wrapping_sub(p[0]), RAD8),
        ];
        let o3 = [
            hi(q[1].wrapping_sub(q[0]), RAD8),
            hi(q[1].wrapping_neg().wrapping_sub(q[0]), RAD8),
        ];
        let (e0, e1, e2, e3) = (x[r], x[r + 32], x[r + 64], x[r + 96]);
        let (s02, d02, s13, d13) = (add(e0, e2), sub(e0, e2), add(e1, e3), sub(e1, e3));
        let f0 = add(s02, s13);
        let f2 = sub(s02, s13);
        let (f1, f3) = pm_j(d02, d13);
        let (g2, g6) = pm_j(f2, o2);
        *y = [
            add(f0, o0),
            add(f1, shl(o1, 2)),
            g2,
            add(f3, shl(o3, 2)),
            sub(f0, o0),
            sub(f1, shl(o1, 2)),
            g6,
            sub(f3, shl(o3, 2)),
        ];
    }
}

/// The 64-point complex FFT's first pass: radix 4, from `x` in digit
/// reversed order into `y`.  `SCALED` divides by 4, as `fnr_fft_64` does.
fn radix4_first<const SCALED: bool>(x: &[C; 64], y: &mut [C; 64]) {
    for (y, &r) in y.as_chunks_mut::<4>().0.iter_mut().zip(&BITREV4) {
        let r = usize::from(r) & 15;
        let (x0, x1, x2, x3) = (x[r], x[r + 16], x[r + 32], x[r + 48]);
        let (x0, x2) = if SCALED {
            (shr(x0, 2), shr(x2, 2))
        } else {
            (x0, x2)
        };
        let (a, b) = (add(x0, x2), sub(x0, x2));
        let (s, d) = (add(x1, x3), sub(x1, x3));
        let (s, d) = if SCALED {
            (shr(s, 2), shr(d, 2))
        } else {
            (s, d)
        };
        let (y1, y3) = pm_j(b, d);
        *y = [add(a, s), y1, sub(a, s), y3];
    }
}

/// A radix-4 pass in place over groups of 4 `S` points, with `S` twiddle
/// triples.  Unscaled, the twiddled points are scaled back up by 4;
/// `SCALED` instead divides the untwiddled point by 4.
fn radix4<const S: usize, const SCALED: bool>(y: &mut [C], tw: &[[C; 3]; S]) {
    for g in y.as_chunks_mut::<S>().0.as_chunks_mut::<4>().0 {
        for (k, t) in tw.iter().enumerate() {
            let m3 = rotate(g[3][k][0], g[3][k][1], t[2]);
            let m2 = rotate(g[2][k][0], g[2][k][1], t[1]);
            let m1 = rotate(g[1][k][0], g[1][k][1], t[0]);
            let (s, d) = (add(m2, m3), sub(m2, m3));
            let x0 = g[0][k];
            let (a, b, s, d) = if SCALED {
                let x = shr(x0, 2);
                (add(x, m1), sub(x, m1), s, d)
            } else {
                let m1 = shl(m1, 2);
                (add(x0, m1), sub(x0, m1), shl(s, 2), shl(d, 2))
            };
            let (y1, y3) = pm_j(b, d);
            g[0][k] = add(a, s);
            g[1][k] = y1;
            g[2][k] = sub(a, s);
            g[3][k] = y3;
        }
    }
}

/// The twiddles of a 2-pass FFT's passes of span `A` and `B`.
fn passes<const N: usize, const A: usize, const B: usize>(
    t: &[[C; 3]; N],
) -> (&[[C; 3]; A], &[[C; 3]; B]) {
    let (a, b) = t.split_at(A);
    (a.try_into().unwrap(), b.try_into().unwrap())
}

/// Stock's `fnr_f_fft_complex_128` without its final negation of word 1.
fn cfft128(x: &[i32; 256], y: &mut [i32; 256]) {
    let y: &mut [C; 128] = complex_mut(y);
    radix8_first(complex(x), y);
    let (t1, t2) = passes(&T_Q30S_8);
    radix4::<8, false>(y, t1);
    radix4::<32, false>(y, t2);
}

/// Stock's `fnr_f_fft_complex_128` and `fnr_fft_post_processing`: the
/// 256-point real FFT.
pub fn forward_256(x: &[i32; 256], y: &mut [i32; 256]) {
    cfft128(x, y);
    // Stock negates word 1 at the end of `fnr_f_fft_complex_128` and then
    // every odd word (the conjugate); the split below takes the negation
    // into its sums, which leaves bin 64.
    y[129] = y[129].wrapping_neg();
    let (dc, im) = (y[0], y[1]);
    y[0] = dc.wrapping_add(im);
    y[1] = im.wrapping_sub(dc);
    let y: &mut [C; 128] = complex_mut(y);
    for k in 1..64 {
        let (x, z) = (y[k], y[128 - k]);
        let c = C_TABLE_256[k] >> 14;
        let s = C_TABLE_256[64 - k].wrapping_neg() >> 14;
        let t = x[1].wrapping_add(z[1]) >> 1;
        let u = x[0].wrapping_sub(z[0]) >> 1;
        let (ct, st, cu, su) = (q15(c, t), q15(s, t), q15(c, u), q15(s, u));
        let a = x[0].wrapping_add(z[0]) >> 1;
        let v = z[1].wrapping_sub(x[1]) >> 1;
        y[k] = [
            a.wrapping_add(ct).wrapping_add(su),
            st.wrapping_sub(v.wrapping_add(cu)),
        ];
        y[128 - k] = [
            a.wrapping_sub(ct).wrapping_sub(su),
            st.wrapping_sub(cu.wrapping_sub(v)),
        ];
    }
}

/// Stock's `fnr_f_fft_real_128`.
pub fn forward_128(x: &[i32; 128], y: &mut [i32; 128]) {
    let y: &mut [C; 64] = complex_mut(y);
    radix4_first::<false>(complex(x), y);
    let (t1, t2) = passes(&T_Q30S_4_128);
    radix4::<4, false>(y, t1);
    radix4::<16, false>(y, t2);
    let [dc, im] = y[0];
    y[0] = [dc.wrapping_add(im), im.wrapping_sub(dc)];
    for k in 1..32 {
        let (x, z) = (shr(y[k], 1), y[64 - k]);
        let a = [x[0].wrapping_add(z[0] >> 1), x[1].wrapping_sub(z[1] >> 1)];
        let r = shl(
            rotate(
                x[1].wrapping_add(z[1] >> 1),
                (z[0] >> 1).wrapping_sub(x[0]),
                SPLIT_128[k],
            ),
            2,
        );
        y[k] = add(a, r);
        y[64 - k] = [a[0].wrapping_sub(r[0]), r[1].wrapping_sub(a[1])];
    }
    y[32][1] = y[32][1].wrapping_neg();
}

/// The split of stock's real inverses, in place: `x` is the packed
/// spectrum of 2N real samples; `c` is N/2 cosines.
fn inverse_split<const W: usize, const N: usize>(x: &mut [i32; W], c: &[i32]) {
    let x: &mut [C; N] = complex_mut(x);
    // Stock first negates the odd words; the sums below take that in.
    x[N / 2][1] = x[N / 2][1].wrapping_neg();
    let [dc, ny] = x[0];
    x[0] = [dc.wrapping_sub(ny) >> 1, dc.wrapping_add(ny) >> 1];
    for k in 1..N / 2 {
        let (y, z) = (x[k], x[N - k]);
        let (ck, sk) = (c[k] >> 14, c[N / 2 - k] >> 14);
        let t = y[1].wrapping_add(z[1]) >> 1;
        let u = y[0].wrapping_sub(z[0]) >> 1;
        let (ct, st, cu, su) = (q15(ck, t), q15(sk, t), q15(ck, u), q15(sk, u));
        let a = y[0].wrapping_add(z[0]) >> 1;
        let v = z[1].wrapping_sub(y[1]) >> 1;
        x[k] = [
            a.wrapping_add(ct).wrapping_add(su),
            v.wrapping_add(cu).wrapping_sub(st),
        ];
        x[N - k] = [
            a.wrapping_sub(ct).wrapping_sub(su),
            cu.wrapping_sub(v).wrapping_sub(st),
        ];
    }
}

/// Stock's `fnr_i_fft_real_256`.
pub fn inverse_256(x: &mut [i32; 256], y: &mut [i32; 256]) {
    inverse_split::<256, 128>(x, &C_TABLE_256);
    cfft128(x, y);
}

/// Stock's `fnr_i_fft_real_128` and the `fnr_fft_64` it ends in.
pub fn inverse_128(x: &mut [i32; 128], y: &mut [i32; 128]) {
    inverse_split::<128, 64>(x, &C_TABLE_128);
    let y: &mut [C; 64] = complex_mut(y);
    radix4_first::<true>(complex(x), y);
    let (t1, t2) = passes(&T_Q30S_4_128);
    radix4::<4, true>(y, t1);
    radix4::<16, true>(y, t2);
}
