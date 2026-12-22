extern crate std;

use super::*;
use core::mem::{offset_of, size_of};
use dvf99_css_eac::{Error, Params, Profile, Report};
use dvf99_css_shm::{
    Canceller, Control, MAGIC, Stream, VERSION, canceller, canceller_offset, error, state, stream,
    stream_offset,
};
use std::boxed::Box;
use std::vec;
use std::vec::Vec;

#[derive(Default)]
struct Fake {
    drt: Option<u32>,
    drt_starts: u32,
    input: [[u32; MAX_WORDS]; 2],
    output: [[u32; MAX_WORDS]; 2],
    speaker: Option<dclass::Config>,
    free: usize,
    played: Vec<i16>,
    doorbells: Vec<u32>,
}

impl Hardware for Fake {
    fn drt_start(&mut self, mode: &Mode) {
        self.drt = Some(mode.rate);
        self.drt_starts += 1;
    }
    fn drt_stop(&mut self) {
        self.drt = None;
    }
    fn drt_read(&mut self, codec: usize, word: usize) -> u32 {
        assert!(self.drt.is_some());
        self.input[codec][word]
    }
    fn drt_write(&mut self, codec: usize, word: usize, value: u32) {
        assert!(self.drt.is_some());
        self.output[codec][word] = value;
    }
    fn speaker_start(&mut self, config: &dclass::Config) {
        self.speaker = Some(*config);
    }
    fn speaker_stop(&mut self) {
        self.speaker = None;
    }
    fn speaker_free(&mut self) -> usize {
        self.free
    }
    fn speaker_write(&mut self, sample: i16) {
        assert!(self.speaker.is_some());
        self.played.push(sample);
    }
    fn doorbell(&mut self, payload: u32) {
        self.doorbells.push(payload);
    }
}

/// A region over host memory.
struct Mem {
    _words: Box<[u32]>,
    shm: Region,
}

const RING: usize = size_of::<Control>().next_multiple_of(0x100);

impl Mem {
    fn new() -> Mem {
        let mut words = vec![0u32; 0x400].into_boxed_slice();
        // SAFETY: the box outlives the region and is reached only through it.
        let shm = unsafe { Region::new(words.as_mut_ptr().cast(), 4 * words.len()) };
        let mut mem = Mem { _words: words, shm };
        Engine::publish(&mut mem.shm);
        mem
    }

    fn set(&mut self, field: usize, value: u32) {
        self.shm.write(field, value);
    }

    fn get(&self, field: usize) -> u32 {
        self.shm.read(field)
    }

    fn stream(&mut self, n: usize, offset: usize, size: u32, period: u32) {
        self.set(stream_offset(n) + offset_of!(Stream, offset), offset as u32);
        self.set(stream_offset(n) + offset_of!(Stream, size), size);
        self.set(stream_offset(n) + offset_of!(Stream, period), period);
    }

    fn position(&self, n: usize) -> u32 {
        self.get(stream_offset(n) + offset_of!(Stream, position))
    }

    fn samples(&self, offset: usize, n: usize) -> Vec<i16> {
        (0..n)
            .map(|i| self.shm.read_sample(offset + 2 * i))
            .collect()
    }

    fn enable(&mut self, streams: u32) {
        self.set(offset_of!(Control, enable), streams);
    }
}

fn engine() -> Engine<'static> {
    Engine::new(Box::leak(Box::new(Queues::new())))
}

fn run(engine: &mut Engine, mem: &mut Mem, hw: &mut Fake, frames: usize) {
    for _ in 0..frames {
        engine.frame(&mut mem.shm, hw);
    }
}

const fn bit(n: usize) -> u32 {
    1 << n
}

