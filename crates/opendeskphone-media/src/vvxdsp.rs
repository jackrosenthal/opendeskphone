// SPDX-License-Identifier: GPL-2.0-or-later
//! [`Dsp`] on the voice DSP of the Polycom VVX series, which runs Polycom's
//! image from the stock firmware.  The facts that differ between models are
//! the model's [`VvxVoice`].
//!
//! The image's acoustic path (the RP client) works on the front end's PCM,
//! 10 ms a tick at the model's rate, so its jobs run where the engine turns
//! PCM into band buffers and back:
//!
//! - [`Dsp::bands_to_speaker`]: the two-band combine of [`crate::bands`],
//!   then the receive frame (operation 4), whose result is played.
//! - [`Dsp::mic_to_bands`]: a DC blocker, the canceller (operation 6) with
//!   the receive frame of a few ticks before as its reference, the send
//!   frame (operation 5), then the two-band split.
//! - [`Dsp::ingress`] and [`Dsp::egress`] pass the bands as they are.
//!
//! On the VVX 500 and 600, whose path runs at 48 kHz, the DSP's resampler
//! (client 11) changes the PCM between the path's rate and the bands'
//! 16 kHz, as stock changes its codecs' rates: up before operation 4, and
//! down after operation 5.  [`Dsp::start`] creates the two contexts, and an
//! attach clears them.
//!
//! Each path opens an instance of the acoustic path, set up as stock sets
//! it ([`path_settings`]): the canceller and the echo suppressor on the
//! handset and the speakerphone and off on the headset, the noise
//! suppressor on the handset and the speakerphone, and the model's transmit
//! gains.  The receive gain is the engine's, in whole dB.  Stock's
//! equalizers are left out.
//!
//! When the DSP does not open a path's instance, each of the path's jobs
//! fails with the error of the open until the path is detached.  After an
//! open that may succeed on a retry (e.g., one that was busy or timed out),
//! the jobs try the open again about once a second.
//!
//! Codecs: G.722, encoded on the ARM, and decoded by the DSP where the
//! image decodes G.722 and on the ARM elsewhere, as stock does; G.729 with
//! Annex B and iLBC on the DSP's vocoder client, each encoder and decoder
//! on a channel of its own.  As stock does, a lost G.729 frame repeats the
//! last SID frame in a silence and otherwise is the decoder's concealment,
//! faded out over eight frames, and a lost iLBC frame is silence.  With
//! the Opus image ([`Dsp::set_firmware`]), Opus in place of G.729 and iLBC,
//! on the Opus client's one encoder and one decoder, which the stream that
//! opened Opus last uses.  The engine runs G.711 itself.

use std::time::{Duration, Instant};

use audio_codec::g722::{G722Decoder, G722Encoder};
use audio_codec::{Decoder, Encoder};
use opendeskphone_state::{VvxPaths, VvxVoice};
use opendeskphone_vpm::startup::{self, Resamplers};
use opendeskphone_vpm::transport::Transport;
use opendeskphone_vpm::vpm::{opus, polycom, rp, rsmpl};
use opendeskphone_vpm::{ChannelMap, Codec, CodecParams, Error, Family, Vpm, codec::swap_pairs};

use crate::bands::{BandFrame, Combine2, SWB, Split2, WB};
use crate::device::{AudioPath, Dsp, DspResult};

const SLOTS: usize = crate::vpmdsp::SLOTS;
const G722_BYTES: usize = WB / 2;
const MAX_FRAME: usize = rp::MAX_FRAME_SAMPLES;
/// The rate of the bands' wide signal.
const WB_RATE: u32 = 16_000;
/// Between the bands' rate and the VVX 500's and 600's 48 kHz.
const RATIO: rsmpl::Ratio = rsmpl::Ratio::Three;
/// Stock's slot number of the one instance opened at a time.
const PCM_CHANNEL: u16 = 0;
/// The audio port an instance is made active on.
const AUDIO_PORT: u16 = 0;
/// The highest frequency of a wide-band call.
const WIDEBAND_HZ: u32 = 7000;
const ATTACH_RETRY: Duration = Duration::from_secs(1);

