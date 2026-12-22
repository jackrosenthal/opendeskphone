use crate::ec::{Bridge, Queues};
use crate::mode::MAX_WORDS;
use crate::{Mode, Region, dclass, mode};
use core::mem::{offset_of, size_of};
use dvf99_css_shm::{CANCELLERS, Control, STREAMS, Stream, error, state, stream, stream_offset};

/// The audio blocks, as the engine drives them.
pub trait Hardware {
    /// Starts both codecs of the DRT in `mode`.
    fn drt_start(&mut self, mode: &Mode);
    fn drt_stop(&mut self);
    /// Input word `word` of `codec` (0 or 1).
    fn drt_read(&mut self, codec: usize, word: usize) -> u32;
    /// Sets output word `word` of `codec`.
    fn drt_write(&mut self, codec: usize, word: usize, value: u32);
    fn speaker_start(&mut self, config: &dclass::Config);
    fn speaker_stop(&mut self);
    /// Free entries in the speaker's FIFO.
    fn speaker_free(&mut self) -> usize;
    fn speaker_write(&mut self, sample: i16);
    /// Rings the host's doorbell with `payload`, unless the last ring is
    /// still pending.
    fn doorbell(&mut self, payload: u32);
}

const fn bit(n: usize) -> u32 {
    1 << n
}

const ALL: u32 = (1 << STREAMS) - 1;
const DRT: u32 =
    bit(stream::CAPTURE1) | bit(stream::CAPTURE2) | bit(stream::PLAYBACK1) | bit(stream::PLAYBACK2);
const SPEAKER: u32 = bit(stream::SPEAKER);

#[derive(Clone, Copy, Debug, Default)]
struct Ring {
    offset: usize,
    size: u32,
    period: u32,
    position: u32,
    /// Samples since the last period.
    elapsed: u32,
}

impl Ring {
    /// Stream `n`'s geometry from the control block, if the ring fits the
    /// region.
    fn load(shm: &Region, n: usize) -> Option<Ring> {
        let at = |field| shm.read(stream_offset(n) + field) as usize;
        let offset = at(offset_of!(Stream, offset));
        let size = at(offset_of!(Stream, size));
        let period = at(offset_of!(Stream, period));
        let end = size.checked_mul(2).and_then(|b| b.checked_add(offset))?;
        if offset % 2 != 0 || offset < size_of::<Control>() || size == 0 || period == 0 {
            return None;
        }
        if end > shm.len() {
            return None;
        }
        Some(Ring {
            offset,
            size: size as u32,
            period: period as u32,
            position: 0,
            elapsed: 0,
        })
    }

    fn address(&self) -> usize {
        self.offset + 2 * self.position as usize
    }

    /// Moves past one sample; true if a period has passed.
    fn advance(&mut self) -> bool {
        self.position += 1;
        if self.position == self.size {
            self.position = 0;
        }
        self.elapsed += 1;
        if self.elapsed == self.period {
            self.elapsed = 0;
            return true;
        }
        false
    }

    fn put(&mut self, shm: &mut Region, samples: &[i16]) -> bool {
        let mut passed = false;
        for &s in samples {
            shm.write_sample(self.address(), s);
            passed |= self.advance();
        }
        passed
    }

    fn take(&mut self, shm: &Region, samples: &mut [i16]) -> bool {
        let mut passed = false;
        for s in samples {
            *s = shm.read_sample(self.address());
            passed |= self.advance();
        }
        passed
    }
}

/// Moves samples between the audio blocks and the rings, and through the
/// echo cancellers' `queues`.
pub struct Engine<'a> {
    mode: &'static Mode,
    frames: u32,
    active: u32,
    /// Streams the host enabled that the firmware refused; ignored until
    /// the host clears them.
    refused: u32,
    rings: [Ring; STREAMS],
    queues: &'a Queues,
    /// The capture streams' cancellers.
    bridges: [Bridge; CANCELLERS],
}

