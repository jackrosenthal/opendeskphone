use crate::dclass;

/// How the codecs and the speaker run at one sample rate.
///
/// On each frame interrupt the DRT offers `words` 32-bit words per codec in
/// each direction, two 16-bit sample slots to a word (the first in bits
/// 15:0).  One PCM sample fills `step` consecutive slots: capture keeps the
/// first of them, and playback repeats the sample in all of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mode {
    pub rate: u32,
    /// The DRT's `drt_con` register: its filters' rate modes.
    pub drt_con: u32,
    pub words: usize,
    pub step: usize,
    pub speaker: dclass::Config,
}

impl Mode {
    /// PCM samples per codec and frame interrupt.
    pub const fn samples(&self) -> usize {
        2 * self.words / self.step
    }

    const fn valid(&self) -> bool {
        self.words >= 1
            && self.words <= MAX_WORDS
            && (self.step == 1 || self.step == 2 || self.step == 4)
            && (2 * self.words).is_multiple_of(self.step)
    }
}

/// Sample words of a codec in each direction.
pub const MAX_WORDS: usize = 4;

/// The supported rates.
pub static MODES: [Mode; 2] = [
    Mode {
        rate: 8000,
        drt_con: 0x4200,
        words: 1,
        step: 2,
        speaker: dclass::Config::new(8000),
    },
    Mode {
        rate: 16000,
        drt_con: 0x4214,
        words: 2,
        step: 2,
        speaker: dclass::Config::new(16000),
    },
];

const _: () = {
    let mut i = 0;
    while i < MODES.len() {
        assert!(MODES[i].valid());
        i += 1;
    }
};

/// The mode for `rate`, if supported.
pub fn mode(rate: u32) -> Option<&'static Mode> {
    MODES.iter().find(|m| m.rate == rate)
}