/// Whether an open that failed with `e` would fail the same way again.
fn lasting(e: &Error) -> bool {
    e.is_fatal() || matches!(e, Error::Rejected { .. } | Error::Invalid)
}

#[derive(Clone, Copy, Debug)]
pub struct VvxDspOptions {
    /// Ticks between a receive frame and its use as the canceller's
    /// reference; stock's is 4.
    pub reference_delay: usize,
    /// Ask for the canceller's statistics every tick, as stock does.
    pub stats: bool,
}

impl Default for VvxDspOptions {
    fn default() -> Self {
        Self {
            reference_delay: 4,
            stats: true,
        }
    }
}

/// How stock sets up a path's instance on every model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PathSettings {
    pub termination: rp::Termination,
    /// The canceller (operation 6) runs on the microphone.
    pub canceller: bool,
    pub echo_suppressor: bool,
    pub duplex_balance: u32,
    pub noise_suppressor: rp::NoiseSuppressor,
    /// The line AGC, where stock sets it.
    pub line_agc: Option<bool>,
}

pub fn path_settings(path: AudioPath) -> PathSettings {
    let ns_off = rp::NoiseSuppressor {
        enable: false,
        enhanced: false,
        stationary: 0,
        non_stationary: 0,
    };
    match path {
        AudioPath::Handset => PathSettings {
            termination: rp::Termination::Handset,
            canceller: true,
            echo_suppressor: true,
            duplex_balance: 0,
            noise_suppressor: rp::NoiseSuppressor {
                enable: true,
                enhanced: true,
                stationary: 195,
                non_stationary: 8,
            },
            line_agc: Some(false),
        },
        AudioPath::Headset => PathSettings {
            termination: rp::Termination::Headset,
            canceller: false,
            echo_suppressor: false,
            duplex_balance: 0,
            noise_suppressor: ns_off,
            line_agc: Some(false),
        },
        AudioPath::Speaker => PathSettings {
            termination: rp::Termination::Handsfree,
            canceller: true,
            echo_suppressor: true,
            duplex_balance: 0,
            noise_suppressor: rp::NoiseSuppressor {
                enable: true,
                ..ns_off
            },
            line_agc: None,
        },
    }
}

/// A gain in dB * 256 to whole dB, rounded.
fn whole_db(q8: i16) -> i16 {
    ((i32::from(q8) + 128).div_euclid(256)) as i16
}

fn of(paths: &VvxPaths, path: AudioPath) -> i16 {
    i16::from(match path {
        AudioPath::Handset => paths.handset,
        AudioPath::Headset => paths.headset,
        AudioPath::Speaker => paths.handsfree,
    })
}

/// A one-pole DC blocker, as stock runs on the microphone before the
/// canceller (its coefficient is not stock's).
#[derive(Clone, Copy, Debug, Default)]
struct DcBlocker {
    x1: i32,
    y1: i32,
}

impl DcBlocker {
    /// 0.995 in Q15.
    const POLE: i32 = 32604;

    fn run(&mut self, pcm: &mut [i16]) {
        for s in pcm {
            let x = i32::from(*s);
            let y = x - self.x1 + ((Self::POLE * self.y1) >> 15);
            self.x1 = x;
            self.y1 = y.clamp(i32::from(i16::MIN), i32::from(i16::MAX));
            *s = self.y1 as i16;
        }
    }
}

/// A stream slot's coder, boxed in its slot.
#[allow(clippy::large_enum_variant)]
enum Coder {
    G722 {
        encoder: G722Encoder,
        /// Where the image does not decode G.722.
        decoder: Option<G722Decoder>,
    },
    /// A codec of the vocoder client.
    Dsp {
        params: CodecParams,
        enc: u16,
        dec: u16,
        /// G.729's last SID frame, while in a silence.
        sid: Option<[u8; 2]>,
        /// G.729 frames lost in a row.
        lost: u16,
    },
    Opus {
        /// Samples of the last packet decoded.
        last: usize,
    },
}

/// The Opus client's contexts.
#[derive(Clone, Copy)]
struct OpusContexts {
    enc: u32,
    dec: u32,
}

