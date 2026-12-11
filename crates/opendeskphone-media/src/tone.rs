// SPDX-License-Identifier: GPL-2.0-or-later
//! Tone generation on the ARM (the DSP has no tone job; the stock firmware
//! generates tones host-side as well).  Integer only: a phase accumulator
//! over a sine table built at compile time.

pub use opendeskphone_tones::Program;
use opendeskphone_tones::freqs;

/// Samples per second of generated tones (they go into the narrow band).
pub const TONE_RATE: u32 = 8_000;

const TABLE_BITS: u32 = 10;
const TABLE_LEN: usize = 1 << TABLE_BITS;

/// sin(x) for x in Q30 radians, |x| <= pi/2, result in Q30.
const fn sin_q30(x: i64) -> i64 {
    // Taylor series to x^11; error below 1e-7 on this range.
    let x2 = (x * x) >> 30;
    let mut term = x;
    let mut sum = x;
    let mut k = 1;
    while k <= 5 {
        term = -(((term * x2) >> 30) / ((2 * k) * (2 * k + 1)));
        sum += term;
        k += 1;
    }
    sum
}

const fn sine_table() -> [i16; TABLE_LEN] {
    const PI_Q30: i64 = 3_373_259_426; // pi * 2^30
    let mut t = [0i16; TABLE_LEN];
    let mut i = 0;
    while i < TABLE_LEN {
        // fold into the first quadrant
        let q = TABLE_LEN / 4;
        let (idx, neg) = if i < q {
            (i, false)
        } else if i < 2 * q {
            (2 * q - i, false)
        } else if i < 3 * q {
            (i - 2 * q, true)
        } else {
            (4 * q - i, true)
        };
        let x = PI_Q30 * idx as i64 / (2 * q as i64);
        let s = (sin_q30(x) * 32767 + (1 << 29)) >> 30;
        t[i] = if neg { -s as i16 } else { s as i16 };
        i += 1;
    }
    t
}

static SINE: [i16; TABLE_LEN] = sine_table();

/// The sine of `phase` (a full turn is 2^32), -32767..=32767: the table,
/// linearly interpolated.
#[inline]
pub fn sin_q15(phase: u32) -> i32 {
    let idx = (phase >> (32 - TABLE_BITS)) as usize;
    let frac = ((phase >> (32 - TABLE_BITS - 8)) & 0xff) as i32;
    let a = i32::from(SINE[idx]);
    let b = i32::from(SINE[(idx + 1) & (TABLE_LEN - 1)]);
    a + (((b - a) * frac) >> 8)
}

/// One sine oscillator.
#[derive(Clone, Debug)]
pub struct Osc {
    phase: u32,
    step: u32,
    /// Peak amplitude, 0..=32767.
    amp: i32,
}

impl Osc {
    pub fn new(freq_hz: u32, rate: u32, amp: i32) -> Self {
        Self {
            phase: 0,
            step: ((u64::from(freq_hz) << 32) / u64::from(rate)) as u32,
            amp,
        }
    }

    #[inline]
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> i16 {
        let s = sin_q15(self.phase);
        self.phase = self.phase.wrapping_add(self.step);
        ((s * self.amp) >> 15) as i16
    }

    pub fn reset(&mut self) {
        self.phase = 0;
    }
}

/// Peak amplitude of a sine at `dbm0` (0 dBm0 is 3.14 dB below full scale).
/// Whole decibels from -40 to +3; integer arithmetic.
pub const fn amplitude_dbm0(dbm0: i32) -> i16 {
    let v = opendeskphone_tones::gain(22_826, dbm0);
    if v > 32_767 { 32_767 } else { v as i16 }
}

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

/// Ramp length in samples at tone edges (2 ms), against clicks.
const RAMP: i32 = 16;

/// Plays a [`Program`] at 8 kHz.
#[derive(Clone, Debug)]
pub struct ToneGen {
    program: Program,
    osc: [Osc; 4],
    /// Each frequency's envelope, 0..=RAMP.
    env: [i32; 4],
    step: usize,
    /// Samples into the step.
    pos: u32,
    /// Times the steps of `program.repeat` have played this round.
    passes: u8,
    done: bool,
}

impl ToneGen {
    pub fn new(program: Program) -> Self {
        Self {
            osc: program.freqs.map(|(hz, dbm0)| {
                Osc::new(
                    u32::from(hz),
                    TONE_RATE,
                    i32::from(amplitude_dbm0(i32::from(dbm0))),
                )
            }),
            program,
            env: [0; 4],
            step: 0,
            pos: 0,
            passes: 0,
            done: false,
        }
    }

    pub fn program(&self) -> &Program {
        &self.program
    }

    pub fn is_done(&self) -> bool {
        self.done
    }

    /// The frequencies of `step` and its length in samples, `None` until
    /// the tone stops.
    fn step(&self, step: usize) -> (u8, Option<u32>) {
        match self.program.steps[step] {
            (0, mask) => (mask, None),
            (ms, mask) => (mask, Some(u32::from(ms) * (TONE_RATE / 1000))),
        }
    }

    /// The step after this one, and the passes then.
    fn next_step(&self) -> (usize, u8) {
        let after = (self.step + 1) % self.program.steps.len();
        match self.program.repeat {
            Some(r) if usize::from(r.last) == self.step && self.passes + 1 < r.times => {
                (0, self.passes + 1)
            }
            Some(r) if usize::from(r.last) == self.step => (after, 0),
            _ => (after, self.passes),
        }
    }

