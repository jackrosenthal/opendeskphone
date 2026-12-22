//! The post-filter's analysis and synthesis: stock's framing in
//! `eac_frame`, around the FFTs.

use crate::dsp::sat16;
use crate::fft;
use crate::spectra::{Geometry, MAX_M, Spectra};
use crate::tables::{WINDOW_64, WINDOW_128};

/// The longest overlap.
const MAX_D: usize = 96;

pub(crate) struct Frame {
    /// Stock's `fft_buffer`: the frame to analyze, then the inverse FFT's
    /// output.
    buf: [i32; MAX_M],
    /// Stock's `z_history_ptr`: the mic's last D samples.
    z_history: [i16; MAX_D],
    /// Stock's `r_history_ptr`: the error's last D samples.
    r_history: [i16; MAX_D],
    /// Stock's `out_history_ptr`: the last inverse FFT's D samples after
    /// its block, for the next block's overlap.
    out_history: [i32; MAX_D],
}

impl Frame {
    pub const fn new() -> Frame {
        Frame {
            buf: [0; MAX_M],
            z_history: [0; MAX_D],
            r_history: [0; MAX_D],
            out_history: [0; MAX_D],
        }
    }

    pub fn reset(&mut self) {
        *self = Frame::new();
    }

    /// Frames the mic's block `mic` for [`Frame::analyze`].
    pub fn input(&mut self, mic: &[i16], g: Geometry) {
        history(mic, &mut self.z_history, &mut self.buf, g);
    }

    /// The spectra of the framed mic and of the error's block `error`,
    /// their difference, and the three magnitudes.
    pub fn analyze(&mut self, error: &[i16], sp: &mut Spectra, g: Geometry) {
        forward(&mut self.buf, &mut sp.z, g);
        history(error, &mut self.r_history, &mut self.buf, g);
        forward(&mut self.buf, &mut sp.r, g);
        for ((y, z), r) in sp.y[..g.m].iter_mut().zip(&sp.z).zip(&sp.r) {
            *y = z.wrapping_sub(*r);
        }
        magnitudes(&sp.z, &mut sp.zm, g);
        magnitudes(&sp.r, &mut sp.rm, g);
        magnitudes(&sp.y, &mut sp.ym, g);
    }

    /// The block `out` of the inverse of `sp.r`, overlap-added; clobbers
    /// `sp.r`.
    pub fn synthesize(&mut self, sp: &mut Spectra, out: &mut [i16], g: Geometry) {
        for r in &mut sp.r[..g.m] {
            *r <<= 4;
        }
        if g.m == 128 {
            fft::inverse_128(first(&mut sp.r), first(&mut self.buf));
        } else {
            fft::inverse_256(&mut sp.r, &mut self.buf);
            for x in &mut self.buf {
                *x >>= 7;
            }
        }
        overlap(&self.buf, &mut self.out_history, out, g);
    }
}

fn first<const N: usize>(x: &mut [i32; MAX_M]) -> &mut [i32; N] {
    x.first_chunk_mut().unwrap()
}

/// Stock's `eac_make_input_history`: the frame of D history samples and
/// the B new ones `x`; the history becomes the last D of `x`.
fn history(x: &[i16], h: &mut [i16; MAX_D], frame: &mut [i32; MAX_M], g: Geometry) {
    let (old, new) = frame[..g.m].split_at_mut(g.d);
    for (f, &h) in old.iter_mut().zip(&h[..g.d]) {
        *f = i32::from(h);
    }
    for (f, &x) in new.iter_mut().zip(&x[..g.b]) {
        *f = i32::from(x);
    }
    h[..g.d].copy_from_slice(&x[g.b - g.d..g.b]);
}

/// Stock's `eac_apply_window`, the result shifted left `SHIFT` bits.
fn window<const SHIFT: u32>(frame: &mut [i32; MAX_M], g: Geometry) {
    let w: &[i16] = if g.m == 128 { &WINDOW_64 } else { &WINDOW_128 };
    let (lo, hi) = frame[..g.m].split_at_mut(g.m / 2);
    for (x, &w) in lo
        .iter_mut()
        .zip(w)
        .chain(hi.iter_mut().zip(w.iter().rev()))
    {
        // SMULBB: the frame's low halfword.
        *x = ((i32::from(*x as i16) * i32::from(w) + 0x4000) >> 15) << SHIFT;
    }
}

/// The window and FFT of `eac_frame`, with its shifts: the input left 8
/// bits, the spectrum right 8.
fn forward(frame: &mut [i32; MAX_M], spectrum: &mut [i32; MAX_M], g: Geometry) {
    window::<8>(frame, g);
    if g.m == 128 {
        fft::forward_128(first(frame), first(spectrum));
    } else {
        fft::forward_256(frame, spectrum);
    }
    for x in &mut spectrum[..g.m] {
        *x >>= 8;
    }
}

/// Stock's `eac_abs_apr`: |x| ≈ (31 max + 12 min) / 32 of each bin of the
/// packed spectrum `x`.
fn magnitudes(x: &[i32; MAX_M], mag: &mut [i32], g: Geometry) {
    let half = g.m / 2;
    mag[0] = x[0].wrapping_abs();
    mag[half] = x[1].wrapping_abs();
    for (m, c) in mag[1..half].iter_mut().zip(x[2..g.m].as_chunks::<2>().0) {
        let (a, b) = (c[0].wrapping_abs(), c[1].wrapping_abs());
        let (max, min) = if a <= b { (b, a) } else { (a, b) };
        *m = max.wrapping_mul(31).wrapping_add(min.wrapping_mul(12)) >> 5;
    }
}

/// Stock's `eac_output_overlap`: the block `out` from the inverse FFT's
/// samples `y` and the last frame's tail `h`, which becomes this frame's.
fn overlap(y: &[i32; MAX_M], h: &mut [i32; MAX_D], out: &mut [i16], g: Geometry) {
    let round = |x: i32| sat16(x.wrapping_add(8) >> 4);
    let (out_old, out_new) = out[..g.b].split_at_mut(g.d);
    for ((o, &y), &h) in out_old.iter_mut().zip(y).zip(&h[..g.d]) {
        *o = round(y.wrapping_add(h));
    }
    for (o, &y) in out_new.iter_mut().zip(&y[g.d..]) {
        *o = round(y);
    }
    h[..g.d].copy_from_slice(&y[g.b..g.m]);
}

#[cfg(test)]
mod tests;
