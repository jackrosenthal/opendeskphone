//! Stock's adaptive filter (`eac_nlms_frame` and its kernels) and the
//! speech detectors that run before the filter.

use crate::MAX_BLOCK;
use crate::dsp::{self, smulbb, smull, smulwb};
use crate::params::{MAX_BG_TAPS, MAX_DELAY, MAX_TAPS, Params};
use crate::spdet::Spdet;
use crate::{mode, status};

/// Stock's internal_0002 (0x2c): the base of the step's power floor.
const FLOOR_BASE: i16 = 102;
/// Stock's internal_0003 (0x34): the pre-whitening filter's a.
const PWF_A: i16 = -32768;

/// `NLMSdelay_shift` copies whole words, so with an odd count it reads one
/// sample past the frame.
const X_LEN: usize = MAX_TAPS + MAX_DELAY + MAX_BLOCK + 2;

/// Word-aligned samples, for the kernel's word loads.
#[repr(C, align(4))]
pub(crate) struct Samples<const N: usize>(pub(crate) [i16; N]);

/// One of `NLMSkernel`'s state blocks: stock's 0x4c..0x60 (foreground) or
/// 0x68..0x7c (background).
pub(crate) struct Kernel {
    /// Eighths of the taps (internal_0005; internal_0012).
    pub(crate) n: u16,
    /// floor(log2(8 n - 1)).
    pub(crate) sh: u16,
    /// The step times the error, for the next sample's update.
    pub(crate) g: i32,
    /// The power of x over the taps, >> (sh - 1).
    pub(crate) px: u32,
    /// The error's smoothed power.
    pub(crate) pe: i32,
    /// The step's power floor.
    pub(crate) floor: u32,
    /// The error power's weight.
    pub(crate) k: i32,
}

impl Kernel {
    const fn new() -> Kernel {
        Kernel {
            n: 0,
            sh: 0,
            g: 0,
            px: 0,
            pe: 0,
            floor: 0,
            k: 0,
        }
    }

    /// `EAC_reset`'s values for `taps` (stock's `NLMS_taps` or
    /// `NLMS_bg_taps`) and the weight `inv`.
    fn reset(&mut self, taps: i16, inv: i32) {
        let n = taps as u16 >> 3;
        let sh = (8 * u32::from(n) - 1).ilog2();
        *self = Kernel {
            n,
            sh: sh as u16,
            g: 0,
            px: 0,
            pe: 0,
            floor: (i32::from(FLOOR_BASE) << (16 - sh)) as u32,
            k: (smull((u32::from(n) << (16 - sh)) as i32, inv) >> 16) as i32,
        };
    }

    fn taps(&self) -> usize {
        8 * usize::from(self.n)
    }

    /// `NLMSkernel`: filters `z` into `e` with coefficients `c`, where
    /// `x[p0 + i]` is the reference for `z[i]`.
    fn run(&mut self, c: &mut [i32], x: &[i16], p0: usize, z: &[i16], e: &mut [i16], mu: i16) {
        let l = c.len();
        assert!(l > 0 && l.is_multiple_of(8) && p0 >= l && p0.is_multiple_of(2));
        assert!(p0 + z.len() <= x.len());
        assert!((x.as_ptr() as usize).is_multiple_of(4) && (2..=8).contains(&self.sh));
        let s = u32::from(self.sh);
        let shift = 14 - s;
        for (i, (&zi, ei)) in z.iter().zip(e.iter_mut()).enumerate() {
            let p = p0 + i;
            // SAFETY: the window x[p - l - 1 ..= p] is in `x` for odd p, and
            // x[p - l ..= p] for even p; `x` is word aligned.
            let acc = unsafe { taps(c, x.as_ptr().add(p), self.g) };
            let y = (acc + if acc < 0 { 0xfff } else { 0 }) >> 12;
            let err = dsp::sat16(i32::from(zi) - y);
            *ei = err;
            let xo = smulbb(x[p - l], x[p - l]) as u32;
            let xn = smulbb(x[p], x[p]) as u32;
            self.px = self
                .px
                .wrapping_sub(xo >> (s - 1))
                .wrapping_add(xn >> (s - 1));
            self.pe = self
                .pe
                .wrapping_add(smulbb(err, err).wrapping_sub(self.pe) >> s);
            let prod = smull(self.k, self.pe);
            let t = if (prod >> 32) as i32 >= 256 {
                u32::MAX
            } else {
                (prod >> 8) as u32
            };
            let d = t.max(self.px).max(self.floor);
            let q = smulbb(mu, err) / (d >> 16).max(1) as i32;
            let m = if q < 0 { !q } else { q };
            self.g = if m.leading_zeros() > shift {
                q << shift
            } else if q < 0 {
                i32::MIN
            } else {
                i32::MAX
            };
        }
    }
}

