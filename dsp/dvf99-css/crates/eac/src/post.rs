//! Stock's spectral post-filter: the noise floor, the residual echo
//! estimate, the speech detectors on the spectrum, the MMSE gains, and
//! comfort noise, from the magnitudes of a block's spectra to the output
//! spectrum.  Field comments give stock's `DSP_EAC_STRUCT` offsets.

pub(crate) mod cni;
pub(crate) mod gains;
mod nfe;
pub(crate) mod suppress;

use crate::params::Params;
use crate::spectra::{Geometry, MAX_M2, Spectra};

/// `EAC_startup`'s internal_0045: the growth of the noise floor's block
/// length.
const NFE_STEP: i32 = 50;
/// `EAC_reset`'s internal_0046: the noise floor's tracking constant, Q15.
const NFE_ALPHA: i16 = 0x0ccd;
/// `EAC_reset`'s comfort-noise generator seed.
const SEED: u32 = 0x3039_1a85;

/// `lo32((a * b) >> n)` with the 64-bit product, as an `SMULL` pair and a
/// funnel shift give.
#[inline(always)]
fn mulsh(a: i32, b: i32, n: u32) -> i32 {
    ((i64::from(a) * i64::from(b)) >> n) as i32
}

/// Clips only the top of a 64-bit value to the s32 range; stock's checks
/// keep the low word of anything below.
#[inline(always)]
fn sat_hi(x: i64) -> i32 {
    if x > i64::from(i32::MAX) {
        i32::MAX
    } else {
        x as i32
    }
}

pub(crate) struct Post {
    /// S, the smoothed magnitude (`SmoothedMagSpec`).
    pub(crate) smoothed: [i32; MAX_M2],
    /// C, the suppression noise floor (`CurNoiseFloor`).
    pub(crate) floor: [i32; MAX_M2],
    /// E, the block minimum (`NoiseFloorEst`).
    pub(crate) floor_min: [i32; MAX_M2],
    /// N, the comfort-noise level (`NoiseFloorCNI`).
    pub(crate) floor_cni: [i32; MAX_M2],
    /// The noise estimate, min(C, S) (`nfsM2`).
    pub(crate) nfs: [i32; MAX_M2],
    /// The residual echo tail (`EchoTail`).
    pub(crate) tail: [i32; MAX_M2],
    /// Echo and noise, the gain rule's disturbance (`subtrM2`).
    pub(crate) subtr: [i32; MAX_M2],
    /// G times the a-posteriori SNR, Q11 (`snrprioM2`).
    pub(crate) snrprio: [i16; MAX_M2],
    /// The gains, Q15 (`gvectM2`).
    pub(crate) gvect: [i16; MAX_M2],
    /// 0x234: the sum of C, which stock writes and never reads.
    pub(crate) floor_sum: i32,
    /// 0x238: gated blocks in the noise floor's current block.
    pub(crate) nfe_cnt: i32,
    /// 0x23c: how far the block length is below its final length.
    pub(crate) nfe_off: i32,
    /// 0x240: `DENS_NFE_blocksize`.
    pub(crate) nfe_len: i32,
    /// 0x244.
    pub(crate) nfe_step: i32,
    /// 0x250 and 0x254: `DENS_limitns` and 0.875 / `DENS_limitns`, Q30,
    /// which stock writes and never reads.
    pub(crate) limitns: [i32; 2],
    /// 0x230, Q15.
    pub(crate) nfe_alpha: i16,
    /// 0x232: the effective gamma_e, Q8.
    pub(crate) gamma_e_eff: i16,
    /// 0x260: the gamma_e in use, Q8.
    pub(crate) gamma_e_use: i16,
    /// 0x100: the gamma_n in use, Q8.
    pub(crate) gamma_n_use: i16,
    /// 0x102: the decision-directed beta, Q15.
    pub(crate) beta: i16,
    /// 0x106: the comfort-noise gain, Q11.
    pub(crate) cni_gain: i16,
    /// 0x264: the broadband echo.
    pub(crate) echo_bb: i32,
    /// 0x26a: the current gamma_e, Q8.
    pub(crate) gamma_e: i16,
    /// 0x2f6: the gamma_e step, Q8.
    pub(crate) gamma_e_step: i16,
    /// 0x2ae: the broadband f_mod gain, Q15.
    pub(crate) f_mod: i16,
    /// 0x2b0: the comfort-noise generator.
    pub(crate) seed: u32,
    /// 0x2be: blocks left of beta = 0 after near-end speech starts.
    pub(crate) fast_beta: i16,
    /// 0x2c0: the tail's alpha, Q15.
    pub(crate) tail_alpha: i16,
    /// 0x2c4: the tail's portion, Q15.
    pub(crate) tail_portion: i16,
    /// 0x2ca: the far-end hangover.
    pub(crate) hangover: i16,
    /// 0x2da: bins below `DENS_gain_zero_thres`.
    pub(crate) gain_zero_cnt: i16,
    /// 0x2e4: the near-end detector's count.
    pub(crate) near_cnt: i16,
    /// Whether a reset has applied stock's startup state.
    started: bool,
}

