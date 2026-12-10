//! Line echo canceller: the kernels of the window-based canceller.  The
//! arithmetic is that of `ecfg` 5, products shifted left by one and sums
//! that saturate to 32 bits, stated in 32 bits.

use crate::mem::{U32, addr, at};

/// The ring of the search filter's input: words from `base` that wrap
/// after `len`.
struct Ring {
    base: *mut u16,
    len: usize,
}

impl Ring {
    fn prev(&self, p: *mut u16) -> *mut u16 {
        match p == self.base {
            true => self.base.wrapping_add(self.len - 1),
            false => p.wrapping_sub(1),
        }
    }
}

/// Adapts the taps of the search filter at `b[0x62]`, one
/// per input of the ring from `b[0x60]` on, by the input times the step
/// `b[0x43]`.  Of two adjacent taps from tap `b[0x4C]` on, the pair with
/// the largest sum of squares gives `b[0x63]`: the index of the later tap,
/// or of the earlier one for the last two taps.  `a` is the canceller's
/// state: word 0x2C is the ring's length less one, and word 0 leads to
/// the ring's start in word 5.
// The ROM's sample kernel calls this function too.
#[inline(never)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lec_wlec_search_update_peak(a: *mut u16, b: *mut u16) {
    unsafe {
        let last = *a.add(0x2c);
        let ring = Ring {
            base: at(*at::<u16>(*a).add(5)),
            len: usize::from(last) + 1,
        };
        let sat16 = |x: i32| x.clamp(i16::MIN.into(), i16::MAX.into());
        let lead = *b.add(0x4c);
        let pairs = sat16(sat16(i32::from(last as i16) - i32::from(lead as i16)) - 2);
        let step = *b.add(0x43) as i16;
        let x = at::<u16>(*b.add(0x60));
        *b.add(0x60) = addr(ring.prev(x));
        // A count of pairs below 1 would run `bkrep` once and leave the loop
        // active.
        if pairs < 1 {
            return;
        }
        let taps = at::<u16>(*b.add(0x62));
        let samples = dsp::Ring {
            first: ring.base,
            last,
        };
        // Without a sum above 0, as with every tap 0 after a reset in
        // silence, the last peak stays.
        if let Some(i) = dsp::peak85(taps, x, samples, step, lead, pairs as u16) {
            let peak = i32::from(*b.add(0x62) as i16) + i32::from(i);
            let first = sat16(i32::from(*b.add(0x62) as i16) + 2);
            *b.add(0x63) = sat16(peak - first) as u16;
        }
    }
}

/// The left shifts that normalize a 32-bit value, as `exp` counts them;
/// 0 for 0.
fn exp32(x: i32) -> u32 {
    dsp::exp32(x) as u32
}

/// `x` shifted left by `n`, up to 40, saturated to 32 bits as
/// `shifta` with `ecfg` 5 does.
fn shl_sat(x: i32, n: u32) -> i32 {
    dsp::shift_sat(x, n as i16)
}

/// The level of a magnitude on a logarithmic scale, 16 steps per octave,
/// moved up by 23 bits: the octave from `exp` and the mantissa.
#[inline(always)]
fn log_level(v: u16) -> i32 {
    // For a magnitude, `exp` gives 0 to 14, the mantissa lies in 16..32,
    // and the level below 256 has the low 23 bits clear.
    let x = i32::from(v as i16) << 16;
    // The bit below the magnitude leaves `exp` of the others alone and
    // makes `exp` of 0 15, which gives 0 octaves.
    // SAFETY: `x` is at most 0x7FFF0000.
    let e = dsp::exp32(unsafe { x.unchecked_add(0x8000) }) as u16;
    // SAFETY: `e` is at most 15.
    let m = (unsafe { x.unchecked_shl(u32::from(e)) } >> 16) as u16;
    // The normalized magnitude has bit 14 set, the top of the mantissa,
    // and so `15 - e` octaves.  Logic and shifts run in any `ecfg` mode.
    let level = ((m >> 3) & 0x780) | ((e ^ 15) << 11);
    i32::from(level as i16) << 16
}

/// `level` moved toward the level `x` by `alpha`: the high word of
/// `round(x + alpha * (level - x))`, with the product doubled and the
/// sums saturated to 32 bits.
#[inline(always)]
fn smooth(x: i32, level: u16, alpha: u16) -> u16 {
    let d = (level as i16).saturating_sub(high(x) as i16);
    dsp::macr_sat(x, d, alpha as i16) as u16
}