#[test]
fn publish_zeroes_the_control_block() {
    let mut words = vec![u32::MAX; size_of::<Control>() / 4].into_boxed_slice();
    // SAFETY: as in `Mem::new`.
    let mut shm = unsafe { Region::new(words.as_mut_ptr().cast(), 4 * words.len()) };
    Engine::publish(&mut shm);
    assert_eq!(shm.read(offset_of!(Control, magic)), MAGIC);
    assert_eq!(shm.read(offset_of!(Control, version)), VERSION);
    assert_eq!(shm.read(offset_of!(Control, state)), state::IDLE);
    assert_eq!(shm.read(offset_of!(Control, enable)), 0);
    assert_eq!(shm.read(stream_offset(4) + offset_of!(Stream, size)), 0);
    assert_eq!(
        shm.read(canceller_offset(1) + offset_of!(Canceller, cycles_max)),
        0
    );
}

#[test]
fn capture_keeps_the_first_slot_of_each_sample() {
    let (mut mem, mut hw, mut engine) = (Mem::new(), Fake::default(), engine());
    mem.set(offset_of!(Control, rate), 16000);
    mem.stream(stream::CAPTURE1, RING, 6, 100);
    mem.enable(bit(stream::CAPTURE1));
    for k in 0..4i16 {
        let s = |i: i16| (4 * k + i) as u16 as u32;
        hw.input[0] = [s(2) << 16 | s(1), s(4) << 16 | s(3), 0, 0];
        run(&mut engine, &mut mem, &mut hw, 1);
    }
    // Samples 1, 3, 5, 7, 9, 11, 13, 15, the last two wrapped.
    assert_eq!(mem.samples(RING, 6), [13, 15, 5, 7, 9, 11]);
    assert_eq!(mem.position(stream::CAPTURE1), 2);
    assert_eq!(mem.get(offset_of!(Control, active)), bit(stream::CAPTURE1));
    assert_eq!(mem.get(offset_of!(Control, state)), state::RUNNING);
    assert_eq!(hw.drt, Some(16000));
}

#[test]
fn playback_repeats_each_sample_in_its_slots() {
    let (mut mem, mut hw, mut engine) = (Mem::new(), Fake::default(), engine());
    mem.set(offset_of!(Control, rate), 16000);
    for (i, s) in [10i16, -1, 30, 40].into_iter().enumerate() {
        mem.shm.write_sample(RING + 2 * i, s);
    }
    mem.stream(stream::PLAYBACK1, RING, 4, 100);
    mem.enable(bit(stream::PLAYBACK1));
    run(&mut engine, &mut mem, &mut hw, 1);
    assert_eq!(hw.output[0][..2], [10 << 16 | 10, 0xffff_ffff]);
    assert_eq!(hw.output[1][..2], [0, 0]);
    run(&mut engine, &mut mem, &mut hw, 1);
    assert_eq!(hw.output[0][..2], [30 << 16 | 30, 40 << 16 | 40]);
    assert_eq!(mem.position(stream::PLAYBACK1), 0);
}

#[test]
fn narrowband_moves_one_sample_a_frame() {
    let (mut mem, mut hw, mut engine) = (Mem::new(), Fake::default(), engine());
    mem.set(offset_of!(Control, rate), 8000);
    mem.stream(stream::CAPTURE2, RING, 8, 100);
    mem.enable(bit(stream::CAPTURE2));
    hw.input[1][0] = 0x0002_0007;
    run(&mut engine, &mut mem, &mut hw, 3);
    assert_eq!(mem.samples(RING, 4), [7, 7, 7, 0]);
    assert_eq!(mem.position(stream::CAPTURE2), 3);
}

#[test]
fn doorbell_rings_once_a_period() {
    let (mut mem, mut hw, mut engine) = (Mem::new(), Fake::default(), engine());
    mem.set(offset_of!(Control, rate), 16000);
    mem.stream(stream::CAPTURE1, RING, 320, 80);
    mem.stream(stream::PLAYBACK1, RING + 640, 320, 80);
    mem.enable(bit(stream::CAPTURE1) | bit(stream::PLAYBACK1));
    run(&mut engine, &mut mem, &mut hw, 200);
    // Two samples a frame: both streams pass a period every 40 frames.
    assert_eq!(hw.doorbells, [40, 80, 120, 160, 200]);
    assert_eq!(mem.get(offset_of!(Control, frames)), 200);
}

