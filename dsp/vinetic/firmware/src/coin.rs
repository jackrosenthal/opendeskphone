//! Coin deposit tones: bursts of 1700 Hz and 2200 Hz together, one 66 ms
//! pulse for a nickel, two 66 ms pulses 66 ms apart for a dime, and five
//! 33 ms pulses 33 ms apart for a quarter.  The tone detector finds them
//! on the upstream signal with COIN of `ECMD_SIG_MFTD`, in the VAD's state.

use crate::mem::U32;

/// The upstream status code of a coin, which the status keeps for
/// `HOLD` reports.
pub const NICKEL: u16 = 0x1b;
pub const DIME: u16 = 0x1c;
pub const QUARTER: u16 = 0x1d;
const HOLD: u16 = 10;

/// Blocks of 8 samples in a frame: 5 ms.
const FRAME_BLOCKS: u16 = 5;
const FRAME: u32 = 40;
/// The right shift of the Goertzel state for the power, which keeps a
/// frame's power below 2^27.
const POWER_SHIFT: u32 = 7;
/// 2 cos(2π f / 8000) in Q15 for 1700 Hz and 2200 Hz.
const COEF_1700: i16 = 15299;
const COEF_2200: i16 = -10252;
/// The frame's sum of squares, each shifted right by 4, below -36 dBm0
/// (0 dBm0 at an amplitude of about 22,700).
const FLOOR: u32 = 66_000 * FRAME / 16;
/// Off frames that end a pulse, and that end a deposit tone: 120 ms lies
/// between the 72 ms of the longest gap in a tone and the 250 ms between
/// the tones of two coins.
const PULSE_END: u16 = 2;
const TONE_END: u16 = 24;
/// Frames of a short (33 ms) and of a long (66 ms) pulse: the frames at
/// the edges of a pulse see the tone in part, and fail.
const SHORT_MIN: u16 = 3;
const LONG_MIN: u16 = 10;
const LONG_MAX: u16 = 18;
const MAX_PULSES: usize = 5;

/// The detector's state; all zero at the start.
#[repr(C)]
pub struct Coin {
    /// Goertzel state of each frequency: the last two values.
    s: [[U32; 2]; 2],
    /// The frame's sum of squares, each shifted right by 4.
    energy: U32,
    blocks: u16,
    /// Frames of the pulse so far, with the off frames behind its last on
    /// frame.
    on: u16,
    off: u16,
    pulses: [u16; MAX_PULSES],
    count: u16,
    /// Not 0: the tone so far matches no coin.
    spoiled: u16,
    /// The status code of the last coin in the high byte, and the reports
    /// left in the low byte.
    report: u16,
}

pub const WORDS: usize = size_of::<Coin>() / 2;

/// `c s / 2^15` of a Q15 factor and a 32-bit value, rounded down.
fn mul_q15(c: i16, s: i32) -> i32 {
    let c = c as i32;
    let hi = (s >> 16) as i16 as i32;
    let lo = s as u16 as i32;
    ((c * hi) << 1) + ((c * lo) >> 15)
}

/// Takes a block of 8 samples.
#[inline(never)]
pub unsafe fn block(st: *mut Coin, samples: *const u16) {
    unsafe {
        let load = |k: usize, i: usize| (*st).s[k][i].0 as i32;
        let (mut a, mut b) = ([load(0, 0), load(0, 1)], [load(1, 0), load(1, 1)]);
        let mut energy = (*st).energy.0;
        for i in 0..8 {
            let x = *samples.add(i) as i16 as i32;
            a = [x + mul_q15(COEF_1700, a[0]) - a[1], a[0]];
            b = [x + mul_q15(COEF_2200, b[0]) - b[1], b[0]];
            energy = energy.wrapping_add((x * x) as u32 >> 4);
        }
        (*st).blocks += 1;
        if (*st).blocks < FRAME_BLOCKS {
            (*st).s = [a, b].map(|s| s.map(|v| U32(v as u32)));
            (*st).energy = U32(energy);
            return;
        }
        let tone = has_tone(a, b, energy);
        (*st).s = [[U32(0); 2]; 2];
        (*st).energy = U32(0);
        (*st).blocks = 0;
        frame(st, tone);
    }
}