/// The fused update and filter of `NLMSkernel` for one sample: for each
/// tap k, `c[k] += (g x[p-1-k]) >> 16`, then the sum of
/// `(c[k] x[p-k]) >> 16`, wrapping.
///
/// # Safety
///
/// `xp` points at x[p] in a word-aligned buffer that holds x[p - L ..= p],
/// and also x[p - L - 1] when p is odd; `c.len()` is L, a non-zero
/// multiple of 8.
#[cfg(not(target_arch = "arm"))]
#[inline]
unsafe fn taps(c: &mut [i32], xp: *const i16, g: i32) -> i32 {
    // SAFETY: per the contract.
    let x = unsafe { core::slice::from_raw_parts(xp.sub(c.len()), c.len() + 1) };
    taps_ref(c, x, g)
}

/// [`taps`] on the window x[p - L ..= p].
#[cfg_attr(target_arch = "arm", allow(dead_code))]
fn taps_ref(c: &mut [i32], x: &[i16], g: i32) -> i32 {
    let mut acc = 0i32;
    for (ck, w) in c.iter_mut().zip(x.windows(2).rev()) {
        *ck = dsp::smlawb(*ck, g, w[0]);
        acc = dsp::smlawb(acc, *ck, w[1]);
    }
    acc
}

/// Four taps with x[p] in the bottom of r1, the next eight samples down
/// loaded into r0 and r7, and the carry for the next four left in r0.
#[cfg(target_arch = "arm")]
macro_rules! even_a {
    () => {
        "ldmdb r8!, {{r0, r7}}
        ldm r9, {{r2, r3, r4, r5}}
        smlawt r2, r10, r7, r2
        smlawb r3, r10, r7, r3
        smlawb r12, r2, r1, r12
        smlawt r4, r10, r0, r4
        smlawt r12, r3, r7, r12
        smlawb r5, r10, r0, r5
        smlawb r12, r4, r7, r12
        stmia r9!, {{r2, r3, r4, r5}}
        smlawt r12, r5, r0, r12
        "
    };
}

/// [`even_a`] with the carry in r0, leaving the next carry in r1.
#[cfg(target_arch = "arm")]
macro_rules! even_b {
    () => {
        "ldmdb r8!, {{r1, r7}}
        ldm r9, {{r2, r3, r4, r5}}
        smlawt r2, r10, r7, r2
        smlawb r3, r10, r7, r3
        smlawb r12, r2, r0, r12
        smlawt r4, r10, r1, r4
        smlawt r12, r3, r7, r12
        smlawb r5, r10, r1, r5
        smlawb r12, r4, r7, r12
        stmia r9!, {{r2, r3, r4, r5}}
        smlawt r12, r5, r1, r12
        "
    };
}

/// [`even_a`] for odd p: x[p] in the top of r1 and x[p-1] in the bottom.
#[cfg(target_arch = "arm")]
macro_rules! odd_a {
    () => {
        "ldmdb r8!, {{r0, r7}}
        ldm r9, {{r2, r3, r4, r5}}
        smlawb r2, r10, r1, r2
        smlawt r3, r10, r7, r3
        smlawt r12, r2, r1, r12
        smlawb r4, r10, r7, r4
        smlawb r12, r3, r1, r12
        smlawt r5, r10, r0, r5
        smlawt r12, r4, r7, r12
        stmia r9!, {{r2, r3, r4, r5}}
        smlawb r12, r5, r7, r12
        "
    };
}