/// The most bytes of a vocoder frame.
const MAX_CODED: usize = 80;
/// G.729 SID frames have 2 bytes.
const SID_BYTES: usize = 2;
/// Lost G.729 frames that fade to silence, by this much of full scale
/// (Q15) each.
const G729_FADE_FRAMES: u16 = 8;
const G729_FADE_STEP: i32 = 0x1000;

pub struct VvxDsp<T: Transport> {
    vpm: Vpm<T>,
    map: ChannelMap,
    opts: VvxDspOptions,
    voice: &'static VvxVoice,
    /// The acoustic path's samples a tick.
    frame: usize,
    /// The DSP's contexts, once started where the path's rate is not the
    /// bands'.
    resamplers: Option<Resamplers>,
    started: bool,
    /// The path whose instance is open, and the instance.
    attached: Option<(AudioPath, u16)>,
    /// Why the last open of the selected path failed, and when.
    attach_error: Option<(AudioPath, Error, Instant)>,
    bandwidth: u32,
    gains: [i16; 3],
    dev_split: Split2,
    dev_combine: Combine2,
    dc: DcBlocker,
    /// The last receive frames played, and whether each held audio; the
    /// next is written at `next`, where the oldest is.
    played: Vec<([i16; MAX_FRAME], bool)>,
    next: usize,
    stream_split: [Split2; SLOTS],
    stream_combine: [Combine2; SLOTS],
    coders: [Option<Box<Coder>>; SLOTS],
    /// The Opus image is loaded.
    opus_image: bool,
    opus: Option<OpusContexts>,
    /// The last statistics, not decoded.
    pub last_stats: [u8; rp::STATS_BYTES],
}

impl<T: Transport + Send> VvxDsp<T> {
    /// `voice` is the model's, at 16 or 48 kHz.
    pub fn new(vpm: Vpm<T>, voice: &'static VvxVoice, opts: VvxDspOptions) -> Self {
        let g = opendeskphone_vpm::startup::tuning(Family::Polycom).gains;
        Self {
            map: ChannelMap::new(Family::Polycom),
            voice,
            frame: (voice.rate / 100) as usize,
            resamplers: None,
            started: false,
            attached: None,
            attach_error: None,
            bandwidth: WIDEBAND_HZ,
            gains: [g.handset, g.headset, g.speaker],
            dev_split: Split2::new(),
            dev_combine: Combine2::new(),
            dc: DcBlocker::default(),
            played: vec![([0; MAX_FRAME], false); opts.reference_delay + 1],
            next: 0,
            stream_split: [const { Split2::new() }; SLOTS],
            stream_combine: [const { Combine2::new() }; SLOTS],
            coders: [const { None }; SLOTS],
            opus_image: false,
            opus: None,
            last_stats: [0; rp::STATS_BYTES],
            opts,
            vpm,
        }
    }

    pub fn vpm(&mut self) -> &mut Vpm<T> {
        &mut self.vpm
    }

    /// The instance of `path`, which must be the attached one.
    fn instance(&mut self, path: AudioPath) -> DspResult<u16> {
        match (&self.attached, &self.attach_error) {
            (Some((p, i)), _) if *p == path => Ok(*i),
            (_, Some((p, e, tried))) if *p == path => {
                if lasting(e) || tried.elapsed() < ATTACH_RETRY {
                    Err(e.clone())
                } else {
                    self.try_open(path)
                }
            }
            _ => Err(Error::Invalid),
        }
    }

    /// Opens `path`'s instance, and keeps the error if that fails.
    fn try_open(&mut self, path: AudioPath) -> DspResult<u16> {
        let r = self.open(path);
        self.attach_error = r.as_ref().err().map(|e| (path, e.clone(), Instant::now()));
        r
    }

    fn slot(slot: usize) -> DspResult<usize> {
        if slot < SLOTS {
            Ok(slot)
        } else {
            Err(Error::Invalid)
        }
    }