#[test]
fn an_unsupported_rate_is_refused_until_reenabled() {
    let (mut mem, mut hw, mut engine) = (Mem::new(), Fake::default(), engine());
    mem.set(offset_of!(Control, rate), 44100);
    mem.stream(stream::CAPTURE1, RING, 16, 8);
    mem.enable(bit(stream::CAPTURE1));
    run(&mut engine, &mut mem, &mut hw, 2);
    assert_eq!(mem.get(offset_of!(Control, error)), error::RATE);
    assert_eq!(mem.get(offset_of!(Control, active)), 0);
    assert_eq!(hw.drt_starts, 0);

    mem.set(offset_of!(Control, rate), 8000);
    run(&mut engine, &mut mem, &mut hw, 1);
    assert_eq!(mem.get(offset_of!(Control, active)), 0);
    mem.enable(0);
    run(&mut engine, &mut mem, &mut hw, 1);
    mem.enable(bit(stream::CAPTURE1));
    run(&mut engine, &mut mem, &mut hw, 1);
    assert_eq!(mem.get(offset_of!(Control, error)), error::NONE);
    assert_eq!(mem.get(offset_of!(Control, active)), bit(stream::CAPTURE1));
    assert_eq!(hw.drt, Some(8000));
}

#[test]
fn a_bad_ring_refuses_only_its_stream() {
    let (mut mem, mut hw, mut engine) = (Mem::new(), Fake::default(), engine());
    mem.set(offset_of!(Control, rate), 16000);
    mem.stream(stream::CAPTURE1, RING, 16, 8);
    // Past the end of the region.
    mem.stream(stream::PLAYBACK1, 0xf00, 0x100, 8);
    // Over the control block.
    mem.stream(stream::CAPTURE2, 0x40, 16, 8);
    mem.enable(bit(stream::CAPTURE1) | bit(stream::CAPTURE2) | bit(stream::PLAYBACK1));
    run(&mut engine, &mut mem, &mut hw, 1);
    assert_eq!(mem.get(offset_of!(Control, error)), error::GEOMETRY);
    assert_eq!(mem.get(offset_of!(Control, active)), bit(stream::CAPTURE1));
}

#[test]
fn the_drt_stops_with_its_last_stream() {
    let (mut mem, mut hw, mut engine) = (Mem::new(), Fake::default(), engine());
    mem.set(offset_of!(Control, rate), 16000);
    mem.stream(stream::CAPTURE1, RING, 16, 8);
    mem.stream(stream::PLAYBACK2, RING + 32, 16, 8);
    mem.enable(bit(stream::CAPTURE1) | bit(stream::PLAYBACK2));
    run(&mut engine, &mut mem, &mut hw, 3);
    mem.enable(bit(stream::PLAYBACK2));
    run(&mut engine, &mut mem, &mut hw, 1);
    assert!(hw.drt.is_some());
    assert_eq!(mem.position(stream::CAPTURE1), 6);
    mem.enable(0);
    run(&mut engine, &mut mem, &mut hw, 1);
    assert_eq!(hw.drt, None);
    assert_eq!(hw.drt_starts, 1);
    assert_eq!(mem.get(offset_of!(Control, active)), 0);
    assert_eq!(mem.get(offset_of!(Control, state)), state::IDLE);
}

#[test]
fn a_restarted_stream_begins_at_the_ring_start() {
    let (mut mem, mut hw, mut engine) = (Mem::new(), Fake::default(), engine());
    mem.set(offset_of!(Control, rate), 16000);
    mem.stream(stream::CAPTURE1, RING, 16, 8);
    mem.enable(bit(stream::CAPTURE1));
    run(&mut engine, &mut mem, &mut hw, 3);
    mem.enable(0);
    run(&mut engine, &mut mem, &mut hw, 1);
    mem.enable(bit(stream::CAPTURE1));
    run(&mut engine, &mut mem, &mut hw, 1);
    assert_eq!(mem.position(stream::CAPTURE1), 2);
}

