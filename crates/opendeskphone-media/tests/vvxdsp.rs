// SPDX-License-Identifier: GPL-2.0-or-later
//! The VVX's DSP adapter against the Polycom image's job layouts, on a mock
//! transport.

use std::net::UdpSocket;
use std::sync::{Arc, Mutex};

use opendeskphone_media::fake::FakeAudio;
use opendeskphone_media::vvxdsp::path_settings;
use opendeskphone_media::{
    AudioPath, BandFrame, Command, Dsp, EngineCore, PayloadCodec, StreamConfig, VvxDsp,
    VvxDspOptions,
};
use opendeskphone_state::{Model, VvxVoice};
use opendeskphone_vpm::transport::{Frame, MockTransport};
use opendeskphone_vpm::vpm::{opus, rp, rsmpl};
use opendeskphone_vpm::{Codec, Error, Family, Vpm};

fn voice(model: Model) -> &'static VvxVoice {
    model.vvx_voice().unwrap()
}

fn dsp_on(t: MockTransport, model: Model) -> VvxDsp<MockTransport> {
    let mut d = VvxDsp::new(Vpm::new(t).unwrap(), voice(model), VvxDspOptions::default());
    d.start(false).unwrap();
    take_log(&mut d);
    d
}

fn dsp_of(model: Model) -> VvxDsp<MockTransport> {
    let mut t = MockTransport::new(Family::Polycom);
    t.log = Some(Vec::new());
    dsp_on(t, model)
}

fn dsp() -> VvxDsp<MockTransport> {
    dsp_of(Model::Vvx400)
}

fn take_log(d: &mut VvxDsp<MockTransport>) -> Vec<Frame> {
    std::mem::take(d.vpm().transport().log.as_mut().unwrap())
}

fn opcode(f: &Frame) -> u32 {
    u32::from(f.words[1]) | u32::from(f.words[2]) << 16
}

/// The u32 at byte `offset` of the whole job frame, counting the three
/// words the driver writes.
fn dword(f: &Frame, offset: usize) -> u32 {
    let i = (offset - 6) / 2;
    u32::from(f.words[i]) | u32::from(f.words[i + 1]) << 16
}

fn rp_ops(log: &[Frame]) -> Vec<u32> {
    log.iter().filter(|f| f.client == 10).map(opcode).collect()
}

/// One tick of a call on `path`: the far end's frame decoded and played,
/// the microphone's sent, and the statistics read.
fn tick(
    d: &mut VvxDsp<MockTransport>,
    path: AudioPath,
    g722: &[u8; 80],
    far: &BandFrame,
    mic: &[i16; 160],
) {
    let mut wb = [0i16; 160];
    d.decode(0, g722, &mut wb).unwrap();
    let mut spk = [0i16; 160];
    d.bands_to_speaker(path, far, &mut spk).unwrap();
    let mut out = BandFrame::default();
    d.mic_to_bands(path, mic, &mut out).unwrap();
    d.poll(path).unwrap();
}

fn position(ops: &[u32], op: u32) -> usize {
    ops.iter().position(|&o| o == op).unwrap()
}

#[test]
fn call_orders_its_jobs() {
    let mut d = dsp();
    d.codec_open(0, Codec::G722).unwrap();
    d.attach(AudioPath::Handset, -15 * 256, false).unwrap();
    for _ in 0..3 {
        tick(
            &mut d,
            AudioPath::Handset,
            &[0; 80],
            &BandFrame::default(),
            &[0; 160],
        );
    }
    let ops = rp_ops(&take_log(&mut d));
    // Open before the instance's setup, Active before its first frame job
    assert_eq!(ops[0], rp::OPEN);
    let active = position(&ops, rp::ACTIVE);
    assert!(active < position(&ops, rp::RX_FRAME));
    // the canceller before the send frame, every tick
    let ticks: Vec<_> = ops[active + 1..]
        .iter()
        .filter(|&&o| o == rp::AEC || o == rp::TX_FRAME)
        .copied()
        .collect();
    assert_eq!(ticks, [rp::AEC, rp::TX_FRAME].repeat(3));
}