/// [`odd_a`] with the carry in r0, leaving the next carry in r1.
#[cfg(target_arch = "arm")]
macro_rules! odd_b {
    () => {
        "ldmdb r8!, {{r1, r7}}
        ldm r9, {{r2, r3, r4, r5}}
        smlawb r2, r10, r0, r2
        smlawt r3, r10, r7, r3
        smlawt r12, r2, r0, r12
        smlawb r4, r10, r7, r4
        smlawb r12, r3, r0, r12
        smlawt r5, r10, r1, r5
        smlawt r12, r4, r7, r12
        stmia r9!, {{r2, r3, r4, r5}}
        smlawb r12, r5, r7, r12
        "
    };
}

/// [`taps_ref`] in assembly, 16 taps a pass; an odd count of eighths
/// enters the pass halfway.
///
/// # Safety
///
/// As the host version's.
#[cfg(target_arch = "arm")]
#[inline]
unsafe fn taps(c: &mut [i32], xp: *const i16, g: i32) -> i32 {
    let acc: i32;
    let n = c.len() / 8;
    // SAFETY: the loads stay in the window that the caller guarantees and
    // the stores in `c`.
    unsafe {
        if xp as usize & 2 == 0 {
            core::arch::asm!(
                "ldrh r1, [r8]",
                "mov r12, #0",
                "tst r14, #1",
                "add r14, r14, #1",
                "mov r14, r14, lsr #1",
                "bne 3f",
                "2:",
                even_a!(),
                even_b!(),
                "3:",
                even_a!(),
                even_b!(),
                "subs r14, r14, #1",
                "bne 2b",
                inout("r8") xp => _,
                inout("r9") c.as_mut_ptr() => _,
                in("r10") g,
                inout("r14") n => _,
                out("r12") acc,
                out("r0") _,
                out("r1") _,
                out("r2") _,
                out("r3") _,
                out("r4") _,
                out("r5") _,
                out("r7") _,
                options(nostack),
            );
        } else {
            core::arch::asm!(
                "ldr r1, [r8, #-2]!",
                "mov r12, #0",
                "tst r14, #1",
                "add r14, r14, #1",
                "mov r14, r14, lsr #1",
                "bne 3f",
                "2:",
                odd_a!(),
                odd_b!(),
                "3:",
                odd_a!(),
                odd_b!(),
                "subs r14, r14, #1",
                "bne 2b",
                inout("r8") xp => _,
                inout("r9") c.as_mut_ptr() => _,
                in("r10") g,
                inout("r14") n => _,
                out("r12") acc,
                out("r0") _,
                out("r1") _,
                out("r2") _,
                out("r3") _,
                out("r4") _,
                out("r5") _,
                out("r7") _,
                options(nostack),
            );
        }
    }
    acc
}

/// `NLMSi_cnorm`: 1/‖c‖² in Q12, from the 64-bit sum of squares of a
/// multiple of 4 coefficients.
fn inv_norm(c: &[i32]) -> i32 {
    let sum = c.as_chunks::<4>().0.iter().fold(0i64, |s, w| {
        w.iter().fold(s, |s, &v| s.wrapping_add(smull(v, v)))
    });
    let d = ((sum >> 32) as i32) >> 6;
    0x4000_0000 / if d == 0 { 1 } else { d }
}

/// `(a b) >> 15`, the low word, as `eac_nlms_frame`'s `SMULL` pairs give.
fn mul_q15(a: i32, b: i32) -> i32 {
    (smull(a, b) >> 15) as i32
}

/// `NLMSpwf`'s one sample: `(b prev - a cur) >> 16`, wrapping.
fn pwf(b: i16, prev: i16, cur: i16) -> i16 {
    (smulbb(b, prev).wrapping_sub(smulbb(PWF_A, cur)) >> 16) as i16
}

