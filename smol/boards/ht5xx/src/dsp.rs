//! The DSP firmware and the line coefficients, embedded at build time.

use odp_smol_app::Country;
use opendeskphone_vinetic::Firmware;

include!(concat!(env!("OUT_DIR"), "/dsp.rs"));

pub const FIRMWARE: Firmware<'static> = Firmware {
    pram: PRAM,
    dram: DRAM,
};

/// The country used when the settings name none or an unknown one.
pub const DEFAULT_COUNTRY: &str = "usa";

/// The code and line coefficients of `country`, or of
/// [`DEFAULT_COUNTRY`] when the board has none for `country`.
pub fn bbd(country: &str) -> (&'static str, &'static [u8]) {
    let i = |c: &str| COUNTRIES.iter().position(|k| k.code == c);
    let i = i(country).or_else(|| i(DEFAULT_COUNTRY)).unwrap();
    (COUNTRIES[i].code, BBD[i])
}