/// The near-end filter, which predicts the near-end sample
/// from the earlier ones and adapts.  `state[0]` leads to the delay line
/// and the taps, `state[1]` to the results, and `state[5]` is the length.
/// The results are the error, the levels of the sample and of the error,
/// the energy of the delay line, and a count that restarts while the
/// error's level reaches the sample's or the sample's level stays below
/// `state[6]`.  The result is 1 when that count has run out.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lec_nlec_fir_adapt(state: *mut u16, near: u16) -> u16 {
    unsafe {
        let lines = at::<u16>(*state);
        let (x, h) = (at::<u16>(*lines), at::<u16>(*lines.add(1)));
        let q = at::<u16>(*state.add(1));
        let len = *state.add(5);
        // The filter over pairs of taps, the delay line and the taps in
        // different memory banks.
        let error = near.wrapping_sub(dsp::dot2_round((len as i16 >> 1) as u16, x, h));
        *q = error;
        let alpha = *state.add(8);
        *q.add(1) = smooth(log_level(magnitude(near)), *q.add(1), alpha);
        *q.add(2) = smooth(log_level(magnitude(error)), *q.add(2), alpha);
        // The energy of the delay line: the sample that leaves goes out,
        // the newest comes in, both scaled down by 8.
        let square = |v: u16| 2 * (i32::from(v as i16 >> 3)).pow(2);
        let old = (*q.add(3).cast::<U32>()).0 as i32;
        let energy = old
            .saturating_sub(square(*x.add(usize::from(len))))
            .saturating_add(square(*x));
        *q.add(3).cast::<U32>() = U32(energy as u32);
        // The step: the error times the rate, scaled up by the energy's
        // headroom; none while the sample's level is below the threshold.
        let quiet = (*state.add(6) as i16) > (*q.add(1) as i16);
        let rate = (i32::from(*state.add(9) as i16) * i32::from(error as i16)) >> 4;
        let step = (shl_sat(rate, exp32(energy)) >> 16) as i16;
        let step = if quiet { 0 } else { step };
        dsp::lms_shift(len, h, x, step, near);
        let count = ((*q.add(5) as i16).max(1) - 1) as u16;
        let error_level = i32::from(*q.add(2) as i16) + i32::from(*state.add(7) as i16);
        let loud = error_level.min(i16::MAX.into()) > i32::from(*q.add(1) as i16);
        let restart = *state.add(10);
        let count = if quiet | loud { restart } else { count };
        *q.add(5) = count;
        let done = u16::from(count as i16 <= 0);
        *q.add(6) = done;
        done
    }
}

/// `x` saturated to 16 bits.
fn sat16(x: i32) -> i16 {
    x.clamp(i16::MIN.into(), i16::MAX.into()) as i16
}

/// A ring of the chip's modulo addressing, by data addresses: an
/// update that leaves the ring comes back by one ring length, also for a
/// pointer that started outside the ring.
#[derive(Clone, Copy)]
struct ModRing {
    base: u16,
    len: u16,
}

impl ModRing {
    // Data addresses of the rings lie far from 0 and 0xFFFF, so 16-bit
    // sums hold them.
    fn step(&self, p: u16, k: i16) -> u16 {
        let n = p.wrapping_add(k as u16);
        match n {
            _ if n >= self.base.wrapping_add(self.len) => n.wrapping_sub(self.len),
            _ if n < self.base => n.wrapping_add(self.len),
            _ => n,
        }
    }

    /// `step` forward by `k`, at most the ring's length, from `p` in the
    /// ring.
    fn up(&self, p: u16, k: u16) -> u16 {
        let n = p.wrapping_add(k);
        match n >= self.base.wrapping_add(self.len) {
            true => n.wrapping_sub(self.len),
            false => n,
        }
    }
}

/// The high word of `lim(round(sum))` of the doubled products of `pairs`
/// pairs of samples from the ring at `x` on and of taps from `c` on, and
/// the ring address behind the last sample.
unsafe fn ring_filter(ring: &ModRing, x: u16, c: *mut u16, pairs: u16) -> (u16, u16) {
    let samples = dsp::Ring {
        first: at(ring.base),
        last: ring.len - 1,
    };
    let y = unsafe { dsp::dot2_ring_round(pairs, at(x), samples, c) };
    (y, ring.step(x, (2 * pairs) as i16))
}