#[test]
fn the_speaker_takes_what_its_fifo_has_room_for() {
    let (mut mem, mut hw, mut engine) = (Mem::new(), Fake::default(), engine());
    mem.set(offset_of!(Control, rate), 8000);
    for i in 0..40 {
        mem.shm.write_sample(RING + 2 * i, i as i16);
    }
    mem.stream(stream::SPEAKER, RING, 40, 20);
    mem.enable(bit(stream::SPEAKER));
    hw.free = 5;
    run(&mut engine, &mut mem, &mut hw, 1);
    assert_eq!(hw.played, [0, 1, 2, 3, 4]);
    assert_eq!(hw.speaker, Some(dclass::Config::new(8000)));
    hw.free = 31;
    run(&mut engine, &mut mem, &mut hw, 1);
    assert_eq!(hw.played.len(), 5 + dclass::FIFO_DEPTH);
    assert_eq!(hw.doorbells, [2]);
    assert_eq!(hw.drt, None);
}

#[derive(Debug, PartialEq)]
enum Event {
    Reset(u32, u16, Box<Params>),
    /// A block's reference.
    Block(Vec<i16>),
}

/// Negates the microphone, and records what it was given.
#[derive(Default)]
struct FakeEac {
    events: Vec<Event>,
}

impl EchoCanceller for FakeEac {
    fn reset(&mut self, rate: u32, mode: u16, params: &Params) -> Result<(), Error> {
        params.validate()?;
        self.events
            .push(Event::Reset(rate, mode, Box::new(*params)));
        Ok(())
    }

    fn process(&mut self, mic: &[i16], far: &[i16], out: &mut [i16]) -> Report {
        self.events.push(Event::Block(far.to_vec()));
        for (o, &m) in out.iter_mut().zip(mic) {
            *o = -m;
        }
        Report {
            status: 3,
            gain_lsp: -2,
            mic_snr: 5,
            erle: -7,
        }
    }
}

/// An engine and a worker at 8 kHz, one sample a frame and 80 a block,
/// with capture 1 on ring `RING`.  Frame `k`'s microphone sample is
/// `k + 1` on both codecs.
struct Rig {
    mem: Mem,
    hw: Fake,
    queues: &'static Queues,
    engine: Engine<'static>,
    worker: Worker<FakeEac>,
    frame: usize,
}

const BLOCK: usize = 80;
const CAPTURE: u32 = 6 * BLOCK as u32;
/// A ring of 400 samples, each 1000 more than its index.
const PLAYBACK: usize = RING + 0x400;
const CAPTURE2: usize = PLAYBACK + 0x400;

impl Rig {
    fn new() -> Rig {
        let queues = Box::leak(Box::new(Queues::new()));
        let mut rig = Rig {
            mem: Mem::new(),
            hw: Fake::default(),
            queues,
            engine: Engine::new(queues),
            worker: Worker::new([FakeEac::default(), FakeEac::default()]),
            frame: 0,
        };
        rig.mem.set(offset_of!(Control, rate), 8000);
        rig.mem.stream(stream::CAPTURE1, RING, CAPTURE, CAPTURE);
        rig.set(0, offset_of!(Canceller, mode), canceller::ON);
        rig.set(
            0,
            offset_of!(Canceller, reference),
            stream::PLAYBACK1 as u32,
        );
        for i in 0..400 {
            rig.mem.shm.write_sample(PLAYBACK + 2 * i, 1000 + i as i16);
        }
        for n in [stream::PLAYBACK1, stream::PLAYBACK2, stream::SPEAKER] {
            rig.mem.stream(n, PLAYBACK, 400, 400);
        }
        rig.mem
            .stream(stream::CAPTURE2, CAPTURE2, 2 * BLOCK as u32, 400);
        rig
    }

    fn params(&mut self, n: usize, params: &Params) {
        let at = canceller_offset(n) + offset_of!(Canceller, params);
        for (i, w) in params.to_words().into_iter().enumerate() {
            self.mem.set(at + 4 * i, w);
        }
    }

