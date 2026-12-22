use super::{Post, mulsh, sat_hi};
use crate::params::Params;

/// Stock's `eac_gain_table`: the MMSE gain, Q14, by the 6 dB bins of the
/// a-priori SNR (rows) and of the a-posteriori SNR less one (columns).
pub(crate) const GAIN_TABLE: [[i16; 11]; 11] = [
    [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [8, 8, 8, 8, 8, 8, 7, 5, 3, 2, 1],
    [162, 162, 162, 161, 160, 154, 137, 102, 61, 32, 16],
    [570, 570, 570, 569, 563, 544, 485, 359, 216, 117, 67],
    [
        2009, 2009, 2009, 2007, 1986, 1923, 1721, 1301, 844, 585, 513,
    ],
    [
        3994, 3994, 3993, 3990, 3953, 3841, 3488, 2781, 2122, 1888, 1794,
    ],
    [
        7533, 7533, 7533, 7529, 7480, 7333, 6889, 6130, 5714, 5467, 5346,
    ],
    [
        11140, 11140, 11140, 11138, 11113, 11046, 10903, 11026, 11281, 10925, 10805,
    ],
    [
        10093, 10093, 10093, 10096, 10136, 10273, 10882, 13197, 15020, 14653, 14477,
    ],
    [
        5119, 5119, 5119, 5124, 5180, 5373, 6242, 10471, 16323, 16027, 15850,
    ],
    [
        1676, 1676, 1676, 1678, 1704, 1793, 2214, 5130, 16407, 16413, 16235,
    ],
];

/// 2^30 / `d` as `__aeabi_uidivmod` divides (`d` unsigned), or 0x7fffffff
/// for 0.
#[inline(always)]
fn inv(d: i32) -> i32 {
    match d as u32 {
        0 => i32::MAX,
        d if d > 0x4000_0000 => 0,
        d => recip30(d) as i32,
    }
}

/// 2^61 / x for x in [2^31, 2^32), from the top 8 bits of x, Q61.
const RECIP: [u32; 128] = {
    let mut t = [0; 128];
    let mut i = 0;
    while i < 128 {
        t[i] = ((1u64 << 61) / ((2 * (128 + i as u64) + 1) << 23)) as u32;
        i += 1;
    }
    t
};

/// 2^30 / `d` for `d` in [1, 2^30], exactly: a reciprocal from a table and
/// two Newton steps, then a correction.  The CSS has no divider, and the
/// generic division takes a loop pass a quotient bit.
fn recip30(d: u32) -> u32 {
    let s = d.leading_zeros();
    let dn = d << s;
    let mut r = RECIP[((dn >> 24) & 0x7f) as usize] as i32;
    for _ in 0..2 {
        let err = (1 << 30) - ((u64::from(dn) * r as u64) >> 31) as i32;
        r += ((i64::from(r) * i64::from(err)) >> 30) as i32;
    }
    let mut q = (r as u32) >> (31 - s);
    let mut rem = (1u32 << 30).wrapping_sub(q.wrapping_mul(d)) as i32;
    while rem < 0 {
        q -= 1;
        rem += d as i32;
    }
    while rem >= d as i32 {
        q += 1;
        rem -= d as i32;
    }
    q
}

/// `lo32((a * b) >> 15)`, or 0x7fffffff where the product's top word
/// exceeds 0x3fff.
#[inline(always)]
fn ratio(a: i32, b: i32) -> i32 {
    let p = i64::from(a) * i64::from(b);
    if p >> 32 > 0x3fff {
        i32::MAX
    } else {
        (p >> 15) as i32
    }
}

/// The table bin of a Q11 value, from the value's low half as in stock.  A
/// value of 0x10000 or more with a low half below 28 makes stock read before
/// the table; with beta from 0 to 1.0 the inputs stay below 0x8000, and the
/// bin stops at 0 here.
#[inline(always)]
fn bin(x: i32) -> usize {
    if x < 28 {
        return 0;
    }
    let b = 13 - (0x4924 * i32::from(x as i16)).leading_zeros() as i32;
    b.clamp(0, 10) as usize
}

impl Post {
    /// Stock's `eac_calc_gains_MMSE` (assembly): `gvect` and `snrprio`.
    pub(crate) fn calc_gains(&mut self, zm: &[i32], rm: &[i32], p: &Params) {
        let m2 = zm.len();
        let beta = i32::from(self.beta);
        let nbeta = i32::from((0x7fff - beta) as i16);
        let gn = i64::from(self.gamma_n_use);
        let lim = i64::from(p.dens_limitns);
        for k in 0..m2 {
            let iv = inv(self.subtr[k]);
            let gam = ratio(zm[k], iv);
            let pm1 = (if gam < 0x8000 { 0 } else { (gam - 0x8000) >> 4 }).min(0x7fff);
            let xi = (beta * i32::from(self.snrprio[k])).wrapping_add(nbeta * pm1) >> 15;
            let share = mulsh(iv, ((i64::from(self.nfs[k]) * gn) >> 8) as i32, 15);
            let fl = i64::from(share) * lim;
            let fl = if fl >> 32 > 3 {
                0x7fff
            } else {
                (fl >> 19) as i32
            };
            let xi = xi.max(fl);
            let g = i32::from(GAIN_TABLE[bin(xi)][bin(pm1)]);
            let sp = i64::from(g) * i64::from(gam);
            self.snrprio[k] = if sp >> 32 > 1 {
                0x7fff
            } else {
                (sp >> 18) as i16
            };
            let q = ratio(zm[k], inv(rm[k]));
            let gv = i64::from(q) * i64::from(g);
            let lo = (gv as u32) >> 14;
            self.gvect[k] = if gv >> 32 == 0 && lo < 0x7fff {
                lo as i16
            } else {
                0x7fff
            };
        }
    }

    /// Stock's `eac_correct_gains_MMSE` without `eac_adaptive_gamma`: the
    /// f_mod gain and the gain-zero rule.
    pub(crate) fn correct_gains(&mut self, zm: &[i32], rm: &[i32], status: u16, p: &Params) {
        let m2 = zm.len();
        if p.dens_f_mod_fact != 0 {
            self.adjust_f_mod(zm, rm);
        }
        let atten = i32::from(p.dens_residual_echo_atten);
        if atten == 0x7fff || status & 0x10 != 0 {
            return;
        }
        let thr = p.dens_gain_zero_thres;
        self.gain_zero_cnt = 0;
        for &g in &self.gvect[..m2] {
            if g < thr {
                self.gain_zero_cnt = self.gain_zero_cnt.wrapping_add(1);
            }
        }
        if self.gain_zero_cnt <= p.dens_gain_zero_cnt_thres {
            return;
        }
        for g in &mut self.gvect[..m2] {
            *g = ((i32::from(*g) * atten) >> 15) as i16;
        }
    }

    /// Stock's `eac_adjust_f_mod`: the broadband gain for the echo share
    /// that `DENS_f_mod_fact` takes out of `subtr`.
    fn adjust_f_mod(&mut self, zm: &[i32], rm: &[i32]) {
        let sz = zm.iter().fold(0i32, |a, &v| a.wrapping_add(v));
        let sr = rm
            .iter()
            .fold(0i32, |a, &v| a.wrapping_add(v))
            .wrapping_shl(1);
        let num = sz.wrapping_sub(self.echo_bb).max(0);
        let sh = headroom(num).min(headroom(sr));
        let den = sr.wrapping_shl(sh) >> 16;
        let den = if den == 0 { 1 } else { den };
        // `__aeabi_idivmod`; `num << sh` stays non-negative, so the
        // quotient cannot overflow.
        let q = num.wrapping_shl(sh) / den;
        let q = if q >= 0x8000 { 0x7fff } else { q };
        let nbeta = i32::from((0x7fff - i32::from(self.beta as u16)) as i16);
        let f = i32::from(self.f_mod as u16);
        let d = i32::from(q.wrapping_sub(f) as i16);
        self.f_mod = f.wrapping_add((nbeta * d) >> 15) as i16;
        let f = i32::from(self.f_mod);
        for g in &mut self.gvect[..zm.len()] {
            *g = ((f * i32::from(*g)) >> 15) as i16;
        }
    }
}

/// Stock's shift search in `eac_adjust_f_mod`: the largest shift below 31
/// that leaves bit 31 of `x << shift` clear, counting from 1.
fn headroom(x: i32) -> u32 {
    let mut s = 1;
    while s < 31 && x.wrapping_shl(s) >= 0 {
        s += 1;
    }
    s - 1
}

/// Stock's `eac_ffwindow_rotated_hanningr`: Q15 to Q7, then four passes of
/// (1, 2, 1) across frequency, mirrored at both ends, in 16 bits.
pub(crate) fn smooth(g: &mut [i16]) {
    for v in g.iter_mut() {
        *v >>= 8;
    }
    let h = g.len() - 1;
    for _ in 0..4 {
        let last = i32::from(g[h]) + i32::from(g[h - 1]);
        let mut prev = i32::from(g[0]) + i32::from(g[1]);
        let mut pair = prev;
        for k in 0..h {
            pair = i32::from(g[k]) + i32::from(g[k + 1]);
            g[k] = (prev + pair) as i16;
            prev = pair;
        }
        g[h] = (pair + last) as i16;
    }
}

/// Stock's `eac_apply_gains`: each part of the packed spectrum `r` by its
/// bin's gain.
pub(crate) fn apply(r: &mut [i32], g: &[i16]) {
    let gain = |x: i32, g: i16| sat_hi((i64::from(x) * i64::from(g)) >> 15);
    let h = g.len() - 1;
    r[0] = gain(r[0], g[0]);
    r[1] = gain(r[1], g[h]);
    for (re_im, &gk) in r[2..].as_chunks_mut::<2>().0.iter_mut().zip(&g[1..h]) {
        re_im[0] = gain(re_im[0], gk);
        re_im[1] = gain(re_im[1], gk);
    }
}

/// Stock's `eac_calc_gain_lsp` for mode & 6: `lsp` (`lsp_atten_range`)
/// times -8 dB over the mean gain of bins 4 to 35, between `lsp` and 1.0.
pub(crate) fn gain_lsp(g: &[i16], lsp: i16) -> i16 {
    let sum: i32 = g[4..36].iter().map(|&v| i32::from(v)).sum();
    let avg = sum >> 5;
    let avg = if avg == 0 { 1 } else { avg };
    let q = i32::from(lsp).wrapping_mul(0x32f5) / avg;
    q.min(0x7fff).max(i32::from(lsp)) as i16
}

#[cfg(test)]
mod tests {
    use super::recip30;

    #[test]
    fn recip30_divides() {
        let check = |d: u32| assert_eq!(recip30(d), (1 << 30) / d, "d = {d}");
        (1..1 << 20).for_each(check);
        (1 << 20..=1 << 30).step_by(997).for_each(check);
        (0..=30)
            .flat_map(|b| [(1u32 << b) - 1, 1 << b, (1 << b) + 1])
            .filter(|&d| (1..=1 << 30).contains(&d))
            .for_each(check);
    }
}