#[test]
fn a_refused_open_fails_the_path() {
    let mut t = MockTransport::new(Family::Polycom);
    t.log = Some(Vec::new());
    let refuse = Arc::new(Mutex::new(false));
    let r = refuse.clone();
    t.set_raw_handler(move |req, reply| {
        let n = MockTransport::default_raw_answer(req, reply)?;
        let (h, _) = rp::Header::decode(req.frame).unwrap();
        if h.opcode == rp::OPEN && *r.lock().unwrap() {
            reply[0x0e..0x12].copy_from_slice(&5u32.to_le_bytes());
        }
        Ok(n)
    });
    let mut d = dsp_on(t, Model::Vvx400);
    *refuse.lock().unwrap() = true;
    let refused = Error::Rejected {
        client: 10,
        opcode: rp::OPEN,
        status: 5,
    };
    assert_eq!(d.attach(AudioPath::Speaker, 0, false), Err(refused.clone()));
    let mut out = BandFrame::default();
    assert_eq!(
        d.mic_to_bands(AudioPath::Speaker, &[0; 160], &mut out),
        Err(refused.clone())
    );
    assert_eq!(d.poll(AudioPath::Speaker), Err(refused));
    assert_eq!(d.detach(AudioPath::Speaker), Ok(()));
    // and at start-up
    assert!(d.start(true).is_err());
}

#[test]
fn bandwidth_follows_the_streams() {
    let mut t = MockTransport::new(Family::Polycom);
    let sent = Arc::new(Mutex::new(Vec::new()));
    let log = sent.clone();
    t.set_raw_handler(move |req, reply| {
        let (h, _) = rp::Header::decode(req.frame).unwrap();
        if h.opcode == rp::BANDWIDTH {
            log.lock().unwrap().push(h.arg_u32(0x18));
        }
        MockTransport::default_raw_answer(req, reply)
    });
    let dsp = VvxDsp::new(
        Vpm::new(t).unwrap(),
        voice(Model::Vvx400),
        VvxDspOptions::default(),
    );
    let (audio, _state) = FakeAudio::new(16_000);
    let mut core = EngineCore::new(Box::new(audio), Box::new(dsp), Box::new(|_| {}));
    core.start();
    core.handle(Command::SetPath(Some(AudioPath::Handset)));
    core.tick();
    let stream = |codec| {
        let far = UdpSocket::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let local = UdpSocket::bind("127.0.0.1:0").unwrap();
        Box::new(StreamConfig::new(codec, 0, local, far))
    };
    core.handle(Command::StartStream {
        id: 0,
        config: stream(PayloadCodec::Pcmu),
    });
    core.handle(Command::StartStream {
        id: 1,
        config: stream(PayloadCodec::G722),
    });
    core.handle(Command::StopStream { id: 1 });
    core.handle(Command::StopStream { id: 0 });
    // two calls cap the wide band
    assert_eq!(*sent.lock().unwrap(), [7000, 4000, 5000, 4000, 7000]);
}

#[test]
fn settings_follow_the_active_path() {
    let mut d = dsp();
    for path in [AudioPath::Handset, AudioPath::Headset, AudioPath::Speaker] {
        d.attach(path, 0, false).unwrap();
        let setup = take_log(&mut d);
        let open = setup.iter().find(|f| opcode(f) == rp::OPEN).unwrap();
        // the termination, a u32 at 0x1c
        assert_eq!(
            open.words[11],
            path_settings(path).termination as u16,
            "{path:?}"
        );
        if path != AudioPath::Handset {
            // the previous path's instance is closed before this one opens
            assert_eq!(
                rp_ops(&setup)[..3],
                [rp::IDLE, rp::CLOSE, rp::OPEN],
                "{path:?}"
            );
        }
        assert_eq!(
            rp_ops(&setup).contains(&rp::LINE_AGC),
            path_settings(path).line_agc.is_some(),
            "{path:?}"
        );
        // the transmit gain: direction, then dB
        let tx = setup
            .iter()
            .find(|f| opcode(f) == rp::GAIN && f.words[9] == rp::TX)
            .unwrap();
        let offsets = voice(Model::Vvx400).tx_offset_db;
        let want = match path {
            AudioPath::Handset => offsets.handset,
            AudioPath::Headset => offsets.headset,
            AudioPath::Speaker => offsets.handsfree,
        };
        assert_eq!(tx.words[10] as i16, i16::from(want), "{path:?}");

        let mut out = BandFrame::default();
        d.mic_to_bands(path, &[0; 160], &mut out).unwrap();
        assert_eq!(
            rp_ops(&take_log(&mut d)).contains(&rp::AEC),
            path_settings(path).canceller,
            "{path:?}"
        );
        // only the attached path runs
        let other = if path == AudioPath::Handset {
            AudioPath::Speaker
        } else {
            AudioPath::Handset
        };
        assert!(d.mic_to_bands(other, &[0; 160], &mut out).is_err());
    }
}

