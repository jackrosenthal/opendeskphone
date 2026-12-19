//! Multiply-accumulate loops for `carmel-cc`: the CLIW references of the
//! line echo canceller and pairs of products, one product per cycle and
//! half.  On the chip each function is a declared function that the
//! compiler replaces with a fixed sequence; on the host, a model of the
//! same arithmetic.
//!
//! The arithmetic is fractional: a product of two 16-bit words is doubled,
//! and an accumulator is 40 bits wide and wraps.  An accumulator lives in
//! an `i64` that holds the 40-bit value sign-extended; a function reads
//! the low 40 bits.  A tap or coefficient array and a sample array must lie
//! in different memory banks of the chip
//! (docs/src/content/docs/dev-guide/carmel-semantics.md, "Pairs").

#![no_std]

/// A ring of words for a sample pointer: `first` is the first word and
/// `last` the offset of the last word, at most 0xFFF.  A pointer that
/// steps past the last word goes to the first.
#[derive(Clone, Copy)]
pub struct Ring {
    pub first: *const u16,
    pub last: u16,
}

#[cfg(target_arch = "msp430")]
unsafe extern "C" {
    fn __carmel_lms81(
        acc: *mut i64,
        n: u16,
        taps: *const u16,
        out: *mut u16,
        x: *const u16,
        first: *const u16,
        last: u16,
        mu: i16,
    ) -> u16;
    fn __carmel_lms81_2_round(
        n1: u16,
        taps: *const u16,
        out: *mut u16,
        x1: *const u16,
        first: *const u16,
        last: u16,
        mu: i16,
        x2: *const u16,
        n2: u16,
    ) -> u32;
    /// The samples behind the windows of the `__carmel_lms81_2_round` call
    /// in front: the compiler takes them from that call's registers.
    fn __carmel_lms81_2_ends() -> u32;
    fn __carmel_dot2(acc: *mut i64, n: u16, x: *const u16, h: *const u16);
    fn __carmel_dot2_ring(
        acc: *mut i64,
        n: u16,
        x: *const u16,
        h: *const u16,
        first: *const u16,
        last: u16,
    );
    fn __carmel_lms_shift(n: u16, count: u16, taps: *mut u16, x: *mut u16, mu: i16, new: u16);
    fn __carmel_dot2_round(n: u16, x: *const u16, h: *const u16) -> u16;
    fn __carmel_dot2_ring_round(
        n: u16,
        x: *const u16,
        h: *const u16,
        first: *const u16,
        last: u16,
    ) -> u16;
    fn __carmel_dot2_ring2_round(
        n1: u16,
        x1: *const u16,
        h: *const u16,
        first: *const u16,
        last: u16,
        n2: u16,
        x2: *const u16,
    ) -> u16;
    fn __carmel_poly2(
        acc: *mut [i64; 2],
        n: u16,
        x: *const u16,
        c: *const u16,
        first: *const u16,
        last: u16,
    );
    fn __carmel_poly2_round(
        n: u16,
        x: *const u16,
        c: *const u16,
        first: *const u16,
        last: u16,
    ) -> u32;
    fn __carmel_far_copy_up(
        acc: *mut i64,
        n: u16,
        src: *const u16,
        dst: *mut u16,
        x: *const u16,
        first: *const u16,
        last: u16,
        scale: i16,
    );
    fn __carmel_far_copy_down(
        acc: *mut i64,
        n: u16,
        src: *const u16,
        dst: *mut u16,
        x: *const u16,
        first: *const u16,
        last: u16,
        scale: i16,
    );
    fn __carmel_far_clear_up(
        acc: *mut i64,
        n: u16,
        dst: *mut u16,
        x: *const u16,
        first: *const u16,
        last: u16,
        scale: i16,
    );
    fn __carmel_far_clear_down(
        acc: *mut i64,
        n: u16,
        dst: *mut u16,
        x: *const u16,
        first: *const u16,
        last: u16,
        scale: i16,
    );
}