/// ARM shifts by a register `n`: by its bottom byte, where 32 or more
/// gives 0.
fn lsl_reg(v: i32, n: u16) -> i32 {
    v.checked_shl(u32::from(n & 0xff)).unwrap_or(0)
}

fn lsr_reg(v: u32, n: u16) -> u32 {
    v.checked_shr(u32::from(n & 0xff)).unwrap_or(0)
}

/// Stock's adaptive filter and speech detectors for one canceller.
pub(crate) struct Nlms {
    /// Samples a block (stock's `B`).
    pub(crate) b: usize,
    /// `echo_path_delay` at reset.
    pub(crate) delay: usize,
    /// The pre-whitening's b (internal_0004, 0x36).
    pub(crate) pwf_b: i16,
    pub(crate) fg: Kernel,
    pub(crate) bg: Kernel,
    /// Stock's `NLMS_c_buf` and `NLMS_bg_c_buf`, Q28.
    pub(crate) c: [i32; MAX_TAPS],
    pub(crate) bg_c: [i32; MAX_BG_TAPS],
    /// `NLMS_x_buf`: the taps' history, the samples `echo_path_delay` holds
    /// back, and the block.
    pub(crate) x: Samples<X_LEN>,
    /// `NLMS_z_bg_z_buf`: the previous block's last mic sample, then the
    /// block; the background filter whitens [0..B] in place.
    pub(crate) z: Samples<{ MAX_BLOCK + 1 }>,
    /// `NLMS_r_buf`: the error.
    pub(crate) r: [i16; MAX_BLOCK],
    /// `NLMS_bg_x_buf`: the whitened far end.
    pub(crate) bg_x: Samples<{ MAX_BG_TAPS + MAX_BLOCK }>,
    /// `NLMS_bg_r_buf`: the de-whitening's state, then the background
    /// error.
    pub(crate) bg_r: [i16; MAX_BLOCK + 1],
    /// The smoothed foreground and background error energies
    /// (internal_0019 0x84, internal_0020 0x88).
    pub(crate) e_fg: i32,
    pub(crate) e_bg: i32,
    /// The slowly tracked 1/‖h‖² (internal_0021 0x8c) and the error
    /// weight I (internal_0022 0x90), Q12.
    pub(crate) inv_slow: i32,
    pub(crate) inv: i32,
    /// The step size, Q15 (internal_0071 0x2f2).
    pub(crate) mu: i16,
    pub(crate) spdet: Spdet,
}

impl Nlms {
    pub const fn new() -> Nlms {
        Nlms {
            b: 0,
            delay: 0,
            pwf_b: 0,
            fg: Kernel::new(),
            bg: Kernel::new(),
            c: [0; MAX_TAPS],
            bg_c: [0; MAX_BG_TAPS],
            x: Samples([0; X_LEN]),
            z: Samples([0; MAX_BLOCK + 1]),
            r: [0; MAX_BLOCK],
            bg_x: Samples([0; MAX_BG_TAPS + MAX_BLOCK]),
            bg_r: [0; MAX_BLOCK + 1],
            e_fg: 0,
            e_bg: 0,
            inv_slow: 0,
            inv: 0,
            mu: 0,
            spdet: Spdet::ZERO,
        }
    }

    /// `EAC_reset`'s part for the filter and the detectors, for blocks of
    /// `b` samples and validated `p`.
    pub fn reset(&mut self, b: usize, p: &Params) {
        self.b = b;
        self.delay = p.echo_path_delay as usize;
        self.pwf_b = if b == 80 { -31130 } else { -31872 };
        self.c.fill(0);
        self.bg_c.fill(0);
        self.x.0.fill(0);
        self.z.0.fill(0);
        self.r.fill(0);
        self.bg_x.0.fill(0);
        self.bg_r.fill(0);
        self.e_fg = 0;
        self.e_bg = 0;
        self.mu = p.nlms_twoalpha_high & 0x7fff;
        self.inv = smulbb(p.nlms_erl, p.nlms_erl);
        self.inv_slow = self.inv;
        self.fg.reset(p.nlms_taps, self.inv);
        self.bg.reset(p.nlms_bg_taps, self.inv);
        let preset = p.nlms_preset_coefs as u16;
        if preset != 0 {
            let erl = i32::from(p.nlms_erl);
            let v = if erl <= 64 {
                0x0fff_ffff
            } else {
                (0x4000_0000 / erl) << 4
            };
            let k = usize::from(preset - 1);
            // Stock writes past a filter shorter than the preset tap.
            if let Some(ck) = self.c[..self.fg.taps()].get_mut(k) {
                *ck = v;
            }
            if let Some(ck) = self.bg_c[..self.bg.taps()].get_mut(k) {
                *ck = v;
            }
        }
        self.spdet.reset();
    }

