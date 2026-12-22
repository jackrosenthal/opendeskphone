//! The interface between the CSS firmware and Linux: a boot block in ITCM,
//! and a region of DRAM that holds a [`Control`] block and the sample rings.
//!
//! All fields are little-endian `u32`s, so the layout is the same for C.
//! Each field has one writer: the host (Linux) or the firmware.
//!
//! Before releasing the CSS, the host writes [`Boot`] at [`BOOT_OFFSET`] in
//! ITCM.  The firmware zeroes the control block, sets [`Control::version`],
//! and then [`Control::magic`] last; the host waits for the magic before
//! writing anything else.
//!
//! The firmware moves samples on every frame interrupt of the CSS.  Each
//! ring is a run of mono S16_LE samples that the firmware walks in a
//! circle, like a cyclic DMA: capture writes the ring and playback reads
//! the ring, whatever the host has done.  The host finds out how far the
//! firmware has come from [`Stream::position`].  When a running stream
//! passes a period, the firmware writes the frame count to SEC slot
//! [`DOORBELL_SLOT`], unless the host has yet to clear the last one.  The
//! firmware rings the doorbell on a fault too.
//!
//! To start a stream, the host writes the stream's [`Stream`] geometry and
//! then sets the stream's bit in [`Control::enable`]; the stream starts at
//! position 0 on the next frame interrupt, and the bit shows in
//! [`Control::active`].  To stop a stream, the host clears the bit; the
//! firmware clears the bit in `active` once the firmware has stopped
//! touching the ring.  The host waits for that before changing the
//! geometry or setting the bit again.  The firmware reads
//! [`Control::rate`] when `active` goes from 0 to nonzero, so the host
//! changes the rate only while `active` is 0.
//!
//! # Echo cancellers
//!
//! Each capture stream has a [`Canceller`], which removes from the stream
//! the echo of one playback stream, its reference.  The firmware reads
//! [`Canceller::mode`], [`Canceller::reference`], and
//! [`Canceller::profile`] when the capture stream starts, so the host
//! changes them only while the stream's bit in `active` is clear.  With a
//! mode other than [`canceller::OFF`], the capture ring receives the
//! canceller's output, which lags the microphone by two blocks (20 ms) and
//! the canceller's overlap ([`canceller::LATENCY_MS`]); the ring's first
//! two blocks are zero.  A block that the canceller is too late for passes
//! the microphone through, two blocks late, and counts in
//! [`Canceller::overruns`].  A reference stream that is not running counts
//! as silence.
//!
//! [`Canceller::params`] holds the canceller's parameters, or zeros for the
//! profile's.  The firmware takes the parameters when the capture stream
//! starts and whenever [`Canceller::generation`] changes, at the next block
//! boundary, and then writes the generation to [`Canceller::applied`], or
//! [`canceller::REFUSED`] with an [`canceller::error`] code if the
//! settings are invalid, in which case the stream passes the microphone
//! through, two blocks late.  The host makes the generation odd while the
//! host writes the parameters, and even again after; the firmware takes
//! the parameters only at an even generation that holds while the
//! firmware reads them, and otherwise tries again at the next block.
//!
//! # Loading
//!
//! The image runs from ITCM at CSS address 0 (0x08000000 for the
//! application core), with its data and stacks in DTCM at 0x00100000,
//! which the firmware fills.  The ITCM bytes are the ELF's loadable
//! segments placed by physical address, from 0 to the end of the last one.
//! The CSS runs without an MMU or caches.  Before releasing the CSS's ARM
//! from reset, the host:
//!
//! 1. enables the CSS, BMP, CSS DRT, DCLASS, APU, PMU, and CSS timer 2
//!    clocks, with the APU clock near 13.824 MHz and the DCLASS clock near
//!    19.008 MHz, both divided from one PLL, which keeps the loudspeaker's
//!    rate equal to the frame rate;
//! 2. asserts and deasserts the CSS BMP, CSS DRT, DCLASS, and CSS timer
//!    resets, with those clocks running;
//! 3. copies the ITCM bytes, and writes [`Boot`] at [`BOOT_OFFSET`].

#![no_std]