/// `acc` plus, for each tap `k` below `n`, the sample `x[k]` times the
/// tap's update `u[k] = round(taps[k] + x[k + 1] * mu)`, with `round` of
/// the 40-bit sum to its high word.  `out[k]` takes `u[k]` saturated to
/// 16 bits, and the product takes the high word of `u[k]` as it is.  The
/// samples come from the ring from `x`.  The function reads `taps[n]`
/// and the samples to `x[n + 1]`.  The result is true when an update left
/// 32 bits, so that the stored tap saturated and the product took a high
/// word of the other sign.
///
/// # Safety
///
/// The pointers reach the words above, and `x` lies in `ring`.
#[inline(always)]
pub unsafe fn lms81(
    acc: &mut i64,
    n: u16,
    taps: *const u16,
    out: *mut u16,
    x: *const u16,
    ring: Ring,
    mu: i16,
) -> bool {
    #[cfg(target_arch = "msp430")]
    unsafe {
        // Bit 2 of `est` is the sticky `l1`, which the limit sets.
        __carmel_lms81(acc, n, taps, out, x, ring.first, ring.last, mu) & 4 != 0
    }
    #[cfg(not(target_arch = "msp430"))]
    unsafe {
        model::lms81(acc, n, taps, out, x, ring, mu)
    }
}

/// The result of [`lms81_2_round`].
#[derive(Clone, Copy)]
pub struct Lms2 {
    /// The sum's high word, rounded and limited to 32 bits.
    pub y: u16,
    /// Whether an update of either window left 32 bits.
    pub limited: bool,
    /// The samples of the ring behind each window: `x1[n1]` and `x2[n2]`.
    pub behind: [u16; 2],
}

/// [`lms81`] over two windows of one ring, into one sum from 0: `n1` taps
/// from `taps` to `out` with the samples from `x1`, and then the next `n2`
/// taps with the samples from `x2`.
///
/// # Safety
///
/// As [`lms81`], for both windows; with `n2` 0, `x2` reaches two words.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub unsafe fn lms81_2_round(
    n1: u16,
    taps: *const u16,
    out: *mut u16,
    x1: *const u16,
    n2: u16,
    x2: *const u16,
    ring: Ring,
    mu: i16,
) -> Lms2 {
    #[cfg(target_arch = "msp430")]
    unsafe {
        let r = __carmel_lms81_2_round(n1, taps, out, x1, ring.first, ring.last, mu, x2, n2);
        let behind = __carmel_lms81_2_ends();
        Lms2 {
            y: (r >> 16) as u16,
            // Bit 2 of `est` is the sticky `l1`, which the limit sets.
            limited: r as u16 & 4 != 0,
            behind: [behind as u16, (behind >> 16) as u16],
        }
    }
    #[cfg(not(target_arch = "msp430"))]
    unsafe {
        let mut acc = 0x8000;
        let l1 = model::lms81(&mut acc, n1, taps, out, x1, ring, mu);
        let (t, o) = (taps.add(n1.into()), out.add(n1.into()));
        let l2 = n2 != 0 && model::lms81(&mut acc, n2, t, o, x2, ring, mu);
        Lms2 {
            y: model::high_lim(acc),
            limited: l1 || l2,
            behind: [model::behind(x1, n1, ring), model::behind(x2, n2, ring)],
        }
    }
}

/// `acc` plus `x[i] * h[i]` for `i` below `2 * n`.
///
/// # Safety
///
/// The pointers reach `2 * n` words.
#[inline(always)]
pub unsafe fn dot2(acc: &mut i64, n: u16, x: *const u16, h: *const u16) {
    #[cfg(target_arch = "msp430")]
    unsafe {
        __carmel_dot2(acc, n, x, h)
    }
    #[cfg(not(target_arch = "msp430"))]
    unsafe {
        model::dot2(acc, n, x, None, h)
    }
}

/// [`dot2`] with the samples from the ring from `x`.
///
/// # Safety
///
/// As [`dot2`], and `x` lies in `ring`.
#[inline(always)]
pub unsafe fn dot2_ring(acc: &mut i64, n: u16, x: *const u16, ring: Ring, h: *const u16) {
    #[cfg(target_arch = "msp430")]
    unsafe {
        __carmel_dot2_ring(acc, n, x, h, ring.first, ring.last)
    }
    #[cfg(not(target_arch = "msp430"))]
    unsafe {
        model::dot2(acc, n, x, Some(ring), h)
    }
}