    fn open(&mut self, path: AudioPath) -> DspResult<u16> {
        if let Some(r) = self.resamplers {
            let (up, down) = self.map.rsmpl();
            self.vpm.rsmpl_reset(up, r.up)?;
            self.vpm.rsmpl_reset(down, r.down)?;
        }
        let ch = self.map.rp();
        let instance = self.vpm.rp_open(
            ch,
            PCM_CHANNEL,
            path_settings(path).termination,
            self.voice.rate,
        )?;
        if let Err(e) = self.configure(path, instance) {
            let _ = self.vpm.rp_close(ch, instance);
            return Err(e);
        }
        self.attached = Some((path, instance));
        Ok(instance)
    }

    fn configure(&mut self, path: AudioPath, instance: u16) -> DspResult<()> {
        let s = path_settings(path);
        let ch = self.map.rp();
        let bandwidth = self.bandwidth;
        let tx_db = of(&self.voice.tx_offset_db, path);
        let v = &mut self.vpm;
        v.rp_gain(ch, instance, rp::TX, tx_db)?;
        v.rp_gain(ch, instance, rp::RX, whole_db(self.gains[path.index()]))?;
        v.rp_aes(ch, instance, s.echo_suppressor)?;
        v.rp_duplex_balance(ch, instance, s.duplex_balance)?;
        v.rp_ns(ch, instance, &s.noise_suppressor)?;
        if let Some(on) = s.line_agc {
            v.rp_line_agc(ch, instance, on)?;
        }
        v.rp_active(ch, instance, AUDIO_PORT)?;
        v.rp_bandwidth(ch, instance, bandwidth)
    }

    fn reset_device(&mut self) {
        self.dev_split.reset();
        self.dev_combine.reset();
        self.dc = DcBlocker::default();
        self.played.fill(([0; MAX_FRAME], false));
        self.next = 0;
    }

    /// The contexts, where the path's rate is not the bands'.
    fn resamplers(&self) -> DspResult<Option<Resamplers>> {
        if self.frame == WB {
            Ok(None)
        } else {
            self.resamplers.ok_or(Error::NotStarted).map(Some)
        }
    }
}

impl<T: Transport + Send> Dsp for VvxDsp<T> {
    fn family(&self) -> Family {
        Family::Polycom
    }

    fn completed_jobs(&self) -> u64 {
        self.vpm.completed_jobs()
    }

    fn start(&mut self, force: bool) -> DspResult<()> {
        if self.started && !force {
            return Ok(());
        }
        self.started = false;
        self.attached = None;
        self.attach_error = None;
        self.coders = [const { None }; SLOTS];
        self.resamplers = None;
        self.opus = None;
        self.vpm.refresh_info()?;
        if !self.vpm.is_online() {
            return Err(Error::NotStarted);
        }
        // An image whose acoustic path gives no instance fails here, not at
        // the first call.
        let ch = self.map.rp();
        let instance =
            self.vpm
                .rp_open(ch, PCM_CHANNEL, rp::Termination::Handset, self.voice.rate)?;
        self.vpm.rp_close(ch, instance)?;
        if self.voice.rate != WB_RATE {
            self.resamplers = Some(startup::open_resamplers(&mut self.vpm)?);
        }
        if self.opus_image {
            self.opus = Some(self.open_opus()?);
        }
        self.started = true;
        Ok(())
    }

    fn set_firmware(&mut self, name: &str) {
        self.opus_image = self.voice.opus_firmware == Some(name);
    }

    fn startup_summary(&self) -> Option<String> {
        self.started.then(|| {
            "Polycom image: the acoustic path opens instances; each path is set up as stock sets it"
                .into()
        })
    }

    fn attach(&mut self, path: AudioPath, rx_gain_q8: i16, _tone: bool) -> DspResult<()> {
        if let Some((p, _)) = self.attached {
            self.detach(p)?;
        }
        self.gains[path.index()] = rx_gain_q8;
        self.reset_device();
        self.try_open(path).map(drop)
    }

