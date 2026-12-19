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
//! # Loading
//!
//! The image runs from ITCM at CSS address 0 (0x08000000 for the
//! application core), with its data and stacks in DTCM at 0x00100000,
//! which the firmware fills.  The ITCM bytes are the ELF's loadable
//! segments placed by physical address, from 0 to the end of the last one.
//! The CSS runs without an MMU or caches.  Before releasing the CSS's ARM
//! from reset, the host:
//!
//! 1. enables the CSS, BMP, CSS DRT, DCLASS, APU, and PMU clocks, with the
//!    APU clock near 13.824 MHz and the DCLASS clock near 19.008 MHz, both
//!    divided from one PLL, which keeps the loudspeaker's rate equal to the
//!    frame rate;
//! 2. asserts and deasserts the CSS BMP, CSS DRT, and DCLASS resets, with
//!    those clocks running;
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
pub const VERSION: u32 = 1;

/// SEC slot of the firmware's doorbell to the host.
pub const DOORBELL_SLOT: usize = 0;

/// Number of [`Stream`]s.
pub const STREAMS: usize = 5;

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
}

/// Byte offset of [`Control::streams`]`[n]`.
pub const fn stream_offset(n: usize) -> usize {
    offset_of!(Control, streams) + n * size_of::<Stream>()
}

const _: () = {
    assert!(size_of::<Boot>() == 20);
    assert!(size_of::<Stream>() == 16);
    assert!(offset_of!(Control, rate) == 0x20);
    assert!(offset_of!(Control, streams) == 0x30);
    assert!(size_of::<Control>() == 0x80);
};