    /// `EAC_calc`'s reads of a block from the mic and the far end.
    pub fn load(&mut self, mic: &[i16], far: &[i16]) {
        let (b, d) = (self.b, self.fg.taps() + self.delay);
        self.z.0[1..=b].copy_from_slice(&mic[..b]);
        self.x.0[d..d + b].copy_from_slice(&far[..b]);
    }

    /// The block's mic samples, until [`Nlms::adapt`].
    pub fn mic(&self) -> &[i16] {
        &self.z.0[1..=self.b]
    }

    /// The block's error: the mic less the echo estimate.
    pub fn error(&self) -> &[i16] {
        &self.r[..self.b]
    }

    /// `eac_frame`'s speech detection and adaptive filter, or the mic as
    /// the error without [`mode::NLMS`].  `x70` is stock's internal_0070,
    /// the detectors' status.
    pub fn adapt(&mut self, status: &mut u16, x70: &mut i16, mode: u16, p: &Params) {
        let b = self.b;
        if mode & mode::NLMS == 0 {
            self.r[..b].copy_from_slice(&self.z.0[1..=b]);
            return;
        }
        let l = self.fg.taps();
        self.spdet.detect(
            &self.x.0[l..l + b],
            &self.z.0[1..=b],
            status,
            x70,
            p.spdet_x_clip,
        );
        let high = p.nlms_twoalpha_high;
        if *x70 as u16 & status::FAR_END != 0 && high < 0 {
            self.mu = self
                .mu
                .wrapping_sub(p.nlms_twoalpha_step)
                .max(p.nlms_twoalpha);
        }
        self.frame(status, mode, p);
        if *status & status::PATH_CHANGE != 0 && high < 0 {
            self.mu = high & 0x7fff;
        }
    }

    /// `eac_nlms_frame`.
    fn frame(&mut self, status: &mut u16, mode: u16, p: &Params) {
        let b = self.b;
        let (l, lb) = (self.fg.taps(), self.bg.taps());
        self.fg.run(
            &mut self.c[..l],
            &self.x.0,
            l,
            &self.z.0[1..=b],
            &mut self.r[..b],
            self.mu,
        );
        if mode & mode::BACKGROUND != 0 {
            self.background(status, p);
        }
        let n = (l + self.delay + 1) & !1;
        self.x.0.copy_within(b..b + n, 0);
        self.z.0[0] = self.z.0[b];
        self.bg_r[0] = self.bg_r[b];
        self.bg_x.0.copy_within(b..b + lb, 0);
    }