    fn detach(&mut self, path: AudioPath) -> DspResult<()> {
        if matches!(&self.attach_error, Some((p, ..)) if *p == path) {
            self.attach_error = None;
            return Ok(());
        }
        let instance = self.instance(path)?;
        self.attached = None;
        let ch = self.map.rp();
        self.vpm.rp_idle(ch, instance)?;
        self.vpm.rp_close(ch, instance)
    }

    fn set_rx_gain(&mut self, path: AudioPath, rx_gain_q8: i16) -> DspResult<()> {
        self.gains[path.index()] = rx_gain_q8;
        match self.instance(path) {
            Ok(i) => self
                .vpm
                .rp_gain(self.map.rp(), i, rp::RX, whole_db(rx_gain_q8)),
            Err(_) => Ok(()),
        }
    }

    fn set_tone_mode(&mut self, _path: AudioPath, _tone: bool) -> DspResult<()> {
        Ok(())
    }

    fn mic_to_bands(&mut self, path: AudioPath, pcm: &[i16], out: &mut BandFrame) -> DspResult<()> {
        let instance = self.instance(path)?;
        if pcm.len() != self.frame {
            return Err(Error::Invalid);
        }
        let mut buf = [0i16; MAX_FRAME];
        let mic = &mut buf[..self.frame];
        mic.copy_from_slice(pcm);
        self.dc.run(mic);
        let ch = self.map.rp();
        if path_settings(path).canceller {
            let (reference, flag) = &self.played[self.next];
            self.vpm
                .rp_aec(ch, instance, mic, &reference[..self.frame], *flag)?;
        }
        self.vpm.rp_tx_frame(ch, instance, mic)?;
        let mut wb = [0i16; WB];
        let wb = match self.resamplers()? {
            Some(r) => {
                let (_, down) = self.map.rsmpl();
                self.vpm.rsmpl_down(down, r.down, RATIO, mic, &mut wb)?;
                &wb[..]
            }
            None => mic,
        };
        self.dev_split.run(wb, &mut out.nb, &mut out.hi1);
        out.hi2 = [0; SWB];
        Ok(())
    }

    fn bands_to_speaker(
        &mut self,
        path: AudioPath,
        bands: &BandFrame,
        pcm: &mut [i16],
    ) -> DspResult<()> {
        let instance = self.instance(path)?;
        if pcm.len() != self.frame {
            return Err(Error::Invalid);
        }
        match self.resamplers()? {
            Some(r) => {
                let mut wb = [0i16; WB];
                self.dev_combine.run(&bands.nb, &bands.hi1, &mut wb);
                let (up, _) = self.map.rsmpl();
                self.vpm.rsmpl_up(up, r.up, RATIO, &wb, pcm)?;
            }
            None => self.dev_combine.run(&bands.nb, &bands.hi1, pcm),
        }
        let audio = pcm.iter().any(|&s| s != 0);
        self.vpm
            .rp_rx_frame(self.map.rp(), instance, audio as u16, pcm)?;
        let slot = &mut self.played[self.next];
        slot.0[..self.frame].copy_from_slice(pcm);
        slot.1 = audio;
        self.next = (self.next + 1) % self.played.len();
        Ok(())
    }

    fn ingress(&mut self, _path: AudioPath, _frame: &mut BandFrame) -> DspResult<()> {
        Ok(())
    }

    fn egress(&mut self, _path: AudioPath, _frame: &mut BandFrame) -> DspResult<()> {
        Ok(())
    }