/// The power of a frequency in a frame, from its Goertzel state, shifted
/// right by twice `POWER_SHIFT`.
#[inline(never)]
fn power(c: i16, s: [i32; 2]) -> i32 {
    let [s1, s2] = s.map(|v| v >> POWER_SHIFT);
    s1 * s1 + s2 * s2 - ((c as i32 * s1) >> 15) * s2
}

/// Both frequencies in the frame, together holding most of its energy.
fn has_tone(a: [i32; 2], b: [i32; 2], energy: u32) -> bool {
    if energy < FLOOR {
        return false;
    }
    let (pa, pb) = (power(COEF_1700, a), power(COEF_2200, b));
    // A tone of amplitude A gives (N A / 2)^2 and adds N A^2 / 2 to the
    // energy: a power of N E / 4 each for two tones of one level.  With
    // the power's 2^14 and the energy's 16, N E is 5 (energy >> 7).
    let share = ((FRAME * 16) >> (2 * POWER_SHIFT - 7)) as i32 * (energy >> 7) as i32;
    12 * pa >= share && 12 * pb >= share && 8 * (pa + pb) >= 3 * share
}

unsafe fn frame(st: *mut Coin, tone: bool) {
    unsafe {
        let st = &mut *st;
        if tone {
            st.on = if st.off >= PULSE_END {
                1
            } else {
                st.on + st.off + 1
            };
            st.off = 0;
            if st.on > LONG_MAX {
                st.spoiled = 1;
            }
            return;
        }
        if st.on == 0 {
            return;
        }
        st.off = st.off.saturating_add(1);
        if st.off == PULSE_END {
            if (st.count as usize) < MAX_PULSES {
                st.pulses[st.count as usize] = st.on;
            } else {
                st.spoiled = 1;
            }
            st.count += 1;
        }
        if st.off < TONE_END {
            return;
        }
        let pulses = &st.pulses[..(st.count as usize).min(MAX_PULSES)];
        let long = pulses.iter().all(|&p| p >= LONG_MIN);
        let short = pulses.iter().all(|&p| (SHORT_MIN..LONG_MIN).contains(&p));
        let code = match st.count {
            _ if st.spoiled != 0 => 0,
            1 if long => NICKEL,
            2 if long => DIME,
            5 if short => QUARTER,
            _ => 0,
        };
        let report = if code != 0 {
            code << 8 | HOLD
        } else {
            st.report
        };
        *st = Coin {
            report,
            ..core::mem::zeroed()
        };
    }
}

