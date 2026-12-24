// SPDX-License-Identifier: GPL-2.0-or-later
//! The echo canceller of a phone whose DSP is the ARM: the Edge B's
//! (`dvf99-css-eac`), on the device's samples.
//!
//! The canceller compares the microphone with what the loudspeaker played
//! at the time.  The card plays a block some time after the engine writes
//! the block, so [`Canceller::played`] keeps the written samples, and
//! [`Canceller::cancel`] takes the ones [`Tuning::reference_delay`] back.

use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;

use dvf99_css_eac::{Eac, HighPass, Params, Profile, mode};

use crate::bands::WB;
use crate::device::AudioPath;
use crate::softdsp::CancellerControl;

const RATE: u32 = 16_000;

/// The longest [`Tuning::reference_delay`]: 80 ms.
const MAX_REFERENCE_DELAY: usize = 8 * WB;

/// A path's settings.
struct Tuning {
    params: Params,
    /// [`mode`] bits.
    mode: u16,
    /// Samples from a write to when the microphone's block of the same tick
    /// holds the write's echo.  Playback runs two blocks behind the writes
    /// (`PcmConfig::voice` in the hardware layer).  The filter covers echoes
    /// up to 25 ms later than this, and no earlier ones.
    reference_delay: usize,
}

/// The T54W's settings.  They start from the Edge B's.
fn t54w(path: AudioPath) -> Tuning {
    let (profile, mode) = match path {
        AudioPath::Handset => (Profile::Handset, mode::ON),
        AudioPath::Headset => (Profile::Headset, mode::ON),
        AudioPath::Speaker => (Profile::Speaker, mode::NONLINEAR),
    };
    Tuning {
        params: profile.params(),
        mode,
        reference_delay: 2 * WB,
    }
}

pub(crate) struct Canceller {
    control: Arc<CancellerControl>,
    eac: Box<Eac>,
    mic_filter: HighPass,
    far_filter: HighPass,
    /// The path's own delay.
    reference_delay: usize,
    /// The newest samples written, the last of them at the end.
    played: Box<[i16; MAX_REFERENCE_DELAY + WB]>,
}

impl Canceller {
    pub(crate) fn new(control: Arc<CancellerControl>) -> Canceller {
        let mut c = Canceller {
            control,
            eac: Box::new(Eac::new()),
            mic_filter: HighPass::new(RATE),
            far_filter: HighPass::new(RATE),
            reference_delay: 0,
            played: Box::new([0; MAX_REFERENCE_DELAY + WB]),
        };
        c.start(AudioPath::Handset);
        c
    }

    /// Starts over on `path`.
    pub(crate) fn start(&mut self, path: AudioPath) {
        let t = t54w(path);
        self.eac
            .reset(RATE, t.mode, &t.params)
            .expect("the settings are constants that the canceller takes");
        self.mic_filter = HighPass::new(RATE);
        self.far_filter = HighPass::new(RATE);
        self.reference_delay = t.reference_delay;
        self.played.fill(0);
        self.control.erle_q8.store(0, Relaxed);
    }

    /// Takes a block as written to the device.
    pub(crate) fn played(&mut self, pcm: &[i16; WB]) {
        self.played.copy_within(WB.., 0);
        let newest = &mut self.played[MAX_REFERENCE_DELAY..];
        for (to, from) in newest.iter_mut().zip(pcm) {
            *to = self.far_filter.filter(*from);
        }
    }

    /// The microphone's block without the echo.
    pub(crate) fn cancel(&mut self, mic: &[i16; WB]) -> [i16; WB] {
        if !self.control.on.load(Relaxed) || self.control.bluetooth.load(Relaxed) {
            return *mic;
        }
        let mic = mic.map(|s| self.mic_filter.filter(s));
        let delay = match self.control.reference_delay.load(Relaxed) {
            0 => self.reference_delay,
            samples => samples.min(MAX_REFERENCE_DELAY),
        };
        let far = &self.played[MAX_REFERENCE_DELAY - delay..][..WB];
        let mut out = [0; WB];
        let report = self.eac.process(&mic, far, &mut out);
        self.control.erle_q8.store(report.erle, Relaxed);
        out
    }
}
