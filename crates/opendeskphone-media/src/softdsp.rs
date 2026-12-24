// SPDX-License-Identifier: GPL-2.0-or-later
//! The engine's DSP for a phone that has none to give jobs to: the D80, the
//! Edge B, and the T5x.
//!
//! The D40 thru D70 have a voice DSP beside the ARM, which runs the echo
//! cancellers, the receive gain, and the codecs other than G.711
//! ([`crate::vpmdsp`]).  The D80 has a voice processor of another kind, a
//! ZL38040, between the SoC and the microphones and loudspeakers: it cancels
//! the echo by itself, on every path, and nothing is sent to it but the
//! audio.  On the Edge B, the CSS, the core that moves the audio, cancels
//! the echo below the PCM devices.  The T5x has only its codec.  So what the engine asks of a DSP is done
//! here, on the ARM, or not at all:
//!
//! - The band buffers: the two-band filter bank of [`crate::bands`], as
//!   for the old family, whose front end is at 16 kHz too.
//! - The cancellers: on the T5x, [`crate::aec`] on the device's samples.
//!   Elsewhere nothing: the audio passes as it is.
//! - The receive gain: applied to the samples on their way to the front
//!   end.  The voice processor takes them as the far end's signal, at the
//!   level they are played at.  On the T5x, whose gain can exceed 0 dB,
//!   through a limiter.
//! - Codecs: G.722, with the `audio-codec` crate's coder, as the stock
//!   firmware runs it in software too (its PJSIP's), and on the T5x that
//!   crate's G.729 and Opus.  G.711 the engine runs itself, and G.726 has
//!   no coder here.

#[cfg(feature = "canceller")]
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize};

use audio_codec::g722::{G722Decoder, G722Encoder};
use audio_codec::{Decoder, Encoder};
#[cfg(feature = "codecs")]
use audio_codec::{
    g729::{G729Decoder, G729Encoder},
    opus::{OpusDecoder, OpusEncoder},
};
#[cfg(feature = "codecs")]
use opendeskphone_vpm::vpm::opus;
use opendeskphone_vpm::{Codec, Error, Family};

#[cfg(feature = "codecs")]
use crate::bands::NB;
use crate::bands::{BandFrame, Combine2, SWB, Split2, WB, scale};
use crate::device::{AudioPath, Dsp, DspResult};
use crate::limiter::Limiter;

const SLOTS: usize = crate::vpmdsp::SLOTS;

/// A gain in dB * 256 as a factor in Q12 (4096 is unity).
pub fn gain_q12(db_q8: i16) -> i32 {
    (4096.0 * 10f64.powf(f64::from(db_q8) / 256.0 / 20.0)).round() as i32
}

/// What other threads set and see of a running canceller.
pub struct CancellerControl {
    /// The canceller runs.  Off, the microphone passes as captured.
    pub on: AtomicBool,
    /// The device is a Bluetooth headset, which cancels its echo.
    pub bluetooth: AtomicBool,
    /// Samples in place of the path's reference delay, or 0.
    pub reference_delay: AtomicUsize,
    /// The echo return loss enhancement, in dB * 256.
    pub erle_q8: AtomicI32,
}

impl Default for CancellerControl {
    fn default() -> Self {
        CancellerControl {
            on: AtomicBool::new(true),
            bluetooth: AtomicBool::new(false),
            reference_delay: AtomicUsize::new(0),
            erle_q8: AtomicI32::new(0),
        }
    }
}

/// See the module's description.
pub struct SoftDsp {
    #[cfg(feature = "canceller")]
    canceller: Option<crate::aec::Canceller>,
    /// Receive gain of each path, Q12.
    gains: [i32; 3],
    limiter: Option<Limiter>,
    dev_split: Split2,
    dev_combine: Combine2,
    stream_split: [Split2; SLOTS],
    stream_combine: [Combine2; SLOTS],
    codecs: &'static [Codec],
    /// Each stream slot's coder, while it has one open.
    coders: [Option<Coder>; SLOTS],
}

enum Coder {
    G722(Box<(G722Encoder, G722Decoder)>),
    #[cfg(feature = "codecs")]
    G729(Box<(G729Encoder, G729Decoder)>),
    #[cfg(feature = "codecs")]
    Opus(Box<OpusCoder>),
}

