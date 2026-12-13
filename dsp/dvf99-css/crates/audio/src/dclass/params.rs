// The DCLASS filter's parameters, which build.rs designs the coefficients
// from and the tests check them against.

/// The modulator's input clock.
pub const CLOCK: u32 = 19_008_000;
/// The rate the biquads run at, after zero insertion.
pub const FILTER_RATE: u32 = 288_000;
/// Input rates, in the order of the generated coefficient table.
pub const RATES: [u32; 2] = [8000, 16000];

/// Biquad sections.
pub const SECTIONS: usize = 4;
/// Chebyshev type II stopband attenuation.
pub const STOPBAND_DB: f64 = 45.0;
/// Stopband edge as a fraction of the input rate: the lowest image of
/// content up to `PASSBAND_EDGE` of the rate.
pub const STOPBAND_EDGE: f64 = 0.575;
/// Passband edge as a fraction of the input rate.
pub const PASSBAND_EDGE: f64 = 0.425;

/// A coefficient of 1.0: the coefficients are signed Q16.
pub const ONE: f64 = 65536.0;
/// The largest coefficient magnitude, which keeps every coefficient within
/// the range of the feedback terms (below 2.0).
pub const LIMIT: i32 = 131_071;
