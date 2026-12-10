# VINETIC DSP firmware

Open firmware for the EDSP of the Infineon VINETIC-2ATA (PEB 3342 V2.2),
written in Rust, and the compiler and assembler that turn the Rust code
into the chip's download images.  A host driver downloads `pram.bin` and
`dram.bin` through the chip's command mailbox; the mask ROM supplies the
codec kernels, DTMF, caller ID, and the tone generators, and the firmware
supplies the coder module (RTP, jitter buffer), the line echo canceller,
the tone detector, the fax data pump control, and the event play-out.

| Path | Content |
|---|---|
| `firmware/` | The firmware ([README](firmware/README.md)) |
| `compiler/` | `carmel-cc`: LLVM IR to Carmel assembly ([README](compiler/README.md)) |
| `crates/carmel/` | Assembler, disassembler, and image format |
| `crates/tables/` | The firmware's data tables |
| `crates/fwbuild/` | Builds the images |
| `symbols/` | Names of the mask ROM's routines |
| `bbd/` | Line coefficients (BBD files) by country |
| `docs/` | The tables, the CLIW format, and instruction semantics |

## Prerequisites

- rustup; `rust-toolchain.toml` pins the Rust version.
- LLVM shared libraries and `llvm-config` of the same major version as
  that Rust's LLVM (23), and `clang` with the `msp430` target.

## Build

```
cargo run --release
```

The images land in `target/firmware/`: `pram.bin`, `dram.bin`,
`firmware.s` (the code), and `firmware.map` (the address of each function
and global).  `nix build .#vinetic-dsp` builds the two images with a
pinned toolchain.

## Image format

Each image is a run of records: a big-endian `u32` word count, a
big-endian `u32` start address, and that many big-endian 16-bit words.
The last record ends with the image's CRC (CRC-16, polynomial 0x1021).
