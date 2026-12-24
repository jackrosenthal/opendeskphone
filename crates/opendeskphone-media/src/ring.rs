// SPDX-License-Identifier: GPL-2.0-or-later
//! Ring playback: ringtones and alarm tones, 16 kHz samples looped with a
//! pause between passes, and the decoding of the WAV files (PCM, mu-law,
//! or A-law) or Ogg Opus files they come in.  The same player plays a sound file once for an
//! app ([`RingSource::Once`]).  Output is 16 kHz mono, 10 ms at a time.

use std::sync::Arc;
#[cfg(feature = "codecs")]
use std::sync::{
    OnceLock,
    atomic::{AtomicI16, AtomicUsize, Ordering},
};

use crate::bands::WB;
use crate::engine::Law;

/// Samples per second of everything the player plays.
pub const RING_RATE: u32 = 16_000;

/// What to ring with.
#[derive(Clone, Debug)]
pub enum RingSource {
    /// 16 kHz samples, looped with a pause between passes.
    Pcm { samples: Samples, pause_ms: u32 },
    /// 16 kHz samples played once, from sample `start` to the end.
    /// `token` names the playback in [`RingPlayer::one_shot`].
    Once {
        samples: Samples,
        start: usize,
        token: u32,
    },
}

#[derive(Clone, Debug)]
enum State {
    Pcm {
        samples: Samples,
        pos: usize,
        pause: u32,
        pause_left: u32,
    },
    Once {
        samples: Samples,
        pos: usize,
        token: u32,
    },
}

/// Produces a ring, 160 samples (10 ms at 16 kHz) at a time.
#[derive(Clone, Debug)]
pub struct RingPlayer {
    state: State,
    /// Output gain, Q12.
    gain_q12: i32,
}

/// Where [`soft_limit`] starts to bend, and what it never exceeds.
const LIMIT_KNEE: i32 = 20_000;
const LIMIT_CEILING: i32 = 32_000;

/// Leaves samples up to [`LIMIT_KNEE`] alone and bends louder ones over
/// smoothly (the slope is continuous at the knee) so that none exceeds
/// [`LIMIT_CEILING`]: a ring turned up past full scale rounds off rather
/// than clips.
fn soft_limit(v: i32) -> i16 {
    let mag = v.abs();
    if mag <= LIMIT_KNEE {
        return v as i16;
    }
    let room = LIMIT_CEILING - LIMIT_KNEE;
    let over = i64::from(mag - LIMIT_KNEE);
    let out = LIMIT_KNEE + (i64::from(room) * over / (i64::from(room) + over)) as i32;
    (if v < 0 { -out } else { out }) as i16
}

impl RingPlayer {
    pub fn new(source: RingSource) -> Self {
        let state = match source {
            RingSource::Pcm { samples, pause_ms } => State::Pcm {
                samples,
                pos: 0,
                pause: pause_ms * (RING_RATE / 1000),
                pause_left: 0,
            },
            RingSource::Once {
                samples,
                start,
                token,
            } => {
                let pos = start.min(samples.len());
                State::Once {
                    samples,
                    pos,
                    token,
                }
            }
        };
        Self {
            state,
            gain_q12: 4096,
        }
    }

    pub fn set_gain_q12(&mut self, gain: i32) {
        self.gain_q12 = gain;
    }

    /// For a [`RingSource::Once`] source: its token, the sample position
    /// reached, and whether it has played to the end.
    pub fn one_shot(&self) -> Option<(u32, usize, bool)> {
        match &self.state {
            State::Once {
                samples,
                pos,
                token,
            } => Some((*token, *pos, *pos >= samples.len())),
            _ => None,
        }
    }