#[test]
fn canceller_reference_is_four_ticks_old() {
    let mut d = dsp();
    d.codec_open(0, Codec::G722).unwrap();
    d.attach(AudioPath::Speaker, 0, false).unwrap();
    let mut loud = BandFrame::default();
    loud.nb.fill(4000);
    loud.hi1.fill(1000);
    let quiet = BandFrame::default();
    let mut played = Vec::new();
    for t in 0..6 {
        let far = if t == 0 { &loud } else { &quiet };
        let mut spk = [0i16; 160];
        d.bands_to_speaker(AudioPath::Speaker, far, &mut spk)
            .unwrap();
        played.push(spk);
        take_log(&mut d);
        let mut out = BandFrame::default();
        d.mic_to_bands(AudioPath::Speaker, &[0; 160], &mut out)
            .unwrap();
        let log = take_log(&mut d);
        let aec = log.iter().find(|f| opcode(f) == rp::AEC).unwrap();
        // header to 0x28, then the microphone, then the reference
        let reference: Vec<i16> = aec.words[17 + 160..].iter().map(|&w| w as i16).collect();
        let want = if t >= 4 { played[t - 4] } else { [0; 160] };
        assert_eq!(reference, want, "tick {t}");
        assert_eq!(
            aec.words[11],
            u16::from(want.iter().any(|&s| s != 0)),
            "tick {t}"
        );
    }
    assert!(played[0].iter().any(|&s| s != 0));
}

#[test]
fn g722_frames_reach_the_dsp_pair_swapped() {
    let mut d = dsp();
    d.codec_open(0, Codec::G722).unwrap();
    take_log(&mut d);
    let frame: [u8; 80] = std::array::from_fn(|i| i as u8);
    let mut wb = [0i16; 160];
    d.decode(0, &frame, &mut wb).unwrap();
    let job = take_log(&mut d).pop().unwrap();
    assert_eq!(job.words[7], u16::from_le_bytes([1, 0]));
    assert_eq!(job.words[8], u16::from_le_bytes([3, 2]));
}

#[test]
fn g722_decodes_on_the_arm_where_the_image_has_no_decoder() {
    let mut d = dsp_of(Model::Vvx401);
    d.codec_open(0, Codec::G722).unwrap();
    let mut wb = [0i16; 160];
    d.decode(0, &[0x55; 80], &mut wb).unwrap();
    d.decode_lost(0, &mut wb).unwrap();
    assert!(take_log(&mut d).iter().all(|f| f.client != 1));
}