    fn set(&mut self, n: usize, field: usize, value: u32) {
        self.mem.set(canceller_offset(n) + field, value);
    }

    fn get(&self, n: usize, field: usize) -> u32 {
        self.mem.get(canceller_offset(n) + field)
    }

    /// Runs `frames` frames, and the worker after each if `poll`.
    fn run(&mut self, frames: usize, poll: bool) {
        for _ in 0..frames {
            self.frame += 1;
            let mic = self.frame as u16 as u32;
            self.hw.input = [[mic; MAX_WORDS]; 2];
            self.engine.frame(&mut self.mem.shm, &mut self.hw);
            while poll && self.worker.poll(self.queues, &mut self.mem.shm, || 0) {}
        }
    }

    fn captured(&self, from: usize, to: usize) -> Vec<i16> {
        self.mem.samples(RING + 2 * from, to - from)
    }

    fn events(&self, n: usize) -> &[Event] {
        &self.worker.cancellers[n].events
    }

    /// The reference of each block canceller `n` processed.
    fn references(&self, n: usize) -> Vec<&[i16]> {
        self.events(n)
            .iter()
            .filter_map(|e| match e {
                Event::Block(far) => Some(&far[..]),
                Event::Reset(..) => None,
            })
            .collect()
    }
}

/// Microphone samples `from..to`, as the rig makes them.
fn mic(from: usize, to: usize) -> Vec<i16> {
    (from..to).map(|i| i as i16 + 1).collect()
}

/// `samples` from a stream's start through the canceller's high-pass.
fn filtered(samples: Vec<i16>) -> Vec<i16> {
    let mut f = crate::highpass::HighPass::new(8000);
    samples.into_iter().map(|s| f.filter(s)).collect()
}

fn negated(samples: Vec<i16>) -> Vec<i16> {
    samples.into_iter().map(|s| -s).collect()
}

fn playback(from: usize, to: usize) -> Vec<i16> {
    (from..to).map(|i| 1000 + i as i16).collect()
}

#[test]
fn the_ring_gets_the_cancellers_output_two_blocks_late() {
    let mut rig = Rig::new();
    rig.mem.enable(bit(stream::CAPTURE1));
    rig.run(4 * BLOCK, true);
    assert_eq!(rig.captured(0, 2 * BLOCK), vec![0; 2 * BLOCK]);
    assert_eq!(
        rig.captured(2 * BLOCK, 4 * BLOCK),
        negated(filtered(mic(0, 2 * BLOCK)))
    );
    assert_eq!(rig.mem.position(stream::CAPTURE1), 4 * BLOCK as u32);
    let handset = Event::Reset(
        8000,
        canceller::ON as u16,
        Box::new(Profile::Handset.params()),
    );
    assert_eq!(rig.events(0)[0], handset);
    assert_eq!(rig.get(0, offset_of!(Canceller, applied)), 0);
    assert_eq!(rig.get(0, offset_of!(Canceller, blocks)), 4);
    assert_eq!(rig.get(0, offset_of!(Canceller, status)), 3);
    assert_eq!(rig.get(0, offset_of!(Canceller, erle)), -7i32 as u32);
    assert_eq!(rig.get(0, offset_of!(Canceller, gain_lsp)), -2i32 as u32);
    assert_eq!(rig.get(0, offset_of!(Canceller, overruns)), 0);
}

#[test]
fn a_late_block_passes_the_microphone_through() {
    let mut rig = Rig::new();
    rig.mem.enable(bit(stream::CAPTURE1));
    rig.run(2 * BLOCK - 1, true);
    // Block 1 is full after frame 2 B, and due after frame 3 B.
    rig.run(BLOCK + 1, false);
    rig.run(2 * BLOCK, true);
    let canceller = negated(filtered(mic(0, 3 * BLOCK)));
    assert_eq!(rig.captured(2 * BLOCK, 3 * BLOCK), canceller[..BLOCK]);
    assert_eq!(rig.captured(3 * BLOCK, 4 * BLOCK), mic(BLOCK, 2 * BLOCK));
    assert_eq!(rig.captured(4 * BLOCK, 5 * BLOCK), canceller[2 * BLOCK..]);
    assert_eq!(rig.get(0, offset_of!(Canceller, overruns)), 1);
}

