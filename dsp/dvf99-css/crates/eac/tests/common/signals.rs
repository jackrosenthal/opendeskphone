//! Deterministic test signals in integer arithmetic, so that every host
//! makes the same samples: a far end of noise bursts shaped like syllables,
//! its echo through a decaying room response, near-end noise, and a near-end
//! talker.

use dvf99_css_eac::{Profile, mode};

/// A test case.
#[derive(Clone, Copy, Debug)]
pub struct Scenario {
    pub name: &'static str,
    pub rate: u32,
    pub profile: Profile,
    pub mode: u16,
    pub blocks: usize,
    /// The far end's level while active, in RMS.
    pub far_rms: i32,
    /// Clips the loudspeaker's drive at this level, for a nonlinear echo.
    pub clip: Option<i32>,
    /// The echo path changes at this block.
    pub change: Option<usize>,
    /// The near-end talker's blocks.
    pub near: Option<(usize, usize)>,
    /// The mic's background noise, in RMS.
    pub noise_rms: i32,
    pub seed: u32,
}

/// The scenarios with stock's output in `tests/stock/`.
pub const STOCK: &[Scenario] = &[
    Scenario {
        name: "handset-16k",
        rate: 16000,
        profile: Profile::Handset,
        mode: mode::ON,
        blocks: 300,
        far_rms: 3000,
        clip: None,
        change: Some(180),
        near: Some((230, 270)),
        noise_rms: 18,
        seed: 1,
    },
    Scenario {
        name: "headset-16k",
        rate: 16000,
        profile: Profile::Headset,
        mode: mode::ON,
        blocks: 200,
        far_rms: 2000,
        clip: None,
        change: None,
        near: Some((120, 160)),
        noise_rms: 18,
        seed: 2,
    },
    Scenario {
        name: "speaker-16k",
        rate: 16000,
        profile: Profile::Speaker,
        mode: mode::NONLINEAR,
        blocks: 300,
        far_rms: 12000,
        clip: Some(16000),
        change: Some(150),
        near: Some((220, 260)),
        noise_rms: 18,
        seed: 3,
    },
    Scenario {
        name: "speaker-on-16k",
        rate: 16000,
        profile: Profile::Speaker,
        mode: mode::ON,
        blocks: 200,
        far_rms: 6000,
        clip: None,
        change: None,
        near: Some((100, 140)),
        noise_rms: 18,
        seed: 4,
    },
    Scenario {
        name: "handset-8k",
        rate: 8000,
        profile: Profile::Handset,
        mode: mode::ON,
        blocks: 300,
        far_rms: 3000,
        clip: None,
        change: Some(180),
        near: Some((230, 270)),
        noise_rms: 18,
        seed: 5,
    },
    Scenario {
        name: "speaker-8k",
        rate: 8000,
        profile: Profile::Speaker,
        mode: mode::NONLINEAR,
        blocks: 200,
        far_rms: 12000,
        clip: Some(16000),
        change: None,
        near: Some((120, 160)),
        noise_rms: 18,
        seed: 6,
    },
];

pub struct Rng(u32);

impl Rng {
    pub fn new(seed: u32) -> Rng {
        Rng(seed.wrapping_mul(0x9e37_79b9) | 1)
    }

    pub fn next(&mut self) -> u32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.0 = x;
        x
    }

    /// Uniform in [lo, hi).
    pub fn range(&mut self, lo: usize, hi: usize) -> usize {
        lo + self.next() as usize % (hi - lo)
    }

    /// White noise of about `rms`.
    pub fn noise(&mut self, rms: i32) -> i32 {
        // A uniform s16 has an RMS of 18919.
        ((i64::from(self.next() as i32 >> 16) * i64::from(rms)) / 18919) as i32
    }
}