impl Post {
    /// `EAC_reset` leaves the effective gamma_e and the f_mod gain, so they
    /// keep their values across resets as stock's do; the first reset sets
    /// them to stock's startup values.
    pub const fn new() -> Post {
        Post {
            smoothed: [0; MAX_M2],
            floor: [0; MAX_M2],
            floor_min: [0; MAX_M2],
            floor_cni: [0; MAX_M2],
            nfs: [0; MAX_M2],
            tail: [0; MAX_M2],
            subtr: [0; MAX_M2],
            snrprio: [0; MAX_M2],
            gvect: [0; MAX_M2],
            floor_sum: 0,
            nfe_cnt: 0,
            nfe_off: 0,
            nfe_len: 0,
            nfe_step: 0,
            limitns: [0; 2],
            nfe_alpha: 0,
            gamma_e_eff: 0,
            gamma_e_use: 0,
            gamma_n_use: 0,
            beta: 0,
            cni_gain: 0,
            echo_bb: 0,
            gamma_e: 0,
            gamma_e_step: 0,
            f_mod: 0,
            seed: 0,
            fast_beta: 0,
            tail_alpha: 0,
            tail_portion: 0,
            hangover: 0,
            gain_zero_cnt: 0,
            near_cnt: 0,
            started: false,
        }
    }

    /// Stock's `EAC_reset` for the post-filter, with `EAC_calc_ns_bias`.
    pub fn reset(&mut self, g: Geometry, mode: u16, p: &Params) {
        let m2 = g.m2;
        if !self.started {
            self.started = true;
            self.gamma_e_eff = 0x800;
        }
        self.nfe_alpha = NFE_ALPHA;
        self.floor_sum = 0;
        let len = i32::from(p.dens_nfe_blocksize);
        self.nfe_cnt = len - 20;
        self.nfe_off = 0;
        self.nfe_len = len;
        self.nfe_step = NFE_STEP;
        self.limitns = [1; 2];
        if p.dens_limitns != 0 {
            let q = 0x4000_0000 / i32::from(p.dens_limitns);
            self.limitns = [i32::from(p.dens_limitns), mulsh(q, 0x7000, 15)];
        }
        self.gamma_e = p
            .dens_gamma_e_high
            .wrapping_add(p.dens_gamma_e_rescue_start);
        self.seed = SEED;
        self.fast_beta = p.dens_fast_beta_dt;
        self.tail_alpha = p.dens_tail_alpha;
        self.tail_portion = p.dens_tail_portion;
        self.hangover = p.spdet_hangover;
        self.near_cnt = 0;
        self.gamma_e_step = p.dens_gamma_e_step_start;
        self.snrprio[..m2].fill(0);
        self.nfs[..m2].fill(0);
        self.tail[..m2].fill(0);
        let init = i32::from(p.dens_nfe5_initlevel);
        for a in [
            &mut self.smoothed,
            &mut self.floor,
            &mut self.floor_min,
            &mut self.floor_cni,
        ] {
            a[..m2].fill(init);
        }
        self.cni_gain = cni::ns_bias(mode, p);
    }

    /// `eac_frame`'s mic energy gate: status 0x80 when the mic is quiet
    /// enough to update the noise floor.  `status` is the last block's.
    pub fn gate(
        &mut self,
        mic: &[i16],
        status: &mut u16,
        mic_snr: &mut i16,
        mode: u16,
        p: &Params,
    ) {
        *status &= !0x80;
        *mic_snr = 0;
        let (t, sh) = if p.dens_nfe_max < 0 {
            (i64::from(p.dens_nfe_max & 0x7fff), 0)
        } else {
            (i64::from(p.dens_nfe_max), 6)
        };
        if *status & 3 == 3 && mode & 0x8000 == 0 {
            return;
        }
        let e: i64 = mic.iter().map(|&x| i64::from(x) * i64::from(x)).sum();
        if e < ((mic.len() as i64 * t) << 15) >> sh {
            *status |= 0x80;
        }
    }