/// For each `k` below `n`, `taps[k]` takes [`macr_sat`] of the tap lined
/// up with bit 16, `x[k]`, and `mu`, and the samples `x[0..n]` move up by
/// one word, with `new` in `x[0]`.
///
/// # Safety
///
/// `taps` reaches `n` words and `x` `n + 1` words, in different memory
/// banks.
#[inline(always)]
pub unsafe fn lms_shift(n: u16, taps: *mut u16, x: *mut u16, mu: i16, new: u16) {
    // `bkrep` with a count of 0 would run the block once.
    if n == 0 {
        unsafe { *x = new };
        return;
    }
    #[cfg(target_arch = "msp430")]
    unsafe {
        __carmel_lms_shift(n, n, taps, x, mu, new)
    }
    #[cfg(not(target_arch = "msp430"))]
    unsafe {
        let mut prev = new;
        for k in 0..usize::from(n) {
            let old = *x.add(k);
            *x.add(k) = prev;
            prev = old;
            let tap = i32::from(*taps.add(k) as i16) << 16;
            *taps.add(k) = macr_sat(tap, old as i16, mu) as u16;
        }
        *x.add(usize::from(n)) = prev;
    }
}

/// The high word of the sum of [`dot2`] from 0, rounded and saturated to
/// 32 bits.
///
/// # Safety
///
/// As [`dot2`].
#[inline(always)]
pub unsafe fn dot2_round(n: u16, x: *const u16, h: *const u16) -> u16 {
    #[cfg(target_arch = "msp430")]
    unsafe {
        __carmel_dot2_round(n, x, h)
    }
    #[cfg(not(target_arch = "msp430"))]
    unsafe {
        model::dot2_round(n, x, None, h)
    }
}

/// [`dot2_round`] with the samples from the ring from `x`.
///
/// # Safety
///
/// As [`dot2_ring`].
#[inline(always)]
pub unsafe fn dot2_ring_round(n: u16, x: *const u16, ring: Ring, h: *const u16) -> u16 {
    #[cfg(target_arch = "msp430")]
    unsafe {
        __carmel_dot2_ring_round(n, x, h, ring.first, ring.last)
    }
    #[cfg(not(target_arch = "msp430"))]
    unsafe {
        model::dot2_round(n, x, Some(ring), h)
    }
}

/// [`dot2_ring_round`] over two windows of the ring: `n1` pairs of samples
/// from `x1` and then `n2` from `x2`, with the taps from `h` on, `2 * n1`
/// for the first window and the next `2 * n2` for the second.
///
/// # Safety
///
/// As [`dot2_ring`], for both windows.
#[inline(always)]
pub unsafe fn dot2_ring2_round(
    n1: u16,
    x1: *const u16,
    n2: u16,
    x2: *const u16,
    ring: Ring,
    h: *const u16,
) -> u16 {
    #[cfg(target_arch = "msp430")]
    unsafe {
        __carmel_dot2_ring2_round(n1, x1, h, ring.first, ring.last, n2, x2)
    }
    #[cfg(not(target_arch = "msp430"))]
    unsafe {
        model::dot2_ring2_round(n1, x1, n2, x2, ring, h)
    }
}

/// Two filters over the same samples: `acc[0]` plus `x[k] * c[2k]`, and
/// `acc[1]` plus `x[k] * c[2k + 1]`, for `k` below `n`, with the samples
/// from the ring from `x`.
///
/// # Safety
///
/// `c` reaches `2 * n` words, and `x` lies in `ring`.
#[inline(always)]
pub unsafe fn poly2(acc: &mut [i64; 2], n: u16, x: *const u16, ring: Ring, c: *const u16) {
    #[cfg(target_arch = "msp430")]
    unsafe {
        __carmel_poly2(acc, n, x, c, ring.first, ring.last)
    }
    #[cfg(not(target_arch = "msp430"))]
    unsafe {
        model::poly2(acc, n, x, ring, c)
    }
}