#[test]
fn a_48_khz_path_takes_48_khz_frames() {
    let mut d = dsp_of(Model::Vvx500);
    d.attach(AudioPath::Speaker, 0, false).unwrap();
    let open = take_log(&mut d)
        .into_iter()
        .find(|f| opcode(f) == rp::OPEN)
        .unwrap();
    // the rate, a u32 at 0x20
    assert_eq!(
        u32::from(open.words[13]) | u32::from(open.words[14]) << 16,
        48_000
    );

    let mut far = BandFrame::default();
    far.nb.fill(3000);
    let mut spk = [0i16; 480];
    d.bands_to_speaker(AudioPath::Speaker, &far, &mut spk)
        .unwrap();
    let mut out = BandFrame::default();
    d.mic_to_bands(AudioPath::Speaker, &[100; 480], &mut out)
        .unwrap();
    let log = take_log(&mut d);
    let samples = |op| {
        let f = log.iter().find(|f| opcode(f) == op).unwrap();
        f.words[3]
    };
    assert_eq!(samples(rp::RX_FRAME), 480);
    assert_eq!(samples(rp::TX_FRAME), 480);
    assert_eq!(samples(rp::AEC), 960);
    assert!(spk.iter().any(|&s| s != 0));
    assert!(
        d.mic_to_bands(AudioPath::Speaker, &[0; 160], &mut out)
            .is_err()
    );
}

fn rsmpl_frames(log: &[Frame]) -> Vec<&Frame> {
    log.iter().filter(|f| f.client == 11).collect()
}

/// A VVX 500 on the speakerphone whose resampler answers each up and down
/// job with `f`'s result header and samples.
fn dsp_500_with(
    mut f: impl FnMut(&rsmpl::Header) -> (rsmpl::Header, Vec<i16>) + Send + 'static,
) -> VvxDsp<MockTransport> {
    let mut t = MockTransport::new(Family::Polycom);
    t.log = Some(Vec::new());
    t.set_raw_handler(move |req, reply| {
        let Some((h, _)) = (req.client == 11)
            .then(|| rsmpl::Header::decode(req.frame))
            .flatten()
            .filter(|(h, _)| matches!(h.opcode, rsmpl::UP | rsmpl::DOWN))
        else {
            return MockTransport::default_raw_answer(req, reply);
        };
        let (r, samples) = f(&h);
        let body: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        let frame = r.encode(&body);
        reply[..frame.len()].copy_from_slice(&frame);
        Ok(frame.len())
    });
    let mut d = dsp_on(t, Model::Vvx500);
    d.attach(AudioPath::Speaker, 0, false).unwrap();
    take_log(&mut d);
    d
}

/// A result as the DSP gives one: the job's header with `n` samples out.
fn result(h: &rsmpl::Header, n: usize) -> rsmpl::Header {
    rsmpl::Header {
        len: n as u16,
        output: n as u32,
        ..*h
    }
}

#[test]
fn a_48_khz_path_resamples_on_the_dsp() {
    let mut t = MockTransport::new(Family::Polycom);
    t.log = Some(Vec::new());
    let mut d = VvxDsp::new(
        Vpm::new(t).unwrap(),
        voice(Model::Vvx500),
        VvxDspOptions::default(),
    );
    d.start(false).unwrap();
    // a context each way: Init, then Reset with Init's handle
    let start: Vec<_> = rsmpl_frames(&take_log(&mut d))
        .iter()
        .map(|f| (f.channel, dword(f, 0x08), dword(f, 0x10)))
        .collect();
    assert_eq!(
        start,
        [
            (3, rsmpl::INIT, 0),
            (3, rsmpl::RESET, 0x103),
            (4, rsmpl::INIT, 0),
            (4, rsmpl::RESET, 0x104),
        ]
    );
    d.attach(AudioPath::Speaker, 0, false).unwrap();
    take_log(&mut d);

    let mut far = BandFrame::default();
    far.nb.fill(3000);
    let mut spk = [0i16; 480];
    d.bands_to_speaker(AudioPath::Speaker, &far, &mut spk)
        .unwrap();
    let mic: [i16; 480] = std::array::from_fn(|i| (i % 7) as i16 * 100);
    let mut out = BandFrame::default();
    d.mic_to_bands(AudioPath::Speaker, &mic, &mut out).unwrap();
    let log = take_log(&mut d);
    let jobs = rsmpl_frames(&log);
    let [up, down] = jobs[..] else {
        panic!("{jobs:?}")
    };
    // the header: operation, count, handle, status, counts, ratio
    assert_eq!(up.channel, 3);
    assert_eq!(
        (
            dword(up, 0x08),
            up.words[3],
            dword(up, 0x10),
            dword(up, 0x14)
        ),
        (rsmpl::UP, 160, 0x103, 0)
    );
    assert_eq!(
        (dword(up, 0x18), dword(up, 0x1c), dword(up, 0x20)),
        (160, 480, 2)
    );
    assert_eq!(up.words.len(), 21 + 160);
    assert!(up.words[21..].iter().any(|&w| w != 0));
    assert_eq!(down.channel, 4);
    assert_eq!(
        (dword(down, 0x08), down.words[3], dword(down, 0x10)),
        (rsmpl::DOWN, 480, 0x104)
    );
    assert_eq!(
        (dword(down, 0x18), dword(down, 0x1c), dword(down, 0x24)),
        (480, 160, 2)
    );
    // the body is what the send frame returned
    let tx = log.iter().find(|f| opcode(f) == rp::TX_FRAME).unwrap();
    assert_eq!(down.words[21..], tx.words[17..]);
}