#[cfg(feature = "codecs")]
struct OpusCoder {
    encoder: OpusEncoder,
    decoder: OpusDecoder,
    /// Samples of the last packet, which a lost one is taken to have.
    last: usize,
}

/// The encoder's effort, 0 to 10.  From 2 on, a frame costs twice the time,
/// all of which one tick of the engine pays.
#[cfg(feature = "codecs")]
const OPUS_COMPLEXITY: i32 = 1;

#[cfg(feature = "codecs")]
impl OpusCoder {
    fn new() -> OpusCoder {
        let mut encoder = OpusEncoder::new(opus::RATE, 1);
        encoder.set_bitrate(24_000);
        encoder.set_complexity(OPUS_COMPLEXITY);
        OpusCoder {
            encoder,
            decoder: OpusDecoder::new(opus::RATE, 1),
            last: opus::FRAME_SAMPLES,
        }
    }

    /// Decodes a packet, or conceals a lost one.  A packet the decoder
    /// refuses, e.g., of more than 20 ms, counts as lost.
    fn decode(&mut self, packet: Option<&[u8]>, pcm: &mut [i16]) -> DspResult<usize> {
        // The decoder follows the packets between mono and stereo.
        let mut out = [0; 2 * opus::FRAME_SAMPLES];
        let decoded = packet.and_then(|p| self.decoder.decode_into(p, &mut out).ok());
        let n = match decoded {
            Some(n) if n > 0 => n,
            _ => self
                .decoder
                .conceal_into(self.last, &mut out)
                .map_err(|_| Error::Invalid)?,
        };
        let channels = usize::from(self.decoder.channels());
        let n = (n / channels).min(pcm.len());
        for (to, from) in pcm.iter_mut().zip(out[..n * channels].chunks(channels)) {
            *to = (from.iter().map(|s| i32::from(*s)).sum::<i32>() / channels as i32) as i16;
        }
        self.last = n;
        Ok(n)
    }
}

/// G.722's frame as the engine codes it: 10 ms, 160 samples at 16 kHz in
/// 80 bytes.
const G722_SAMPLES: usize = WB;
const G722_BYTES: usize = WB / 2;

impl Default for SoftDsp {
    fn default() -> Self {
        Self::new()
    }
}

impl SoftDsp {
    pub fn new() -> SoftDsp {
        let g = opendeskphone_vpm::startup::tuning(Family::Old).gains;
        SoftDsp {
            #[cfg(feature = "canceller")]
            canceller: None,
            gains: [g.handset, g.headset, g.speaker].map(gain_q12),
            limiter: None,
            dev_split: Split2::new(),
            dev_combine: Combine2::new(),
            stream_split: [const { Split2::new() }; SLOTS],
            stream_combine: [const { Combine2::new() }; SLOTS],
            codecs: Self::CODECS,
            coders: [const { None }; SLOTS],
        }
    }

    /// With the echo canceller, on a phone with none in its hardware.
    #[cfg(feature = "canceller")]
    pub fn with_canceller(control: Arc<CancellerControl>) -> SoftDsp {
        SoftDsp {
            canceller: Some(crate::aec::Canceller::new(control)),
            ..SoftDsp::new()
        }
    }

    /// What the engine gives a DSP to run that can run here.
    pub const CODECS: &'static [Codec] = &[Codec::G722];

    /// The same on a phone with a faster ARM ([`SoftDsp::running`]).
    #[cfg(feature = "codecs")]
    pub const MORE_CODECS: &'static [Codec] = &[Codec::G722, Codec::G729, Codec::Opus];

    /// Runs `codecs` in place of [`SoftDsp::CODECS`].
    pub fn running(self, codecs: &'static [Codec]) -> SoftDsp {
        SoftDsp { codecs, ..self }
    }

    /// Limits what the receive gain takes past full scale, in place of
    /// clipping.  Delays every path by 1 ms.
    pub fn limiting(self) -> SoftDsp {
        SoftDsp {
            limiter: Some(Limiter::new()),
            ..self
        }
    }

    fn slot(slot: usize) -> DspResult<usize> {
        if slot < SLOTS {
            Ok(slot)
        } else {
            Err(Error::Invalid)
        }
    }
}

impl Dsp for SoftDsp {
    /// The old family's: a front end at 16 kHz, and the filter bank on the
    /// ARM.
    fn family(&self) -> Family {
        Family::Old
    }

    fn start(&mut self, _force: bool) -> DspResult<()> {
        Ok(())
    }

