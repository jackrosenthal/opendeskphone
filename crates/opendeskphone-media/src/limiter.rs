// SPDX-License-Identifier: GPL-2.0-or-later
//! A receive gain above 0 dB without clipping: a peak limiter that turns the
//! gain down ahead of a loud passage and back up after the passage, so that
//! waveforms keep their shape.

use crate::bands::WB;

/// Samples per step of the gain, and the limiter's delay: 1 ms.
const STEP: usize = 16;
const CEILING: i32 = i16::MAX as i32;
/// Q15.
const UNITY: i32 = 1 << 15;
/// Steps for which a reduced gain stays: more than the period of a low voice.
const HOLD: u32 = 15;
/// The gain's return to unity: a time constant of 2^6 steps.
const RELEASE_SHIFT: u32 = 6;

pub(crate) struct Limiter {
    /// The last step's input, with the receive gain, which is played next.
    held: [i32; STEP],
    /// The highest gain at which `held` fits.
    held_fit: i32,
    gain: i32,
    hold: u32,
}

impl Limiter {
    pub(crate) const fn new() -> Limiter {
        Limiter {
            held: [0; STEP],
            held_fit: UNITY,
            gain: UNITY,
            hold: 0,
        }
    }

    /// Applies a gain in Q12, as [`crate::bands::scale`] does, and delays the
    /// samples by 1 ms.
    pub(crate) fn scale(&mut self, pcm: &mut [i16; WB], gain_q12: i32) {
        for step in pcm.as_chunks_mut::<STEP>().0 {
            let next = step.map(|s| (i32::from(s) * gain_q12) >> 12);
            let peak = next.iter().fold(0, |peak, s| s.abs().max(peak));
            let next_fit = if peak > CEILING {
                CEILING * UNITY / peak
            } else {
                UNITY
            };
            // The gain runs from `from` to `to` over `held`.  Both ends fit
            // `held`, and `to` fits `next`, where the following run starts.
            let from = self.gain;
            let fit = self.held_fit.min(next_fit);
            let to = if fit <= from {
                self.hold = HOLD;
                fit
            } else if self.hold > 0 {
                self.hold -= 1;
                from
            } else {
                (from + ((UNITY - from) >> RELEASE_SHIFT) + 1).min(fit)
            };
            if from == UNITY && to == UNITY {
                *step = self.held.map(|s| s as i16);
            } else {
                for (i, (out, s)) in (1..).zip(step.iter_mut().zip(self.held)) {
                    let gain = from + (to - from) * i / STEP as i32;
                    *out = ((i64::from(s) * i64::from(gain)) >> 15) as i16;
                }
            }
            self.held = next;
            self.held_fit = next_fit;
            self.gain = to;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::{PI, TAU};

    /// +9 dB.
    const GAIN: f64 = 2.8184;
    const GAIN_Q12: i32 = 11_544;

    /// `signal` through the limiter, without the delay.
    fn limited(signal: &[f64]) -> Vec<f64> {
        let mut limiter = Limiter::new();
        let mut out = Vec::new();
        for block in signal.as_chunks::<WB>().0 {
            let mut pcm = block.map(|s| s as i16);
            limiter.scale(&mut pcm, GAIN_Q12);
            out.extend(pcm.map(f64::from));
        }
        out.drain(..STEP);
        out
    }

    fn sine(hz: f64, amplitude: f64, blocks: usize) -> Vec<f64> {
        (0..blocks * WB)
            .map(|n| amplitude * (n as f64 * TAU * hz / 16_000.0).sin())
            .collect()
    }

    fn peak(x: &[f64]) -> f64 {
        x.iter().fold(0.0, |p, s| s.abs().max(p))
    }

    /// The level of `out` over `signal`, as a factor, and how far the rest of
    /// `out`, which is not `signal` at that level, is below `out`, in dB.
    fn compare(signal: &[f64], out: &[f64]) -> (f64, f64) {
        let dot = |a: &[f64], b: &[f64]| a.iter().zip(b).map(|(a, b)| a * b).sum::<f64>();
        let level = dot(signal, out) / dot(signal, signal);
        let rest: f64 = signal
            .iter()
            .zip(out)
            .map(|(s, o)| (o - level * s).powi(2))
            .sum();
        (level, 10.0 * (dot(out, out) / rest).log10())
    }

    /// Syllables of 200 ms and pauses of 100 ms: a voice of 110 Hz with two
    /// formants, at a peak of `amplitude`.
    fn speech(amplitude: f64, syllables: usize) -> Vec<f64> {
        let voice: Vec<f64> = (0..syllables * 30 * WB)
            .map(|n| {
                let t = n as f64 / 16_000.0;
                let since_pulse = (t * 110.0).fract() / 110.0;
                let formant = |hz: f64, decay: f64| {
                    (-since_pulse * decay).exp() * (TAU * hz * since_pulse).sin()
                };
                let envelope = ((t % 0.3 / 0.2).min(1.0) * PI).sin();
                envelope * (formant(600.0, 300.0) + 0.5 * formant(1700.0, 500.0))
            })
            .collect();
        let scale = amplitude / peak(&voice);
        voice.iter().map(|s| s * scale).collect()
    }

    #[test]
    fn what_fits_only_gets_the_gain() {
        // The dial tone's peak, and about the highest that fits.
        for amplitude in [10_190.0, 11_620.0] {
            let signal = sine(440.0, amplitude, 50);
            for (s, o) in signal.iter().zip(limited(&signal)) {
                assert!((s.trunc() * GAIN - o).abs() < 3.0, "{o} for {s}");
            }
        }
    }

    #[test]
    fn a_tone_above_full_scale_stays_a_sine() {
        for hz in [100.0, 440.0, 1000.0, 3000.0] {
            let signal = sine(hz, 32_767.0, 100);
            let out = limited(&signal);
            assert!(peak(&out) <= 32_767.0);
            let settled = 50 * WB..99 * WB;
            let (level, clean) = compare(&signal[settled.clone()], &out[settled]);
            println!("{hz} Hz: level {level:.3}, distortion -{clean:.1} dB");
            assert!(level > 0.97, "{hz} Hz: {level}");
            assert!(clean > 45.0, "{hz} Hz: {clean} dB");
        }
    }

    #[test]
    fn loud_speech_keeps_its_shape_and_soft_speech_its_gain() {
        let mut signal = speech(32_767.0, 5);
        let loud = signal.len();
        signal.extend(speech(5000.0, 5));
        let out = limited(&signal);
        assert!(peak(&out) <= 32_767.0);
        let clipped: Vec<f64> = signal
            .iter()
            .map(|s| (s * GAIN).clamp(-32_768.0, 32_767.0))
            .collect();
        // The mean over the loud syllables' windows of 5 ms, in which the
        // gain hardly moves.
        let distortion = |out: &[f64]| {
            let windows: Vec<f64> = signal[..loud]
                .chunks(WB / 2)
                .zip(out.chunks(WB / 2))
                .filter(|(s, _)| peak(s) > 32_767.0 / GAIN)
                .map(|(s, o)| 10f64.powf(-compare(s, o).1 / 10.0))
                .collect();
            10.0 * (windows.iter().sum::<f64>() / windows.len() as f64).log10()
        };
        let (limited, clipped) = (distortion(&out), distortion(&clipped));
        println!("distortion: limited {limited:.1} dB, clipped {clipped:.1} dB");
        assert!(limited < -25.0 && limited < clipped - 10.0);
        let after = loud + 60 * WB..out.len();
        let (level, _) = compare(&signal[after.clone()], &out[after]);
        assert!((level / GAIN - 1.0).abs() < 0.02, "{level}");
    }
}