/// The high words of the sums of [`poly2`] from 0, rounded and saturated
/// to 32 bits: the even coefficients' filter first.
///
/// # Safety
///
/// As [`poly2`].
#[inline(always)]
pub unsafe fn poly2_round(n: u16, x: *const u16, ring: Ring, c: *const u16) -> (u16, u16) {
    #[cfg(target_arch = "msp430")]
    unsafe {
        let r = __carmel_poly2_round(n, x, c, ring.first, ring.last);
        ((r >> 16) as u16, r as u16)
    }
    #[cfg(not(target_arch = "msp430"))]
    unsafe {
        let mut acc = [0x8000; 2];
        model::poly2(&mut acc, n, x, ring, c);
        (model::high_lim(acc[0]), model::high_lim(acc[1]))
    }
}

/// Copies `n` pairs of words from `src` to `dst`, each pair low word
/// first, and adds to `acc` the squares of `2 * n` samples from the ring
/// from `x`, each sample scaled to the high word of `x * scale` first.
/// With `DOWN`, the pairs go from `src` and `dst` down: the second pair is
/// at `src - 2`.
///
/// # Safety
///
/// The pointers reach the words, and `x` lies in `ring`.
#[inline(always)]
pub unsafe fn far_copy<const DOWN: bool>(
    acc: &mut i64,
    n: u16,
    src: *const u16,
    dst: *mut u16,
    x: *const u16,
    ring: Ring,
    scale: i16,
) {
    if n == 0 {
        return;
    }
    #[cfg(target_arch = "msp430")]
    unsafe {
        if DOWN {
            __carmel_far_copy_down(acc, n, src, dst, x, ring.first, ring.last, scale)
        } else {
            __carmel_far_copy_up(acc, n, src, dst, x, ring.first, ring.last, scale)
        }
    }
    #[cfg(not(target_arch = "msp430"))]
    unsafe {
        model::far(acc, n, Some(src), dst, x, ring, scale, DOWN)
    }
}

/// [`far_copy`] with pairs of zeros in place of the copied words.
///
/// # Safety
///
/// As [`far_copy`].
#[inline(always)]
pub unsafe fn far_clear<const DOWN: bool>(
    acc: &mut i64,
    n: u16,
    dst: *mut u16,
    x: *const u16,
    ring: Ring,
    scale: i16,
) {
    if n == 0 {
        return;
    }
    #[cfg(target_arch = "msp430")]
    unsafe {
        if DOWN {
            __carmel_far_clear_down(acc, n, dst, x, ring.first, ring.last, scale)
        } else {
            __carmel_far_clear_up(acc, n, dst, x, ring.first, ring.last, scale)
        }
    }
    #[cfg(not(target_arch = "msp430"))]
    unsafe {
        model::far(acc, n, None, dst, x, ring, scale, DOWN)
    }
}

#[cfg(target_arch = "msp430")]
unsafe extern "C" {
    fn __carmel_exp32(x: i32) -> i16;
    fn __carmel_exp_sum3(a: i32, b: i32, c: i32) -> i16;
    fn __carmel_macr_sat(acc: i32, a: i16, b: i16) -> i16;
    fn __carmel_shift_sat32(x: i32, n: i16) -> i32;
    fn __carmel_abs_sat16(x: i16) -> i16;
}

/// The left shifts that normalize `x` to 32 bits, as `exp` counts them:
/// the bits below bit 31 that equal bit 31, less 0; 0 for 0.  For
/// example, 30 for 1 and 0 for 0x40000000.
#[inline(always)]
pub fn exp32(x: i32) -> i16 {
    #[cfg(target_arch = "msp430")]
    unsafe {
        __carmel_exp32(x)
    }
    #[cfg(not(target_arch = "msp430"))]
    match x {
        0 => 0,
        x if x < 0 => x.leading_ones() as i16 - 1,
        x => x.leading_zeros() as i16 - 1,
    }
}

