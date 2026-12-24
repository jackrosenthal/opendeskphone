//! The DC-blocking high-pass for the audio ahead of the echo canceller: a second-order
//! Butterworth biquad with its -3 dB corner at 145 Hz, the lower edge of
//! the pass band of the stock firmware's band-pass on the microphone and
//! the reference (`EEQ_H` and `EEQ_G`).  The microphone and the reference
//! take the same filter, so the echo path the canceller sees keeps its
//! shape.

const CORNER_HZ: f64 = 145.0;

/// Direct form I, with the output's state in Q14 so that the filter
/// stays accurate at low frequencies.
#[derive(Clone, Copy)]
pub struct HighPass {
    /// b0, b1, b2, a1, a2, normalized by a0, Q30.
    k: [i32; 5],
    x: [i32; 2],
    y: [i32; 2],
}

const K8000: [i32; 5] = coefficients(8000.0);
const K16000: [i32; 5] = coefficients(16000.0);

impl HighPass {
    /// `rate` is 8000 or 16000.
    pub const fn new(rate: u32) -> HighPass {
        HighPass {
            k: if rate == 8000 { K8000 } else { K16000 },
            x: [0; 2],
            y: [0; 2],
        }
    }

    pub fn filter(&mut self, x: i16) -> i16 {
        let [b0, b1, b2, a1, a2] = self.k.map(i64::from);
        let x0 = i64::from(x);
        let [x1, x2] = self.x.map(i64::from);
        let [y1, y2] = self.y.map(i64::from);
        let acc = ((b0 * x0 + b1 * x1 + b2 * x2) << 14) - a1 * y1 - a2 * y2;
        let y = ((acc + (1 << 29)) >> 30).clamp(i32::MIN.into(), i32::MAX.into()) as i32;
        self.x = [x.into(), self.x[0]];
        self.y = [y, self.y[0]];
        ((y + (1 << 13)) >> 14).clamp(i16::MIN.into(), i16::MAX.into()) as i16
    }
}

/// The bilinear transform's coefficients (the Audio EQ Cookbook's
/// high-pass, Q = 1/sqrt(2)) at `rate` samples a second.
const fn coefficients(rate: f64) -> [i32; 5] {
    let w = 2.0 * core::f64::consts::PI * CORNER_HZ / rate;
    let (sin, cos) = sin_cos(w);
    let alpha = sin / core::f64::consts::SQRT_2;
    let a0 = 1.0 + alpha;
    let b0 = (1.0 + cos) / 2.0 / a0;
    [
        q30(b0),
        q30(-2.0 * b0),
        q30(b0),
        q30(-2.0 * cos / a0),
        q30((1.0 - alpha) / a0),
    ]
}

/// Taylor series, for the small angles of [`coefficients`].
const fn sin_cos(w: f64) -> (f64, f64) {
    let (mut sin, mut cos) = (0.0, 0.0);
    // w^n / n!
    let mut term = 1.0;
    let mut n = 0;
    while n < 24 {
        let t = if n % 4 < 2 { term } else { -term };
        if n % 2 == 0 {
            cos += t;
        } else {
            sin += t;
        }
        n += 1;
        term *= w / n as f64;
    }
    (sin, cos)
}

const fn q30(v: f64) -> i32 {
    let s = v * (1u32 << 30) as f64;
    (if s < 0.0 { s - 0.5 } else { s + 0.5 }) as i32
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use std::vec::Vec;

    /// The output's power over its input's, in dB, for a tone at `hz`
    /// after the filter settles.
    fn gain(rate: u32, hz: f64) -> f64 {
        let mut f = HighPass::new(rate);
        let tone: Vec<i16> = (0..rate as usize)
            .map(|n| {
                let t = 2.0 * std::f64::consts::PI * hz * n as f64 / f64::from(rate);
                (16000.0 * t.sin()).round() as i16
            })
            .collect();
        let out: Vec<i16> = tone.iter().map(|&x| f.filter(x)).collect();
        let power = |x: &[i16]| x.iter().map(|&s| f64::from(s).powi(2)).sum::<f64>();
        let half = tone.len() / 2;
        10.0 * (power(&out[half..]) / power(&tone[half..])).log10()
    }

    #[test]
    fn passes_speech_and_blocks_hum() {
        for rate in [8000, 16000] {
            assert!((gain(rate, CORNER_HZ) + 3.01).abs() < 0.1, "{rate}");
            assert!(gain(rate, 1000.0).abs() < 0.05, "{rate}");
            assert!(gain(rate, 50.0) < -18.0, "{rate}");
        }
    }

    #[test]
    fn removes_dc() {
        for rate in [8000, 16000] {
            let mut f = HighPass::new(rate);
            let out: Vec<i16> = (0..rate / 10).map(|_| f.filter(-20000)).collect();
            assert!(out[out.len() - 100..].iter().all(|&y| y == 0), "{rate}");
        }
    }
}