    /// The background filter, the path-change test, and the weight's and
    /// step's control.
    fn background(&mut self, status: &mut u16, p: &Params) {
        let b = self.b;
        let (l, lb) = (self.fg.taps(), self.bg.taps());
        let pb = self.pwf_b;
        let mut prev = self.x.0[l - 1];
        for (v, &cur) in self.bg_x.0[lb..lb + b].iter_mut().zip(&self.x.0[l..l + b]) {
            *v = pwf(pb, prev, cur);
            prev = cur;
        }
        let z = &mut self.z.0[..=b];
        let mut prev = z[0];
        for k in 0..b {
            let cur = z[k + 1];
            z[k] = pwf(pb, prev, cur);
            prev = cur;
        }
        self.bg.run(
            &mut self.bg_c[..lb],
            &self.bg_x.0,
            lb,
            &self.z.0[..b],
            &mut self.bg_r[1..=b],
            self.mu,
        );

        let w = 0x1_0000u32.wrapping_sub(u32::from(PWF_A as u16) | u32::from(pb as u16) << 16);
        let (lo, hi) = (w as i16, (w >> 16) as i16);
        let mut s = self.bg_r[0];
        for v in &mut self.bg_r[1..=b] {
            s = (smulbb(hi, s).wrapping_sub(smulbb(lo, *v)) as u32 >> 15) as i16;
            *v = s;
        }

        let ef = (dsp::energy(&self.r[..b]) >> 7) as i32;
        let eb = (dsp::energy(&self.bg_r[1..=b]) >> 5) as i32;
        self.e_fg = self
            .e_fg
            .wrapping_add(mul_q15(7864, ef.wrapping_sub(self.e_fg)));
        self.e_bg = self
            .e_bg
            .wrapping_add(mul_q15(7864, eb.wrapping_sub(self.e_bg)));
        let far = *status & status::FAR_END != 0;
        if !far {
            self.e_bg = self.e_fg;
        }
        self.e_bg = self.e_bg.min(self.e_fg);

        let high = p.nlms_twoalpha_high;
        let inv_fg = inv_norm(&self.c[..l]);
        if self.e_bg < mul_q15(self.e_fg, i32::from(p.nlms_path_change_th as u16)) {
            *status |= status::PATH_CHANGE;
            if high >= 0 {
                self.mu = high;
            }
            let inv_bg = inv_norm(&self.bg_c[..lb]);
            self.inv_slow = self
                .inv_slow
                .wrapping_add(mul_q15(8192, inv_bg.wrapping_sub(self.inv_slow)));
            let target = inv_fg.min(self.inv_slow);
            self.inv = self
                .inv
                .wrapping_add(mul_q15(8192, target.wrapping_sub(self.inv)));
        } else {
            *status &= !status::PATH_CHANGE;
            self.inv_slow = self
                .inv_slow
                .wrapping_add(mul_q15(328, inv_fg.wrapping_sub(self.inv_slow)));
            if far {
                let t = (smull(i32::from(p.nlms_erle_step) << 16, self.inv) >> 30) as i32;
                let grown = if t < 0 { i32::MAX } else { t };
                let range = p.nlms_erle_range as u16;
                let cap = if self.inv_slow <= lsr_reg(i32::MAX as u32, range) as i32 {
                    lsl_reg(self.inv_slow, range)
                } else {
                    i32::MAX
                };
                self.inv = if grown > cap {
                    if high >= 0 {
                        self.mu = p.nlms_twoalpha;
                    }
                    cap
                } else {
                    grown
                };
            }
        }
        let n = ((u32::from(self.fg.n) << (16 - u32::from(self.fg.sh))) as u16) as i16;
        self.fg.k = smulwb(self.inv, n);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The kernel against a direct reading of its equations, over both
    /// alignments and odd and even counts of eighths.
    #[test]
    fn taps_match_reference() {
        let mut seed = 1u32;
        let mut rnd = || {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            seed
        };
        let mut x = Samples([0i16; 80]);
        for v in x.0.iter_mut() {
            *v = rnd() as i16;
        }
        for l in [8, 16, 24, 48] {
            for p in [l, l + 1, l + 7, 70] {
                let g = rnd() as i32;
                let mut c: [i32; 48] = core::array::from_fn(|_| rnd() as i32);
                let mut want = c;
                let mut acc = 0i32;
                for k in 0..l {
                    want[k] = want[k]
                        .wrapping_add(((i64::from(g) * i64::from(x.0[p - 1 - k])) >> 16) as i32);
                    acc = acc
                        .wrapping_add(((i64::from(want[k]) * i64::from(x.0[p - k])) >> 16) as i32);
                }
                // SAFETY: x[p - l - 1 ..= p] is in the aligned buffer.
                let got = unsafe { taps(&mut c[..l], x.0.as_ptr().add(p), g) };
                assert_eq!((got, &c[..l]), (acc, &want[..l]), "l {l} p {p}");
            }
        }
    }
}