    fn startup_summary(&self) -> Option<String> {
        Some("no DSP: the filter bank and the receive gain run on the ARM".into())
    }

    fn attach(&mut self, path: AudioPath, rx_gain_q8: i16, _tone: bool) -> DspResult<()> {
        self.gains[path.index()] = gain_q12(rx_gain_q8);
        self.dev_split.reset();
        self.dev_combine.reset();
        if let Some(l) = &mut self.limiter {
            *l = Limiter::new();
        }
        #[cfg(feature = "canceller")]
        if let Some(c) = &mut self.canceller {
            c.start(path);
        }
        Ok(())
    }

    fn detach(&mut self, _path: AudioPath) -> DspResult<()> {
        Ok(())
    }

    fn set_rx_gain(&mut self, path: AudioPath, rx_gain_q8: i16) -> DspResult<()> {
        self.gains[path.index()] = gain_q12(rx_gain_q8);
        Ok(())
    }

    fn set_tone_mode(&mut self, _path: AudioPath, _tone: bool) -> DspResult<()> {
        Ok(())
    }

    fn mic_to_bands(
        &mut self,
        _path: AudioPath,
        pcm: &[i16],
        out: &mut BandFrame,
    ) -> DspResult<()> {
        let pcm: &[i16; WB] = pcm.try_into().map_err(|_| Error::Invalid)?;
        #[cfg(feature = "canceller")]
        let pcm = &match &mut self.canceller {
            Some(c) => c.cancel(pcm),
            None => *pcm,
        };
        self.dev_split.run(pcm, &mut out.nb, &mut out.hi1);
        out.hi2 = [0; SWB];
        Ok(())
    }

    fn bands_to_speaker(
        &mut self,
        path: AudioPath,
        bands: &BandFrame,
        pcm: &mut [i16],
    ) -> DspResult<()> {
        let pcm: &mut [i16; WB] = pcm.try_into().map_err(|_| Error::Invalid)?;
        self.dev_combine.run(&bands.nb, &bands.hi1, pcm);
        let gain = self.gains[path.index()];
        match &mut self.limiter {
            Some(l) => l.scale(pcm, gain),
            None => scale(pcm, gain),
        }
        #[cfg(feature = "canceller")]
        if let Some(c) = &mut self.canceller {
            c.played(pcm);
        }
        Ok(())
    }

    fn ingress(&mut self, _path: AudioPath, _frame: &mut BandFrame) -> DspResult<()> {
        Ok(())
    }

    fn egress(&mut self, _path: AudioPath, _frame: &mut BandFrame) -> DspResult<()> {
        Ok(())
    }

    fn poll(&mut self, _path: AudioPath) -> DspResult<()> {
        Ok(())
    }

    fn wb_to_bands(&mut self, slot: usize, wb: &[i16; WB], out: &mut BandFrame) -> DspResult<()> {
        let slot = Self::slot(slot)?;
        self.stream_split[slot].run(wb, &mut out.nb, &mut out.hi1);
        out.hi2 = [0; SWB];
        Ok(())
    }

    fn bands_to_wb(&mut self, slot: usize, bands: &BandFrame, wb: &mut [i16; WB]) -> DspResult<()> {
        let slot = Self::slot(slot)?;
        self.stream_combine[slot].run(&bands.nb, &bands.hi1, wb);
        Ok(())
    }

    fn codec_open(&mut self, slot: usize, codec: Codec) -> DspResult<()> {
        let slot = Self::slot(slot)?;
        self.coders[slot] = None;
        let coder = match codec {
            _ if !self.codecs.contains(&codec) => None,
            // 64 kbit/s, the one mode RTP carries.
            Codec::G722 => Some(Coder::G722(Box::new((
                G722Encoder::new(),
                G722Decoder::new(),
            )))),
            #[cfg(feature = "codecs")]
            Codec::G729 => Some(Coder::G729(Box::new((
                G729Encoder::new(),
                G729Decoder::new(),
            )))),
            #[cfg(feature = "codecs")]
            Codec::Opus => Some(Coder::Opus(Box::new(OpusCoder::new()))),
            _ => None,
        };
        self.coders[slot] = Some(coder.ok_or(Error::Unsupported(
            "a codec without software for this phone",
        ))?);
        self.stream_split[slot].reset();
        self.stream_combine[slot].reset();
        Ok(())
    }

