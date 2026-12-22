use super::{Post, sat_hi};
use crate::params::Params;

/// Stock's `eac_estimate_nl_echo`: on a loud far end (status 0x04), raises
/// each bin of |Y| to `DENS_NL_atten` times the largest |Y| at or below the
/// bin.
pub(crate) fn estimate_nl_echo(ym: &mut [i32], status: u16, p: &Params) {
    if status & 4 == 0 {
        return;
    }
    let f = i64::from(p.dens_nl_atten);
    let mut m = 0;
    for y in ym.iter_mut() {
        m = m.max(*y);
        *y = sat_hi((f * i64::from(m)) >> 11).max(*y);
    }
}

/// Stock's `eac_ud_nl_att`: the intermodulation and nonlinear rules, which
/// raise |Y| in place.
///
/// Stock indexes |Y| with the rules' bytes and halfwords unchecked; bins at
/// or past M2 are skipped here, where stock reads and writes past the array.
pub(crate) fn ud_nl_att(ym: &mut [i32], status: &mut u16, mode: u16, p: &Params) {
    let m2 = ym.len();
    *status &= !0x100;
    if *status & 1 != 0 {
        let [lo, hi, flo, fhi] = p.dens_imd_att_buf[0].to_le_bytes().map(usize::from);
        let thr = p.dens_imd_att_buf[1] as i32;
        let floor = p.dens_imd_att_buf[2];
        if (lo..=hi.min(m2.wrapping_sub(1))).any(|i| ym[i] > thr) {
            *status |= 0x100;
            for y in ym.iter_mut().take(fhi + 1).skip(flo) {
                if (*y as u32) < floor {
                    *y = floor as i32;
                }
            }
        }
    }
    if mode & 0x20 == 0 {
        return;
    }
    *status &= !8;
    let fac = i64::from(if *status & 0x10 != 0 {
        p.dens_nl_atten_dt
    } else {
        p.dens_nl_atten_high
    });
    let mut peak = 0;
    for rule in p.dens_nl_att_buf[..6].as_chunks::<2>().0 {
        let start = (rule[0] & 0xffff) as usize;
        let n = ((rule[0] >> 16) + 1) as usize & 0xffff;
        let thr = rule[1];
        let mut max = -1;
        for (i, &y) in ym.iter().enumerate().take((start + n).min(m2)).skip(start) {
            if y > max {
                max = y;
                peak = i;
            }
        }
        if thr != 0 && ym[peak] as u32 > thr {
            *status |= 8;
            let v = sat_hi((fac * i64::from(ym[peak])) >> 11);
            for y in ym.iter_mut().skip(start) {
                *y = (*y).max(v);
            }
        }
    }
}

impl Post {
    /// Stock's `eac_spdet_near`: status 0x10 and `mic_snr`.
    pub(crate) fn spdet_near(
        &mut self,
        zm: &[i32],
        status: &mut u16,
        mic_snr: &mut i16,
        p: &Params,
    ) {
        let m2 = zm.len();
        let ge = i32::from(self.gamma_e);
        let low = i32::from(p.spdet_echo_fact_low);
        let (fact, k_end) = if low != 0 && self.near_cnt >= p.spdet_dbl_count_thres {
            (ge.wrapping_mul(low), m2)
        } else {
            // A negative `SpDet_max_freq` skips the loop, as in stock.
            let k = usize::try_from(p.spdet_max_freq).unwrap_or(0).min(m2);
            (ge.wrapping_mul(i32::from(p.spdet_echo_fact)), k)
        };
        let f = i64::from((fact >> 8).min(0x7fff) as i16);
        let cc = i64::from(p.spdet_cc);
        let mut s = 0i32;
        let mut nsum = 0i32;
        let mut nraw = 0i32;
        for k in 1..k_end {
            let n = sat_hi((i64::from(self.nfs[k]) * cc) >> 8);
            let e = sat_hi((i64::from(self.tail[k]) * f) >> 8);
            let d = zm[k].wrapping_sub(e);
            nsum = sat_hi(i64::from(nsum) + i64::from(n));
            if d > 0 {
                s = s.wrapping_add(d);
            }
            nraw = nraw.wrapping_add(self.nfs[k]);
        }
        let cnt = if s > nsum {
            *status |= 0x10;
            self.near_cnt.wrapping_add(1)
        } else {
            *status &= !0x10;
            self.near_cnt.wrapping_sub(1)
        };
        self.near_cnt = cnt.max(0).min(p.spdet_dbl_count_max);
        let x = s.wrapping_sub(nraw).max(0);
        let inv = if nraw <= 0 {
            i32::MAX
        } else {
            0x4000_0000 / nraw
        };
        let snr = ((i64::from(x) * i64::from(inv)) >> 15).min(0x1ff_ffff);
        *mic_snr = (snr >> 10) as i16;
    }

