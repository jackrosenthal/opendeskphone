//! The echo cancellers, between the frame interrupt and the main loop.
//!
//! The frame interrupt hands each microphone sample of a capture stream
//! with a canceller, and the reference sample paired with the microphone
//! sample, to the stream's bridge, which collects 10 ms blocks in the
//! stream's [`Queue`] and gives back the sample for the capture ring: the
//! canceller's output two blocks after the microphone, and zeros for the
//! first two blocks.  The main loop's [`Worker`] runs the cancellers on
//! the full blocks.  The canceller takes the microphone and the reference
//! through the same DC-blocking high-pass ([`crate::highpass`]).  A block
//! that the worker has not finished when the block's output is due passes
//! the raw microphone through and counts as an overrun.

use crate::Region;
use crate::highpass::HighPass;
use core::cell::UnsafeCell;
use core::mem::offset_of;
use core::ptr;
use dvf99_css_eac::{Eac, Error, PARAMS_WORDS, Params, Profile, Report};
use dvf99_css_shm::{CANCELLERS, Canceller, canceller, canceller_offset, stream};

/// What the worker needs of a canceller; [`Eac`]'s interface.
pub trait EchoCanceller {
    fn reset(&mut self, rate: u32, mode: u16, params: &Params) -> Result<(), Error>;
    fn process(&mut self, mic: &[i16], far: &[i16], out: &mut [i16]) -> Report;
}

impl EchoCanceller for Eac {
    fn reset(&mut self, rate: u32, mode: u16, params: &Params) -> Result<(), Error> {
        Eac::reset(self, rate, mode, params)
    }

    fn process(&mut self, mic: &[i16], far: &[i16], out: &mut [i16]) -> Report {
        Eac::process(self, mic, far, out)
    }
}

const _: () = {
    use canceller::error;
    assert!(PARAMS_WORDS == dvf99_css_shm::PARAMS_WORDS);
    assert!(Error::Rate as u32 == error::RATE && Error::Mode as u32 == error::MODE);
    assert!(Error::Taps as u32 == error::TAPS && Error::Delay as u32 == error::DELAY);
};

const MAX_BLOCK: usize = dvf99_css_eac::MAX_BLOCK;
const SLOTS: usize = 3;
/// Where block numbers wrap: a multiple of [`SLOTS`], so that block `b`
/// is always in slot `b % SLOTS`.
const WRAP: u32 = 3 << 30;

const fn after(block: u32, n: u32) -> u32 {
    (block + n) % WRAP
}

const fn slot(block: u32) -> usize {
    (block % SLOTS as u32) as usize
}

/// A compiler fence: the firmware's target, which has no atomics, makes a
/// library call of `compiler_fence`.
fn barrier() {
    // SAFETY: an empty instruction sequence.
    unsafe { core::arch::asm!("", options(nostack, preserves_flags)) }
}

/// A word with one writer, shared between the frame interrupt and the main
/// loop.  The frame interrupt preempts the main loop and never nests, so
/// volatile accesses and [`barrier`] order the two.
struct Word(UnsafeCell<u32>);

impl Word {
    const fn new() -> Word {
        Word(UnsafeCell::new(0))
    }

    fn get(&self) -> u32 {
        // SAFETY: an aligned word that only `Word` reaches.
        unsafe { ptr::read_volatile(self.0.get()) }
    }

    fn set(&self, value: u32) {
        // SAFETY: as in `get`.
        unsafe { ptr::write_volatile(self.0.get(), value) }
    }
}

struct Slot {
    mic: UnsafeCell<[i16; MAX_BLOCK]>,
    far: UnsafeCell<[i16; MAX_BLOCK]>,
    out: UnsafeCell<[i16; MAX_BLOCK]>,
}

/// The blocks and handshakes of one canceller.  Block numbers in the words
/// are stored plus one, so that 0 is no block.
struct Queue {
    slots: [Slot; SLOTS],

