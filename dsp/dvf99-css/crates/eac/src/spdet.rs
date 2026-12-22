//! Stock's far-end and mic speech detectors (`eac_spdet`, `SPDET_sad`).

use crate::dsp::{energy, smull, smulwb};
use crate::status;

/// Decisions of [`Sad::count`] that mean speech.
const SPEECH: u32 = 14;

/// One of `SPDET_sad`'s detectors: a peak envelope against a slowly rising
/// floor.  Stock's six words at 0x9c (far end) and 0xb4 (mic).
pub(crate) struct Sad {
    /// The envelope's decay and attack, Q15 (0x9c, 0x9e; 0xb4, 0xb6).
    pub(crate) decay: i16,
    pub(crate) attack: i16,
    /// The margin over the floor (0xa0; 0xb8) and the envelope's scale,
    /// Q15 (0xa2; 0xba).
    pub(crate) margin: i16,
    pub(crate) scale: i16,
    /// The floor's rise a decision (0xa4; 0xbc) and ceiling (0xa8; 0xc0).
    pub(crate) floor_inc: i32,
    pub(crate) floor_max: i32,
    /// 0xac and 0xb0; 0xc4 and 0xc8.
    pub(crate) env: i32,
    pub(crate) floor: i32,
}

impl Sad {
    const ZERO: Sad = Sad {
        decay: 0,
        attack: 0,
        margin: 0,
        scale: 0,
        floor_inc: 0,
        floor_max: 0,
        env: 0,
        floor: 0,
    };

    const fn new(scale: i16) -> Sad {
        Sad {
            decay: 0x7d70,
            attack: 0x5999,
            margin: 99,
            scale,
            floor_inc: 0x4000,
            floor_max: 0x0800_0000,
            env: 0,
            floor: 0,
        }
    }

    /// `SPDET_sad`: the decisions above the floor, over every third
    /// sample of 80 or every sixth of 160.
    fn count(&mut self, x: &[i16]) -> u32 {
        let stride = if x.len() >= 128 { 6 } else { 3 };
        let margin = i32::from(self.margin) << 16;
        let mut n = 0;
        for &v in x.iter().step_by(stride) {
            let a = (2 * i32::from(v).abs()).min(0x7fff) << 16;
            self.env = if self.env >= a {
                smulwb(self.env, self.decay) << 1
            } else {
                a.wrapping_add(smulwb(self.env.wrapping_sub(a), self.attack) << 1)
            };
            if (smulwb(self.env, self.scale) << 1).wrapping_sub(self.floor) > margin {
                n += 1;
            }
            self.floor = self
                .floor
                .wrapping_add(self.floor_inc)
                .min(self.floor_max)
                .min(self.env);
        }
        n
    }
}

/// Stock's `eac_spdet` state: the far end's detector and the mic's.
pub(crate) struct Spdet {
    pub(crate) far: Sad,
    pub(crate) mic: Sad,
}

impl Spdet {
    pub(crate) const ZERO: Spdet = Spdet {
        far: Sad::ZERO,
        mic: Sad::ZERO,
    };

    const fn startup() -> Spdet {
        Spdet {
            far: Sad::new(0x4000),
            mic: Sad::new(0x7333),
        }
    }

    /// `EAC_startup`'s and `EAC_reset`'s values.
    pub(crate) fn reset(&mut self) {
        *self = Spdet::startup();
    }

    /// `eac_spdet` on a block (a multiple of 16 samples) of the delayed far
    /// end and of the mic: sets the far-end, mic, loud far-end, and onset
    /// bits of `status`, clears [`status::NONLINEAR_ATTENUATION`], and
    /// copies the result to `x70`.
    pub(crate) fn detect(
        &mut self,
        far: &[i16],
        mic: &[i16],
        status: &mut u16,
        x70: &mut i16,
        x_clip: i16,
    ) {
        let mut st = *status
            & !(status::FAR_END
                | status::MIC_ACTIVE
                | status::FAR_END_LOUD
                | status::NONLINEAR_ATTENUATION
                | status::FAR_END_ONSET);
        if energy(far) >= smull(i32::from(x_clip as u16), (far.len() as i32) << 16) {
            st |= status::FAR_END_LOUD;
        }
        if self.far.count(far) >= SPEECH {
            st |= status::FAR_END;
            if *x70 as u16 & status::FAR_END == 0 {
                st |= status::FAR_END_ONSET;
            }
        }
        if self.mic.count(mic) >= SPEECH {
            st |= status::MIC_ACTIVE;
        }
        *status = st;
        *x70 = st as i16;
    }
}