/// Every fourth sample: the levels of eight samples of the
/// search filter's input, the level of the decimated reference, the
/// search filter's error, its step, and the state of the search.  `state`
/// is the canceller's state, with the search ring's start in word 5 of
/// the block at `state[0]` and the ring's length less one in
/// `state[0x2C]`; `q` is the search state, with the ring position in
/// `q[0x60]` and the search filter's taps at `q[0x62]`.
// The ROM's sample kernel calls this function too.
#[inline(never)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lec_wlec_search_error_and_levels(state: *mut u16, q: *mut u16) {
    unsafe {
        let s = |i: usize| *state.add(i);
        let p = at::<u16>(s(0));
        let last = s(0x2c);
        let ring = ModRing {
            base: *p.add(5),
            len: (last & 0xfff) + 1,
        };
        // The levels of the decimated reference and of seven samples
        // further on, apart by an eighth of the ring.
        let stride = ((last as i16) >> 3) as u16;
        let mut x = *q.add(0x60);
        *at::<u16>(x) = *q.add(0x3b);
        // A pair of samples that one instruction reads from the ring's
        // last word takes the word behind the ring, which repeats the
        // ring's first word.  The copy follows the store, so that the copy
        // holds the new input when the position lands on the ring's start.
        let first = ring.step(addr(p), 0x460);
        *at::<u16>(ring.step(first, -1).wrapping_add(1)) = *at::<u16>(first);
        let alpha = s(0x31);
        let mut peak = 0i16;
        for i in 0..8 {
            let v = *at::<u16>(x);
            x = ring.up(x, stride);
            let level = p.add(0x10 + i);
            *level = smooth(log_level(magnitude(v)), *level, alpha);
            peak = peak.max(*level as i16);
        }
        *q.add(0x3f) = peak as u16;
        let reference = log_level(magnitude(*q.add(0x3c)));
        *q.add(0x40) = smooth(reference, *q.add(0x40), alpha);
        let threshold = (i32::from(*q.add(0x40) as i16) + i32::from(s(0x2e) as i16))
            .clamp(i16::MIN.into(), i16::MAX.into()) as i16;
        if *q.add(0x41) == 0 {
            *q.add(0x41) = match () {
                _ if *q.add(0x5d) as i16 > 0 => 6,
                _ if peak < s(0x2d) as i16 => 4,
                _ if peak < threshold => 8,
                _ => 0,
            };
        }
        // The search filter's error and the energy of its input.
        let start = *q.add(0x60);
        let scaled = |a: u16| i32::from(*at::<u16>(a) as i16 >> 4);
        let mut energy = (*q.add(0x45).cast::<U32>()).0 as i32;
        let in_sample = 2 * scaled(start).pow(2);
        let (y, end) = ring_filter(&ring, start, at(*q.add(0x62)), (last as i16 >> 1) as u16);
        let out_sample = 2 * scaled(end).pow(2);
        energy = energy.saturating_add(in_sample - out_sample);
        *q.add(0x45).cast::<U32>() = U32(energy as u32);
        let error = q.add(0x3c).read().wrapping_sub(y);
        *q.add(0x42) = error;
        // The step, scaled up by the energy's headroom; none while the
        // search waits.
        let rate = (i32::from(s(0x32) as i16) * i32::from(error as i16)) >> 6;
        *q.add(0x43) = match *q.add(0x41) {
            0 => (shl_sat(rate, exp32(energy)).saturating_add(0x8000) >> 16) as u16,
            _ => 0,
        };
        // The smoothed gain of the search filter, and the count of samples
        // with a low gain, which clears the taps after twice the ring.
        let gain = sat16(i32::from((reference >> 16) as i16) - (log_level(magnitude(error)) >> 16));
        let toward = sat16(i32::from(*q.add(0x44) as i16) - i32::from(gain));
        let mixed = (2 * i32::from(s(0x33) as i16) * i32::from(toward))
            .saturating_add(i32::from(gain) << 16);
        let smoothed = (mixed.saturating_add(0x8000) >> 16) as i16;
        *q.add(0x44) = smoothed as u16;
        let mut count = sat16(i32::from(*q.add(0x4f) as i16) + 1);
        if smoothed >= -0x800 || *q.add(0x41) != 0 {
            count = 0;
        }
        *q.add(0x4f) = count as u16;
        if count as u16 == last << 1 {
            let taps = at::<u16>(*q.add(0x62));
            for k in 0..usize::from((last as i16 >> 1) as u16) * 2 {
                *taps.add(k) = 0;
            }
        }
    }
}