#[test]
fn resampled_results_are_used() {
    let ramp = |n: usize| (0..n).map(|i| i as i16).collect::<Vec<_>>();
    let mut d = dsp_500_with(move |h| match h.opcode {
        rsmpl::UP => (result(h, 480), ramp(480)),
        _ => (result(h, 160), vec![2000; 160]),
    });
    let mut spk = [0i16; 480];
    d.bands_to_speaker(AudioPath::Speaker, &BandFrame::default(), &mut spk)
        .unwrap();
    let mut out = BandFrame::default();
    d.mic_to_bands(AudioPath::Speaker, &[0; 480], &mut out)
        .unwrap();
    // the receive frame takes the up job's samples
    let log = take_log(&mut d);
    let rx = log.iter().find(|f| opcode(f) == rp::RX_FRAME).unwrap();
    let played: Vec<i16> = rx.words[17..].iter().map(|&w| w as i16).collect();
    assert_eq!(played, ramp(480));
    // and the bands come from the down job's
    assert!(out.nb.iter().any(|&s| s != 0));
}

#[test]
fn a_resampler_failure_fails_the_tick() {
    let mut d = dsp_500_with(|h| match h.opcode {
        rsmpl::UP => (result(h, 479), vec![0; 479]),
        _ => (rsmpl::Header { status: 3, ..*h }, Vec::new()),
    });
    let mut spk = [0i16; 480];
    assert_eq!(
        d.bands_to_speaker(AudioPath::Speaker, &BandFrame::default(), &mut spk),
        Err(Error::ShortReply {
            want: 960,
            got: 958,
            client: 11,
            channel: 3,
            opcode: rsmpl::UP as u16,
        })
    );
    // the receive frame waits for the up job
    assert!(rp_ops(&take_log(&mut d)).is_empty());
    let mut out = BandFrame::default();
    assert_eq!(
        d.mic_to_bands(AudioPath::Speaker, &[0; 480], &mut out),
        Err(Error::Rejected {
            client: 11,
            opcode: rsmpl::DOWN,
            status: 3,
        })
    );
}

#[test]
fn a_48_khz_tick_orders_its_jobs() {
    let mut d = dsp_500_with(|h| {
        let n = h.output as usize;
        (result(h, n), vec![0; n])
    });
    let mut spk = [0i16; 480];
    d.bands_to_speaker(AudioPath::Speaker, &BandFrame::default(), &mut spk)
        .unwrap();
    let mut out = BandFrame::default();
    d.mic_to_bands(AudioPath::Speaker, &[0; 480], &mut out)
        .unwrap();
    let jobs: Vec<_> = take_log(&mut d)
        .iter()
        .map(|f| (f.client, opcode(f)))
        .collect();
    assert_eq!(
        jobs,
        [
            (11, rsmpl::UP),
            (10, rp::RX_FRAME),
            (10, rp::AEC),
            (10, rp::TX_FRAME),
            (11, rsmpl::DOWN),
        ]
    );
}

