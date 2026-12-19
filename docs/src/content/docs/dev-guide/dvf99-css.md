---
title: "DVF99 CSS firmware"
---

`dsp/dvf99-css` holds open firmware for the CSS of the DSP Group DVF99 in the Edge B series: the ARMv5TE core beside the application core, which owns the audio blocks.  On each frame interrupt of the BMP (the frame timer), the firmware moves samples between the DRT (the filters and sample registers of the DVF9A's two codecs), the DCLASS (the loudspeaker's class-D modulator), and rings in DRAM that Linux shares.  For example, a call on the handset runs codec 1's capture and playback rings at 16 kHz while Linux sets the DVF9A's muxes to the handset.

| Path | Contents |
| --- | --- |
| `firmware/` | The image, on a library of the start-up, the blocks' registers, and the frame interrupt |
| `crates/shm/` | `dvf99-css-shm`: the interface with Linux, from loading the image to the shared memory's layout and protocol |
| `crates/audio/` | The rate modes, the DCLASS configuration and filter, and the engine, with host tests |

The kernel's side is the remoteproc driver, `kernel/files/drivers/remoteproc/dvf99_css_rproc.c`, and the ASoC platform driver, `kernel/files/sound/soc/dspg/dvf99-css-pcm.c` (see [The Edge B series' kernel](kernel.md#the-edge-b-series-kernel)).

## Build

The firmware needs rustup: `firmware/rust-toolchain.toml` pins a nightly, for `-Zbuild-std`, since `armv5te-none-eabi` has no prebuilt core library.

```sh
cd dsp/dvf99-css/firmware
cargo build --release
```

The ELF is `firmware/target/armv5te-none-eabi/release/dvf99-css-firmware`.  `nix build .#dvf99-css-firmware` builds the ELF as `dvf99-css.elf`, the file that the Edge B's kernel loads from `/lib/firmware`.

To run the host tests, run `cargo test` in `dsp/dvf99-css`.
