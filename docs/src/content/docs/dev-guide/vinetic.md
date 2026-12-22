---
title: "VINETIC DSP firmware"
---

`dsp/vinetic` holds open firmware for the EDSP of the Infineon VINETIC-2ATA (PEB 3342 V2.2), the voice processor of the [ATAs](odp-smol.md), written in Rust, with [carmel-cc](carmel-cc.md), which compiles the Rust code, and [carmel](carmel.md), which assembles the download images.  A host driver downloads `pram.bin` and `dram.bin` through the chip's command mailbox.  The mask ROM supplies the codec kernels, DTMF, caller ID, and the tone generators, and the firmware supplies the coder module (RTP and the jitter buffer), the line echo canceller, the tone detector, the fax data pump control, and the event play-out.

## Prerequisites

- LLVM 23 shared libraries with `llvm-config`: the major version of the LLVM of the Rust that `dsp/vinetic/rust-toolchain.toml` pins, so that the system's LLVM reads the bitcode that `rustc` writes.
- `clang` with the `msp430` target, which compiles carmel-cc's runtime.

## Build

`cargo run --release` in `dsp/vinetic` writes the images to `target/firmware/`, and `cargo test` in `firmware/` runs the firmware's handlers on the host.

## Firmware

`fwbuild` starts from empty images and writes only what `firmware/` and `crates/tables` give.  The mask ROM enters the download through the vectors and the tables of `firmware/ports.toml` only.

## Stacks

A stack overflow corrupts the data below the stack without a sign.  The ROM's kernel has these stacks besides the task stacks of `cod_stack` in `firmware/layout.toml`:

| Stack | Words | Size | Runs |
| --- | --- | --- | --- |
| `interrupt` | 0x033E–0x04CB | 398 | The periodic interrupt: command handlers, the tick tasks with the packet path of the jitter buffer, the stages, and the line DC control |
| `idle` | 0x05D8–0x0632 | 91 | The ROM's idle loop; an interrupt puts 86 words here |

`fwbuild` prints, for each exported function, the frame and the deepest path of calls.  The free words of a task stack must stay well above the 86 words of an interrupt.

A coder task runs on into the fax pump's stack below the task's stack, the encoder into the fax demodulator's and the decoder into the fax modulator's, and the firmware refuses a fax data pump on the block of a running coder and a coder on the block of a running pump.  The bound of a coder task is thus 262 words for the encoder and 298 for the decoder; below the decoder's bound on channels 1 to 3 lies the encoder stack of the channel before.  The worst case of a task is the task's words, the task's deepest frame function, and an interrupt there.  Measured on the chip, in words:

| Coder | Encoder frame | Encoder worst | Decoder frame | Decoder worst |
| --- | --- | --- | --- | --- |
| G.711 | 43 | 131 | 40 | 129 |
| G.726 | 34 | 122 | 40 | 129 |
| G.729 | 54 | 142 | 46 | 135 |
| G.723.1 | 48 | 136 | 57 | 146 |
| iLBC | 155 | 243 | 182 | 271 |

## Interrupt budget

The *budget* is the time of a sample interrupt period that the firmware leaves to the ROM's idle loop.  The idle loop (ROM 0xA8A8) runs 20 products in 25 program words a pass, one word per instruction time, and a sample period holds about 19,600 instruction times.  Counting the idle loop's products between interrupts gives the idle time of one sample.  Measured on the chip, as the mean products of 511 consecutive samples and the share of the sample period left:

| Load | Products | Share |
| --- | --- | --- |
| Every module disabled | 12,944 | 83% |
| Four coder channels encode and decode G.726 at 32 kbit/s in packets of 20 ms, with AGC, the event units, and the three tone detectors | 7,231 | 46% |
| That, and the near-end echo cancellers of two PCM channels | 5,047 | 32% |
| That, with the window echo cancellers at the longest window, 32 ms, with the window search on | 4,130 | 26% |
| That, with iLBC in place of G.726 | 3,625 | 23% |

Single samples range from no idle time to about 64% of the period under every load.  `sys_error_flags` bit 11 marks a coder task that overran.