fn pve_jobs(log: &[Frame]) -> Vec<(u16, [u16; 6])> {
    log.iter()
        .filter(|f| f.client == 1)
        .map(|f| (f.channel, f.words[1..7].try_into().unwrap()))
        .collect()
}

#[test]
fn vocoders_have_channels_of_their_own() {
    let mut d = dsp();
    d.codec_open(1, Codec::G729).unwrap();
    d.codec_open(2, Codec::Ilbc30).unwrap();
    // instance, codec, operation, arg1, arg2, body bytes
    assert_eq!(
        pve_jobs(&take_log(&mut d)),
        [
            (7, [7, 2, 0, 1, 6, 6]),
            (8, [8, 2, 3, 1, 6, 6]),
            (15, [15, 0x0d, 0, 1, 0x0f, 6]),
            (16, [16, 0x0d, 3, 1, 0x0f, 6]),
        ]
    );

    let mut coded = [0u8; 80];
    assert_eq!(d.encode(1, &[0; 80], &mut coded), Ok(10));
    assert_eq!(d.encode(2, &[0; 240], &mut coded), Ok(50));
    let mut pcm = [0i16; 240];
    assert_eq!(d.decode(1, &[0; 10], &mut pcm), Ok(80));
    assert_eq!(d.decode(1, &[1, 2], &mut pcm), Ok(80));
    assert_eq!(d.decode(2, &[0; 50], &mut pcm), Ok(240));
    let jobs = pve_jobs(&take_log(&mut d));
    assert_eq!(
        jobs,
        [
            (7, [7, 2, 2, 0, 0, 160]),
            (15, [15, 0x0d, 2, 0, 0, 480]),
            (8, [8, 2, 5, 0x100, 1, 10]),
            (8, [8, 2, 5, 0x200, 1, 2]),
            (16, [16, 0x0d, 5, 0x100, 1, 50]),
        ]
    );
    // a frame of the wrong size stays on the ARM
    assert_eq!(d.decode(2, &[0; 38], &mut pcm), Err(Error::Invalid));
}

#[test]
fn lost_frames_conceal_as_stock_does() {
    // a decoder whose every sample is loud
    let mut t = MockTransport::with_handler(Family::Polycom, |req, reply| {
        let r = MockTransport::default_answer(Family::Polycom, req, reply)?;
        if req.client == 1 && req.opcode == 5 {
            for b in reply[..r.len].as_chunks_mut::<2>().0 {
                *b = 0x4000i16.to_le_bytes();
            }
        }
        Ok(r)
    });
    t.log = Some(Vec::new());
    let mut d = dsp_on(t, Model::Vvx400);
    d.codec_open(0, Codec::G729).unwrap();
    d.codec_open(1, Codec::Ilbc20).unwrap();
    take_log(&mut d);
    let mut pcm = [0i16; 160];
    // in a silence, the last SID frame again
    d.decode(0, &[1, 2], &mut pcm).unwrap();
    take_log(&mut d);
    d.decode_lost(0, &mut pcm).unwrap();
    let log = take_log(&mut d);
    assert_eq!(pve_jobs(&log), [(6, [6, 2, 5, 0x200, 1, 2])]);
    assert_eq!(log[0].words[7], 0x0102);
    // in speech, the decoder's concealment, faded out to silence
    d.decode(0, &[0; 10], &mut pcm).unwrap();
    take_log(&mut d);
    let mut peaks = Vec::new();
    for _ in 0..9 {
        assert_eq!(d.decode_lost(0, &mut pcm[..80]), Ok(80));
        peaks.push(pcm[..80].iter().map(|s| s.unsigned_abs()).max().unwrap());
    }
    assert!(
        pve_jobs(&take_log(&mut d))
            .iter()
            .all(|j| *j == (6, [6, 2, 5, 0x100, 1, 0]))
    );
    assert!(peaks[0] > 0x3800 && peaks[..8].windows(2).all(|w| w[1] < w[0]));
    assert_eq!(peaks[8], 0);
    // a lost iLBC frame is silence, without a job
    pcm.fill(1);
    assert_eq!(d.decode_lost(1, &mut pcm), Ok(160));
    assert_eq!(pcm, [0; 160]);
    assert!(pve_jobs(&take_log(&mut d)).is_empty());
}