#[test]
fn a_restart_resets_the_canceller() {
    let mut rig = Rig::new();
    rig.mem.enable(bit(stream::CAPTURE1));
    rig.run(3 * BLOCK, true);
    rig.mem.enable(0);
    rig.run(1, true);
    rig.set(0, offset_of!(Canceller, profile), canceller::SPEAKER);
    rig.mem.enable(bit(stream::CAPTURE1));
    rig.run(3 * BLOCK, true);
    let resets: Vec<_> = rig
        .events(0)
        .iter()
        .filter(|e| matches!(e, Event::Reset(..)))
        .collect();
    let mode = canceller::ON as u16;
    assert_eq!(
        resets,
        [
            &Event::Reset(8000, mode, Box::new(Profile::Handset.params())),
            &Event::Reset(8000, mode, Box::new(Profile::Speaker.params())),
        ]
    );
    let start = 3 * BLOCK + 1;
    assert_eq!(rig.captured(0, 2 * BLOCK), vec![0; 2 * BLOCK]);
    assert_eq!(
        rig.captured(2 * BLOCK, 3 * BLOCK),
        negated(filtered(mic(start, start + BLOCK)))
    );
    assert_eq!(rig.get(0, offset_of!(Canceller, blocks)), 3);
}

#[test]
fn a_drt_reference_pairs_sample_for_sample() {
    let mut rig = Rig::new();
    // Capture 2's codec comes after playback 1's in the frame.
    rig.set(1, offset_of!(Canceller, mode), canceller::ON);
    rig.set(
        1,
        offset_of!(Canceller, reference),
        stream::PLAYBACK1 as u32,
    );
    rig.set(1, offset_of!(Canceller, profile), canceller::HEADSET);
    let captures = bit(stream::CAPTURE1) | bit(stream::CAPTURE2);
    rig.mem.enable(captures);
    rig.run(40, true);
    rig.mem.enable(captures | bit(stream::PLAYBACK1));
    rig.run(2 * BLOCK - 40, true);
    let far = filtered([vec![0; 40], playback(0, 120)].concat());
    assert_eq!(rig.references(0), [&far[..BLOCK], &far[BLOCK..]]);
    assert_eq!(rig.references(1), rig.references(0));
}

#[test]
fn a_stopped_reference_is_silence() {
    let mut rig = Rig::new();
    rig.set(
        0,
        offset_of!(Canceller, reference),
        stream::PLAYBACK2 as u32,
    );
    rig.mem
        .enable(bit(stream::CAPTURE1) | bit(stream::PLAYBACK1));
    rig.run(BLOCK, true);
    assert_eq!(rig.references(0), [&[0; BLOCK][..]]);
}

#[test]
fn the_speaker_reference_lags_by_the_fifo() {
    // Started together: the speaker plays its first sample at once.
    let mut rig = Rig::new();
    rig.set(0, offset_of!(Canceller, reference), stream::SPEAKER as u32);
    rig.mem.enable(bit(stream::CAPTURE1) | bit(stream::SPEAKER));
    rig.hw.free = dclass::FIFO_DEPTH;
    rig.run(1, true);
    rig.hw.free = 1;
    rig.run(BLOCK - 1, true);
    assert_eq!(rig.references(0), [&filtered(playback(0, BLOCK))[..]]);

    // The speaker first: the sample written as the capture starts plays
    // after the other 15 in the FIFO.
    let mut rig = Rig::new();
    rig.set(0, offset_of!(Canceller, reference), stream::SPEAKER as u32);
    rig.mem.enable(bit(stream::SPEAKER));
    rig.hw.free = dclass::FIFO_DEPTH;
    rig.run(1, true);
    rig.hw.free = 1;
    rig.run(9, true);
    rig.mem.enable(bit(stream::CAPTURE1) | bit(stream::SPEAKER));
    rig.run(BLOCK, true);
    let expected = filtered([vec![0; 15], playback(25, 25 + BLOCK - 15)].concat());
    assert_eq!(rig.references(0), [&expected[..]]);
}