use core::mem::{offset_of, size_of};

/// Byte offset of [`Boot`] in ITCM.
pub const BOOT_OFFSET: usize = 0x20;

/// Where the shared region is.  Its first bytes hold [`Control`].
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Boot {
    /// Physical address; the CSS runs without an MMU, so this is its
    /// address on both cores.
    pub base: u32,
    /// Size in bytes.
    pub size: u32,
    pub reserved: [u32; 3],
}

/// "ODPA".
pub const MAGIC: u32 = u32::from_le_bytes(*b"ODPA");
/// Bumped on any change to this layout or protocol.
pub const VERSION: u32 = 2;

/// SEC slot of the firmware's doorbell to the host.
pub const DOORBELL_SLOT: usize = 0;

/// Number of [`Stream`]s.
pub const STREAMS: usize = 5;

/// Number of [`Canceller`]s, one a capture stream.
pub const CANCELLERS: usize = 2;

/// Words of [`Canceller::params`].
pub const PARAMS_WORDS: usize = 103;

/// Stream numbers: bit `n` of [`Control::enable`] and [`Control::active`]
/// is stream `n`.
pub mod stream {
    /// Codec 1 input (ADC0).
    pub const CAPTURE1: usize = 0;
    /// Codec 2 input (ADC1).
    pub const CAPTURE2: usize = 1;
    /// Codec 1 output (DAC0).
    pub const PLAYBACK1: usize = 2;
    /// Codec 2 output (DAC1).
    pub const PLAYBACK2: usize = 3;
    /// The loudspeaker, through the digital class-D modulator.
    pub const SPEAKER: usize = 4;
}

/// [`Control::state`].
pub mod state {
    pub const BOOT: u32 = 0;
    pub const IDLE: u32 = 1;
    pub const RUNNING: u32 = 2;
    /// Halted; [`super::Control::fault`] says why.
    pub const FAULT: u32 = 3;
}

/// [`Control::error`]: why the firmware refused the last start.
pub mod error {
    pub const NONE: u32 = 0;
    /// [`super::Control::rate`] is not a supported rate.
    pub const RATE: u32 = 1;
    /// A stream's geometry does not fit the region.
    pub const GEOMETRY: u32 = 2;
}

/// [`Control::fault`].
pub mod fault {
    pub const UNDEFINED: u32 = 1;
    pub const SWI: u32 = 2;
    pub const PREFETCH_ABORT: u32 = 3;
    pub const DATA_ABORT: u32 = 4;
    pub const IRQ: u32 = 5;
    pub const PANIC: u32 = 6;
}

/// [`Canceller`] values.
pub mod canceller {
    /// [`super::Canceller::mode`]: the canceller is off, and the capture
    /// ring receives the microphone.
    pub const OFF: u32 = 0;
    /// Stock's "On": the adaptive filter, echo and noise suppression, and
    /// comfort noise.
    pub const ON: u32 = 0x8f;
    /// Stock's "Non-linear": "On" and the nonlinear attenuation.
    pub const NONLINEAR: u32 = 0xaf;

    /// [`super::Canceller::profile`]: stock's tuning for a path.
    pub const HANDSET: u32 = 0;
    pub const HEADSET: u32 = 1;
    pub const SPEAKER: u32 = 2;

    /// Set in [`super::Canceller::applied`] with an [`error`] code.
    pub const REFUSED: u32 = 1 << 31;

    /// Why the firmware refused a canceller's settings.
    pub mod error {
        pub const RATE: u32 = 1;
        /// A mode bit that the canceller does not implement.
        pub const MODE: u32 = 2;
        /// The tap counts are out of range.
        pub const TAPS: u32 = 3;
        /// The echo path delay is out of range.
        pub const DELAY: u32 = 4;
        /// The reference is not a playback stream.
        pub const REFERENCE: u32 = 5;
        pub const PROFILE: u32 = 6;
    }

    /// The canceller's latency past two blocks, the post-filter's overlap:
    /// 6 ms, 48 samples at 8 kHz and 96 at 16 kHz.
    pub const LATENCY_MS: u32 = 6;
}

