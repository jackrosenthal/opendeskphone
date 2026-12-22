use super::Post;
use super::gains::GAIN_TABLE;
use crate::params::Params;
use crate::spectra::{Geometry, Spectra};

/// Stock's `eac_CNI_conv_coeffs`, Q15.
const CONV: [i32; 5] = [-3809, -8156, 23930, -8156, -3809];
/// The comfort noise's amplitude, Q15.
const AMPLITUDE: i32 = 0x67e3;

/// Stock's `EAC_calc_ns_bias`: the comfort-noise gain, Q11.
pub(crate) fn ns_bias(mode: u16, p: &Params) -> i16 {
    if mode & 4 == 0 {
        return p.dens_cni_level;
    }
    let x = i32::from(p.dens_limitns) >> 4;
    let mut v = x.wrapping_mul(0x9248) as u32;
    let mut n = 0;
    if v != 0 {
        while v & 0x4000_0000 == 0 {
            n += 1;
            v <<= 1;
            if n >= 32 {
                break;
            }
        }
    }
    let i = if x < 28 {
        0
    } else {
        (11 - n).clamp(0, 10) as usize
    };
    (((i32::from(GAIN_TABLE[i][i]) * i32::from(p.dens_cni_level)) >> 15) << 1) as i16
}

/// Five taps of `CONV` along `x` from `x[i]`, each product's low word
/// shifted before the sum.
#[inline(always)]
fn conv(x: &[i32]) -> i32 {
    x.iter()
        .zip(CONV)
        .fold(0i32, |a, (&v, c)| a.wrapping_add(v.wrapping_mul(c) >> 15))
}

impl Post {
    /// Stock's generator: a shift and XOR on internal_0063, giving s16.
    fn rng(&mut self) -> i32 {
        let s = self.seed;
        let s = (((s ^ (s << 3)) >> 16) | ((s >> 1) << 16)) << 1;
        self.seed = s;
        (s as i32) >> 16
    }

    /// Stock's `eac_insert_noise`: adds noise of the comfort-noise level
    /// where the gains removed the error, to `sp.r`.  Builds the noise's
    /// real parts in `sp.z` and imaginary parts in `sp.y`, as stock does in
    /// `zbuf` and `fft_buffer`.
    pub(crate) fn insert_noise(&mut self, sp: &mut Spectra, g: Geometry) {
        let m2 = g.m2;
        let (re, im) = (&mut sp.z, &mut sp.y);
        let level =
            |n: i32, g: i16| n.wrapping_mul(i32::from((0x7fff - i32::from(g as u16)) as i16)) >> 15;
        let sign = |b: bool| if b { AMPLITUDE } else { -AMPLITUDE };
        let r = self.rng();
        re[2] = level(self.floor_cni[0], self.gvect[0]).wrapping_mul(sign(r & 1 != 0)) >> 15;
        re[m2 + 1] =
            level(self.floor_cni[m2 - 1], self.gvect[m2 - 1]).wrapping_mul(sign(r & 2 != 0)) >> 15;
        im[m2 + 1] = 0;
        im[2] = 0;
        for k in 1..m2 - 1 {
            let r = self.rng();
            let a = level(self.floor_cni[k], self.gvect[k]);
            im[k + 2] = a.wrapping_mul(r) >> 15;
            let v = a.wrapping_mul(i32::from((0x7fff - r) as i16)) >> 15;
            re[k + 2] = if r & 2 != 0 { v.wrapping_neg() } else { v };
        }
        re[1] = re[3];
        re[0] = re[4];
        re[m2 + 2] = re[m2];
        re[m2 + 3] = re[m2 - 1];
        for i in 0..m2 {
            re[i] = conv(&re[i..i + 5]);
        }
        im[1] = im[3].wrapping_neg();
        im[m2 + 2] = im[m2].wrapping_neg();
        for i in 1..m2 - 1 {
            im[i] = conv(&im[i..i + 5]);
        }
        let cg = i32::from(self.cni_gain);
        let r = &mut sp.r;
        r[0] = r[0].wrapping_add(re[0].wrapping_mul(cg) >> 11);
        r[1] = r[1].wrapping_add(re[m2 - 1].wrapping_mul(cg) >> 11);
        let n = if g.m == 128 { 63 } else { 127 };
        for (k, ri) in r[2..2 + 2 * n]
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .enumerate()
        {
            ri[0] = ri[0].wrapping_add(re[k + 1].wrapping_mul(cg) >> 11);
            ri[1] = ri[1].wrapping_add(im[k + 1].wrapping_mul(cg) >> 11);
        }
    }
}