/// After the search's update: moves the far window, the
/// second window of the canceller, to the delay of the search's peak.
/// `peak` is `q[0x63]`, the peak's tap of the decimated search filter, so
/// the delay is `4 * peak` samples less a third of the second window,
/// kept from the first window's end to the ring's end; `q[0x4A]` keeps
/// the delay.  On a change, the taps of the second window that stay in
/// the window move with the window, the others start at 0, and
/// `q[0x59]` gets the energy of the window's samples.  `state[0x18]` and
/// `state[0x19]` are the lengths of the two windows; the first window's
/// taps go from `q[0x55]` to `q[0x56]`.
// The ROM's sample kernel calls this function too.
#[inline(never)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lec_wlec_move_far_window(state: *mut u16, q: *mut u16, peak: u16) {
    unsafe {
        let s = |i: usize| *state.add(i) as i16;
        let (len1, len2) = (s(0x18), s(0x19));
        let wide = |x: i16| i32::from(x);
        // These sums saturate to 16 bits, as with `ecfg` 5.
        let third = ((2 * wide(len2) * 0x2aaa) >> 16) as i16;
        let mut delay = sat16(wide((peak << 2) as i16) - wide(third));
        if sat16(wide(delay) - wide(len1)) <= 4 {
            delay = len1;
        }
        delay = delay.min(sat16(wide(*q.add(0x23) as i16) - wide(len2)));
        let old = *q.add(0x4a) as i16;
        if delay == old {
            return;
        }
        *q.add(0x4a) = delay as u16;
        let p = at::<u16>(s(0) as u16);
        let last = *q.add(0x23) & 0xfff;
        let ring = ModRing {
            base: *p.add(2),
            len: last + 1,
        };
        let samples = dsp::Ring {
            first: at(ring.base),
            last,
        };
        // The window's moved samples: the taps that stay take a word
        // each, the others none.  From here 16-bit sums wrap,
        // as with `ecfg` 1.
        let moved = sat16(wide(delay) - wide(old)).wrapping_abs();
        let kept = match wide(len2) - wide(moved) {
            k if k < 0 => 0,
            k => k as i16,
        };
        let rest = len2.wrapping_sub(kept);
        let first = kept.wrapping_add(1);
        let copies = first >> 1;
        let mut x = ring.step(ring.step(*q.add(0x54), 1), delay);
        let (taps_in, taps) = (*q.add(0x55), (*q.add(0x56)).wrapping_add(len1 as u16));
        let mut acc = 0i64;
        let up = delay > old;
        let mut to = match up {
            true => taps,
            false => taps.wrapping_add(len2.wrapping_sub(2) as u16),
        };
        if copies > 0 {
            let n = copies as u16;
            let from = taps_in.wrapping_add(len1 as u16);
            if up {
                let from = from.wrapping_add(rest as u16);
                dsp::far_copy::<false>(&mut acc, n, at(from), at(to), at(x), samples, 0x800);
                to = to.wrapping_add(2 * n);
            } else {
                let from = from.wrapping_add(kept.wrapping_sub(2) as u16);
                dsp::far_copy::<true>(&mut acc, n, at(from), at(to), at(x), samples, 0x800);
                to = to.wrapping_sub(2 * n);
            }
            // The copied pairs stay shorter than the ring.
            x = ring.step(x, (2 * n) as i16);
        }
        // An odd count of kept taps copies one word too many, which the
        // cleared part takes back.
        if first & 1 == 0 {
            *at::<u16>(if up {
                to.wrapping_sub(1)
            } else {
                to.wrapping_add(2)
            }) = 0;
        }
        let clears = rest >> 1;
        if clears > 0 {
            let n = clears as u16;
            match up {
                true => dsp::far_clear::<false>(&mut acc, n, at(to), at(x), samples, 0x800),
                false => dsp::far_clear::<true>(&mut acc, n, at(to), at(x), samples, 0x800),
            }
        }
        let energy = lim_acc(&acc);
        *q.add(0x59) = energy as u16;
        *q.add(0x5a) = (energy >> 16) as u16;
        *q.add(0x17) = 0xa;
        // The first window's taps go to the other buffer.
        if *q.add(0x56) != taps_in {
            // The two buffers lie apart.
            let words = 2 * (len1 >> 1).max(0) as usize;
            core::ptr::copy_nonoverlapping(at::<u16>(taps_in), at::<u16>(*q.add(0x56)), words);
            *q.add(0x55) = *q.add(0x56);
        }
    }
}

/// A product of two words.
fn mul(a: u16, b: u16) -> i32 {
    i32::from(a as i16) * i32::from(b as i16)
}

/// The high word of `round(2 * t)`, saturated to 16 bits: a fractional
/// product rounded.
fn frac(t: i32) -> u16 {
    high(dsp::shift_sat(t, 1).saturating_add(0x8000))
}

/// The words of an accumulator that the loops of `dsp` leave: bits 15..0,
/// 31..16, and the guard byte sign-extended.
fn acc_words(acc: &i64) -> [u16; 3] {
    let w = (acc as *const i64).cast::<u16>();
    unsafe { [*w, *w.add(1), *w.add(2)] }
}

/// `round` and `lim` of an accumulator: the high word of the result.
fn round_lim(acc: &i64) -> u16 {
    let [low, mid, guard] = acc_words(acc);
    sat16(((guard as i32) << 16 | i32::from(mid)) + i32::from(low >> 15)) as u16
}

/// `lim` of an accumulator: saturated to 32 bits.
fn lim_acc(acc: &i64) -> i32 {
    match acc_words(acc) {
        [low, mid, 0] if mid < 0x8000 => i32::from(mid) << 16 | i32::from(low),
        [low, mid, 0xffff] if mid >= 0x8000 => (u32::from(mid) << 16 | u32::from(low)) as i32,
        [_, _, guard] if (guard as i16) < 0 => i32::MIN,
        _ => i32::MAX,
    }
}

/// The high word.
fn high(v: i32) -> u16 {
    (v >> 16) as u16
}
/// `shifta` of a 32-bit value by a count of -40 to 40 with `ecfg` 5: a
/// left shift saturates to 32 bits.
fn shift_sat(v: i32, n: i32) -> i32 {
    dsp::shift_sat(v, n as i16)
}