/// `exp` of the sum of three 32-bit values, which 40 bits hold: negative
/// for a sum that needs the guard byte, down to -8.
#[inline(always)]
pub fn exp_sum3(a: i32, b: i32, c: i32) -> i16 {
    #[cfg(target_arch = "msp430")]
    unsafe {
        __carmel_exp_sum3(a, b, c)
    }
    #[cfg(not(target_arch = "msp430"))]
    match i64::from(a) + i64::from(b) + i64::from(c) {
        0 => 0,
        v if v < 0 => v.leading_ones() as i16 - 33,
        v => v.leading_zeros() as i16 - 33,
    }
}

/// The high word of `acc` plus `2 * a * b` plus 0x8000, saturated to 32
/// bits: `macr` under `ecfg` 5, a fractional product
/// added and rounded.
#[inline(always)]
pub fn macr_sat(acc: i32, a: i16, b: i16) -> i16 {
    #[cfg(target_arch = "msp430")]
    unsafe {
        __carmel_macr_sat(acc, a, b)
    }
    #[cfg(not(target_arch = "msp430"))]
    {
        let sum = i64::from(acc) + 2 * i64::from(a) * i64::from(b) + 0x8000;
        (sum.clamp(i32::MIN.into(), i32::MAX.into()) >> 16) as i16
    }
}

/// The magnitude of `x`, saturated: `abs` with `ecfg` 4.
#[inline(always)]
pub fn abs_sat(x: i16) -> i16 {
    #[cfg(target_arch = "msp430")]
    unsafe {
        __carmel_abs_sat16(x)
    }
    #[cfg(not(target_arch = "msp430"))]
    x.saturating_abs()
}

/// `x` shifted left by `n`, or right for a negative `n`: `shifta` with
/// `ecfg` 4, whose left shift saturates the 40-bit result to 32 bits.  The
/// count is the low seven bits of `n`, signed, limited to 40 either way, as
/// a count from a register is
/// (docs/src/content/docs/dev-guide/carmel-semantics.md, "Shifts").  Bits
/// that pass bit 39 are lost first: 1 shifted by 39 gives `i32::MIN`, and
/// by 40 gives 0.
#[inline(always)]
pub fn shift_sat(x: i32, n: i16) -> i32 {
    #[cfg(target_arch = "msp430")]
    unsafe {
        __carmel_shift_sat32(x, n)
    }
    #[cfg(not(target_arch = "msp430"))]
    match ((n << 9) >> 9).clamp(-40, 40) {
        n if n < 0 => x >> (-n).min(31),
        n => {
            let wide = (i64::from(x).wrapping_shl(n as u32) << 24) >> 24;
            wide.clamp(i32::MIN.into(), i32::MAX.into()) as i32
        }
    }
}

#[cfg(target_arch = "msp430")]
unsafe extern "C" {
    fn __carmel_peak85(
        taps: *mut u16,
        x: *const u16,
        first: *const u16,
        last: u16,
        step: i16,
        lead: u16,
        pairs: u16,
    ) -> u16;
    fn __carmel_addr(p: *const u8) -> u16;
}

/// Adapts `lead + 2 + pairs` taps from `taps` on, each to `round(tap + x
/// * step)` with the samples from the ring from `x`, with `ecfg` 5 (the
/// sum saturated), and finds the largest sum of the squares of two
/// adjacent adapted taps from tap `lead` on.  The result is the index of the
/// later tap of the first largest pair, of the tap behind the last for the
/// last pair, or `None` when no sum is above 0.  `pairs` is at least 1.
///
/// # Safety
///
/// `taps` reaches the taps, and `x` lies in `ring`.
#[inline(always)]
pub unsafe fn peak85(
    taps: *mut u16,
    x: *const u16,
    ring: Ring,
    step: i16,
    lead: u16,
    pairs: u16,
) -> Option<u16> {
    #[cfg(target_arch = "msp430")]
    unsafe {
        // The sequence leaves the address that `maxm` recorded, 0 for none.
        match __carmel_peak85(taps, x, ring.first, ring.last, step, lead, pairs) {
            0 => None,
            at => Some(at.wrapping_sub(__carmel_addr(taps.cast()))),
        }
    }
    #[cfg(not(target_arch = "msp430"))]
    unsafe {
        model::peak85(taps, x, ring, step, lead, pairs)
    }
}

