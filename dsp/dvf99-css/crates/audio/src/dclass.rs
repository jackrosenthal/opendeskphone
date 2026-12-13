//! The digital class-D modulator (DCLASS) that drives the loudspeaker.
//!
//! The block takes 16-bit samples through a FIFO, inserts zeros to raise the
//! rate to [`params::FILTER_RATE`], filters with four biquads, holds each
//! result to the modulator clock, and modulates.  The biquads remove the
//! images that zero insertion leaves at multiples of the input rate; their
//! coefficients are an order 8 Chebyshev type II lowpass that build.rs
//! designs (`params.rs` holds the specification).

#[path = "dclass/params.rs"]
pub mod params;

include!(concat!(env!("OUT_DIR"), "/dclass.rs"));

/// FIFO entries.
pub const FIFO_DEPTH: usize = 16;

/// Control register fields.
pub mod ctrl {
    pub const ENABLE: u32 = 1 << 0;
    pub const ZI_RATIO_SHIFT: u32 = 8;
    pub const UPS_RATIO_SHIFT: u32 = 14;
    /// Set on chips of revision 2 and later.
    pub const REVISION2: u32 = 1 << 22;
}

/// Mode register fields.
pub mod mode {
    pub const DITHER2_SHIFT: u32 = 4;
    pub const MOD_LIM_SHIFT: u32 = 8;
}

/// Hold factor from [`params::FILTER_RATE`] to [`params::CLOCK`].
const UPS_RATIO: u32 = params::CLOCK / params::FILTER_RATE;
/// Modulation limit in 128ths: about 94 %, which keeps a minimum pulse for
/// the output stage.
const MOD_LIM: u32 = 120;
/// Second-stage dither, against idle tones.
const DITHER2: u32 = 3;

const _: () = assert!(UPS_RATIO * params::FILTER_RATE == params::CLOCK && UPS_RATIO <= 0xff);

/// The register values for one input rate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Config {
    /// Control register, without [`ctrl::ENABLE`] and [`ctrl::REVISION2`].
    pub ctrl: u32,
    pub mode: u32,
    /// Biquads `[b0, b1, b2, a1, a2]`, first to last, for
    /// `y = b0 x + b1 x' + b2 x'' + a1 y' + a2 y''`.
    pub coefficients: [i32; 20],
}

impl Config {
    /// The configuration for `rate`, one of [`params::RATES`].
    pub const fn new(rate: u32) -> Config {
        let mut i = 0;
        while params::RATES[i] != rate {
            i += 1;
        }
        let zi = params::FILTER_RATE / rate;
        assert!(zi * rate == params::FILTER_RATE && zi <= 0x3f);
        Config {
            ctrl: zi << ctrl::ZI_RATIO_SHIFT | UPS_RATIO << ctrl::UPS_RATIO_SHIFT,
            mode: MOD_LIM << mode::MOD_LIM_SHIFT | DITHER2 << mode::DITHER2_SHIFT,
            coefficients: COEFFICIENTS[i],
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::params::*;
    use super::*;
    use num_complex::Complex64;
    use std::f64::consts::PI;
    use std::vec::Vec;

    fn section(c: &[i32], f: f64) -> Complex64 {
        let z1 = Complex64::from_polar(1.0, -2.0 * PI * f / f64::from(FILTER_RATE));
        let z2 = z1 * z1;
        let [b0, b1, b2, a1, a2] = [c[0], c[1], c[2], c[3], c[4]].map(|x| f64::from(x) / ONE);
        (b0 + b1 * z1 + b2 * z2) / (1.0 - a1 * z1 - a2 * z2)
    }

    /// The response in dB relative to the zero-insertion ratio, after the
    /// first `sections` biquads.
    fn gain(rate: u32, sections: usize, f: f64) -> f64 {
        let c = Config::new(rate).coefficients;
        let h: Complex64 = c.chunks(5).take(sections).map(|s| section(s, f)).product();
        20.0 * (h.norm() / f64::from(FILTER_RATE / rate)).log10()
    }

    fn grid(from: f64, to: f64) -> Vec<f64> {
        (0..=2000)
            .map(|i| from + (to - from) * i as f64 / 2000.0)
            .collect()
    }

    #[test]
    fn response() {
        for rate in RATES {
            let r = f64::from(rate);
            assert!(gain(rate, SECTIONS, 0.0).abs() < 0.05, "{rate}: DC");
            for f in grid(0.0, PASSBAND_EDGE * r) {
                let g = gain(rate, SECTIONS, f);
                assert!((-1.1..0.05).contains(&g), "{rate}: {g:.2} dB at {f:.0} Hz");
            }
            for f in grid(STOPBAND_EDGE * r, f64::from(FILTER_RATE) / 2.0) {
                let g = gain(rate, SECTIONS, f);
                assert!(g < -STOPBAND_DB + 0.5, "{rate}: {g:.2} dB at {f:.0} Hz");
            }
        }
    }

    #[test]
    fn nodes_stay_below_the_output() {
        for rate in RATES {
            for n in 1..SECTIONS {
                for f in grid(0.0, f64::from(FILTER_RATE) / 2.0) {
                    assert!(gain(rate, n, f) < 0.01, "{rate}: node {n} at {f:.0} Hz");
                }
            }
        }
    }

    #[test]
    fn coefficients_fit() {
        for rate in RATES {
            let c = Config::new(rate).coefficients;
            assert!(c.iter().all(|x| x.abs() <= LIMIT), "{rate}: {c:?}");
            for s in c.chunks(5) {
                // Poles inside the unit circle: |a2| < 1 and |a1| < 1 - a2.
                let (a1, a2) = (f64::from(s[3]) / ONE, f64::from(s[4]) / ONE);
                assert!(a2.abs() < 1.0 && a1.abs() < 1.0 - a2, "{rate}: {s:?}");
            }
        }
    }
}
