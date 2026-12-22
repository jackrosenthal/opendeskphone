//! Stock's analysis windows and FFT tables, from formulas that reproduce
//! every entry.

/// Stock's `eac_fft_window_64`: the first half of the M = 128 window.
pub static WINDOW_64: [i16; 64] = window_64();
/// Stock's `eac_fft_window_128`: the first half of the M = 256 window.
pub static WINDOW_128: [i16; 128] = window_128();
/// Stock's `fnr_fft_c_table_256`: cos(2πk/256) in Q29, rounded down.
pub static C_TABLE_256: [i32; 64] = c_table();
/// Stock's `fnr_fft_c_table_128`: cos(2πk/128) in Q29, rounded down.
pub static C_TABLE_128: [i32; 32] = c_table();
/// Stock's `t_Q30R_rad8`: sin(π/4) in Q30.
pub const RAD8: i32 = q30(sin_cos(1, 8).0);
/// A twiddle (cos θ - sin θ, sin θ), Q30.
pub type Twiddle = [i32; 2];
/// Stock's `fnr_t_Q30S_8`: the 128-point complex FFT's radix-4 twiddles.
pub static T_Q30S_8: [[Twiddle; 3]; 40] = radix4_twiddles(&[8, 32]);
/// Stock's `fnr_t_Q30S_4_128`: the 64-point complex FFT's radix-4 twiddles.
pub static T_Q30S_4_128: [[Twiddle; 3]; 20] = radix4_twiddles(&[4, 16]);
/// The twiddles of the real 128-point FFT's split, 2πk/128: the 32 of the
/// 64 after the radix-4 ones in stock's `fnr_t_Q30S_4_128` that stock reads.
pub static SPLIT_128: [Twiddle; 32] = split_twiddles();

/// sin and cos of 2π p / q, exact to about 1e-16.
const fn sin_cos(p: i64, q: i64) -> (f64, f64) {
    let n = (4 * p).rem_euclid(4 * q);
    let x = core::f64::consts::FRAC_PI_2 * (n % q) as f64 / q as f64;
    let mut s = 0.0;
    let mut c = 0.0;
    let mut term = 1.0;
    let mut k = 0;
    while k < 30 {
        if k % 4 == 0 {
            c += term;
        } else if k % 4 == 1 {
            s += term;
        } else if k % 4 == 2 {
            c -= term;
        } else {
            s -= term;
        }
        k += 1;
        term = term * x / k as f64;
    }
    match n / q {
        0 => (s, c),
        1 => (c, -s),
        2 => (-s, -c),
        _ => (-c, s),
    }
}

const fn round(x: f64) -> i64 {
    if x < 0.0 {
        -((0.5 - x) as i64)
    } else {
        (x + 0.5) as i64
    }
}

const fn q30(x: f64) -> i32 {
    round(x * (1u32 << 30) as f64) as i32
}

const fn twiddle(p: i64, q: i64) -> Twiddle {
    let (s, c) = sin_cos(p, q);
    [q30(c - s), q30(s)]
}

/// Per pass of span L, per butterfly k, the twiddles of the angles 2θ, θ,
/// and 3θ, θ = 2πk / 4L.
const fn radix4_twiddles<const N: usize>(spans: &[i64]) -> [[Twiddle; 3]; N] {
    let mut t = [[[0; 2]; 3]; N];
    let mut i = 0;
    let mut pass = 0;
    while pass < spans.len() {
        let l = spans[pass];
        let mut k = 0;
        while k < l {
            t[i] = [
                twiddle(2 * k, 4 * l),
                twiddle(k, 4 * l),
                twiddle(3 * k, 4 * l),
            ];
            i += 1;
            k += 1;
        }
        pass += 1;
    }
    assert!(i == N);
    t
}

const fn split_twiddles<const N: usize>() -> [Twiddle; N] {
    let mut t = [[0; 2]; N];
    let mut k = 0;
    while k < N {
        t[k] = twiddle(k as i64, 4 * N as i64);
        k += 1;
    }
    t
}

const fn c_table<const N: usize>() -> [i32; N] {
    let mut t = [0; N];
    let mut k = 0;
    while k < N {
        t[k] = (sin_cos(k as i64, 4 * N as i64).1 * (1u32 << 29) as f64) as i32;
        k += 1;
    }
    t
}

const fn window_64() -> [i16; 64] {
    let mut w = [32767; 64];
    let mut j = 0;
    while j < 48 {
        let s = sin_cos(2 * j as i64 + 1, 384).0;
        w[j] = round(32767.0 * s * s) as i16;
        j += 1;
    }
    w
}

/// The 96-sample taper is the 48-sample half and the mirror that makes
/// w[j] + w[95 - j] = 32767.
const fn window_128() -> [i16; 128] {
    let mut w = [32767; 128];
    let mut j = 0;
    while j < 48 {
        let s = sin_cos(2 * j as i64 + 1, 770).0;
        w[j] = round(32768.0 * s * s) as i16;
        w[95 - j] = 32767 - w[j];
        j += 1;
    }
    w
}
