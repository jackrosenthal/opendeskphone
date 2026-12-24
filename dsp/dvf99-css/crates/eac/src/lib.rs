//! The Edge B's acoustic echo canceller: stock's CSS echo canceller (DSP
//! Group's EAC) ported operation by operation, so that the output matches
//! stock's sample for sample.  A canceller takes 10 ms blocks of the
//! microphone and of the far end (the loudspeaker's reference) and gives a
//! block of the microphone with the echo removed.
//!
//! The output lags the microphone by the post-filter's overlap: 48 samples
//! at 8 kHz and 96 at 16 kHz, unless the mode turns the post-filter off.

#![no_std]

mod dsp;
mod fft;
mod frame;
mod highpass;
mod nlms;
mod params;
mod post;
mod spdet;
mod spectra;
mod tables;

use frame::Frame;
pub use highpass::HighPass;
use nlms::Nlms;
use post::Post;
use spectra::{Geometry, Spectra};

pub use params::{
    Error, GAMMA_E_FACT_LEN, MAX_BG_TAPS, MAX_DELAY, MAX_TAPS, PARAMS_WORDS, Params, Profile,
};

/// Stock's mode bits.
pub mod mode {
    /// Speech detection and the adaptive filter.
    pub const NLMS: u16 = 0x0001;
    /// Residual echo suppression.
    pub const ECHO_SUPPRESSION: u16 = 0x0002;
    /// Noise suppression.
    pub const NOISE_SUPPRESSION: u16 = 0x0004;
    /// Comfort noise.
    pub const COMFORT_NOISE: u16 = 0x0008;
    /// The nonlinear echo estimate of a loud far end.
    pub const NONLINEAR_ESTIMATE: u16 = 0x0010;
    /// The nonlinear attenuation rules.
    pub const NONLINEAR_ATTENUATION: u16 = 0x0020;
    /// The background filter, which detects echo path changes.
    pub const BACKGROUND: u16 = 0x0080;
    /// The noise floor updates whatever the speech detectors say.
    pub const NFE_UNGATED: u16 = 0x8000;
    /// The bits the canceller implements.
    pub const SUPPORTED: u16 = 0x80bf;

    /// Stock's "On".
    pub const ON: u16 = 0x8f;
    /// Stock's "Non-linear".
    pub const NONLINEAR: u16 = 0xaf;
}

/// Stock's status bits, per block.
pub mod status {
    pub const FAR_END: u16 = 0x001;
    pub const MIC_ACTIVE: u16 = 0x002;
    pub const FAR_END_LOUD: u16 = 0x004;
    pub const NONLINEAR_ATTENUATION: u16 = 0x008;
    pub const NEAR_END: u16 = 0x010;
    pub const FAR_END_ONSET: u16 = 0x020;
    pub const PATH_CHANGE: u16 = 0x040;
    pub const NOISE_FLOOR_UPDATE: u16 = 0x080;
    pub const IMD_ATTENUATION: u16 = 0x100;
}

/// The most samples a block.
pub const MAX_BLOCK: usize = 160;

/// What a block did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// [`status`] bits.
    pub status: u16,
    /// Stock's loudspeaker gain for loss balancing, Q15.
    pub gain_lsp: i16,
    /// The microphone's excess over echo and noise, Q5.
    pub mic_snr: i16,
    /// The echo return loss enhancement, microphone over output power on
    /// blocks of far end alone, smoothed, in Q8 dB.
    pub erle: i32,
}

/// One canceller.
pub struct Eac {
    geom: Geometry,
    mode: u16,
    params: Params,
    status: u16,
    gain_lsp: i16,
    mic_snr: i16,
    /// Stock's internal_0070: the speech detectors' status this block.
    x70: i16,
    nlms: Nlms,
    frame: Frame,
    post: Post,
    sp: Spectra,
    erle: Erle,
}

impl Default for Eac {
    fn default() -> Eac {
        Eac::new()
    }
}

impl Eac {
    pub const fn new() -> Eac {
        Eac {
            geom: Geometry::ZERO,
            mode: 0,
            params: Params::ZERO,
            status: 0,
            gain_lsp: 0,
            mic_snr: 0,
            x70: 0,
            nlms: Nlms::new(),
            frame: Frame::new(),
            post: Post::new(),
            sp: Spectra::new(),
            erle: Erle::new(),
        }
    }