/// The DC filters and the emphasis of cfg bit 10: `on` is 1 with the bit
/// and 0 without, and `f` the filters' factor, 0x5000 or 0.
#[derive(Clone, Copy)]
struct Dc {
    on: u16,
    f: i16,
}

impl Dc {
    unsafe fn of(state: *mut u16) -> Dc {
        let on = unsafe { *state.add(3) } >> 10 & 1;
        Dc {
            on,
            f: on.wrapping_mul(0x5000) as i16,
        }
    }
}

/// The input's DC filter: half of `x + 2 * 0xB000 * y1`, with the last
/// input `x` kept for the next sample; without the filter, `x`.  The
/// result lines `x` up with bit 16.
unsafe fn dc_filter(x: u16, kept: *mut u16, dc: Dc) -> i32 {
    unsafe {
        let a = (i32::from(x as i16) << (16 - dc.on)) - i32::from(*kept as i16) * i32::from(dc.f);
        *kept = x;
        a
    }
}

/// The emphasis of the canceller's signals: `x + 2 * 0x5000 * y1`,
/// saturated, kept as the next `y1`, and doubled with saturation; without
/// it, `x`.
unsafe fn emphasis(x: i32, kept: *mut u16, dc: Dc) -> i32 {
    unsafe {
        let a = x.saturating_add(2 * i32::from(*kept as i16) * i32::from(dc.f));
        *kept = high(a);
        dsp::shift_sat(a, dc.on as i16)
    }
}

/// The magnitude of a word, saturated.
fn magnitude(v: u16) -> u16 {
    dsp::abs_sat(v as i16) as u16
}

/// A sum of two words saturated to 16 bits.
fn add16(a: u16, b: u16) -> i16 {
    (a as i16).saturating_add(b as i16)
}

/// A difference of two words saturated to 16 bits.
fn sub16(a: u16, b: u16) -> u16 {
    (a as i16).saturating_sub(b as i16) as u16
}

/// The far ring of a canceller: the `last + 1` words from `base`, with
/// `base` in `p[2]` and `last` in the low 12 bits of `q[0x23]`, `q` the
/// canceller's result block.  The kernel keeps its positions in the ring.
#[derive(Clone, Copy)]
struct Far {
    base: u16,
    last: u16,
}

impl Far {
    unsafe fn of(state: *mut u16, q: *mut u16) -> Far {
        unsafe {
            Far {
                base: *at::<u16>(*state).add(2),
                last: *q.add(0x23) & 0xfff,
            }
        }
    }

    /// The ring from `base`, with its length read again.
    unsafe fn at(base: u16, q: *mut u16) -> Far {
        Far {
            base,
            last: unsafe { q.add(0x23).read_volatile() } & 0xfff,
        }
    }

    /// `p` stepped forward by `k`, at most the ring's length.
    fn up(self, p: u16, k: u16) -> u16 {
        let n = p.wrapping_add(k);
        match n > self.base.wrapping_add(self.last) {
            true => n.wrapping_sub(self.last).wrapping_sub(1),
            false => n,
        }
    }

    /// `p` stepped back by one word.
    fn back(self, p: u16) -> u16 {
        match p == self.base {
            true => p.wrapping_add(self.last),
            false => p.wrapping_sub(1),
        }
    }

    fn samples(self) -> dsp::Ring {
        dsp::Ring {
            first: at(self.base),
            last: self.last,
        }
    }
}

/// One sample of the window-based canceller.  `near` is the
/// canceller's reference, which goes into the far ring (`q[0x54]` in the
/// ring of `q[0x23] + 1` words at `p[2]`), and `far` the signal with the
/// echo; `flag` and `fir` come from the caller.  The sample adapts the
/// taps of two windows of the ring, the first at the ring position and
/// the second `q[0x4A]` samples later, by the step `q[0x10]`, reading the
/// taps at `q[0x55]` and writing them to `q[0x56]`; a second set of taps
/// at `q[0x5F]` gives the output, which the adapted set replaces when the
/// adapted set does better.  With cfg bit 11, the decimated search runs
/// and may move the second window.  The result is `far` less the echo
/// estimate.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lec_wlec_sample_kernel(
    state: *mut u16,
    near: u16,
    far: u16,
    flag: u16,
    fir: u16,
) -> u16 {
    unsafe {
        let q = at::<u16>(*state.add(1));
        *q.add(0x5c) = near;
        *q.add(0x5b) = far;
        *q.add(0x5d) = fir;
        *q.add(0x41) = flag;
        *q.add(0x11) = flag;
        let pos = take_inputs(state, q, near, far);
        if *state.add(3) & 0x800 != 0 {
            search(state, q, pos);
        }
        // The positions of the sample: the second window's start, that of
        // the output filter's second window, and the next sample's.
        let ring = Far::of(state, q);
        let start = ring.up(pos, *q.add(0x4a));
        let start2 = ring.up(pos, *q.add(0x4b));
        *q.add(0x54) = ring.back(pos);
        track_levels(state, q, pos, start);
        let headroom = adapt(state, q, ring.base, pos, start);
        update_step(state, q, headroom);
        filter_output(state, q, ring.base, pos, start2)
    }
}