    /// Fills `out` with the next 10 ms.
    pub fn fill(&mut self, out: &mut [i16; WB]) {
        match &mut self.state {
            State::Pcm {
                samples,
                pos,
                pause,
                pause_left,
            } => {
                let mut at = 0;
                while at < WB && !samples.is_empty() {
                    if *pause_left > 0 {
                        let n = (WB - at).min(*pause_left as usize);
                        out[at..at + n].fill(0);
                        *pause_left -= n as u32;
                        at += n;
                        continue;
                    }
                    let n = samples.read(*pos, &mut out[at..]);
                    if n == 0 {
                        break;
                    }
                    *pos += n;
                    at += n;
                    if *pos >= samples.len() {
                        *pos = 0;
                        *pause_left = *pause;
                    }
                }
                out[at..].fill(0);
            }
            State::Once { samples, pos, .. } => {
                let n = samples.read(*pos, out);
                out[n..].fill(0);
                *pos += n;
            }
        }
        if self.gain_q12 <= 4096 {
            // Nothing can pass full scale.
            crate::bands::scale(out, self.gain_q12.max(0));
        } else {
            let gain = self.gain_q12.min(8 << 12);
            for o in out.iter_mut() {
                *o = soft_limit((i32::from(*o) * gain) >> 12);
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WavError {
    NotWav,
    Truncated,
    /// Format tag, channels, or sample size this player does not handle.
    Unsupported(&'static str),
}

impl std::fmt::Display for WavError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WavError::NotWav => f.write_str("not a RIFF/WAVE file"),
            WavError::Truncated => f.write_str("truncated WAVE file"),
            WavError::Unsupported(what) => write!(f, "unsupported WAVE file: {what}"),
        }
    }
}

impl std::error::Error for WavError {}

/// Decodes a WAV file (8-bit or 16-bit PCM, mu-law, or A-law; mono or the
/// first channel of more) to 16 kHz mono.  Not for the audio thread: it
/// allocates, and it resamples by linear interpolation.
pub fn decode_wav(data: &[u8]) -> Result<Vec<i16>, WavError> {
    if data.len() < 12 || &data[..4] != b"RIFF" || &data[8..12] != b"WAVE" {
        return Err(WavError::NotWav);
    }
    let u16_at = |b: &[u8], o: usize| u16::from_le_bytes([b[o], b[o + 1]]);
    let u32_at = |b: &[u8], o: usize| u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
    let mut fmt: Option<(u16, usize, u32, u16)> = None;
    let mut pcm: Option<&[u8]> = None;
    let mut o = 12;
    while o + 8 <= data.len() {
        let id = &data[o..o + 4];
        let len = u32_at(data, o + 4) as usize;
        let body = &data[o + 8..data.len().min(o + 8 + len)];
        match id {
            b"fmt " => {
                if body.len() < 16 {
                    return Err(WavError::Truncated);
                }
                fmt = Some((
                    u16_at(body, 0),
                    usize::from(u16_at(body, 2)),
                    u32_at(body, 4),
                    u16_at(body, 14),
                ));
            }
            b"data" => pcm = Some(body),
            _ => {}
        }
        o += 8 + len + (len & 1);
    }
    let (tag, channels, rate, bits) = fmt.ok_or(WavError::NotWav)?;
    let pcm = pcm.ok_or(WavError::Truncated)?;
    if channels == 0 || rate == 0 || rate > 192_000 {
        return Err(WavError::Unsupported("channel count or sample rate"));
    }
    let frame = channels * usize::from(bits / 8);
    let first: Vec<i16> = match (tag, bits) {
        (1, 16) => pcm
            .chunks_exact(frame)
            .map(|f| i16::from_le_bytes([f[0], f[1]]))
            .collect(),
        (1, 8) => pcm
            .chunks_exact(frame)
            .map(|f| (i16::from(f[0]) - 128) << 8)
            .collect(),
        (7 | 6, 8) => {
            let coded: Vec<u8> = pcm.chunks_exact(frame).map(|f| f[0]).collect();
            let mut out = vec![0i16; coded.len()];
            (if tag == 7 { Law::Mu } else { Law::A }).decode(&coded, &mut out);
            out
        }
        _ => return Err(WavError::Unsupported("sample format")),
    };
    if rate == RING_RATE || first.is_empty() {
        return Ok(first);
    }
    // linear interpolation to 16 kHz, positions in Q16
    let out_len = (first.len() as u64 * u64::from(RING_RATE) / u64::from(rate)) as usize;
    let step = (u64::from(rate) << 16) / u64::from(RING_RATE);
    Ok((0..out_len)
        .map(|i| {
            let p = i as u64 * step;
            let (idx, frac) = ((p >> 16) as usize, (p & 0xffff) as i32);
            let a = i32::from(first[idx.min(first.len() - 1)]);
            let b = i32::from(first[(idx + 1).min(first.len() - 1)]);
            (a + (((b - a) * frac) >> 16)) as i16
        })
        .collect())
}

#[cfg(feature = "codecs")]
#[derive(Debug)]
pub enum OpusError {
    Ogg(ogg::OggReadError),
    /// Not a mono Opus stream without an output gain.
    Unsupported,
    Truncated,
    Thread(std::io::Error),
}

#[cfg(feature = "codecs")]
impl std::fmt::Display for OpusError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OpusError::Ogg(e) => write!(f, "Ogg: {e}"),
            OpusError::Unsupported => f.write_str("not a mono Opus file"),
            OpusError::Truncated => f.write_str("truncated Opus file"),
            OpusError::Thread(e) => write!(f, "no thread to decode Opus: {e}"),
        }
    }
}

