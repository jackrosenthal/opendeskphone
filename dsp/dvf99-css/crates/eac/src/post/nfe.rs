use super::{Post, mulsh};
use crate::params::Params;

impl Post {
    /// Stock's `eac_NFE`: the noise floor of |R|, updated on blocks with
    /// status 0x80.
    pub(crate) fn nfe(&mut self, rm: &[i32], status: u16, p: &Params) {
        if status & 0x80 == 0 {
            return;
        }
        let m2 = rm.len();
        if self.nfe_cnt == self.nfe_len {
            if self.nfe_off < self.nfe_len {
                self.nfe_off = self.nfe_off.wrapping_add(self.nfe_step);
            }
            self.nfe_cnt = self.nfe_len.wrapping_sub(self.nfe_off);
        }
        self.nfe_cnt = self.nfe_cnt.wrapping_add(1);
        let fast = i32::from(p.dens_nfe_delta_f);
        let slow = i32::from(p.dens_nfe_delta_s);
        let ac = i32::from(self.nfe_alpha);
        let s = &mut self.smoothed[..m2];
        let c = &mut self.floor[..m2];
        let e = &mut self.floor_min[..m2];
        let n = &mut self.floor_cni[..m2];
        for k in 0..m2 {
            let x = rm[k];
            let sk = s[k];
            let ck = c[k];
            let a = if x > sk.wrapping_shl(1) || x.max(ck) < sk >> 1 {
                fast
            } else {
                slow
            };
            let sk = sk.wrapping_add(mulsh(a, x.wrapping_sub(sk), 15));
            s[k] = sk;
            if x < ck.wrapping_shl(1) {
                c[k] = ck.wrapping_add(mulsh(x.wrapping_sub(ck), ac, 15));
            }
            let ek = sk.min(e[k]);
            e[k] = ek;
            n[k] = ek.min(n[k]);
        }
        if self.nfe_cnt == self.nfe_len {
            for k in 0..m2 {
                let ek = e[k];
                let ck = ek.max(c[k]);
                c[k] = ck;
                let d = ck.min(ek).wrapping_sub(n[k]);
                n[k] = n[k].wrapping_add(d >> 1);
                e[k] = i32::MAX;
            }
        }
        self.floor_sum = c.iter().fold(0i32, |a, &v| a.wrapping_add(v));
        for (f, (&ck, &sk)) in self.nfs[..m2].iter_mut().zip(c.iter().zip(s.iter())) {
            *f = ck.min(sk);
        }
    }
}