/// The inputs' DC filters (cfg bit 10): `far` to `q[7]`, `near` into the
/// far ring at the ring position.  The result is the position and the
/// filtered `near`.
#[inline(always)]
unsafe fn take_inputs(state: *mut u16, q: *mut u16, near: u16, far: u16) -> u16 {
    unsafe {
        let dc = Dc::of(state);
        let ring = Far::of(state, q);
        let x = high(dc_filter(near, q.add(0x1b), dc));
        let d = dc_filter(far, q.add(0x1c), dc);
        *q.add(7) = high(d);
        let pos = *q.add(0x54);
        *at::<u16>(pos) = x;
        // A pair of samples that one instruction reads from the ring's last
        // word takes the word behind the ring, which repeats the first word,
        // copied after the store of the new input.
        let behind = ring.base.wrapping_add(ring.last).wrapping_add(1);
        *at::<u16>(behind) = *at::<u16>(ring.base);
        pos
    }
}

/// The level of `v`, and `*kept` moved toward the level by `alpha`.
#[inline(always)]
unsafe fn track(v: u16, kept: *mut u16, alpha: u16) -> (i32, u16) {
    let level = log_level(magnitude(v));
    unsafe {
        let smoothed = smooth(level, *kept, alpha);
        *kept = smoothed;
        (level, smoothed)
    }
}

/// The levels of the emphasized samples `x` and `s` at the two windows'
/// starts, and of `far`, and the adaptation's state in `q[0x11]` when
/// `flag`, which `q[0x11]` holds, is 0.
#[inline(always)]
unsafe fn track_levels(state: *mut u16, q: *mut u16, pos: u16, start: u16) {
    unsafe {
        let st = |i: usize| *state.add(i);
        let dc = Dc::of(state);
        let alpha = st(0x10);
        let a2 = emphasis(i32::from(*at::<u16>(pos) as i16) << 16, q.add(0x1f), dc);
        let a1 = emphasis(i32::from(*at::<u16>(start) as i16) << 16, q.add(0x20), dc);
        let (_, l8) = track(high(a2), q.add(8), alpha);
        let (_, l9) = track(high(a1), q.add(9), alpha);
        let peak = (l8 as i16).max(l9 as i16);
        *q.add(0xa) = peak as u16;
        let (level, b) = track(*q.add(0x5b), q.add(0xb), alpha);
        *q.add(0x5e) = high(level);
        if *q.add(0x11) == 0 {
            let mut state = 0;
            if peak < add16(b, st(0xd)) {
                state = 8;
            }
            if peak < st(0xc) as i16 {
                state = 4;
            }
            if *q.add(0x5d) as i16 > 0 {
                state = 6;
            }
            *q.add(0x11) = state;
        }
    }
}

/// The two windows: adapt the taps and filter, into `q[0xE]`, and the
/// energies of the windows' samples, which move by one sample.  The
/// result is the normalizing shift of the energies' sum.
#[inline(always)]
unsafe fn adapt(state: *mut u16, q: *mut u16, base: u16, pos: u16, start: u16) -> i32 {
    unsafe {
        let ring = Far::at(base, q);
        let (len1, len2) = (*state.add(0x18), *state.add(0x19));
        let mu = *q.add(0x10) as i16;
        let (taps, out) = (*q.add(0x55), *q.add(0x56));
        *q.add(0x55) = out;
        let w = dsp::lms81_2_round(
            len1,
            at(taps),
            at(out),
            at(pos),
            len2,
            at(start),
            ring.samples(),
            mu,
        );
        *q.add(0xe) = w.y;
        if w.limited {
            *q.add(0xe) = stored_taps_sum(state, q, pos, start);
        }
        let energy = |v: u16| {
            let v = i32::from(v as i16 >> 4);
            2 * v * v
        };
        let d1 = energy(*at(pos)) - energy(w.behind[0]);
        // Without a second window, the sample behind it is the one at its
        // start, and the difference 0.
        let d2 = energy(*at(start)) - energy(w.behind[1]);
        let long = |i: usize| (*q.add(i).cast::<U32>()).0 as i32;
        let (s1, s2) = (long(0x57), long(0x59));
        // The stores keep bits 31..0 of the 40-bit sums.
        *q.add(0x57).cast::<U32>() = U32(s1.wrapping_add(d1) as u32);
        *q.add(0x59).cast::<U32>() = U32(s2.wrapping_add(d2) as u32);
        *q.add(0x1a) = *state.add(0xe);
        i32::from(dsp::exp_sum3(s1, s2, d1 + d2))
    }
}

