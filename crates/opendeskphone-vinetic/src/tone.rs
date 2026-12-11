//! Call progress tones as programs of the universal tone generator (UTG).

use opendeskphone_fxs::Tone;

use crate::regs::*;

/// One UTG program: up to four frequencies and up to six cadence steps,
/// counting the step of `hold`.
pub struct Program {
    /// Hz and level byte: `256 * 10^(dB / 20)`.
    pub freqs: &'static [(u16, u8)],
    /// Step length in ms, `0` for a continuous step, and whether the
    /// frequencies sound.  The steps repeat from the first.
    pub steps: &'static [(u16, bool)],
    pub hold: Option<Hold>,
}

/// Ends a program after its steps play `times` times (1 to 8), with a
/// continuous step that sounds or not.
pub struct Hold {
    pub times: u16,
    pub sound: bool,
}

const DIAL_FREQS: &[(u16, u8)] = &[(350, 57), (440, 57)]; // -13 dB
const DIAL: Program = Program {
    freqs: DIAL_FREQS,
    steps: &[(0, true)],
    hold: None,
};
const BURSTS: &[(u16, bool)] = &[(100, true), (100, false)];
const RECALL_DIAL: Program = Program {
    freqs: DIAL_FREQS,
    steps: BURSTS,
    hold: Some(Hold {
        times: 3,
        sound: true,
    }),
};
const CONFIRM: Program = Program {
    freqs: DIAL_FREQS,
    steps: BURSTS,
    hold: Some(Hold {
        times: 3,
        sound: false,
    }),
};
const RINGBACK: Program = Program {
    freqs: &[(440, 29), (480, 29)], // -19 dB
    steps: &[(2000, true), (4000, false)],
    hold: None,
};
const LOW_FREQS: &[(u16, u8)] = &[(480, 16), (620, 16)]; // -24 dB
const BUSY: Program = Program {
    freqs: LOW_FREQS,
    steps: &[(500, true), (500, false)],
    hold: None,
};
const REORDER: Program = Program {
    freqs: LOW_FREQS,
    steps: &[(250, true), (250, false)],
    hold: None,
};
const HOWLER: Program = Program {
    freqs: &[(1400, 64), (2060, 64), (2450, 64), (2600, 64)], // -12 dB
    steps: &[(100, true), (100, false)],
    hold: None,
};
/// The subscriber alerting signal: the call waiting tone, and the start of
/// off-hook caller ID.  The driver times each burst.
pub const SAS: Program = Program {
    freqs: &[(440, 57)],
    steps: &[(0, true)],
    hold: None,
};
pub const SAS_MS: u32 = 300;
/// The CPE alerting signal of off-hook caller ID (SR-TSV-002476).
pub const CAS: Program = Program {
    freqs: &[(2130, 45), (2750, 45)], // -15 dB
    steps: &[(0, true)],
    hold: None,
};
pub const CAS_MS: u32 = 80;

pub fn program(tone: Tone) -> &'static Program {
    match tone {
        Tone::Dial => &DIAL,
        Tone::RecallDial => &RECALL_DIAL,
        Tone::Ringback => &RINGBACK,
        Tone::Busy => &BUSY,
        Tone::Reorder => &REORDER,
        Tone::CallWaiting => &SAS,
        Tone::Confirm => &CONFIRM,
        Tone::OffHookWarning => &HOWLER,
    }
}

/// The 25 data words of ECMD_UTG_COEF for `p`.
pub fn coefficients(p: &Program) -> [u16; 25] {
    const MASKS: [u16; 4] = [UTG_MSK_F1, UTG_MSK_F2, UTG_MSK_F3, UTG_MSK_F4];
    const NEXT_SHIFT: u16 = 12;
    // A step with a repeat count goes back to its next step that many
    // times, then on to the step after it.
    const REPEAT_SHIFT: u16 = 9;
    const SA_AFTER_STEP: u16 = 0x0002;
    let mut w = [0u16; 25];
    let mut all = 0;
    for (i, &(hz, level)) in p.freqs.iter().enumerate() {
        w[5 + i] = (8192 * u32::from(hz) / 1000) as u16;
        let shift = if i % 2 == 0 { 8 } else { 0 };
        w[9 + i / 2] |= u16::from(level) << shift;
        all |= MASKS[i];
    }
    let mut step = |i: usize, ms: u16, sound: bool, next: usize| {
        w[11 + 2 * i] = if ms == 0 { 0xFFFF } else { 2 * ms };
        w[12 + 2 * i] = if sound { all } else { 0 } | (next as u16) << NEXT_SHIFT;
    };
    let n = p.steps.len();
    for (i, &(ms, sound)) in p.steps.iter().enumerate() {
        step(i, ms, sound, (i + 1) % n);
    }
    let last = match &p.hold {
        Some(hold) => {
            step(n, 0, hold.sound, n);
            w[12 + 2 * (n - 1)] |= (hold.times - 1) << REPEAT_SHIFT;
            n
        }
        None => n - 1,
    };
    w[12 + 2 * last] |= SA_AFTER_STEP;
    w[23] = 0x8000;
    w[24] = 0x8000;
    w
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIAL_MSK: u16 = UTG_MSK_F1 | UTG_MSK_F2;

    #[test]
    fn busy_words() {
        let w = coefficients(&BUSY);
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
        let w = coefficients(&DIAL);
        assert_eq!(&w[11..13], &[0xFFFF, DIAL_MSK | 0x0002]);
    }

    #[test]
    fn bursts_then_hold() {
        let w = coefficients(&RECALL_DIAL);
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
}