    /// Stock's `eac_suppression_ctrl`: this block's gamma_e, gamma_n, beta,
    /// and the tail's alpha and portion.
    pub(crate) fn suppression_ctrl(&mut self, status: u16, x70: i16, mode: u16, p: &Params) {
        let high = p.dens_gamma_e_high;
        if self.gamma_e == high {
            self.gamma_e_step = p.dens_gamma_e_step;
        }
        if status & 0x40 != 0 {
            let r = i32::from(p.dens_gamma_e_rescue) + i32::from(high);
            self.gamma_e = r.max(i32::from(self.gamma_e)) as i16;
            self.tail_alpha = p.dens_tail_alpha;
            self.tail_portion = p.dens_tail_portion;
        }
        if x70 & 1 != 0 && x70 & 0x10 == 0 {
            self.gamma_e = self.gamma_e.wrapping_sub(self.gamma_e_step).max(high);
            self.tail_alpha = p.dens_tail_alpha;
            self.tail_portion = p.dens_tail_portion;
        }
        if status & 1 != 0 {
            if status & 0x10 == 0 {
                self.gamma_e_eff = self.gamma_e;
            } else {
                self.gamma_e_eff = self
                    .gamma_e
                    .wrapping_sub(high.wrapping_sub(p.dens_gamma_e_dt));
                self.tail_alpha = p.dens_tail_alpha_dt;
                self.tail_portion = p.dens_tail_portion_dt;
            }
        } else {
            self.tail_alpha = p.dens_tail_alpha_dt;
            self.tail_portion = p.dens_tail_portion_dt;
            if self.tail_alpha == 0 {
                self.tail_alpha = p.dens_tail_alpha;
            }
            let a = i64::from(p.dens_tail_alpha);
            let acc =
                (0x7fff - a) * i64::from(p.dens_gamma_e_low) + i64::from(self.gamma_e_eff) * a;
            self.gamma_e_eff = (acc >> 15).clamp(-0x8000, 0x7fff) as i16;
        }
        if self.tail_alpha == 0 {
            self.tail_alpha = p.dens_tail_alpha;
        }
        if self.tail_portion == 0 {
            self.tail_portion = p.dens_tail_portion;
        }
        self.gamma_e_use = if mode & 2 != 0 { self.gamma_e_eff } else { 0 };
        self.gamma_n_use = if mode & 4 == 0 {
            0
        } else if p.dens_gamma_n_low != 0 && status & 0x10 != 0 {
            p.dens_gamma_n_low
        } else {
            p.dens_gamma_n
        };
        self.beta = if status & 3 != 0 { p.beta_f } else { p.beta_s };
        if status & 0x20 != 0 {
            self.beta = 0;
        }
        if status & 0x10 == 0 {
            self.fast_beta = p.dens_fast_beta_dt;
        } else if self.fast_beta > 0 {
            self.fast_beta -= 1;
            self.beta = 0;
        }
    }
}