/// The echo canceller of a capture stream.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Canceller {
    /// Host: a [`canceller`] mode, or stock's mode bits.
    pub mode: u32,
    /// Host: the playback stream whose echo the canceller removes.
    pub reference: u32,
    /// Host: a [`canceller`] profile.
    pub profile: u32,
    /// Host: odd while the host writes [`Canceller::params`], and a new
    /// even value after.
    pub generation: u32,
    /// Host: the parameters, laid out as `dvf99_css_eac::Params`, or all
    /// zero for the profile's.
    pub params: [u32; PARAMS_WORDS],
    /// Firmware: the generation in use, or [`canceller::REFUSED`] and an
    /// error code.
    pub applied: u32,
    /// Firmware: the last block's status bits, as stock's.
    pub status: u32,
    /// Firmware: the echo return loss enhancement, in 1/256 dB.
    pub erle: i32,
    /// Firmware: the microphone's excess over echo and noise, Q5.
    pub mic_snr: i32,
    /// Firmware: stock's loudspeaker gain for loss balancing, Q15.
    pub gain_lsp: i32,
    /// Firmware: blocks processed since the stream started.
    pub blocks: u32,
    /// Firmware: blocks that the canceller was too late for, and that
    /// passed the microphone through.
    pub overruns: u32,
    /// Firmware: CPU cycles that the last block took, frame interrupts
    /// included, or 0 without a running timer.
    pub cycles: u32,
    /// Firmware: the most CPU cycles a block took.
    pub cycles_max: u32,
    pub reserved: [u32; 4],
}

impl Default for Canceller {
    fn default() -> Canceller {
        Canceller {
            mode: 0,
            reference: 0,
            profile: 0,
            generation: 0,
            params: [0; PARAMS_WORDS],
            applied: 0,
            status: 0,
            erle: 0,
            mic_snr: 0,
            gain_lsp: 0,
            blocks: 0,
            overruns: 0,
            cycles: 0,
            cycles_max: 0,
            reserved: [0; 4],
        }
    }
}

/// One ring.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stream {
    /// Host: byte offset of the ring from the region's base, even, and past
    /// [`Control`].
    pub offset: u32,
    /// Host: samples in the ring.
    pub size: u32,
    /// Host: samples per period.
    pub period: u32,
    /// Firmware: index of the next sample the firmware moves.
    pub position: u32,
}

/// The control block, at offset 0 of the shared region.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Control {
    /// Firmware: [`MAGIC`] once the rest is valid.
    pub magic: u32,
    /// Firmware: [`VERSION`].
    pub version: u32,
    /// Firmware: a [`state`].
    pub state: u32,
    /// Firmware: a [`fault`] code.
    pub fault: u32,
    /// Firmware: the address of the faulting instruction.
    pub fault_address: u32,
    /// Firmware: frame interrupts since boot.
    pub frames: u32,
    /// Firmware: the streams that run.
    pub active: u32,
    /// Firmware: an [`error`] code.
    pub error: u32,
    /// Host: sample rate in Hz.
    pub rate: u32,
    /// Host: the streams to run.
    pub enable: u32,
    pub reserved: [u32; 2],
    pub streams: [Stream; STREAMS],
    /// The capture streams' cancellers, [`stream::CAPTURE1`] first.
    pub cancellers: [Canceller; CANCELLERS],
}

/// Byte offset of [`Control::streams`]`[n]`.
pub const fn stream_offset(n: usize) -> usize {
    offset_of!(Control, streams) + n * size_of::<Stream>()
}

/// Byte offset of [`Control::cancellers`]`[n]`.
pub const fn canceller_offset(n: usize) -> usize {
    offset_of!(Control, cancellers) + n * size_of::<Canceller>()
}

const _: () = {
    assert!(size_of::<Boot>() == 20);
    assert!(size_of::<Stream>() == 16);
    assert!(offset_of!(Control, rate) == 0x20);
    assert!(offset_of!(Control, streams) == 0x30);
    assert!(size_of::<Canceller>() == 0x1e0);
    assert!(offset_of!(Canceller, applied) == 0x1ac);
    assert!(offset_of!(Control, cancellers) == 0x80);
    assert!(size_of::<Control>() == 0x440);
};