/// Every 10 ms: the code of a coin that the status still reports.
pub unsafe fn report(st: *mut Coin) -> Option<u16> {
    unsafe {
        let r = (*st).report;
        if r & 0xff == 0 {
            return None;
        }
        (*st).report = r - 1;
        Some(r >> 8)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mem::{at, host};

    const STATE: u16 = 0x1799;

    /// Amplitude of a sine of `dbm0`.
    fn amplitude(dbm0: f64) -> f64 {
        22_700.0 * 10f64.powf(dbm0 / 20.0)
    }

    /// Bursts of 1700 + 2200 Hz at `dbm0` per frequency: (on, off) in ms.
    fn tone(dbm0: f64, cadence: &[(u32, u32)]) -> Vec<f64> {
        let a = amplitude(dbm0);
        let mut out = Vec::new();
        for &(on, off) in cadence {
            for n in 0..on * 8 {
                let t = f64::from(n) / 8000.0;
                let w = |f: f64| (2.0 * core::f64::consts::PI * f * t).sin();
                out.push(a * (w(1700.0) + w(2200.0)));
            }
            out.extend(core::iter::repeat_n(0.0, off as usize * 8));
        }
        out
    }

    fn coin_tone(code: u16, dbm0: f64) -> Vec<f64> {
        match code {
            NICKEL => tone(dbm0, &[(66, 300)]),
            DIME => tone(dbm0, &[(66, 66), (66, 300)]),
            _ => tone(
                dbm0,
                &[(33, 33); 4]
                    .into_iter()
                    .chain([(33, 300)])
                    .collect::<Vec<_>>(),
            ),
        }
    }

    /// Runs the samples through the detector, from `skip` samples of
    /// silence, in blocks of 8; returns the codes of the coins.
    fn detect(signal: &[f64], skip: usize) -> Vec<u16> {
        let samples: Vec<u16> = core::iter::repeat_n(0.0, skip)
            .chain(signal.iter().copied())
            .map(|x| x.clamp(-32_768.0, 32_767.0) as i16 as u16)
            .collect();
        let st = at::<Coin>(STATE);
        let mut coins = Vec::new();
        for chunk in samples.as_chunks::<8>().0 {
            unsafe { block(st, chunk.as_ptr()) };
            let r = unsafe { (*st).report };
            if r & 0xff == HOLD {
                coins.push(r >> 8);
                unsafe { (*st).report = 0 };
            }
        }
        coins
    }

    #[test]
    fn each_coin_at_any_phase_and_level() {
        let _mem = host::fresh();
        for code in [NICKEL, DIME, QUARTER] {
            for dbm0 in [-6.0, -20.0, -30.0] {
                let signal = coin_tone(code, dbm0);
                for skip in 0..40 {
                    assert_eq!(detect(&signal, skip), [code], "{code:x} {dbm0} {skip}");
                }
            }
        }
    }

    #[test]
    fn coins_in_a_row() {
        let _mem = host::fresh();
        let coins = [QUARTER, NICKEL, DIME, DIME];
        let signal: Vec<f64> = coins.iter().flat_map(|&c| coin_tone(c, -12.0)).collect();
        assert_eq!(detect(&signal, 7), coins);
    }

    #[test]
    fn noise_under_the_tone() {
        let _mem = host::fresh();
        // A linear congruential generator: uniform noise about 20 dB under
        // the tone.
        let mut seed = 1u32;
        let signal: Vec<f64> = coin_tone(QUARTER, -20.0)
            .into_iter()
            .map(|x| {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                x + (f64::from(seed >> 16) / 32_768.0 - 1.0) * amplitude(-37.0)
            })
            .collect();
        assert_eq!(detect(&signal, 0), [QUARTER]);
    }

    #[test]
    fn other_signals_are_no_coin() {
        let _mem = host::fresh();
        let a = amplitude(-10.0);
        let sines = |freqs: &[f64], ms: u32| -> Vec<f64> {
            (0..ms * 8)
                .map(|n| {
                    let t = f64::from(n) / 8000.0;
                    freqs
                        .iter()
                        .map(|f| a * (2.0 * core::f64::consts::PI * f * t).sin())
                        .sum()
                })
                .chain(core::iter::repeat_n(0.0, 2400))
                .collect()
        };
        // 1700 Hz alone, DTMF D, and a dual tone too long for a pulse.
        assert!(detect(&sines(&[1700.0], 66), 0).is_empty());
        assert!(detect(&sines(&[941.0, 1633.0], 66), 0).is_empty());
        assert!(detect(&sines(&[1700.0, 2200.0], 500), 0).is_empty());
        // Pulses of the wrong count or length.
        assert!(detect(&tone(-10.0, &[(66, 66); 3]), 0).is_empty());
        assert!(detect(&tone(-10.0, &[(33, 300)]), 0).is_empty());
        assert!(detect(&tone(-10.0, &[(33, 33); 4]), 0).is_empty());
        // Below the floor.
        assert!(detect(&coin_tone(NICKEL, -45.0), 0).is_empty());
    }

    #[test]
    fn the_status_keeps_a_coin_for_its_reports() {
        let _mem = host::fresh();
        let st = at::<Coin>(STATE);
        unsafe { (*st).report = DIME << 8 | 2 };
        let reports: Vec<_> = (0..3).map(|_| unsafe { report(st) }).collect();
        assert_eq!(reports, [Some(DIME), Some(DIME), None]);
    }
}
