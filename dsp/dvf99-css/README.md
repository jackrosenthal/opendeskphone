# DVF99 CSS firmware

Open firmware for the CSS of the DSP Group DVF99: the ARMv5TE core beside
the application core that owns the audio blocks.  On each frame interrupt
of the BMP (the frame timer), the firmware moves samples between the DRT
(the filters and sample registers of the DVF9A's two codecs), the DCLASS
(the loudspeaker's class-D modulator), and rings in DRAM that Linux shares.
For example, a call on the handset runs codec 1's capture and playback
rings at 16 kHz while Linux sets the DVF9A's muxes to the handset.

| Path | Content |
|---|---|
| `firmware/` | The image, on a library of the start-up, the blocks' registers, and the frame interrupt |
| `crates/shm/` | The shared memory layout and protocol (`dvf99-css-shm`) |
| `crates/audio/` | The rate modes, the DCLASS configuration, and the engine, with host tests |

## Prerequisites

- rustup.  `firmware/rust-toolchain.toml` pins a nightly, for build-std:
  `armv5te-none-eabi` has no prebuilt core library.

## Build

```
cd firmware
cargo build --release
```

The ELF lands in `firmware/target/armv5te-none-eabi/release/dvf99-css-firmware`.

`nix build .#dvf99-css-firmware` builds it as `dvf99-css.elf`, the file
the Edge B's kernel loads from `/lib/firmware`.

## Test

```
cargo test
```

## Loading

The image runs from ITCM at CSS address 0 (0x08000000 for the
application core), with its data and stacks in DTCM at 0x00100000, which
the firmware fills.  The ITCM bytes are the ELF's loadable segments placed
by physical address, from 0 to the end of the last one.  The CSS runs
without an MMU or caches.

Before releasing the CSS's ARM from reset, Linux:

1. Enables the CSS, BMP, CSS DRT, DCLASS, APU, and PMU clocks, with the
   APU clock near 13.824 MHz and the DCLASS clock near 19.008 MHz.  Both
   divide one PLL, which keeps the loudspeaker's rate equal to the
   frame rate.
2. Asserts and deasserts the CSS BMP, CSS DRT, and DCLASS resets, with
   those clocks running.
3. Copies the ITCM bytes, and writes the boot block at ITCM offset 0x20.
4. Releases the ARM.  Streams start once the control block holds the
   magic and the version.

## Shared memory

The rules are in `crates/shm/src/lib.rs`.  In C, with every field a
little-endian `uint32_t`:

```c
/* At ITCM offset 0x20. */
struct dvf99_css_boot {
	uint32_t base;          /* physical address of the region */
	uint32_t size;          /* bytes */
	uint32_t reserved[3];
};

struct dvf99_css_stream {
	uint32_t offset;        /* host: byte offset of the ring, even, >= 0x80 */
	uint32_t size;          /* host: S16_LE samples in the ring */
	uint32_t period;        /* host: samples per period */
	uint32_t position;      /* firmware: the next sample */
};

/* At offset 0 of the region. */
struct dvf99_css_control {
	uint32_t magic;         /* firmware: 0x4150444f ("ODPA") */
	uint32_t version;       /* firmware: 1 */
	uint32_t state;         /* firmware: 0 boot, 1 idle, 2 running, 3 fault */
	uint32_t fault;         /* firmware: 1 undefined, 2 SWI, 3 prefetch abort,
	                           4 data abort, 5 IRQ, 6 panic */
	uint32_t fault_address; /* firmware */
	uint32_t frames;        /* firmware: frame interrupts */
	uint32_t active;        /* firmware: streams running */
	uint32_t error;         /* firmware: 0 none, 1 rate, 2 geometry */
	uint32_t rate;          /* host: 8000 or 16000 */
	uint32_t enable;        /* host: streams to run */
	uint32_t reserved[2];
	struct dvf99_css_stream streams[5];
};
```

Bit `n` of `enable` and `active` is stream `n`: 0 codec 1 capture, 1 codec
2 capture, 2 codec 1 playback, 3 codec 2 playback, and 4 the loudspeaker.
The firmware's doorbell is SEC slot 0, with the frame count as its
payload.

## Rates

The firmware runs at 8 or 16 kHz.  Each mode in `crates/audio/src/mode.rs`
sets the DRT's filter rates (`drt_con`), how many sample words each codec
offers per frame interrupt, and how many 16-bit slots carry one sample.

## Loudspeaker filter

The DCLASS takes samples at the stream rate, inserts zeros to raise the
rate to 288 kHz, filters with four biquads, and holds each output for 66
cycles of its 19.008 MHz clock.  Zero insertion leaves images of the
signal around each multiple of the stream rate, and the biquads remove
them.

`crates/audio/build.rs` designs the biquads with the `impiir` crate, as an
order 8 Chebyshev type II lowpass by the bilinear transform at 288 kHz:

- Passband: to 0.425 of the stream rate, 1 dB down at its edge.
- Stopband: from 0.575 of the stream rate, 45 dB down.
- DC gain: the zero insertion ratio (36 at 8 kHz, 18 at 16 kHz), which
  restores the level that the inserted zeros take away.

The sections run from lowest to highest Q.  Each gets unit DC gain, and
the gain is then given to the earliest sections as far as the
coefficients' range allows, so that no section's output exceeds the
filter's.  The coefficients are signed Q16, each below 2.0 in magnitude,
the range that the feedback terms need.  For example, at 16 kHz the
passband reaches 6.8 kHz, and images from 9.2 kHz up are 45 dB down.