/// An Opus job: channel, opcode, count, handle, arguments, and body.
type OpusJob = (u16, u32, u16, u32, [u32; 5], Vec<u8>);

fn opus_jobs(log: &[Frame]) -> Vec<OpusJob> {
    log.iter()
        .filter(|f| f.client == 15)
        .map(|f| {
            let bytes: Vec<u8> = f.words.iter().flat_map(|w| w.to_le_bytes()).collect();
            let (h, body) = opus::Header::decode(&bytes).unwrap();
            (
                f.channel,
                h.opcode,
                h.count,
                h.handle,
                h.args,
                body.to_vec(),
            )
        })
        .collect()
}

#[test]
fn the_opus_image_runs_opus_in_place_of_the_vocoders() {
    let mut d = dsp_of(Model::Vvx401);
    assert!(matches!(
        d.codec_open(1, Codec::Opus),
        Err(Error::Unsupported(_))
    ));

    let v = voice(Model::Vvx401);
    let mut t = MockTransport::new(Family::Polycom);
    t.log = Some(Vec::new());
    let mut d = VvxDsp::new(Vpm::new(t).unwrap(), v, VvxDspOptions::default());
    d.set_firmware(v.opus_firmware.unwrap());
    d.start(false).unwrap();
    let jobs = opus_jobs(&take_log(&mut d));
    let (enc, dec) = (0x111, 0x112);
    let mut want = vec![
        (17, opus::ENC_CREATE, 0, 0, [1, 0, 0, 0, 0]),
        (
            17,
            opus::ENC_INIT,
            0,
            enc,
            [16_000, 1, 2048, 0x1000, 0x3000],
        ),
    ];
    want.extend(opus::ENCODER.map(|(p, v)| (17, opus::ENC_SET, 0, enc, [p, v, 0, 0, 0])));
    want.extend([
        (18, opus::DEC_CREATE, 0, 0, [1, 0, 0, 0, 0]),
        (18, opus::DEC_INIT, 0, dec, [16_000, 1, 0x1000, 0x3000, 0]),
        (18, opus::DEC_SET, 0, dec, [opus::GAIN, 0, 0, 0, 0]),
    ]);
    let got: Vec<_> = jobs.iter().map(|j| (j.0, j.1, j.2, j.3, j.4)).collect();
    assert_eq!(got, want);

    assert!(matches!(
        d.codec_open(1, Codec::G729),
        Err(Error::Unsupported(_))
    ));
    d.codec_open(1, Codec::Opus).unwrap();
    let ops: Vec<_> = opus_jobs(&take_log(&mut d))
        .iter()
        .map(|j| (j.0, j.1))
        .collect();
    assert_eq!(ops, [(17, opus::ENC_RESET), (18, opus::DEC_RESET)]);

    let mut packet = [0u8; 400];
    let pcm: Vec<i16> = (0..320).map(|i| (i as i16) << 8).collect();
    assert_eq!(d.encode(1, &pcm, &mut packet), Ok(41));
    let mut out = [0i16; 960];
    assert_eq!(d.decode(1, &packet[..41], &mut out), Ok(320));
    assert_eq!(d.decode_lost(1, &mut out), Ok(320));
    let jobs = opus_jobs(&take_log(&mut d));
    let body = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
    assert_eq!(
        jobs[0],
        (17, opus::ENCODE, 320, enc, [1, 400, 0, 0, 0], body)
    );
    // a code 0 packet of odd length goes as code 3, one frame
    let mut even = vec![0x4b, 1];
    even.extend(&packet[1..41]);
    assert_eq!(
        jobs[1],
        (18, opus::DECODE, 21, dec, [42, 0, 960, 0, 0], even)
    );
    // a lost packet is concealed as long as the last
    assert_eq!(
        jobs[2],
        (18, opus::DECODE, 0, dec, [0, 0, 320, 0, 0], vec![])
    );
}