#[cfg(feature = "codecs")]
impl std::error::Error for OpusError {}

#[cfg(feature = "codecs")]
impl From<ogg::OggReadError> for OpusError {
    fn from(e: ogg::OggReadError) -> Self {
        OpusError::Ogg(e)
    }
}

/// Decodes a mono Ogg Opus file with packets of up to 20 ms to the 16 kHz
/// samples that were encoded, without the encoder's delay before them and
/// the padding after them, so that a pass loops as the original does.
/// Returns once the file is read; the samples follow from a thread.
#[cfg(feature = "codecs")]
pub fn decode_opus(data: &[u8]) -> Result<Samples, OpusError> {
    // Opus counts samples at 48 kHz, whatever the decoder's rate.
    const PER_SAMPLE: u64 = 48_000 / RING_RATE as u64;
    let mut reader = ogg::PacketReader::new(std::io::Cursor::new(data));
    let head = reader.read_packet()?.ok_or(OpusError::Truncated)?.data;
    if head.len() < 19 || !head.starts_with(b"OpusHead") || head[9] != 1 || head[16..18] != [0, 0] {
        return Err(OpusError::Unsupported);
    }
    let skip = u64::from(u16::from_le_bytes([head[10], head[11]]));
    // The comments.
    reader.read_packet()?.ok_or(OpusError::Truncated)?;
    let mut packets = Vec::new();
    let mut end = None;
    while let Some(packet) = reader.read_packet()? {
        end = packet.last_in_stream().then(|| packet.absgp_page());
        packets.push(packet.data);
    }
    let end = end.ok_or(OpusError::Truncated)?;
    let len = (end.saturating_sub(skip) / PER_SAMPLE) as usize;
    if len > packets.len() * FRAME {
        return Err(OpusError::Truncated);
    }
    let decoding = Arc::new(Decoding {
        samples: std::iter::repeat_with(AtomicI16::default)
            .take(len)
            .collect(),
        ready: AtomicUsize::new(0),
        done: OnceLock::new(),
    });
    let to = decoding.clone();
    std::thread::Builder::new()
        .name("tone".into())
        .spawn(move || to.run(&packets, (skip / PER_SAMPLE) as usize))
        .map_err(OpusError::Thread)?;
    Ok(Samples::Decoding(decoding))
}

/// The samples of an Opus packet of 20 ms.
#[cfg(feature = "codecs")]
const FRAME: usize = RING_RATE as usize / 50;

/// Samples that a thread decodes, from the first to the last.
#[cfg(feature = "codecs")]
#[derive(Debug)]
pub struct Decoding {
    samples: Box<[AtomicI16]>,
    /// How many of `samples` are there.
    ready: AtomicUsize,
    done: OnceLock<()>,
}

#[cfg(feature = "codecs")]
impl Decoding {
    /// Decodes `packets`, whose first `skip` samples are the encoder's
    /// delay, unless nobody is left to play them.
    fn run(self: Arc<Self>, packets: &[Vec<u8>], mut skip: usize) {
        use audio_codec::{Decoder, opus::OpusDecoder};

        let mut decoder = OpusDecoder::new(RING_RATE, 1);
        let mut at = 0;
        for packet in packets {
            if Arc::strong_count(&self) == 1 {
                return;
            }
            // A packet that cannot be decoded is silence.
            let mut frame = [0i16; FRAME];
            let n = decoder.decode_into(packet, &mut frame).unwrap_or(FRAME);
            let skipped = skip.min(n);
            skip -= skipped;
            for (to, from) in self.samples[at..].iter().zip(&frame[skipped..n]) {
                to.store(*from, Ordering::Relaxed);
                at += 1;
            }
            self.ready.store(at, Ordering::Release);
        }
        self.ready.store(self.samples.len(), Ordering::Release);
        let _ = self.done.set(());
    }
}