/// Bursts of resonant noise: 120-300 ms on, 50-400 ms off, with 10 ms
/// ramps.
pub fn talker(rng: &mut Rng, rate: u32, n: usize, rms: i32) -> Vec<i32> {
    let ms = |m: usize| m * rate as usize / 1000;
    let mut out = vec![0; n];
    let mut t = ms(100);
    let ramp = ms(10);
    while t < n {
        let len = rng.range(ms(120), ms(300));
        // A resonance between 300 Hz and 1 kHz of pole radius 0.957:
        // y = x + a1 y' + a2 y'', Q14.
        let (lo, hi) = if rate == 16000 {
            (29000, 31100)
        } else {
            (22300, 30400)
        };
        let a1 = rng.range(lo, hi) as i64;
        let a2 = -15000i64;
        let (mut y1, mut y2) = (0i64, 0i64);
        let m = len.min(n - t);
        let mut burst = vec![0i64; m];
        for y in burst.iter_mut() {
            let x = i64::from(rng.noise(1000));
            *y = x + ((a1 * y1 + a2 * y2) >> 14);
            y2 = y1;
            y1 = *y;
        }
        let power = burst.iter().map(|y| y * y).sum::<i64>() / m as i64;
        let level = power.isqrt().max(1);
        for (i, y) in burst.iter().enumerate() {
            let env = i.min(len - i).min(ramp) as i64;
            out[t + i] = (y * i64::from(rms) * env / (level * ramp as i64)) as i32;
        }
        t += len + rng.range(ms(50), ms(400));
    }
    out
}

/// A room response: a bulk delay, a direct tap, then 20 ms of noise decaying
/// 40 dB, in Q15, for about 10 dB of echo loss.
pub fn room(rng: &mut Rng, rate: u32, delay: usize) -> Vec<i32> {
    let len = 20 * rate as usize / 1000;
    // 0.01^(1/len), per tap, Q15.
    let decay: i64 = if rate == 16000 { 32296 } else { 31862 };
    let mut h = vec![0; delay + len];
    let mut a: i64 = 6000;
    h[delay] = 8000;
    for k in 1..len {
        h[delay + k] = ((i64::from(rng.next() as i32 >> 16) * a) >> 15) as i32;
        a = (a * decay) >> 15;
    }
    h
}

fn convolve(x: &[i32], h: &[i32]) -> Vec<i32> {
    (0..x.len())
        .map(|n| {
            let acc: i64 = h
                .iter()
                .enumerate()
                .filter(|&(k, _)| k <= n)
                .map(|(k, &c)| i64::from(c) * i64::from(x[n - k]))
                .sum();
            (acc >> 15) as i32
        })
        .collect()
}

fn sat(x: i32) -> i16 {
    x.clamp(-32768, 32767) as i16
}

/// The far end, the mic, and the mic's clean near-end talker.
pub struct Signals {
    pub far: Vec<i16>,
    pub mic: Vec<i16>,
    pub near: Vec<i16>,
}

impl Scenario {
    pub fn block(&self) -> usize {
        self.rate as usize / 100
    }

    pub fn signals(&self) -> Signals {
        let n = self.blocks * self.block();
        let mut rng = Rng::new(self.seed);
        let far: Vec<i16> = talker(&mut rng, self.rate, n, self.far_rms)
            .into_iter()
            .map(sat)
            .collect();
        let drive: Vec<i32> = far
            .iter()
            .map(|&x| match self.clip {
                Some(c) => i32::from(x).clamp(-c, c),
                None => i32::from(x),
            })
            .collect();
        let h1 = room(&mut rng, self.rate, 16);
        let h2 = room(&mut rng, self.rate, 24);
        let split = self.change.map_or(n, |b| b * self.block());
        let mut echo = convolve(&drive, &h1);
        if split < n {
            let other = convolve(&drive, &h2);
            echo[split..].copy_from_slice(&other[split..]);
        }
        let mut near = vec![0; n];
        if let Some((a, b)) = self.near {
            let talk = talker(
                &mut rng,
                self.rate,
                (b - a) * self.block(),
                self.far_rms / 2,
            );
            near[a * self.block()..b * self.block()].copy_from_slice(&talk);
        }
        let mic = (0..n)
            .map(|i| sat(echo[i] + near[i] + rng.noise(self.noise_rms)))
            .collect();
        Signals {
            far,
            mic,
            near: near.into_iter().map(sat).collect(),
        }
    }
}