    /// Adds the tone to `out` (8 kHz samples).  Returns false once the
    /// tone has ended silent.
    pub fn mix_into(&mut self, out: &mut [i16]) -> bool {
        if self.done {
            return false;
        }
        for o in out.iter_mut() {
            let (mask, len) = self.step(self.step);
            let left = len.map(|len| len - self.pos);
            // ramp down just before the end of a step whose next step
            // drops the frequency
            let next = match left {
                Some(left) if left <= RAMP as u32 => self.step(self.next_step().0).0,
                _ => mask,
            };
            let mut s = 0;
            for (i, osc) in self.osc.iter_mut().enumerate() {
                let bit = 1 << i;
                let target = if mask & next & bit != 0 { RAMP } else { 0 };
                let env = &mut self.env[i];
                *env += (target - *env).signum();
                if *env > 0 {
                    s += i32::from(osc.next()) * *env / RAMP;
                }
            }
            *o = crate::bands::sat16(i32::from(*o) + s);
            let Some(len) = len else { continue };
            self.pos += 1;
            if self.pos < len {
                continue;
            }
            let next;
            (next, self.passes) = self.next_step();
            self.step = next;
            self.pos = 0;
            for (osc, &env) in self.osc.iter_mut().zip(&self.env) {
                if env == 0 {
                    osc.reset();
                }
            }
            if self.step(next) == (0, None) {
                self.done = true;
                return false;
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opendeskphone_tones::{Repeat, Tone, ToneSet, program};

    fn precise(tone: Tone) -> Program {
        *program(ToneSet::Precise, tone)
    }

    fn goertzel(x: &[i16], f: u32, rate: u32) -> f64 {
        let w = 2.0 * std::f64::consts::PI * f64::from(f) / f64::from(rate);
        let c = 2.0 * w.cos();
        let (mut s1, mut s2) = (0.0, 0.0);
        for &v in x {
            let s0 = f64::from(v) + c * s1 - s2;
            s2 = s1;
            s1 = s0;
        }
        ((s1 * s1 + s2 * s2 - c * s1 * s2).sqrt()) * 2.0 / x.len() as f64
    }

    #[test]
    fn sine_table_is_a_sine() {
        for (i, &v) in SINE.iter().enumerate() {
            let want = (2.0 * std::f64::consts::PI * i as f64 / TABLE_LEN as f64).sin() * 32767.0;
            assert!((f64::from(v) - want).abs() <= 1.0, "{i}: {v} vs {want}");
        }
    }

    #[test]
    fn levels() {
        assert_eq!(amplitude_dbm0(0), 22_826);
        assert!((i32::from(amplitude_dbm0(-13)) - 5110).abs() < 10);
        assert!((i32::from(amplitude_dbm0(-20)) - 2283).abs() < 5);
        assert_eq!(amplitude_dbm0(10), 32_767);
    }

    #[test]
    fn dial_tone_has_its_two_frequencies() {
        let mut g = ToneGen::new(precise(Tone::Dial));
        let mut buf = vec![0i16; 8000];
        assert!(g.mix_into(&mut buf));
        let a = f64::from(amplitude_dbm0(-13));
        assert!((goertzel(&buf, 350, 8000) - a).abs() < a * 0.02);
        assert!((goertzel(&buf, 440, 8000) - a).abs() < a * 0.02);
        assert!(goertzel(&buf, 620, 8000) < a * 0.01);
    }

    #[test]
    fn cadence_and_end() {
        // busy: 0.5 s on, 0.5 s off
        let mut g = ToneGen::new(precise(Tone::Busy));
        let mut buf = vec![0i16; 16000];
        g.mix_into(&mut buf);
        assert!(buf[400..3900].iter().any(|&s| s != 0));
        assert!(buf[4000..8000].iter().all(|&s| s == 0));
        assert!(buf[8100..11900].iter().any(|&s| s != 0));
        // a one-shot ends
        let mut g = ToneGen::new(BEEP);
        let mut buf = vec![0i16; 8000];
        let mut alive = true;
        for chunk in buf.chunks_mut(80) {
            alive = g.mix_into(chunk);
            if !alive {
                break;
            }
        }
        assert!(!alive && g.is_done());
        assert!(buf[..960].iter().any(|&s| s != 0));
        assert!(buf[960..].iter().all(|&s| s == 0));
        // recall dial ends steady
        let mut g = ToneGen::new(precise(Tone::RecallDial));
        let mut buf = vec![0i16; 24000];
        g.mix_into(&mut buf);
        assert!(buf[820..1580].iter().all(|&s| s == 0));
        assert!(buf[16000..].iter().filter(|&&s| s != 0).count() > 7000);
    }

    #[test]
    fn repeat_runs_each_round() {
        // three bursts of 100 ms, then 500 ms off, every 1.1 s
        let mut g = ToneGen::new(Program {
            freqs: freqs(&[(440, -13)]),
            steps: &[(100, 1), (100, 0), (500, 0)],
            repeat: Some(Repeat { last: 1, times: 3 }),
        });
        let mut buf = vec![0i16; 8 * 2400];
        g.mix_into(&mut buf);
        let silent =
            |from_ms: usize, to_ms: usize| buf[from_ms * 8..to_ms * 8].iter().all(|&s| s == 0);
        for round in [0, 1100] {
            assert!(!silent(round + 410, round + 490));
            assert!(silent(round + 510, round + 1090));
            assert!(!silent(round + 1110, round + 1190));
        }
    }

    #[test]
    fn dtmf_pairs() {
        let hz = |key| dtmf(key, -10).unwrap().freqs.map(|f| f.0);
        assert_eq!(hz('5'), [770, 1336, 0, 0]);
        assert_eq!(hz('#'), [941, 1477, 0, 0]);
        assert_eq!(hz('d'), [941, 1633, 0, 0]);
        assert!(dtmf('x', -10).is_none());
    }
}