    /// `eac_frame`'s far-end hangover.
    pub fn hangover(&mut self, status: &mut u16, p: &Params) {
        if *status & 1 != 0 {
            self.hangover = p.spdet_hangover;
        } else {
            let h = self.hangover.wrapping_sub(1);
            if h < 0 {
                self.hangover = 0;
            } else {
                self.hangover = h;
                *status |= 1;
            }
        }
    }

    /// `eac_frame` from `eac_NFE` through `eac_insert_noise`.  Takes the
    /// magnitudes and the error spectrum in `sp`, leaves the output spectrum
    /// in `sp.r`, and uses `sp.z` and `sp.y` as scratch.  `x70` is this
    /// block's raw spdet status (internal_0070).
    #[allow(clippy::too_many_arguments)]
    pub fn suppress(
        &mut self,
        sp: &mut Spectra,
        status: &mut u16,
        x70: i16,
        mic_snr: &mut i16,
        mode: u16,
        p: &Params,
        g: Geometry,
    ) {
        let m2 = g.m2;
        self.nfe(&sp.rm[..m2], *status, p);
        let ym = &mut sp.ym[..m2];
        if mode & 0x10 != 0 {
            suppress::estimate_nl_echo(ym, *status, p);
        }
        suppress::ud_nl_att(ym, status, mode, p);
        self.tail_add(ym);
        self.spdet_near(&sp.zm[..m2], status, mic_snr, p);
        self.suppression_ctrl(*status, x70, mode, p);
        self.subtr(p, m2);
        self.calc_gains(&sp.zm[..m2], &sp.rm[..m2], p);
        self.correct_gains(&sp.zm[..m2], &sp.rm[..m2], *status, p);
        self.tail_sub(&sp.ym[..m2]);
        gains::smooth(&mut self.gvect[..m2]);
        gains::apply(&mut sp.r[..g.m], &self.gvect[..m2]);
        if mode & 8 != 0 {
            self.insert_noise(sp, g);
        }
    }

    /// Stock's `eac_calc_gain_lsp`: the loudspeaker gain for loss balancing,
    /// Q15.
    pub fn gain_lsp(&self, mode: u16, p: &Params, g: Geometry) -> i16 {
        let _ = g;
        if mode & 6 == 0 {
            return 0x7fff;
        }
        gains::gain_lsp(&self.gvect, p.lsp_atten_range)
    }

    /// `eac_frame`'s first tail update: Tail = alpha * Tail + |Y|.
    pub(crate) fn tail_add(&mut self, ym: &[i32]) {
        let alpha = i32::from(self.tail_alpha);
        for (t, &y) in self.tail.iter_mut().zip(ym) {
            *t = mulsh(alpha, *t, 15).wrapping_add(y);
        }
    }

    /// `eac_frame`'s second tail update, after the gains, which leaves
    /// alpha * Tail + portion * |Y|.
    pub(crate) fn tail_sub(&mut self, ym: &[i32]) {
        let keep = 0x7fff - i32::from(self.tail_portion);
        for (t, &y) in self.tail.iter_mut().zip(ym) {
            *t = t.wrapping_sub(mulsh(keep, y, 15));
        }
    }

    /// The `subtr` loop and internal_0058 (0x264) of `eac_frame`.
    pub(crate) fn subtr(&mut self, p: &Params, m2: usize) {
        let ge = i32::from(self.gamma_e_use);
        let f = i32::from(p.dens_f_mod_fact);
        let gb = (ge * f).wrapping_shl(1) >> 16;
        let gk = i32::from(((ge * i32::from((0x7fff - f) as i16)).wrapping_shl(1) >> 16) as i16);
        let gn = i32::from(self.gamma_n_use);
        let mut sum = 0i32;
        for k in 0..m2 {
            let fact = (i32::from(p.dens_gamma_e_fact[k]) * gk).wrapping_shl(4) >> 16;
            let t = self.tail[k];
            let acc = i64::from(gn) * i64::from(self.nfs[k]) + i64::from(fact) * i64::from(t);
            self.subtr[k] = (acc >> 8) as i32;
            sum = sum.wrapping_add(t);
        }
        self.echo_bb = mulsh(sum, gb, 8);
    }
}
