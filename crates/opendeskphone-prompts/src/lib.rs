//! Spoken prompts as 8 kHz µ-law clips.

#![no_std]

use core::net::Ipv4Addr;

static DIGITS: [&[u8]; 10] = [
    include_bytes!("../clips/zero.ul"),
    include_bytes!("../clips/one.ul"),
    include_bytes!("../clips/two.ul"),
    include_bytes!("../clips/three.ul"),
    include_bytes!("../clips/four.ul"),
    include_bytes!("../clips/five.ul"),
    include_bytes!("../clips/six.ul"),
    include_bytes!("../clips/seven.ul"),
    include_bytes!("../clips/eight.ul"),
    include_bytes!("../clips/nine.ul"),
];
static DOT: &[u8] = include_bytes!("../clips/dot.ul");
static IP_ADDRESS: &[u8] = include_bytes!("../clips/ip_address.ul");
/// "If you'd like to make a call, please hang up and try again.  If you
/// need help, hang up and then dial your operator," loud enough to clip,
/// as G.729 frames of 10 ms.
pub static PLEASE_HANG_UP: &[u8] = include_bytes!("../clips/please_hang_up.g729");

const SAMPLES_PER_MS: usize = 8;
const LEAD_IN_GAP_MS: usize = 500;
const DOT_GAP_MS: usize = 250;
const DIGIT_GAP_MS: usize = 150;

/// µ-law zero.
const SILENT: u8 = 0xFF;
static SILENCE: [u8; LEAD_IN_GAP_MS * SAMPLES_PER_MS] = [SILENT; LEAD_IN_GAP_MS * SAMPLES_PER_MS];

fn silence(ms: usize) -> &'static [u8] {
    &SILENCE[..ms * SAMPLES_PER_MS]
}

/// "IP address", then the address digit by digit with "dot" between
/// octets, as clips and silent gaps to play in order.
pub fn announce_ipv4(addr: Ipv4Addr) -> impl Iterator<Item = &'static [u8]> {
    // Lead-in and its gap, then per octet up to three digits and two gaps,
    // and three dots with a gap on each side.
    let mut clips = [None; 2 + 4 * 5 + 3 * 3];
    let mut n = 0;
    let mut push = |clip| {
        clips[n] = Some(clip);
        n += 1;
    };
    push(IP_ADDRESS);
    push(silence(LEAD_IN_GAP_MS));
    for (i, octet) in addr.octets().into_iter().enumerate() {
        if i > 0 {
            push(silence(DOT_GAP_MS));
            push(DOT);
            push(silence(DOT_GAP_MS));
        }
        let digits = [octet / 100, octet / 10 % 10, octet % 10];
        let first = match octet {
            100.. => 0,
            10.. => 1,
            _ => 2,
        };
        for (j, &d) in digits[first..].iter().enumerate() {
            if j > 0 {
                push(silence(DIGIT_GAP_MS));
            }
            push(DIGITS[usize::from(d)]);
        }
    }
    clips.into_iter().flatten()
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use std::{string::String, vec::Vec};

    fn spoken(addr: Ipv4Addr) -> String {
        let words: Vec<_> = announce_ipv4(addr)
            .map(|clip| {
                if clip.iter().all(|&b| b == SILENT) {
                    "_".into()
                } else if clip == IP_ADDRESS {
                    "ip".into()
                } else if clip == DOT {
                    "dot".into()
                } else {
                    let d = DIGITS.iter().position(|&c| c == clip).unwrap();
                    std::format!("{d}")
                }
            })
            .collect();
        words.join(" ")
    }

    #[test]
    fn sequences() {
        assert_eq!(
            spoken(Ipv4Addr::new(192, 168, 0, 255)),
            "ip _ 1 _ 9 _ 2 _ dot _ 1 _ 6 _ 8 _ dot _ 0 _ dot _ 2 _ 5 _ 5"
        );
        assert_eq!(
            spoken(Ipv4Addr::new(10, 100, 7, 20)),
            "ip _ 1 _ 0 _ dot _ 1 _ 0 _ 0 _ dot _ 7 _ dot _ 2 _ 0"
        );
        assert_eq!(
            spoken(Ipv4Addr::new(0, 0, 0, 0)),
            "ip _ 0 _ dot _ 0 _ dot _ 0 _ dot _ 0"
        );
        assert_eq!(announce_ipv4(Ipv4Addr::BROADCAST).count(), 31);
    }

    /// Peak and RMS in dB relative to µ-law full scale.
    fn levels(clip: &[u8]) -> (f64, f64) {
        let full = f64::from(nanoaudio_g711::decode_mu_law(0x80));
        let samples: Vec<f64> = clip
            .iter()
            .map(|&b| f64::from(nanoaudio_g711::decode_mu_law(b)) / full)
            .collect();
        let peak = samples.iter().fold(0.0f64, |m, s| m.max(s.abs()));
        let rms = (samples.iter().map(|s| s * s).sum::<f64>() / samples.len() as f64).sqrt();
        (20.0 * peak.log10(), 20.0 * rms.log10())
    }

    #[test]
    fn clips_are_speech_at_telephone_level() {
        for clip in DIGITS.iter().chain([&DOT, &IP_ADDRESS]) {
            let ms = clip.len() / SAMPLES_PER_MS;
            assert!((150..=1200).contains(&ms), "{ms} ms");
            let (peak, rms) = levels(clip);
            assert!((-6.0..=-1.0).contains(&peak), "peak {peak:.1} dB");
            assert!((-30.0..=-10.0).contains(&rms), "rms {rms:.1} dB");
        }
    }
}