/// The arithmetic of the chip, from
/// docs/src/content/docs/dev-guide/carmel-semantics.md and
/// docs/src/content/docs/dev-guide/cliw.md.
#[cfg(not(target_arch = "msp430"))]
mod model {
    use super::Ring;

    /// A 40-bit accumulator, sign-extended.
    fn wrap(v: i64) -> i64 {
        (v << 24) >> 24
    }

    /// A product with `ecfg` bit 0 set.
    fn product(a: u16, b: u16) -> i64 {
        2 * i64::from(a as i16) * i64::from(b as i16)
    }

    /// Adds 0x8000 and clears the low word.
    fn round(v: i64) -> i64 {
        wrap((v + 0x8000) & !0xffff)
    }

    /// Bits 31..16.
    fn high(v: i64) -> u16 {
        (v >> 16) as u16
    }

    /// `lim`: saturated to 32 bits.
    fn lim(v: i64) -> i64 {
        v.clamp(i32::MIN.into(), i32::MAX.into())
    }

    struct Samples {
        at: *const u16,
        ring: Option<Ring>,
    }

    impl Samples {
        unsafe fn next(&mut self) -> u16 {
            let v = unsafe { *self.at };
            self.at = match self.ring {
                Some(r) if self.at == r.first.wrapping_add(r.last.into()) => r.first,
                _ => self.at.wrapping_add(1),
            };
            v
        }

        /// Two samples that one instruction reads with two updates of
        /// the pointer: the second from the word behind the first, also
        /// behind the ring's last word, and the pointer moves by two with
        /// one correction.
        unsafe fn pair(&mut self) -> (u16, u16) {
            let v = unsafe { (*self.at, *self.at.add(1)) };
            self.at = self.at.wrapping_add(2);
            if let Some(r) = self.ring
                && self.at > r.first.wrapping_add(r.last.into())
            {
                self.at = self.at.wrapping_sub(usize::from(r.last) + 1);
            }
            v
        }
    }

    pub unsafe fn peak85(
        taps: *mut u16,
        x: *const u16,
        ring: Ring,
        step: i16,
        lead: u16,
        pairs: u16,
    ) -> Option<u16> {
        let mut x = Samples {
            at: x,
            ring: Some(ring),
        };
        let sat = |v: i64| v.clamp(i32::MIN.into(), i32::MAX.into());
        let mut c = taps;
        unsafe {
            let mut update = |c: *mut u16| {
                let v = (i64::from(*c as i16) << 16) + product(x.next(), step as u16) + 0x8000;
                (sat(v) >> 16) as u16
            };
            for _ in 0..lead {
                *c = update(c);
                c = c.add(1);
            }
            let mut a0 = update(c);
            *c = a0;
            let mut a1 = product(a0, a0);
            c = c.add(1);
            a0 = update(c);
            *c = a0;
            c = c.add(1);
            let (mut a3, mut a4, mut peak) = (0, 0, None);
            for _ in 0..pairs {
                let a5 = sat(a1 + a3);
                (a3, a1) = (a1, product(a0, a0));
                a0 = update(c);
                if a5 > a4 {
                    (a4, peak) = (a5, Some(c.offset_from(taps) as u16));
                }
                *c = a0;
                c = c.add(1);
            }
            if sat(a1 + product(a0, a0)) > a4 {
                peak = Some(c.offset_from(taps) as u16);
            }
            peak
        }
    }