impl<'a> Engine<'a> {
    pub const fn new(queues: &'a Queues) -> Engine<'a> {
        Engine {
            mode: &mode::MODES[0],
            frames: 0,
            active: 0,
            refused: 0,
            rings: [Ring {
                offset: 0,
                size: 0,
                period: 0,
                position: 0,
                elapsed: 0,
            }; STREAMS],
            queues,
            bridges: [Bridge::new(); CANCELLERS],
        }
    }

    /// Zeroes and then publishes the control block.
    pub fn publish(shm: &mut Region) {
        for offset in (0..size_of::<Control>()).step_by(4) {
            shm.write(offset, 0);
        }
        shm.write(offset_of!(Control, version), dvf99_css_shm::VERSION);
        shm.write(offset_of!(Control, state), state::IDLE);
        shm.write(offset_of!(Control, magic), dvf99_css_shm::MAGIC);
    }

    /// Handles one frame interrupt.
    pub fn frame(&mut self, shm: &mut Region, hw: &mut impl Hardware) {
        self.frames = self.frames.wrapping_add(1);
        shm.write(offset_of!(Control, frames), self.frames);
        let enable = shm.read(offset_of!(Control, enable)) & ALL;
        self.refused &= enable;
        let enable = enable & !self.refused;
        if enable != self.active {
            self.reconfigure(shm, hw, enable);
        }

        let mut passed = false;
        let mut mic = [[0i16; 2 * MAX_WORDS]; CANCELLERS];
        if self.active & DRT != 0 {
            passed |= self.drt(shm, hw, &mut mic);
        }
        if self.active & SPEAKER != 0 {
            passed |= self.speaker(shm, hw);
        }
        passed |= self.cancel(shm, &mic);
        for n in 0..STREAMS {
            if self.active & bit(n) != 0 {
                let position = stream_offset(n) + offset_of!(Stream, position);
                shm.write(position, self.rings[n].position);
            }
        }
        if passed {
            hw.doorbell(self.frames);
        }
    }

    fn reconfigure(&mut self, shm: &mut Region, hw: &mut impl Hardware, mut enable: u32) {
        let requested = enable & !self.active;
        let mut code = error::NONE;
        if self.active == 0 {
            match mode::mode(shm.read(offset_of!(Control, rate))) {
                Some(m) => self.mode = m,
                None => {
                    code = error::RATE;
                    self.refused |= enable;
                    enable = 0;
                }
            }
        }
        let start = enable & !self.active;
        for n in 0..STREAMS {
            if start & bit(n) == 0 {
                continue;
            }
            match Ring::load(shm, n) {
                Some(ring) => self.rings[n] = ring,
                None => {
                    code = error::GEOMETRY;
                    self.refused |= bit(n);
                    enable &= !bit(n);
                }
            }
        }

        let (before, after) = (self.active, enable);
        if after & DRT != 0 && before & DRT == 0 {
            hw.drt_start(self.mode);
        } else if after & DRT == 0 && before & DRT != 0 {
            hw.drt_stop();
        }
        if after & SPEAKER != 0 && before & SPEAKER == 0 {
            hw.speaker_start(&self.mode.speaker);
        } else if after & SPEAKER == 0 && before & SPEAKER != 0 {
            hw.speaker_stop();
        }

        self.active = enable;
        let (started, changed) = (after & !before, after ^ before);
        for (n, b) in self.bridges.iter_mut().enumerate() {
            let capture = stream::CAPTURE1 + n;
            if started & bit(capture) != 0 {
                b.start(self.queues, shm, n, self.mode.rate);
            } else if changed & bit(capture) != 0 {
                b.on = false;
            } else if !b.on || changed & bit(b.reference) == 0 {
                continue;
            }
            if b.on {
                // The samples already in the speaker's FIFO play first:
                // `speaker` queues as many zeros.
                b.sync(0);
                b.speaker_sync = b.reference == stream::SPEAKER && after & SPEAKER != 0;
            }
        }
        if requested != 0 {
            shm.write(offset_of!(Control, error), code);
        }
        shm.write(offset_of!(Control, active), enable);
        let s = if enable == 0 {
            state::IDLE
        } else {
            state::RUNNING
        };
        shm.write(offset_of!(Control, state), s);
    }

    /// Moves the codecs' samples, and leaves in `mic` those of the capture
    /// streams with a canceller.
    fn drt(
        &mut self,
        shm: &mut Region,
        hw: &mut impl Hardware,
        mic: &mut [[i16; 2 * MAX_WORDS]; CANCELLERS],
    ) -> bool {
        let (words, step, n) = (self.mode.words, self.mode.step, self.mode.samples());
        let mut passed = false;
        for codec in 0..2 {
            let mut slots = [0i16; 2 * MAX_WORDS];
            for w in 0..words {
                let v = hw.drt_read(codec, w);
                slots[2 * w] = v as i16;
                slots[2 * w + 1] = (v >> 16) as i16;
            }
            let capture = stream::CAPTURE1 + codec;
            if self.active & bit(capture) != 0 {
                let samples = &mut mic[codec];
                for (i, s) in samples[..n].iter_mut().enumerate() {
                    *s = slots[i * step];
                }
                if !self.bridges[codec].on {
                    passed |= self.rings[capture].put(shm, &samples[..n]);
                }
            }

            let playback = stream::PLAYBACK1 + codec;
            let mut samples = [0i16; 2 * MAX_WORDS];
            if self.active & bit(playback) != 0 {
                passed |= self.rings[playback].take(shm, &mut samples[..n]);
                self.tap(playback, 0, &samples[..n]);
            }
            for w in 0..words {
                let lo = samples[2 * w / step] as u16 as u32;
                let hi = samples[(2 * w + 1) / step] as u16 as u32;
                hw.drt_write(codec, w, hi << 16 | lo);
            }
        }
        passed
    }

    fn speaker(&mut self, shm: &mut Region, hw: &mut impl Hardware) -> bool {
        let n = hw.speaker_free().min(dclass::FIFO_DEPTH);
        let mut samples = [0i16; dclass::FIFO_DEPTH];
        let passed = self.rings[stream::SPEAKER].take(shm, &mut samples[..n]);
        for &s in &samples[..n] {
            hw.speaker_write(s);
        }
        self.tap(stream::SPEAKER, dclass::FIFO_DEPTH - n, &samples[..n]);
        passed
    }

    /// Queues the samples that `playback` took for the cancellers whose
    /// reference `playback` is; `queued` is how many samples the output
    /// held before.
    fn tap(&mut self, playback: usize, queued: usize, samples: &[i16]) {
        for b in &mut self.bridges {
            if b.on && b.reference == playback {
                if b.speaker_sync {
                    b.speaker_sync = false;
                    b.sync(queued);
                }
                b.push(samples);
            }
        }
    }

    /// Runs the capture streams with a canceller through their bridges.
    fn cancel(&mut self, shm: &mut Region, mic: &[[i16; 2 * MAX_WORDS]; CANCELLERS]) -> bool {
        let n = self.mode.samples();
        let mut passed = false;
        for (c, b) in self.bridges.iter_mut().enumerate() {
            let capture = stream::CAPTURE1 + c;
            if !b.on || self.active & bit(capture) == 0 {
                continue;
            }
            let mut out = [0i16; 2 * MAX_WORDS];
            for (o, &m) in out[..n].iter_mut().zip(&mic[c][..n]) {
                *o = b.sample(self.queues, c, m);
            }
            passed |= self.rings[capture].put(shm, &out[..n]);
        }
        passed
    }
}

/// Records a fault in the control block.
pub fn fault(shm: &mut Region, code: u32, address: u32) {
    shm.write(offset_of!(Control, fault), code);
    shm.write(offset_of!(Control, fault_address), address);
    shm.write(offset_of!(Control, state), state::FAULT);
}
