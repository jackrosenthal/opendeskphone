extern crate std;

use super::*;
use core::mem::offset_of;
use dvf99_css_shm::{Control, MAGIC, Stream, VERSION, error, state, stream, stream_offset};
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

const RING: usize = 0x100;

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
    let mut words = vec![u32::MAX; 0x40].into_boxed_slice();
    // SAFETY: as in `Mem::new`.
    let mut shm = unsafe { Region::new(words.as_mut_ptr().cast(), 4 * words.len()) };
    Engine::publish(&mut shm);
    assert_eq!(shm.read(offset_of!(Control, magic)), MAGIC);
    assert_eq!(shm.read(offset_of!(Control, version)), VERSION);
    assert_eq!(shm.read(offset_of!(Control, state)), state::IDLE);
    assert_eq!(shm.read(offset_of!(Control, enable)), 0);
    assert_eq!(shm.read(stream_offset(4) + offset_of!(Stream, size)), 0);
}

#[test]
fn capture_keeps_the_first_slot_of_each_sample() {
    let (mut mem, mut hw, mut engine) = (Mem::new(), Fake::default(), Engine::new());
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
    let (mut mem, mut hw, mut engine) = (Mem::new(), Fake::default(), Engine::new());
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
    let (mut mem, mut hw, mut engine) = (Mem::new(), Fake::default(), Engine::new());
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
    let (mut mem, mut hw, mut engine) = (Mem::new(), Fake::default(), Engine::new());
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
    let (mut mem, mut hw, mut engine) = (Mem::new(), Fake::default(), Engine::new());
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
    let (mut mem, mut hw, mut engine) = (Mem::new(), Fake::default(), Engine::new());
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
    let (mut mem, mut hw, mut engine) = (Mem::new(), Fake::default(), Engine::new());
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
    let (mut mem, mut hw, mut engine) = (Mem::new(), Fake::default(), Engine::new());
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
    let (mut mem, mut hw, mut engine) = (Mem::new(), Fake::default(), Engine::new());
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