    // The frame interrupt's.
    /// The block that the frame interrupt fills.
    filling: Word,
    /// The newest block written whole.
    full: Word,
    /// Bumped to ask for a reset with the words below.
    request: Word,
    rate: Word,
    mode: Word,
    reference: Word,
    profile: Word,
    /// The first block after the reset, which is the block before plus
    /// one.
    first: Word,
    overruns: Word,

    // The worker's.
    /// The block that the worker processes; equal to `done` while idle.
    taken: Word,
    /// The newest block processed.
    done: Word,
    /// `request << 1`, and 1 if the worker refused the settings.
    ack: Word,
}

/// The queues between the frame interrupt's [`crate::Engine`] and the main
/// loop's [`Worker`], one a capture stream.
pub struct Queues([Queue; CANCELLERS]);

// SAFETY: one core; each `Word` has one writer, and the protocol in `Bridge`
// and `Worker` keeps each slot's arrays to one side at a time.
unsafe impl Sync for Queues {}

impl Default for Queues {
    fn default() -> Queues {
        Queues::new()
    }
}

impl Queues {
    pub const fn new() -> Queues {
        Queues(
            [const {
                Queue {
                    slots: [const {
                        Slot {
                            mic: UnsafeCell::new([0; MAX_BLOCK]),
                            far: UnsafeCell::new([0; MAX_BLOCK]),
                            out: UnsafeCell::new([0; MAX_BLOCK]),
                        }
                    }; SLOTS],
                    filling: Word::new(),
                    full: Word::new(),
                    request: Word::new(),
                    rate: Word::new(),
                    mode: Word::new(),
                    reference: Word::new(),
                    profile: Word::new(),
                    first: Word::new(),
                    overruns: Word::new(),
                    taken: Word::new(),
                    done: Word::new(),
                    ack: Word::new(),
                }
            }; CANCELLERS],
        )
    }
}

/// Reference samples in the order the outputs take them, each popped for
/// one microphone sample.
#[derive(Clone, Copy)]
struct Pair {
    samples: [i16; Pair::SIZE],
    head: u8,
    tail: u8,
}

impl Pair {
    const SIZE: usize = 32;
    const MASK: u8 = Pair::SIZE as u8 - 1;

    fn push(&mut self, sample: i16) {
        if self.tail.wrapping_sub(self.head) as usize == Pair::SIZE {
            self.head = self.head.wrapping_add(1);
        }
        self.samples[(self.tail & Pair::MASK) as usize] = sample;
        self.tail = self.tail.wrapping_add(1);
    }

    fn pop(&mut self) -> i16 {
        if self.head == self.tail {
            return 0;
        }
        let s = self.samples[(self.head & Pair::MASK) as usize];
        self.head = self.head.wrapping_add(1);
        s
    }

