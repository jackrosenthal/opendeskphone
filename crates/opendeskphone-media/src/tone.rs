// SPDX-License-Identifier: GPL-2.0-or-later
//! Tone generation on the ARM (the DSP has no tone job; the stock firmware
//! generates tones host-side as well).

pub use opendeskphone_tones::Program;
use opendeskphone_tones::freqs;
pub use opendeskphone_tones::synth::{Osc, TONE_RATE, ToneGen, amplitude_dbm0, sin_q15};

/// A short confirmation beep.
pub const BEEP: Program = Program {
    freqs: freqs(&[(1000, -16)]),
    steps: &[(120, 1), (0, 0)],
    repeat: None,
};

/// The DTMF pair of a key (`0`-`9`, `*`, `#`, `A`-`D`), at the given level
/// of the low frequency, continuous until stopped.
pub fn dtmf(key: char, dbm0: i8) -> Option<Program> {
    const ROWS: [u16; 4] = [697, 770, 852, 941];
    const COLS: [u16; 4] = [1209, 1336, 1477, 1633];
    const KEYS: [[char; 4]; 4] = [
        ['1', '2', '3', 'A'],
        ['4', '5', '6', 'B'],
        ['7', '8', '9', 'C'],
        ['*', '0', '#', 'D'],
    ];
    let key = key.to_ascii_uppercase();
    let r = KEYS.iter().position(|row| row.contains(&key))?;
    let c = KEYS[r].iter().position(|&k| k == key)?;
    Some(Program {
        // the high group is sent 2 dB louder, as usual
        freqs: freqs(&[(ROWS[r], dbm0), (COLS[c], dbm0 + 2)]),
        steps: &[(0, 0b11)],
        repeat: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dtmf_pairs() {
        let hz = |key| dtmf(key, -10).unwrap().freqs.map(|f| f.0);
        assert_eq!(hz('5'), [770, 1336, 0, 0]);
        assert_eq!(hz('#'), [941, 1477, 0, 0]);
        assert_eq!(hz('d'), [941, 1633, 0, 0]);
        assert!(dtmf('x', -10).is_none());
    }
}