    pub unsafe fn lms81(
        acc: &mut i64,
        n: u16,
        mut taps: *const u16,
        mut out: *mut u16,
        x: *const u16,
        ring: Ring,
        mu: i16,
    ) -> bool {
        let mut x = Samples {
            at: x,
            ring: Some(ring),
        };
        let mut limited = false;
        let update = |tap: u16, sample: u16| {
            round(wrap(
                (i64::from(tap as i16) << 16) + product(sample, mu as u16),
            ))
        };
        unsafe {
            let mut a0 = wrap(*acc);
            let mut a1l = x.next();
            let mut ff1 = *x.at;
            let mut a2 = update(*taps, ff1);
            x.next();
            taps = taps.add(1);
            for _ in 0..n {
                let sample = *x.at;
                let next = update(*taps, sample);
                limited |= lim(a2) != a2;
                *out = high(lim(a2));
                a0 = wrap(a0 + product(a1l, high(a2)));
                (a1l, ff1, a2) = (ff1, sample, next);
                x.next();
                taps = taps.add(1);
                out = out.add(1);
            }
            *acc = a0;
        }
        limited
    }

    /// The sample `n` words from `x` on in the ring.
    pub unsafe fn behind(x: *const u16, n: u16, ring: Ring) -> u16 {
        let mut x = Samples {
            at: x,
            ring: Some(ring),
        };
        for _ in 0..n {
            unsafe { x.next() };
        }
        unsafe { *x.at }
    }

    /// The high word of `lim`.
    pub fn high_lim(v: i64) -> u16 {
        high(lim(v))
    }

    pub unsafe fn dot2_round(n: u16, x: *const u16, ring: Option<Ring>, h: *const u16) -> u16 {
        let mut acc = 0x8000;
        unsafe { dot2(&mut acc, n, x, ring, h) };
        high(lim(acc))
    }

    pub unsafe fn dot2_ring2_round(
        n1: u16,
        x1: *const u16,
        n2: u16,
        x2: *const u16,
        ring: Ring,
        h: *const u16,
    ) -> u16 {
        let mut acc = 0x8000;
        unsafe {
            dot2(&mut acc, n1, x1, Some(ring), h);
            dot2(&mut acc, n2, x2, Some(ring), h.add(2 * usize::from(n1)));
        }
        high(lim(acc))
    }

    pub unsafe fn dot2(acc: &mut i64, n: u16, x: *const u16, ring: Option<Ring>, h: *const u16) {
        let mut x = Samples { at: x, ring };
        let (mut a0, mut a1) = (wrap(*acc), 0);
        unsafe {
            for k in 0..usize::from(n) {
                let (even, odd) = x.pair();
                a0 = wrap(a0 + product(even, *h.add(2 * k)));
                a1 = wrap(a1 + product(odd, *h.add(2 * k + 1)));
            }
        }
        *acc = wrap(a0 + a1);
    }

    pub unsafe fn poly2(acc: &mut [i64; 2], n: u16, x: *const u16, ring: Ring, c: *const u16) {
        let mut x = Samples {
            at: x,
            ring: Some(ring),
        };
        let (mut a0, mut a1) = (wrap(acc[0]), wrap(acc[1]));
        unsafe {
            for k in 0..usize::from(n) {
                let s = x.next();
                a0 = wrap(a0 + product(s, *c.add(2 * k)));
                a1 = wrap(a1 + product(s, *c.add(2 * k + 1)));
            }
        }
        *acc = [a0, a1];
    }

    #[allow(clippy::too_many_arguments)]
    pub unsafe fn far(
        acc: &mut i64,
        n: u16,
        mut src: Option<*const u16>,
        mut dst: *mut u16,
        x: *const u16,
        ring: Ring,
        scale: i16,
        down: bool,
    ) {
        let mut x = Samples {
            at: x,
            ring: Some(ring),
        };
        let step: isize = if down { -2 } else { 2 };
        let (mut a3, mut a4) = (wrap(*acc), 0);
        unsafe {
            for _ in 0..n {
                let (even, odd) = x.pair();
                let a1h = high(product(even, scale as u16));
                let a0h = high(product(odd, scale as u16));
                let pair = match src {
                    Some(s) => {
                        src = Some(s.wrapping_offset(step));
                        [*s, *s.add(1)]
                    }
                    None => [0, 0],
                };
                a3 = wrap(a3 + product(a1h, a1h));
                *dst = pair[0];
                *dst.add(1) = pair[1];
                a4 = wrap(a4 + product(a0h, a0h));
                dst = dst.wrapping_offset(step);
            }
        }
        *acc = wrap(a3 + a4);
    }
}