    /// Starts over at `rate` (8000 or 16000) with `mode` ([`mode`] bits)
    /// and `params`, as stock's `EAC_reset` does on a path change.
    pub fn reset(&mut self, rate: u32, mode: u16, params: &Params) -> Result<(), Error> {
        let b = match rate {
            8000 => 80,
            16000 => 160,
            _ => return Err(Error::Rate),
        };
        if mode & !mode::SUPPORTED != 0 {
            return Err(Error::Mode);
        }
        params.validate()?;
        self.geom = Geometry::new(b);
        self.mode = mode;
        self.params = *params;
        self.status = 0;
        self.gain_lsp = 0;
        self.mic_snr = 0;
        self.x70 = 0;
        self.nlms.reset(b, params);
        self.frame.reset();
        self.post.reset(self.geom, mode, params);
        self.erle = Erle::new();
        Ok(())
    }

    /// Samples a block: 80 at 8 kHz, 160 at 16 kHz.
    pub fn block(&self) -> usize {
        self.geom.b
    }

    /// Cancels the echo of `far` in `mic` into `out`, each of
    /// [`Eac::block`] samples.  Stock's `EAC_calc` and `eac_frame`.
    pub fn process(&mut self, mic: &[i16], far: &[i16], out: &mut [i16]) -> Report {
        let (g, mode, p) = (self.geom, self.mode, &self.params);
        let (mic, far, out) = (&mic[..g.b], &far[..g.b], &mut out[..g.b]);
        self.nlms.load(mic, far);
        self.frame.input(self.nlms.mic(), g);
        if mode & (mode::ECHO_SUPPRESSION | mode::NOISE_SUPPRESSION) != 0 {
            self.post.gate(
                self.nlms.mic(),
                &mut self.status,
                &mut self.mic_snr,
                mode,
                p,
            );
        }
        self.nlms.adapt(&mut self.status, &mut self.x70, mode, p);
        self.post.hangover(&mut self.status, p);
        if mode & (mode::ECHO_SUPPRESSION | mode::NOISE_SUPPRESSION) == 0 {
            out.copy_from_slice(self.nlms.error());
            self.gain_lsp = 0x7fff;
        } else {
            self.frame.analyze(self.nlms.error(), &mut self.sp, g);
            self.post.suppress(
                &mut self.sp,
                &mut self.status,
                self.x70,
                &mut self.mic_snr,
                mode,
                p,
                g,
            );
            self.frame.synthesize(&mut self.sp, out, g);
            self.gain_lsp = self.post.gain_lsp(mode, p, g);
        }
        let far_alone = mode & mode::NLMS != 0
            && self.x70 as u16 & status::FAR_END != 0
            && self.status & status::NEAR_END == 0;
        Report {
            status: self.status,
            gain_lsp: self.gain_lsp,
            mic_snr: self.mic_snr,
            erle: self.erle.update(far_alone, mic, out),
        }
    }

    /// The adaptive filter's error for the last block, for comparison with
    /// stock's.
    #[doc(hidden)]
    pub fn nlms_error(&self) -> &[i16] {
        self.nlms.error()
    }
}

/// Smoothed powers of the microphone and the output on blocks of far end
/// alone.
struct Erle {
    mic: u64,
    out: u64,
}

impl Erle {
    const fn new() -> Erle {
        Erle { mic: 0, out: 0 }
    }

    /// Q8 dB.
    fn update(&mut self, far_alone: bool, mic: &[i16], out: &[i16]) -> i32 {
        if far_alone {
            let power = |x: &[i16]| {
                x.iter()
                    .map(|&s| (i32::from(s) * i32::from(s)) as u64)
                    .sum()
            };
            let (m, o): (u64, u64) = (power(mic), power(out));
            self.mic = self.mic - (self.mic >> 3) + (m >> 3);
            self.out = self.out - (self.out >> 3) + (o >> 3);
        }
        if self.mic == 0 {
            return 0;
        }
        // 10 log10(2) in Q8.
        (log2_q8(self.mic) - log2_q8(self.out.max(1))) * 771 / 256
    }
}

/// log2 in Q8, of a nonzero `x`.
fn log2_q8(x: u64) -> i32 {
    let e = 63 - x.leading_zeros() as i32;
    // The mantissa in [1, 2), Q30.
    let mut m = if e >= 30 {
        x >> (e - 30)
    } else {
        x << (30 - e)
    };
    let mut frac = 0;
    for _ in 0..8 {
        m = (m * m) >> 30;
        frac <<= 1;
        if m >= 2 << 30 {
            m >>= 1;
            frac |= 1;
        }
    }
    e << 8 | frac
}

#[cfg(test)]
mod tests {
    use super::log2_q8;

    #[test]
    fn log2_is_exact_on_powers_and_close_between() {
        assert_eq!(log2_q8(1), 0);
        assert_eq!(log2_q8(1 << 40), 40 << 8);
        // log2(10) = 3.3219.
        assert!((log2_q8(10) - 850).abs() <= 1);
        assert!((log2_q8(u64::MAX) - (64 << 8)).abs() <= 1);
    }
}