    fn poll(&mut self, path: AudioPath) -> DspResult<()> {
        if !self.opts.stats {
            return Ok(());
        }
        let instance = self.instance(path)?;
        self.vpm
            .rp_stats(self.map.rp(), instance, &mut self.last_stats)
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

    fn set_bandwidth(&mut self, hz: u32, streams: usize) -> DspResult<()> {
        let hz = self.voice.bandwidth(hz, streams);
        if hz == self.bandwidth {
            return Ok(());
        }
        self.bandwidth = hz;
        match self.attached {
            Some((_, instance)) => self.vpm.rp_bandwidth(self.map.rp(), instance, hz),
            None => Ok(()),
        }
    }

    fn codec_open(&mut self, slot: usize, codec: Codec) -> DspResult<()> {
        let slot = Self::slot(slot)?;
        self.coders[slot] = None;
        let p = codec.params(Family::Polycom)?;
        self.stream_split[slot].reset();
        self.stream_combine[slot].reset();
        let opus = codec == Codec::Opus;
        if opus != self.opus_image && codec != Codec::G722 {
            return Err(Error::Unsupported("not in the loaded DSP image"));
        }
        if opus {
            let o = self.opus.ok_or(Error::NotStarted)?;
            let (enc, dec) = self.map.polycom_codec(slot, codec);
            self.vpm.opus_reset(enc, o.enc, true)?;
            self.vpm.opus_reset(dec, o.dec, false)?;
            for c in &mut self.coders {
                if matches!(c.as_deref(), Some(Coder::Opus { .. })) {
                    *c = None;
                }
            }
            self.coders[slot] = Some(Box::new(Coder::Opus { last: 0 }));
            return Ok(());
        }
        if codec != Codec::G722 {
            let arg2 = polycom::init_arg2(p.number).ok_or(Error::Unsupported("no init"))?;
            let (enc, dec) = self.map.polycom_codec(slot, codec);
            self.vpm.polycom_enc_init(enc, enc, p.number, arg2)?;
            self.vpm.polycom_dec_init(dec, dec, p.number, arg2)?;
            self.coders[slot] = Some(Box::new(Coder::Dsp {
                params: p,
                enc,
                dec,
                sid: None,
                lost: 0,
            }));
            return Ok(());
        }
        if self.voice.dsp_g722_decode {
            let (_, dec) = self.map.pve(slot);
            self.vpm
                .polycom_dec_init(dec, slot as u16, p.number, polycom::G722_INIT_ARG2)?;
        }
        self.coders[slot] = Some(Box::new(Coder::G722 {
            encoder: G722Encoder::new(),
            decoder: (!self.voice.dsp_g722_decode).then(G722Decoder::new),
        }));
        Ok(())
    }

    fn encode(&mut self, slot: usize, pcm: &[i16], out: &mut [u8]) -> DspResult<usize> {
        let coder = self.coders[Self::slot(slot)?]
            .as_deref_mut()
            .ok_or(Error::Invalid)?;
        match coder {
            Coder::G722 { encoder, .. } => {
                if pcm.len() != WB || out.len() < G722_BYTES {
                    return Err(Error::Invalid);
                }
                match encoder.encode_into(pcm, &mut out[..G722_BYTES]) {
                    Ok(G722_BYTES) => Ok(G722_BYTES),
                    _ => Err(Error::Invalid),
                }
            }
            Coder::Dsp { params, enc, .. } => {
                let (p, ch) = (*params, *enc);
                if pcm.len() != p.frame_samples || out.len() < p.frame_bytes {
                    return Err(Error::Invalid);
                }
                let mut body = [0u8; 2 * MAX_FRAME];
                for (b, s) in body.as_chunks_mut::<2>().0.iter_mut().zip(pcm) {
                    *b = s.to_le_bytes();
                }
                let mut coded = [0u8; MAX_CODED];
                let n = self.vpm.polycom_encode(
                    ch,
                    ch,
                    p.number,
                    &body[..2 * pcm.len()],
                    &mut coded,
                )?;
                let g729 = p.number == polycom::G729;
                if n != p.frame_bytes && !(g729 && (n == 0 || n == SID_BYTES)) {
                    return Err(Error::ShortReply {
                        want: p.frame_bytes,
                        got: n,
                        client: opendeskphone_vpm::abi::CLIENT_PVE,
                        channel: ch,
                        opcode: opendeskphone_vpm::vpm::pve::ENCODE,
                    });
                }
                swap_pairs(&mut coded[..n]);
                out[..n].copy_from_slice(&coded[..n]);
                Ok(n)
            }
            Coder::Opus { .. } => {
                let o = self.opus.ok_or(Error::NotStarted)?;
                if pcm.len() != opus::FRAME_SAMPLES {
                    return Err(Error::Invalid);
                }
                let (enc, _) = self.map.polycom_codec(slot, Codec::Opus);
                let max = out.len().min(opus::MAX_PACKET);
                self.vpm.opus_encode(enc, o.enc, pcm, &mut out[..max])
            }
        }
    }

    fn decode(&mut self, slot: usize, frame: &[u8], pcm: &mut [i16]) -> DspResult<usize> {
        let slot = Self::slot(slot)?;
        let coder = self.coders[slot].as_deref_mut().ok_or(Error::Invalid)?;
        let (p, ch) = match coder {
            Coder::G722 { decoder, .. } => {
                if frame.len() != G722_BYTES || pcm.len() < WB {
                    return Err(Error::Invalid);
                }
                if let Some(decoder) = decoder {
                    return match decoder.decode_into(frame, &mut pcm[..WB]) {
                        Ok(WB) => Ok(WB),
                        _ => Err(Error::Invalid),
                    };
                }
                let mut swapped = [0u8; G722_BYTES];
                swapped.copy_from_slice(frame);
                swap_pairs(&mut swapped);
                return self.decode_frame(slot, Some(&swapped), pcm);
            }
            Coder::Dsp {
                params,
                dec,
                sid,
                lost,
                ..
            } => {
                let g729 = params.number == polycom::G729;
                let is_sid = g729 && frame.len() == SID_BYTES;
                if (frame.len() != params.frame_bytes && !is_sid)
                    || pcm.len() < params.frame_samples
                {
                    return Err(Error::Invalid);
                }
                *sid = is_sid.then(|| [frame[0], frame[1]]);
                *lost = 0;
                (*params, *dec)
            }
            Coder::Opus { .. } => {
                if frame.len() > opus::MAX_DECODE {
                    return Err(Error::TooLong);
                }
                let mut even = [0u8; opus::MAX_DECODE + 1];
                let n = opus::even(frame, &mut even).ok_or(Error::Invalid)?;
                return self.opus_decode(slot, Some(&even[..n]), pcm);
            }
        };
        let mut coded = [0u8; MAX_CODED];
        let coded = &mut coded[..frame.len()];
        coded.copy_from_slice(frame);
        swap_pairs(coded);
        let kind = if coded.len() == SID_BYTES {
            polycom::FRAME_SID
        } else {
            polycom::FRAME_GOOD
        };
        self.vocoder_decode(p, ch, kind, coded, pcm)
    }

    /// A lost frame is the DSP's concealment, as stock asks for it, or
    /// silence where the ARM decodes.
    fn decode_lost(&mut self, slot: usize, pcm: &mut [i16]) -> DspResult<usize> {
        let slot = Self::slot(slot)?;
        let coder = self.coders[slot].as_deref_mut().ok_or(Error::Invalid)?;
        match coder {
            Coder::G722 { decoder, .. } => {
                if pcm.len() < WB {
                    return Err(Error::Invalid);
                }
                if decoder.is_some() {
                    pcm[..WB].fill(0);
                    return Ok(WB);
                }
                self.decode_frame(slot, None, pcm)
            }
            Coder::Dsp {
                params,
                dec,
                sid,
                lost,
                ..
            } => {
                let (p, ch) = (*params, *dec);
                if pcm.len() < p.frame_samples {
                    return Err(Error::Invalid);
                }
                if p.number != polycom::G729 {
                    pcm[..p.frame_samples].fill(0);
                    return Ok(p.frame_samples);
                }
                if let Some(sid) = *sid {
                    let mut coded = sid;
                    swap_pairs(&mut coded);
                    return self.vocoder_decode(p, ch, polycom::FRAME_SID, &coded, pcm);
                }
                let run = *lost;
                *lost = run.saturating_add(1);
                let n = self.vocoder_decode(p, ch, polycom::FRAME_GOOD, &[], pcm)?;
                fade(&mut pcm[..n], run);
                Ok(n)
            }
            Coder::Opus { .. } => self.opus_decode(slot, None, pcm),
        }
    }
}

/// Stock's fade of the `run`th lost G.729 frame in a row: a ramp down by
/// one step of full scale across the frame, silence from the eighth on.
fn fade(pcm: &mut [i16], run: u16) {
    if run >= G729_FADE_FRAMES {
        pcm.fill(0);
        return;
    }
    let from = 0x7fff - G729_FADE_STEP * i32::from(run);
    let to = (from - G729_FADE_STEP).max(0);
    let n = pcm.len() as i32;
    for (i, s) in pcm.iter_mut().enumerate() {
        let gain = from + (to - from) * i as i32 / n;
        *s = ((i32::from(*s) * gain) >> 15) as i16;
    }
}

impl<T: Transport + Send> VvxDsp<T> {
    /// Opens the Opus client's encoder and decoder, set as stock sets them
    /// for a call.
    fn open_opus(&mut self) -> DspResult<OpusContexts> {
        let (enc_ch, dec_ch) = self.map.polycom_codec(0, Codec::Opus);
        let enc = self.vpm.opus_open(enc_ch, true)?;
        for (param, value) in opus::ENCODER {
            self.vpm.opus_set(enc_ch, enc, true, param, value)?;
        }
        let dec = self.vpm.opus_open(dec_ch, false)?;
        self.vpm.opus_set(dec_ch, dec, false, opus::GAIN, 0)?;
        Ok(OpusContexts { enc, dec })
    }