/// Samples to play, all there or still being decoded.
#[derive(Clone, Debug)]
pub enum Samples {
    Whole(Arc<[i16]>),
    #[cfg(feature = "codecs")]
    Decoding(Arc<Decoding>),
}

impl Samples {
    pub fn len(&self) -> usize {
        match self {
            Samples::Whole(s) => s.len(),
            #[cfg(feature = "codecs")]
            Samples::Decoding(d) => d.samples.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Copies the samples from `pos` on to `out`, and returns how many:
    /// less than `out` holds at the end, and where the decoder is behind.
    fn read(&self, pos: usize, out: &mut [i16]) -> usize {
        match self {
            Samples::Whole(s) => {
                let n = (s.len() - pos).min(out.len());
                out[..n].copy_from_slice(&s[pos..pos + n]);
                n
            }
            #[cfg(feature = "codecs")]
            Samples::Decoding(d) => {
                let ready = d.ready.load(Ordering::Acquire);
                let n = ready.saturating_sub(pos).min(out.len());
                for (o, s) in out[..n].iter_mut().zip(&d.samples[pos..]) {
                    *o = s.load(Ordering::Relaxed);
                }
                n
            }
        }
    }

    /// Every sample.  Waits for the decoder.
    pub fn to_vec(&self) -> Vec<i16> {
        #[cfg(feature = "codecs")]
        if let Samples::Decoding(d) = self {
            d.done.wait();
        }
        let mut all = vec![0; self.len()];
        self.read(0, &mut all);
        all
    }
}

impl From<Arc<[i16]>> for Samples {
    fn from(samples: Arc<[i16]>) -> Self {
        Samples::Whole(samples)
    }
}

impl From<Vec<i16>> for Samples {
    fn from(samples: Vec<i16>) -> Self {
        Samples::Whole(samples.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wav(tag: u16, channels: u16, rate: u32, bits: u16, data: &[u8]) -> Vec<u8> {
        let mut w = Vec::new();
        w.extend_from_slice(b"RIFF");
        w.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
        w.extend_from_slice(b"WAVEfmt ");
        w.extend_from_slice(&16u32.to_le_bytes());
        w.extend_from_slice(&tag.to_le_bytes());
        w.extend_from_slice(&channels.to_le_bytes());
        w.extend_from_slice(&rate.to_le_bytes());
        w.extend_from_slice(&(rate * u32::from(channels) * u32::from(bits) / 8).to_le_bytes());
        w.extend_from_slice(&(channels * bits / 8).to_le_bytes());
        w.extend_from_slice(&bits.to_le_bytes());
        w.extend_from_slice(b"data");
        w.extend_from_slice(&(data.len() as u32).to_le_bytes());
        w.extend_from_slice(data);
        w
    }

    #[test]
    fn wav_formats() {
        let pcm: Vec<u8> = [100i16, -200, 300, -400]
            .iter()
            .flat_map(|s| s.to_le_bytes())
            .collect();
        assert_eq!(
            decode_wav(&wav(1, 1, 16_000, 16, &pcm)).unwrap(),
            [100, -200, 300, -400]
        );
        // stereo: first channel
        assert_eq!(
            decode_wav(&wav(1, 2, 16_000, 16, &pcm)).unwrap(),
            [100, 300]
        );
        // 8 kHz is brought to 16 kHz
        let up = decode_wav(&wav(1, 1, 8_000, 16, &pcm)).unwrap();
        assert_eq!(up.len(), 8);
        assert_eq!((up[0], up[1], up[2]), (100, -50, -200));
        // mu-law
        let mut mu = [0u8; 2];
        Law::Mu.encode(&[1000, -1000], &mut mu);
        let d = decode_wav(&wav(7, 1, 16_000, 8, &mu)).unwrap();
        assert!((d[0] - 1000).abs() < 40 && (d[1] + 1000).abs() < 40);
        assert_eq!(decode_wav(b"nope"), Err(WavError::NotWav));
        assert_eq!(
            decode_wav(&wav(3, 1, 16_000, 32, &pcm)),
            Err(WavError::Unsupported("sample format"))
        );
    }

    /// 0.13 s of 400 Hz, which is no whole number of packets, in an Ogg Opus
    /// file.
    #[cfg(feature = "codecs")]
    fn opus_file() -> (Vec<i16>, Vec<u8>) {
        use audio_codec::{
            Encoder,
            opus::{OpusApplication, OpusEncoder},
        };
        use ogg::PacketWriteEndInfo::{EndPage, EndStream};

        const DELAY: usize = 104;
        let sound: Vec<i16> = (0..2080)
            .map(|i| ((f64::from(i) * std::f64::consts::TAU / 40.0).sin() * 10_000.0) as i16)
            .collect();
        let mut head = b"OpusHead\x01\x01".to_vec();
        head.extend_from_slice(&(3 * DELAY as u16).to_le_bytes());
        head.extend_from_slice(&RING_RATE.to_le_bytes());
        head.extend_from_slice(&[0, 0, 0]);
        let mut file = Vec::new();
        let mut ogg = ogg::PacketWriter::new(&mut file);
        ogg.write_packet(head, 1, EndPage, 0).unwrap();
        ogg.write_packet(b"OpusTags".to_vec(), 1, EndPage, 0)
            .unwrap();
        let mut encoder = OpusEncoder::new_with_application(RING_RATE, 1, OpusApplication::Audio);
        encoder.set_bitrate(64_000);
        let mut padded = sound.clone();
        padded.resize((sound.len() + DELAY).next_multiple_of(FRAME), 0);
        let packets = padded.len() / FRAME;
        for (i, frame) in padded.chunks(FRAME).enumerate() {
            let (info, samples) = if i + 1 == packets {
                (EndStream, DELAY + sound.len())
            } else {
                (EndPage, (i + 1) * FRAME)
            };
            ogg.write_packet(encoder.encode(frame), 1, info, 3 * samples as u64)
                .unwrap();
        }
        (sound, file)
    }

    #[cfg(feature = "codecs")]
    #[test]
    fn opus_plays_what_was_encoded() {
        let (sound, file) = opus_file();
        let samples = decode_opus(&file).unwrap();
        assert_eq!(samples.len(), sound.len());
        let decoded = samples.to_vec();
        let square = |v: i32| i64::from(v) * i64::from(v);
        let noise: i64 = std::iter::zip(&sound, &decoded)
            .map(|(a, b)| square(i32::from(*a) - i32::from(*b)))
            .sum();
        let signal: i64 = sound.iter().map(|s| square(i32::from(*s))).sum();
        assert!(noise * 50 < signal, "{noise} of {signal}");
        // Without a pause, a pass follows the other at once.
        let mut p = RingPlayer::new(RingSource::Pcm {
            samples,
            pause_ms: 0,
        });
        let mut played = Vec::new();
        for _ in 0..26 {
            let mut buf = [0; WB];
            p.fill(&mut buf);
            played.extend_from_slice(&buf);
        }
        assert_eq!(played, [&decoded[..], &decoded[..]].concat());

        assert!(matches!(decode_opus(b"RIFF"), Err(OpusError::Ogg(_))));
        assert!(decode_opus(&file[..file.len() - 40]).is_err());
    }

    #[cfg(feature = "codecs")]
    #[test]
    fn a_ring_waits_for_its_decoder() {
        let decoding = Arc::new(Decoding {
            samples: (1..=200).map(AtomicI16::new).collect(),
            ready: AtomicUsize::new(100),
            done: OnceLock::new(),
        });
        let mut p = RingPlayer::new(RingSource::Pcm {
            samples: Samples::Decoding(decoding.clone()),
            pause_ms: 0,
        });
        let mut buf = [0; WB];
        p.fill(&mut buf);
        assert_eq!((buf[99], buf[100]), (100, 0));
        decoding.ready.store(200, Ordering::Release);
        p.fill(&mut buf);
        assert_eq!((buf[0], buf[99], buf[100]), (101, 200, 1));
    }

    /// A loud 1 kHz pass of 0.1 s (peak 26,000, the loudest a ringtone is
    /// stored at).
    fn pass() -> Arc<[i16]> {
        (0..1600)
            .map(|i| ((f64::from(i) * std::f64::consts::TAU / 16.0).sin() * 26_000.0) as i16)
            .collect()
    }

    /// [`pass`] and a 0.1 s pause, through the player at `gain_q12`.
    fn render(gain_q12: i32) -> Vec<i16> {
        let mut p = RingPlayer::new(RingSource::Pcm {
            samples: pass().into(),
            pause_ms: 100,
        });
        p.set_gain_q12(gain_q12);
        let mut pcm = Vec::new();
        for _ in 0..20 {
            let mut buf = [0i16; WB];
            p.fill(&mut buf);
            pcm.extend_from_slice(&buf);
        }
        pcm
    }

    #[test]
    fn a_loud_ring_is_limited_not_clipped() {
        assert_eq!(soft_limit(0), 0);
        assert_eq!(soft_limit(LIMIT_KNEE), LIMIT_KNEE as i16);
        assert_eq!(soft_limit(-12_345), -12_345);
        let mut last = 0;
        for v in (0..400_000).step_by(7) {
            let out = i32::from(soft_limit(v));
            assert!(out >= last && out <= LIMIT_CEILING, "{v} -> {out}");
            assert_eq!(i32::from(soft_limit(-v)), -out);
            last = out;
        }
        // The top of the volume scale is 15 dB above unity: rounded off,
        // and still louder than one step down.
        let peak = |pcm: &[i16]| pcm.iter().map(|s| i32::from(*s).abs()).max().unwrap();
        let top = render(23_033);
        assert!(
            peak(&top) > 30_000 && peak(&top) <= LIMIT_CEILING,
            "{}",
            peak(&top)
        );
        assert!(peak(&render(16_306)) < peak(&top));
        // At unity and below, the samples are the stored ones, scaled.
        let unity = render(4096);
        assert_eq!(unity[..1600], pass()[..]);
        let quiet = render(2048);
        assert!(
            quiet
                .iter()
                .zip(&unity)
                .all(|(q, u)| (i32::from(*q) - i32::from(*u) / 2).abs() <= 1)
        );
        assert!(render(0).iter().all(|&s| s == 0));
    }

    #[test]
    fn one_shot_plays_from_its_start_to_the_end() {
        let samples: Arc<[i16]> = (0..400).map(|i| i as i16 + 1).collect();
        let mut p = RingPlayer::new(RingSource::Once {
            samples: samples.clone().into(),
            start: 100,
            token: 7,
        });
        assert_eq!(p.one_shot(), Some((7, 100, false)));
        let mut buf = [0i16; WB];
        p.fill(&mut buf);
        assert_eq!((buf[0], buf[159]), (101, 260));
        assert_eq!(p.one_shot(), Some((7, 260, false)));
        p.fill(&mut buf);
        assert_eq!((buf[0], buf[139]), (261, 400));
        assert!(buf[140..].iter().all(|&s| s == 0));
        assert_eq!(p.one_shot(), Some((7, 400, true)));
        p.fill(&mut buf);
        assert!(buf.iter().all(|&s| s == 0));
        // A start beyond the end is the end.
        let p = RingPlayer::new(RingSource::Once {
            samples: samples.into(),
            start: 9000,
            token: 1,
        });
        assert_eq!(p.one_shot(), Some((1, 400, true)));
        assert_eq!(
            RingPlayer::new(RingSource::Pcm {
                samples: vec![1].into(),
                pause_ms: 0
            })
            .one_shot(),
            None
        );
    }

    #[test]
    fn pcm_ring_loops() {
        let samples: Arc<[i16]> = (0..240).map(|i| i as i16 + 1).collect();
        let mut p = RingPlayer::new(RingSource::Pcm {
            samples: samples.into(),
            pause_ms: 10,
        });
        let mut buf = [0i16; WB];
        p.fill(&mut buf);
        assert_eq!(buf[159], 160);
        p.fill(&mut buf);
        assert_eq!(buf[79], 240);
        assert!(buf[80..].iter().all(|&s| s == 0));
        p.fill(&mut buf);
        assert!(buf[..80].iter().all(|&s| s == 0));
        assert_eq!(buf[80], 1);
    }
}