    /// Empties the FIFO and then queues `lead` zeros.
    fn sync(&mut self, lead: usize) {
        self.head = self.tail;
        for _ in 0..lead {
            self.push(0);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Zero,
    Mic,
    Out,
}

/// The frame interrupt's side of one canceller.
#[derive(Clone, Copy)]
pub(crate) struct Bridge {
    pub(crate) on: bool,
    /// The reference stream, or [`dvf99_css_shm::STREAMS`] for none.
    pub(crate) reference: usize,
    /// The speaker's samples in its FIFO are still to be queued in `pair`.
    pub(crate) speaker_sync: bool,
    pair: Pair,
    mic_filter: HighPass,
    far_filter: HighPass,
    size: usize,
    /// The block being filled, its slot, and the next sample.
    block: u32,
    fill: usize,
    pos: usize,
    /// The slot of the block two before.
    drain: usize,
    /// The block before.
    previous: u32,
    /// Whether the worker leaves `fill` to this block.
    write: bool,
    /// Where the samples of the block two before come from.
    source: Source,
    /// Blocks of zeros still to come after this one.
    delay: u8,
    /// The microphone of the last two blocks, by block parity.
    mic: [[i16; MAX_BLOCK]; 2],
    half: usize,
    request: u32,
    overruns: u32,
}

impl Bridge {
    pub(crate) const fn new() -> Bridge {
        Bridge {
            on: false,
            reference: dvf99_css_shm::STREAMS,
            speaker_sync: false,
            pair: Pair {
                samples: [0; Pair::SIZE],
                head: 0,
                tail: 0,
            },
            mic_filter: HighPass::new(16000),
            far_filter: HighPass::new(16000),
            size: MAX_BLOCK,
            block: 0,
            fill: 0,
            pos: 0,
            drain: 0,
            previous: 0,
            write: false,
            source: Source::Zero,
            delay: 0,
            mic: [[0; MAX_BLOCK]; 2],
            half: 0,
            request: 0,
            overruns: 0,
        }
    }

    /// Starts the canceller of capture stream `n`, from the stream's
    /// [`Canceller`] settings, and asks the worker for a reset.
    pub(crate) fn start(&mut self, queues: &Queues, shm: &Region, n: usize, rate: u32) {
        let at = |field| shm.read(canceller_offset(n) + field);
        let mode = at(offset_of!(Canceller, mode));
        self.on = mode != canceller::OFF;
        if !self.on {
            return;
        }
        let reference = at(offset_of!(Canceller, reference));
        self.reference = match reference as usize {
            stream::PLAYBACK1 | stream::PLAYBACK2 | stream::SPEAKER => reference as usize,
            _ => dvf99_css_shm::STREAMS,
        };
        self.size = (rate / 100) as usize;
        self.mic_filter = HighPass::new(rate);
        self.far_filter = HighPass::new(rate);
        self.block = after(self.block, 1);
        self.fill = slot(self.block);
        self.drain = (self.fill + 1) % SLOTS;
        self.pos = 0;
        self.source = Source::Zero;
        self.delay = 1;
        self.overruns = 0;
        self.request = self.request.wrapping_add(1);

        let q = &queues.0[n];
        q.filling.set(self.block + 1);
        q.full.set(self.block);
        self.write = q.is_free(self.fill);
        q.overruns.set(0);
        q.rate.set(rate);
        q.mode.set(mode);
        q.reference.set(reference);
        q.profile.set(at(offset_of!(Canceller, profile)));
        q.first.set(self.block);
        q.request.set(self.request);
    }

    /// Pairs the reference with the microphone from here on, `lead`
    /// reference samples ahead.
    pub(crate) fn sync(&mut self, lead: usize) {
        self.pair.sync(lead);
    }

    pub(crate) fn push(&mut self, reference: &[i16]) {
        for &s in reference {
            self.pair.push(s);
        }
    }

    /// Takes one microphone sample, and gives the capture ring's.
    pub(crate) fn sample(&mut self, queues: &Queues, n: usize, mic: i16) -> i16 {
        let q = &queues.0[n];
        let far = self.far_filter.filter(self.pair.pop());
        let p = self.pos;
        let raw = core::mem::replace(&mut self.mic[self.half][p], mic);
        let mic = self.mic_filter.filter(mic);
        let slots = &q.slots;
        if self.write {
            // SAFETY: the worker leaves the slot alone (`write`).
            unsafe {
                (*slots[self.fill].mic.get())[p] = mic;
                (*slots[self.fill].far.get())[p] = far;
            }
        }
        let out = match self.source {
            Source::Zero => 0,
            Source::Mic => raw,
            // SAFETY: the worker is done with the slot until the slot's next
            // block is full, which is after this block.
            Source::Out => unsafe { (*slots[self.drain].out.get())[p] },
        };
        self.pos += 1;
        if self.pos == self.size {
            self.boundary(q);
        }
        out
    }

    fn boundary(&mut self, q: &Queue) {
        if self.write {
            barrier();
            q.full.set(self.block + 1);
        }
        let drained = self.previous;
        self.previous = self.block;
        self.block = after(self.block, 1);
        self.fill = self.drain;
        self.drain = (self.fill + 1) % SLOTS;
        self.pos = 0;
        self.half ^= 1;
        // Before `is_free`: the worker checks `filling` after taking a block.
        q.filling.set(self.block + 1);
        self.write = q.is_free(self.fill);

        self.source = if self.delay > 0 {
            self.delay -= 1;
            Source::Zero
        } else if q.done.get() == drained + 1 {
            barrier();
            Source::Out
        } else {
            if q.ack.get() != self.request << 1 | 1 {
                self.overruns = self.overruns.wrapping_add(1);
                q.overruns.set(self.overruns);
            }
            Source::Mic
        };
    }
}

impl Queue {
    /// True unless the worker is processing a block in `slot`.
    fn is_free(&self, slot: usize) -> bool {
        let taken = self.taken.get();
        taken == self.done.get() || self::slot(taken - 1) != slot
    }
}

#[derive(Clone, Copy)]
struct State {
    request: u32,
    /// The newest block handled, plus one.
    last: u32,
    rate: u32,
    mode: u32,
    reference: u32,
    profile: u32,
    generation: u32,
    ok: bool,
    blocks: u32,
    cycles_max: u32,
}

/// The main loop's side: runs the cancellers on the blocks of [`Queues`]
/// and publishes each canceller's results in its [`Canceller`].
pub struct Worker<C> {
    pub(crate) cancellers: [C; CANCELLERS],
    states: [State; CANCELLERS],
}

impl<C: EchoCanceller> Worker<C> {
    pub const fn new(cancellers: [C; CANCELLERS]) -> Worker<C> {
        const STATE: State = State {
            request: 0,
            last: 0,
            rate: 0,
            mode: 0,
            reference: 0,
            profile: 0,
            generation: 0,
            ok: false,
            blocks: 0,
            cycles_max: 0,
        };
        Worker {
            cancellers,
            states: [STATE; CANCELLERS],
        }
    }

    /// Handles each canceller's reset and newest full block, if any;
    /// `cycles` counts CPU cycles.  False if there was no work.
    pub fn poll(
        &mut self,
        queues: &Queues,
        shm: &mut Region,
        mut cycles: impl FnMut() -> u32,
    ) -> bool {
        let mut busy = false;
        for (n, q) in queues.0.iter().enumerate() {
            busy |= self.poll_one(n, q, shm, &mut cycles);
        }
        busy
    }

    fn poll_one(
        &mut self,
        n: usize,
        q: &Queue,
        shm: &mut Region,
        cycles: &mut impl FnMut() -> u32,
    ) -> bool {
        let full = q.full.get();
        let request = q.request.get();
        let base = canceller_offset(n);
        if request != self.states[n].request {
            let s = &mut self.states[n];
            *s = State {
                request,
                last: q.first.get(),
                rate: q.rate.get(),
                mode: q.mode.get(),
                reference: q.reference.get(),
                profile: q.profile.get(),
                ..*s
            };
            if !self.apply(n, q, shm) {
                self.states[n].ok = false;
                q.ack.set(request << 1 | 1);
            }
            let s = &mut self.states[n];
            s.blocks = 0;
            s.cycles_max = 0;
            for field in [
                offset_of!(Canceller, status),
                offset_of!(Canceller, erle),
                offset_of!(Canceller, mic_snr),
                offset_of!(Canceller, gain_lsp),
                offset_of!(Canceller, blocks),
                offset_of!(Canceller, overruns),
                offset_of!(Canceller, cycles),
                offset_of!(Canceller, cycles_max),
            ] {
                shm.write(base + field, 0);
            }
            return true;
        }
        if full == self.states[n].last {
            return false;
        }
        self.states[n].last = full;
        if shm.read(base + offset_of!(Canceller, generation)) != self.states[n].generation {
            self.apply(n, q, shm);
        }
        if !self.states[n].ok {
            return true;
        }

        let block = full - 1;
        q.taken.set(full);
        if q.filling.get() != after(block, 1) + 1 {
            // Too late to be of use, and the slot may be filling again.
            q.done.set(full);
            return true;
        }
        barrier();
        let slot = &q.slots[slot(block)];
        let size = (self.states[n].rate / 100) as usize;
        let start = cycles();
        // SAFETY: the frame interrupt leaves the slot alone until `done`,
        // or `filling` says otherwise, which the check above rules out.
        let (mic, far, out) = unsafe { (&*slot.mic.get(), &*slot.far.get(), &mut *slot.out.get()) };
        let report = self.cancellers[n].process(&mic[..size], &far[..size], &mut out[..size]);
        let elapsed = cycles().wrapping_sub(start);
        barrier();
        q.done.set(full);

        let s = &mut self.states[n];
        s.blocks = s.blocks.wrapping_add(1);
        s.cycles_max = s.cycles_max.max(elapsed);
        for (field, value) in [
            (offset_of!(Canceller, status), u32::from(report.status)),
            (offset_of!(Canceller, erle), report.erle as u32),
            (
                offset_of!(Canceller, mic_snr),
                i32::from(report.mic_snr) as u32,
            ),
            (
                offset_of!(Canceller, gain_lsp),
                i32::from(report.gain_lsp) as u32,
            ),
            (offset_of!(Canceller, blocks), s.blocks),
            (offset_of!(Canceller, overruns), q.overruns.get()),
            (offset_of!(Canceller, cycles), elapsed),
            (offset_of!(Canceller, cycles_max), s.cycles_max),
        ] {
            shm.write(base + field, value);
        }
        true
    }

    /// Takes the generation and parameters from `shm`, resets the
    /// canceller, and publishes the outcome.  False, with the canceller
    /// left alone, while the host is writing the parameters.
    fn apply(&mut self, n: usize, q: &Queue, shm: &mut Region) -> bool {
        let base = canceller_offset(n);
        let Some((generation, words)) = read_params(base, shm) else {
            // Odd, so the next block tries again.
            self.states[n].generation = 1;
            return false;
        };
        let outcome = self.configure(n, &words);
        let s = &mut self.states[n];
        s.generation = generation;
        s.ok = outcome.is_ok();
        let applied = match outcome {
            Ok(()) => generation,
            Err(code) => canceller::REFUSED | code,
        };
        shm.write(base + offset_of!(Canceller, applied), applied);
        q.ack.set(s.request << 1 | u32::from(!s.ok));
        true
    }

    fn configure(&mut self, n: usize, words: &[u32; PARAMS_WORDS]) -> Result<(), u32> {
        use canceller::error;
        let s = &self.states[n];
        if !matches!(
            s.reference as usize,
            stream::PLAYBACK1 | stream::PLAYBACK2 | stream::SPEAKER
        ) {
            return Err(error::REFERENCE);
        }
        let profile = Profile::from_index(s.profile).ok_or(error::PROFILE)?;
        let mode = u16::try_from(s.mode).map_err(|_| error::MODE)?;
        let params = if words.iter().all(|&w| w == 0) {
            profile.params()
        } else {
            Params::from_words(words)
        };
        self.cancellers[n]
            .reset(s.rate, mode, &params)
            .map_err(|e| e as u32)
    }
}

/// The generation and the parameters of the canceller at `base`, or `None`
/// if the host was writing them: the generation is odd during a write.
fn read_params(base: usize, shm: &Region) -> Option<(u32, [u32; PARAMS_WORDS])> {
    let generation = || shm.read(base + offset_of!(Canceller, generation));
    let before = generation();
    if before & 1 != 0 {
        return None;
    }
    let params = base + offset_of!(Canceller, params);
    let words = core::array::from_fn(|i| shm.read(params + 4 * i));
    (generation() == before).then_some((before, words))
}
