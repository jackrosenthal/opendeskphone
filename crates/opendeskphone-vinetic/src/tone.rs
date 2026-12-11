//! Programs of the universal tone generator (UTG).

use opendeskphone_tones::{Program, freqs, gain};

use crate::regs::*;

/// The subscriber alerting signal: the call waiting tone, and the start of
/// off-hook caller ID.  The driver times each burst.
pub const SAS: Program = Program {
    freqs: freqs(&[(440, -13)]),
    steps: &[(0, 1)],
    repeat: None,
};
pub const SAS_MS: u32 = 300;
/// The CPE alerting signal of off-hook caller ID (SR-TSV-002476).
pub const CAS: Program = Program {
    freqs: freqs(&[(2130, -15), (2750, -15)]),
    steps: &[(0, 0b11)],
    repeat: None,
};
pub const CAS_MS: u32 = 80;

/// The 25 data words of ECMD_UTG_COEF for `p`.
pub fn coefficients(p: &Program) -> [u16; 25] {
    const MASKS: [u16; 4] = [UTG_MSK_F1, UTG_MSK_F2, UTG_MSK_F3, UTG_MSK_F4];
    const NEXT_SHIFT: u16 = 12;
    // A step with a repeat count goes back to its next step that many
    // times, then on to the step after it.
    const REPEAT_SHIFT: u16 = 9;
    const SA_AFTER_STEP: u16 = 0x0002;
    let masks = |bits: u8| {
        (0..4)
            .filter(|i| bits & 1 << i != 0)
            .fold(0, |m, i| m | MASKS[i])
    };
    let mut w = [0u16; 25];
    for (i, &(hz, dbm0)) in p.freqs.iter().enumerate() {
        w[5 + i] = (8192 * u32::from(hz) / 1000) as u16;
        // 256 * 10^(dB / 20)
        let level = gain(256, i32::from(dbm0)).min(255) as u16;
        let shift = if i % 2 == 0 { 8 } else { 0 };
        w[9 + i / 2] |= level << shift;
    }
    let mut step = |i: usize, ms: u16, bits: u8, next: usize| {
        w[11 + 2 * i] = if ms == 0 { 0xFFFF } else { 2 * ms };
        w[12 + 2 * i] = masks(bits) | (next as u16) << NEXT_SHIFT;
    };
    let n = p.steps.len();
    for (i, &(ms, bits)) in p.steps.iter().enumerate() {
        let next = match p.repeat {
            Some(r) if usize::from(r.last) == i => 0,
            // A step without end stays.
            _ if ms == 0 => i,
            _ => (i + 1) % n,
        };
        step(i, ms, bits, next);
    }
    if let Some(r) = p.repeat {
        w[12 + 2 * usize::from(r.last)] |= u16::from(r.times - 1) << REPEAT_SHIFT;
    }
    w[12 + 2 * (n - 1)] |= SA_AFTER_STEP;
    w[23] = 0x8000;
    w[24] = 0x8000;
    w
}

#[cfg(test)]
mod tests {
    use super::*;
    use opendeskphone_tones::{Tone, ToneSet, program};

    fn precise(tone: Tone) -> &'static Program {
        program(ToneSet::Precise, tone)
    }

    const DIAL_MSK: u16 = UTG_MSK_F1 | UTG_MSK_F2;

    #[test]
    fn busy_words() {
        let w = coefficients(precise(Tone::Busy));
        assert_eq!(&w[5..7], &[3932, 5079]);
        assert_eq!(w[9], 16 << 8 | 16);
        assert_eq!(
            &w[11..15],
            &[1000, UTG_MSK_F1 | UTG_MSK_F2 | 1 << 12, 1000, 0x0002]
        );
        assert_eq!(w[15], 0);
    }

    #[test]
    fn continuous_step() {
        let w = coefficients(precise(Tone::Dial));
        assert_eq!(&w[11..13], &[0xFFFF, DIAL_MSK | 0x0002]);
    }

    #[test]
    fn bursts_then_hold() {
        let w = coefficients(precise(Tone::RecallDial));
        assert_eq!(
            &w[11..17],
            &[
                200,
                DIAL_MSK | 1 << 12,
                200,
                2 << 9,
                0xFFFF,
                DIAL_MSK | 2 << 12 | 0x0002
            ]
        );
    }

    #[test]
    fn repeat_before_the_last_step() {
        let w = coefficients(&Program {
            freqs: freqs(&[(440, -13), (480, -13)]),
            steps: &[(100, 0b01), (100, 0b10), (500, 0)],
            repeat: Some(opendeskphone_tones::Repeat { last: 1, times: 5 }),
        });
        assert_eq!(&w[13..17], &[200, UTG_MSK_F2 | 4 << 9, 1000, 0x0002]);
    }
}