    /// Decodes an even-length `packet`, or conceals a lost one as long as
    /// the last packet (10 ms before the first).
    fn opus_decode(
        &mut self,
        slot: usize,
        packet: Option<&[u8]>,
        pcm: &mut [i16],
    ) -> DspResult<usize> {
        let o = self.opus.ok_or(Error::NotStarted)?;
        let (_, dec) = self.map.polycom_codec(slot, Codec::Opus);
        let Some(Coder::Opus { last }) = self.coders[slot].as_deref_mut() else {
            return Err(Error::Invalid);
        };
        let want = match packet {
            Some(_) => pcm.len().min(opus::MAX_SAMPLES),
            None if *last == 0 => WB,
            None => *last,
        };
        if pcm.len() < want {
            return Err(Error::Invalid);
        }
        let n = self.vpm.opus_decode(dec, o.dec, packet, &mut pcm[..want])?;
        if let Some(Coder::Opus { last }) = self.coders[slot].as_deref_mut() {
            *last = n;
        }
        Ok(n)
    }

    /// A vocoder decode of `coded`, in the DSP's word order, into a frame
    /// of PCM.
    fn vocoder_decode(
        &mut self,
        p: CodecParams,
        ch: u16,
        kind: u16,
        coded: &[u8],
        pcm: &mut [i16],
    ) -> DspResult<usize> {
        let mut out = [0u8; 2 * MAX_FRAME];
        let want = 2 * p.frame_samples;
        let n = self
            .vpm
            .polycom_decode_as(ch, ch, p.number, kind, coded, &mut out[..want])?;
        if n != want {
            return Err(Error::ShortReply {
                want,
                got: n,
                client: opendeskphone_vpm::abi::CLIENT_PVE,
                channel: ch,
                opcode: opendeskphone_vpm::vpm::pve::DECODE,
            });
        }
        for (s, b) in pcm.iter_mut().zip(out[..want].as_chunks::<2>().0) {
            *s = i16::from_le_bytes(*b);
        }
        Ok(p.frame_samples)
    }

    fn decode_frame(
        &mut self,
        slot: usize,
        frame: Option<&[u8]>,
        pcm: &mut [i16],
    ) -> DspResult<usize> {
        let (_, dec) = self.map.pve(slot);
        let mut out = [0u8; 2 * WB];
        let n = self
            .vpm
            .polycom_decode(dec, slot as u16, polycom::G722, frame, &mut out)?;
        if n != out.len() {
            return Err(Error::ShortReply {
                want: out.len(),
                got: n,
                client: opendeskphone_vpm::abi::CLIENT_PVE,
                channel: dec,
                opcode: opendeskphone_vpm::vpm::pve::DECODE,
            });
        }
        for (s, b) in pcm.iter_mut().zip(out.as_chunks::<2>().0) {
            *s = i16::from_le_bytes(*b);
        }
        Ok(WB)
    }
}
