//! Designs the DCLASS interpolation filter for each input rate and writes
//! the coefficient table to `$OUT_DIR/dclass.rs`.
//!
//! The DCLASS takes samples at the stream rate, inserts zeros to raise the
//! rate to `FILTER_RATE`, filters with the biquads, and holds each output
//! for 66 cycles of its clock.  Zero insertion leaves images of the signal
//! around each multiple of the stream rate, which the filter removes, and
//! takes away level, which the filter's DC gain, the zero-insertion ratio
//! (36 at 8 kHz, 18 at 16 kHz), restores.  For example, at 16 kHz the
//! passband reaches 6.8 kHz, and images from 9.2 kHz up are 45 dB down.

use impiir::Chebyshev2Filter;
use std::fmt::Write;

#[allow(dead_code)]
#[path = "src/dclass/params.rs"]
mod params;
use params::*;

fn main() {
    println!("cargo::rerun-if-changed=src/dclass/params.rs");
    let mut out = String::new();
    writeln!(
        out,
        "pub(crate) const COEFFICIENTS: [[i32; {}]; {}] = [",
        SECTIONS * 5,
        RATES.len()
    )
    .unwrap();
    for rate in RATES {
        writeln!(out, "    {:?},", design(rate)).unwrap();
    }
    out.push_str("];\n");
    let path = std::path::Path::new(&std::env::var("OUT_DIR").unwrap()).join("dclass.rs");
    std::fs::write(path, out).unwrap();
}

/// An order `2 * SECTIONS` Chebyshev type II lowpass, as biquads
/// `[b0, b1, b2, a1, a2]` with `y = b0 x + b1 x' + b2 x'' + a1 y' + a2 y''`,
/// lowest Q first, with a DC gain of the zero-insertion ratio.
fn design(rate: u32) -> Vec<i32> {
    let mut sections = Chebyshev2Filter::new(2 * SECTIONS, STOPBAND_DB)
        .lowpass(STOPBAND_EDGE * f64::from(rate))
        .sample_rate(f64::from(FILTER_RATE))
        .sos()
        .unwrap();
    assert_eq!(sections.len(), SECTIONS);
    // a2 is the squared radius of the section's poles.
    sections.sort_by(|x, y| (x.a[2] / x.a[0]).total_cmp(&(y.a[2] / y.a[0])));

    // The gain goes to the earliest sections, as much as each can carry
    // within LIMIT.  Every section alone peaks at DC, so no node of the
    // cascade sees more than the final gain.
    let mut gain = f64::from(FILTER_RATE / rate);
    let mut coefficients = Vec::new();
    for s in sections {
        let a = s.a.map(|x| x / s.a[0]);
        let unity = a.iter().sum::<f64>() / s.b.iter().sum::<f64>();
        let largest = s.b.iter().fold(0f64, |m, x| m.max(x.abs())) * unity;
        let g = gain.min((f64::from(LIMIT) - 0.5) / (largest * ONE));
        gain /= g;
        let q = |x: f64| (x * ONE).round() as i32;
        coefficients.extend(s.b.map(|x| q(x * unity * g)));
        coefficients.extend([q(-a[1]), q(-a[2])]);
    }
    assert!(
        (gain - 1.0).abs() < 1e-9,
        "{rate} Hz: the sections cannot carry the gain"
    );
    coefficients
}