/// The echo estimate of both windows from the stored taps: without a
/// limit, the sums are what the update multiplied.  The taps are at
/// `q[0x55]` now.
#[cold]
#[inline(never)]
unsafe fn stored_taps_sum(state: *mut u16, q: *mut u16, pos: u16, start: u16) -> u16 {
    unsafe {
        let (len1, len2) = (*state.add(0x18), *state.add(0x19));
        let (out, ring) = (*q.add(0x55), Far::of(state, q));
        let mut acc = window_sum(len1, pos, out, ring);
        if len2 != 0 {
            acc += window_sum(len2, start, out.wrapping_add(len1), ring);
        }
        round_lim(&acc)
    }
}

/// The echo estimate of a window from its stored taps: the doubled
/// products of `n` samples of the ring from `x` and the taps from `taps`.
/// A window whose update left 32 bits for a tap takes this sum, since
/// `dsp::lms81` multiplies by the update's high word before `lim`, which
/// gives such a tap the wrong sign.
#[inline(never)]
unsafe fn window_sum(n: u16, x: u16, taps: u16, ring: Far) -> i64 {
    let mut acc = 0i64;
    unsafe {
        dsp::dot2_ring(&mut acc, n >> 1, at(x), ring.samples(), at(taps));
        if n & 1 != 0 {
            let last = *at::<u16>(ring.up(x, n - 1));
            acc += 2 * i64::from(mul(last, *at(taps.wrapping_add(n - 1))));
        }
    }
    acc
}

/// The step for the next sample, `q[0x10]`: the error times the gain over
/// the energy.  While the adaptation runs, the gain triples when the
/// smoothed levels of the error's power differ.
#[inline(always)]
unsafe fn update_step(state: *mut u16, q: *mut u16, headroom: i32) {
    unsafe {
        let st = |i: usize| *state.add(i);
        let y = *q.add(0xe);
        let error = (*q.add(7)).wrapping_sub(y);
        let adapting = *q.add(0x11) == 0;
        let mut gain = match adapting {
            true => i32::from(st(0x11) as i16),
            false => 0,
        };
        if st(3) & 0x200 == 0 && adapting {
            // The doubled square in 40 bits, shifted by `-1 - q[0x22]`, is the
            // square shifted by `-q[0x22]`, also where `shifta` limits the
            // count's low seven bits to 40.
            let square = i32::from(error as i16) * i32::from(error as i16);
            let power = shift_sat(square, -i32::from(*q.add(0x22) as i16));
            // The sum with the doubled product saturates to 32 bits.
            let t = mul(y, error);
            let a4 = power.saturating_add(t).saturating_add(t) >> 6;
            let level = log_level(magnitude(high(shift_sat(a4, headroom))));
            let fast = smooth(level, *q.add(0x18), st(0x14));
            let slow = smooth(level, *q.add(0x19), st(0x15));
            *q.add(0x18) = fast;
            *q.add(0x19) = slow;
            if i32::from(magnitude(sub16(fast, slow)) as i16) > i32::from(st(0x16) as i16) {
                // The tripled gain saturates to 16 bits: the low word of a gain
                // above 0x2AAA would turn the step's sign.
                gain = i32::from(sat16(3 * gain));
                *q.add(0x1a) = add16(*q.add(0x1a), st(0xf)) as u16;
            }
        }
        let step = shift_sat(mul(error, gain as u16) >> 6, headroom);
        *q.add(0x10) = high(step.wrapping_add(0x8000));
    }
}