#[test]
fn a_new_generation_applies_at_the_next_block() {
    let mut rig = Rig::new();
    rig.mem.enable(bit(stream::CAPTURE1));
    rig.run(BLOCK + 10, true);
    let speaker = Profile::Speaker.params();
    rig.params(0, &speaker);
    rig.set(0, offset_of!(Canceller, generation), 6);
    rig.run(BLOCK, true);
    let kinds: Vec<_> = rig
        .events(0)
        .iter()
        .map(|e| match e {
            Event::Reset(_, _, p) => Some(**p),
            Event::Block(_) => None,
        })
        .collect();
    assert_eq!(
        kinds,
        [Some(Profile::Handset.params()), None, Some(speaker), None]
    );
    assert_eq!(rig.get(0, offset_of!(Canceller, applied)), 6);
}

#[test]
fn parameters_wait_for_the_host_to_finish_writing() {
    let mut rig = Rig::new();
    rig.set(0, offset_of!(Canceller, generation), 1);
    rig.mem.enable(bit(stream::CAPTURE1));
    rig.run(3 * BLOCK, true);
    assert!(rig.events(0).is_empty());
    assert_eq!(rig.captured(2 * BLOCK, 3 * BLOCK), mic(0, BLOCK));

    let speaker = Profile::Speaker.params();
    rig.params(0, &speaker);
    rig.set(0, offset_of!(Canceller, generation), 2);
    rig.run(BLOCK, true);
    assert!(matches!(rig.events(0), [Event::Reset(_, _, p), Event::Block(_)] if **p == speaker));
    assert_eq!(rig.get(0, offset_of!(Canceller, applied)), 2);
}

#[test]
fn refused_settings_pass_the_microphone_through() {
    use canceller::error;
    for (field, value, code) in [
        (offset_of!(Canceller, reference), 7, error::REFERENCE),
        (offset_of!(Canceller, profile), 3, error::PROFILE),
        (offset_of!(Canceller, mode), 0x1_0000, error::MODE),
    ] {
        let mut rig = Rig::new();
        rig.set(0, field, value);
        rig.mem.enable(bit(stream::CAPTURE1));
        rig.run(3 * BLOCK, true);
        let applied = rig.get(0, offset_of!(Canceller, applied));
        assert_eq!(applied, canceller::REFUSED | code);
        assert_eq!(rig.captured(0, 2 * BLOCK), vec![0; 2 * BLOCK]);
        assert_eq!(rig.captured(2 * BLOCK, 3 * BLOCK), mic(0, BLOCK));
        assert!(rig.references(0).is_empty());
    }
}

#[test]
fn bad_parameters_hold_until_a_good_generation() {
    let mut rig = Rig::new();
    let mut bad = Profile::Handset.params();
    bad.nlms_taps = 0;
    rig.params(0, &bad);
    rig.mem.enable(bit(stream::CAPTURE1));
    rig.run(2 * BLOCK, true);
    let applied = rig.get(0, offset_of!(Canceller, applied));
    assert_eq!(applied, canceller::REFUSED | canceller::error::TAPS);

    rig.params(0, &Params::from_words(&[0; dvf99_css_shm::PARAMS_WORDS]));
    rig.set(0, offset_of!(Canceller, generation), 2);
    rig.run(3 * BLOCK, true);
    assert_eq!(rig.get(0, offset_of!(Canceller, applied)), 2);
    assert_eq!(rig.captured(2 * BLOCK, 4 * BLOCK), mic(0, 2 * BLOCK));
    assert_eq!(
        rig.captured(4 * BLOCK, 5 * BLOCK),
        negated(filtered(mic(0, 3 * BLOCK)))[2 * BLOCK..]
    );
    assert_eq!(rig.get(0, offset_of!(Canceller, overruns)), 0);
}