    fn encode(&mut self, slot: usize, pcm: &[i16], out: &mut [u8]) -> DspResult<usize> {
        let coder = self.coders[Self::slot(slot)?]
            .as_mut()
            .ok_or(Error::Invalid)?;
        let (samples, coded) = match coder {
            Coder::G722(c) => (G722_SAMPLES, c.0.encode_into(pcm, out)),
            #[cfg(feature = "codecs")]
            Coder::G729(c) => (NB, c.0.encode_into(pcm, out)),
            #[cfg(feature = "codecs")]
            Coder::Opus(c) => (opus::FRAME_SAMPLES, c.encoder.encode_into(pcm, out)),
        };
        match coded {
            Ok(n) if pcm.len() == samples => Ok(n),
            _ => Err(Error::Invalid),
        }
    }

    fn decode(&mut self, slot: usize, frame: &[u8], pcm: &mut [i16]) -> DspResult<usize> {
        let coder = self.coders[Self::slot(slot)?]
            .as_mut()
            .ok_or(Error::Invalid)?;
        let decoded = match coder {
            Coder::G722(c) if frame.len() == G722_BYTES => c.1.decode_into(frame, pcm),
            Coder::G722(_) => return Err(Error::Invalid),
            // A speech frame, or a SID frame of 2 bytes.
            #[cfg(feature = "codecs")]
            Coder::G729(c) if matches!(frame.len(), 10 | 2) => c.1.decode_into(frame, pcm),
            #[cfg(feature = "codecs")]
            Coder::G729(_) => return Err(Error::Invalid),
            #[cfg(feature = "codecs")]
            Coder::Opus(c) => return c.decode(Some(frame), pcm),
        };
        decoded.map_err(|_| Error::Invalid)
    }