/// The output filter, with the taps at `q[0x5F]`, the result, and the echo
/// return losses of both filters, smoothed; the filters swap when the
/// adapted one does better.
#[inline(always)]
unsafe fn filter_output(state: *mut u16, q: *mut u16, base: u16, pos: u16, start: u16) -> u16 {
    unsafe {
        let ring = Far::at(base, q);
        let st = |i: usize| *state.add(i);
        let (len1, len2) = (st(0x18), st(0x19));
        // The second window's taps follow the first's.
        let fore = *q.add(0x5f);
        let pairs1 = (len1 as i16 >> 1) as u16;
        let pairs2 = (len2 as i16 >> 1) as u16;
        let first = *at::<u16>(start);
        *q.add(0x4e) = if len2 != 0 { first } else { 0 };
        let samples = ring.samples();
        let y = dsp::dot2_ring2_round(pairs1, at(pos), pairs2, at(start), samples, at(fore));
        let dc = Dc::of(state);
        let b = emphasis(i32::from(y as i16) << 16, q.add(0x1d), dc);
        let a = emphasis(i32::from(*q.add(0xe) as i16) << 16, q.add(0x1e), dc);
        let far = *q.add(0x5b);
        let e2 = sub16(far, high(b));
        let e1 = sub16(far, high(a));
        *q.add(7) = e2;
        let (level2, _) = track(e2, q.add(0xc), st(0x10));
        let level1 = log_level(magnitude(e1));
        let loss = |level: i32| shl_sat(i32::from(*q.add(0x5e) as i16) - (level >> 16), 16);
        let erl2 = smooth(loss(level2), *q.add(0x14), st(0x12));
        let mut erl1 = smooth(loss(level1), *q.add(0x15), st(0x12));
        *q.add(0x14) = erl2;
        *q.add(0x15) = erl1;
        let gap = shl_sat(i32::from(erl1 as i16) - i32::from(erl2 as i16), 16);
        let mut gap = smooth(gap, *q.add(0x16), st(0x13));
        *q.add(0x16) = gap;
        let count = *q.add(0x17) as i16;
        if count > 0 {
            *q.add(0x17) = (count - 1) as u16;
            (erl1, gap) = (0, 0);
        }
        if *q.add(0x11) as i16 > 0 {
            (erl1, gap) = (0, 0);
        }
        *q.add(0x12) = 0;
        let better = i32::from(*q.add(0x13) as i16) - i32::from(erl1 as i16);
        if better <= 0 || i32::from(*q.add(0x1a) as i16) - i32::from(gap as i16) <= 0 {
            *q.add(0x14) = erl1;
            *q.add(0x13) = erl1;
            *q.add(0x12) = 1;
            *q.add(0x56) = *q.add(0x5f);
            *q.add(0x5f) = *q.add(0x55);
            *q.add(0x4b) = *q.add(0x4a);
        }
        let level = *q.add(0xb);
        let count = q.add(0xd);
        *count = match add16(level, 0x800) < *q.add(0xc) as i16 && (level as i16) >= 0x2a00 {
            true => add16(*count, 1) as u16,
            false => 0,
        };
        e2
    }
}

/// The decimated search of the window-based canceller, with cfg bit 11:
/// both signals go through two filters into a decimated pair every
/// sample, and every fourth sample the search filter runs, every fourth
/// sample after that its update, and then the far window may move.
#[inline(always)]
unsafe fn search(state: *mut u16, q: *mut u16, pos: u16) {
    unsafe {
        // The history of the far ring's input `q[7]`, 70 words from `p[3]`.
        let base = *at::<u16>(*state).add(3);
        let newest = *q.add(0x61);
        *at::<u16>(newest) = *q.add(7);
        *q.add(0x61) = match newest == base {
            true => newest.wrapping_add(0x45),
            false => newest.wrapping_sub(1),
        };
        if *q.add(0x3a) == 0 {
            search_filter(state, q, pos, newest);
        }
        let due = *q.add(0x3a);
        *q.add(0x3a) = due.wrapping_sub(1) & 3;
        if due == 3 {
            search_update(state, q);
        }
    }
}

/// Two filters of 70 taps on each signal, the history from `newest` and
/// the far ring from `pos`, and an oscillator, which turns both down in
/// frequency into the search filter's input; then the search filter.
#[inline(never)]
unsafe fn search_filter(state: *mut u16, q: *mut u16, pos: u16, newest: u16) {
    unsafe {
        let coefs = at::<u16>(0x9e42);
        let ring6 = dsp::Ring {
            first: at(*at::<u16>(*state).add(3)),
            last: 0x45,
        };
        let (d0, d1) = dsp::poly2_round(0x46, at(newest), ring6, coefs);
        let samples = Far::of(state, q).samples();
        let (x0, x1) = dsp::poly2_round(0x46, at(pos), samples, coefs);
        let (c, s) = (0x9872u16 as i16, 0xb4c3u16);
        let (re, im) = (*q.add(0x50), *q.add(0x51));
        // The rounded sums of `re * c - im * s` and `re * s + im * c`,
        // whose first doubled product 32 bits hold, since `s` is not
        // -0x8000.
        *q.add(0x50) = dsp::macr_sat(2 * mul(im, s.wrapping_neg()), re as i16, c) as u16;
        *q.add(0x51) = dsp::macr_sat(2 * mul(re, s), im as i16, c) as u16;
        let (re, im) = (*q.add(0x50), *q.add(0x51));
        // Only two products of -0x8000 squared leave 32 bits, which the
        // saturated sum rounds to 0x7FFF.
        let mix = |f0: u16, f1: u16| frac(mul(im, f1).saturating_add(mul(re, f0)));
        *q.add(0x3b) = mix(x0, x1);
        *q.add(0x3c) = mix(d0, d1);
        lec_wlec_search_error_and_levels(state, q);
    }
}

/// The search filter's update, and the far window's move when the
/// search's gain `q[0x44]` reaches `state[0x38]`.
#[inline(never)]
unsafe fn search_update(state: *mut u16, q: *mut u16) {
    unsafe {
        lec_wlec_search_update_peak(state, q);
        if (*q.add(0x44) as i16) >= *state.add(0x38) as i16 {
            lec_wlec_move_far_window(state, q, *q.add(0x63));
        }
    }
}