    /// A lost G.722 frame plays as silence, as on the phones with the DSP.
    fn decode_lost(&mut self, slot: usize, pcm: &mut [i16]) -> DspResult<usize> {
        match &mut self.coders[Self::slot(slot)?] {
            Some(Coder::G722(_)) => {
                pcm.get_mut(..G722_SAMPLES).ok_or(Error::Invalid)?.fill(0);
                Ok(G722_SAMPLES)
            }
            #[cfg(feature = "codecs")]
            Some(Coder::G729(c)) => c.1.conceal_into(NB, pcm).map_err(|_| Error::Invalid),
            #[cfg(feature = "codecs")]
            Some(Coder::Opus(c)) => c.decode(None, pcm),
            None => Err(Error::Invalid),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bands::BANK_DELAY;

    #[test]
    fn gains_in_decibels_are_factors() {
        assert_eq!(gain_q12(0), 4096);
        // -6.02 dB is a half, +6.02 dB is double.
        assert!((gain_q12(-6 * 256) - 2053).abs() <= 1);
        assert!((gain_q12(6 * 256) - 8173).abs() <= 1);
        assert_eq!(gain_q12(-20 * 256), 410);
    }

    /// A tone through the microphone's split and the loudspeaker's combine
    /// comes back as it went in, later by the filter bank's delay, at the
    /// path's receive gain.
    #[test]
    fn audio_passes_at_the_receive_gain() {
        let tone: Vec<i16> = (0..4 * WB)
            .map(|n| {
                (8000.0 * (n as f64 * 2.0 * std::f64::consts::PI * 1000.0 / 16000.0).sin()) as i16
            })
            .collect();
        for (db, factor) in [(0i16, 1.0f64), (-6, 0.5012)] {
            let mut dsp = SoftDsp::new();
            dsp.start(false).unwrap();
            dsp.attach(AudioPath::Speaker, db * 256, false).unwrap();
            let mut out = Vec::new();
            for block in tone.as_chunks::<WB>().0 {
                let mut bands = BandFrame::default();
                dsp.mic_to_bands(AudioPath::Speaker, block, &mut bands)
                    .unwrap();
                dsp.ingress(AudioPath::Speaker, &mut bands).unwrap();
                dsp.egress(AudioPath::Speaker, &mut bands).unwrap();
                let mut pcm = [0i16; WB];
                dsp.bands_to_speaker(AudioPath::Speaker, &bands, &mut pcm)
                    .unwrap();
                out.extend_from_slice(&pcm);
            }
            for n in WB..3 * WB {
                let want = f64::from(tone[n]) * factor;
                let got = f64::from(out[n + BANK_DELAY]);
                assert!(
                    (got - want).abs() < 12.0,
                    "{db} dB, sample {n}: {got} for {want}"
                );
            }
        }
    }

    /// The canceller on a simulated call: the whole receive side, a card
    /// that plays two blocks late, and a room.  Returns the microphone's
    /// power over the output's, in dB, first for a far end that talks alone
    /// and then for a near end that does.
    #[cfg(feature = "canceller")]
    fn losses(path: AudioPath, db: i16, on: bool) -> [f64; 2] {
        use std::collections::VecDeque;

        const ROOM: usize = 200;
        let control = Arc::new(CancellerControl::default());
        control.on.store(on, std::sync::atomic::Ordering::Relaxed);
        let mut dsp = SoftDsp::with_canceller(control).limiting();
        dsp.attach(path, db * 256, false).unwrap();
        let mut seed = 1u32;
        let mut noise = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            f64::from(seed as i32) / 2f64.powi(31)
        };
        // An acoustic delay, a direct path, and a tail: about 10 dB of loss.
        let room: Vec<f64> = (0..ROOM)
            .map(|k| match k {
                0..30 => 0.0,
                30 => 0.25,
                _ => 0.15 * noise() * 10f64.powf(-2.0 * (k - 30) as f64 / 170.0),
            })
            .collect();
        let mut card: VecDeque<i16> = [0; 2 * WB].into();
        let mut heard = [0.0; ROOM + WB];
        let mut powers = [[0.0; 2]; 2];
        for tick in 0..500 {
            let near_talks = tick >= 400;
            let burst = f64::from(u8::from(tick % 40 < 25));
            // As in the engine's tick, the microphone's block is captured
            // before the tick's block is written.
            heard.copy_within(WB.., 0);
            for h in &mut heard[ROOM..] {
                *h = card.pop_front().unwrap().into();
            }
            let mic: [i16; WB] = std::array::from_fn(|n| {
                let echo: f64 = room
                    .iter()
                    .zip(heard[..=ROOM + n].iter().rev())
                    .map(|(h, x)| h * x)
                    .sum();
                let near = if near_talks { 3000.0 * burst } else { 10.0 };
                (echo + near * noise()) as i16
            });
            let mut far = BandFrame::default();
            if !near_talks {
                far.nb.fill_with(|| (9000.0 * burst * noise()) as i16);
                far.hi1.fill_with(|| (9000.0 * burst * noise()) as i16);
            }
            let mut spk = [0; WB];
            dsp.bands_to_speaker(path, &far, &mut spk).unwrap();
            card.extend(spk);
            let mut out = BandFrame::default();
            dsp.mic_to_bands(path, &mic, &mut out).unwrap();
            // Not while the filter converges, nor in the first echo tail.
            if (200..400).contains(&tick) || tick >= 410 {
                let power = |x: &[i16]| x.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>();
                let p = &mut powers[usize::from(near_talks)];
                p[0] += power(&mic);
                // Each band has half the samples, at full level.
                p[1] += 2.0 * (power(&out.nb) + power(&out.hi1));
            }
        }
        powers.map(|[mic, out]| 10.0 * (mic / out).log10())
    }

    #[cfg(feature = "canceller")]
    #[test]
    fn the_canceller_removes_echo_and_keeps_the_near_end() {
        // At 9 dB, the limiter is at work.
        for (path, db) in AudioPath::ALL
            .map(|path| (path, 0))
            .into_iter()
            .chain([(AudioPath::Handset, 9)])
        {
            let [far, near] = losses(path, db, true);
            println!("{path:?}, {db} dB: far end alone {far:.1} dB, near end alone {near:.1} dB");
            assert!(far >= 20.0, "{path:?}, {db} dB: {far:.1} dB");
            assert!(near < 6.0, "{path:?}, {db} dB: {near:.1} dB");
        }
        let [far, near] = losses(AudioPath::Speaker, 0, false);
        assert!(
            far.abs() < 3.0 && near.abs() < 3.0,
            "off: {far:.1}, {near:.1} dB"
        );
    }

    /// A 1 kHz tone through the G.722 coder comes back a tone of about the
    /// same level, 10 ms at a time, and a slot's coder is its own.
    #[test]
    fn g722_codes_a_tone() {
        let mut dsp = SoftDsp::new();
        assert!(dsp.encode(0, &[0; WB], &mut [0; 80]).is_err());
        dsp.codec_open(0, Codec::G722).unwrap();
        let tone: Vec<i16> = (0..20 * WB)
            .map(|n| {
                (8000.0 * (n as f64 * 2.0 * std::f64::consts::PI * 1000.0 / 16000.0).sin()) as i16
            })
            .collect();
        let mut back = Vec::new();
        for block in tone.as_chunks::<WB>().0 {
            let mut coded = [0u8; 80];
            assert_eq!(dsp.encode(0, block, &mut coded).unwrap(), 80);
            let mut pcm = [0i16; WB];
            assert_eq!(dsp.decode(0, &coded, &mut pcm).unwrap(), WB);
            back.extend_from_slice(&pcm);
        }
        let rms = |x: &[i16]| {
            (x.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>() / x.len() as f64).sqrt()
        };
        let (sent, got) = (rms(&tone[4 * WB..]), rms(&back[4 * WB..]));
        assert!((got / sent - 1.0).abs() < 0.1, "level {got} for {sent}");
        // The tone is still at 1 kHz: 16 samples a cycle, so a sample and
        // the one a cycle later agree.
        let apart = back[4 * WB..]
            .windows(17)
            .map(|w| f64::from(w[16] - w[0]).abs())
            .sum::<f64>()
            / (16 * WB) as f64;
        assert!(apart < 400.0, "not periodic: {apart}");
        // A lost frame is silence; another slot has no coder; a wrong
        // length is refused.
        let mut pcm = [1i16; WB];
        assert_eq!(dsp.decode_lost(0, &mut pcm).unwrap(), WB);
        assert_eq!(pcm, [0; WB]);
        assert!(dsp.decode(1, &[0; 80], &mut pcm).is_err());
        assert!(dsp.decode(0, &[0; 40], &mut pcm).is_err());
    }

    /// Speech-like tones keep their level through G.729 and Opus, and a
    /// lost packet, or one that is not Opus, is concealed at its length.
    #[cfg(feature = "codecs")]
    #[test]
    fn g729_and_opus_code_a_tone() {
        for (codec, rate, samples) in [
            (Codec::G729, 8000.0, NB),
            (Codec::Opus, 16000.0, opus::FRAME_SAMPLES),
        ] {
            let mut dsp = SoftDsp::new().running(SoftDsp::MORE_CODECS);
            dsp.codec_open(1, codec).unwrap();
            let tone: Vec<i16> = (0..100 * samples)
                .map(|n| {
                    let t = n as f64 * std::f64::consts::TAU / rate;
                    (4000.0 * (300.0 * t).sin() + 2000.0 * (900.0 * t).sin()) as i16
                })
                .collect();
            let mut back = Vec::new();
            for block in tone.chunks_exact(samples) {
                let mut coded = [0; opus::MAX_PACKET];
                let n = dsp.encode(1, block, &mut coded).unwrap();
                let mut pcm = [0; opus::FRAME_SAMPLES];
                assert_eq!(dsp.decode(1, &coded[..n], &mut pcm).unwrap(), samples);
                back.extend_from_slice(&pcm[..samples]);
            }
            let rms = |x: &[i16]| {
                (x.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>() / x.len() as f64).sqrt()
            };
            let half = tone.len() / 2;
            let ratio = rms(&back[half..]) / rms(&tone[half..]);
            assert!((0.7..1.4).contains(&ratio), "{codec:?}: {ratio}");
            let mut pcm = [0; opus::FRAME_SAMPLES];
            assert_eq!(dsp.decode_lost(1, &mut pcm).unwrap(), samples);
            if codec == Codec::Opus {
                // A 60 ms packet's header without the frame.
                assert_eq!(
                    dsp.decode(1, &[0x18, 0xff, 0xff], &mut pcm).unwrap(),
                    samples
                );
            }
            assert!(dsp.encode(1, &tone[..samples - 1], &mut [0; 200]).is_err());
        }
    }

    #[test]
    fn other_codecs_do_not_open() {
        let mut dsp = SoftDsp::new();
        assert!(dsp.codec_open(0, Codec::G726_32).is_err());
        assert!(dsp.codec_open(0, Codec::G729).is_err());
        assert_eq!(dsp.family().device_rate(), 16_000);
        // A wrong frame length is refused, as by the other DSP.
        let mut bands = BandFrame::default();
        assert!(
            dsp.mic_to_bands(AudioPath::Handset, &[0; 320], &mut bands)
                .is_err()
        );
    }
}
