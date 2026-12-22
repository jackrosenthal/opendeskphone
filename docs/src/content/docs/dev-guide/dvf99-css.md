---
title: "DVF99 CSS firmware"
---

`dsp/dvf99-css` holds open firmware for the CSS of the DSP Group DVF99 in the Edge B series: the ARMv5TE core beside the application core, which owns the audio blocks.  On each frame interrupt of the BMP (the frame timer), the firmware moves samples between the DRT (the filters and sample registers of the DVF9A's two codecs), the DCLASS (the loudspeaker's class-D modulator), and rings in DRAM that Linux shares.  For example, a call on the handset runs codec 1's capture and playback rings at 16 kHz while Linux sets the DVF9A's muxes to the handset.  [The Edge B series' kernel](kernel.md#the-edge-b-series-kernel) describes the kernel's side.

## Echo cancellation

`crates/eac` ports the stock firmware's EAC (DSP Group's acoustic echo canceller).  The port matches stock's output sample for sample against `crates/eac/tests/stock/`, stock's results under emulation.  The comment above the canceller controls in `kernel/files/sound/soc/dspg/dvf99-css-pcm.c` describes the controls, and the "Echo cancellers" section of `crates/shm`'s documentation describes the latency and the overruns.

## Tests

`cargo test` in `dsp/dvf99-css` runs the host tests, which leave out the canceller's assembly.  To run the canceller's tests on the CSS's instruction set, use `qemu-arm` in the Nix shell (`nix develop`), which has the target:

```sh
cd dsp/dvf99-css
CARGO_TARGET_ARMV5TE_UNKNOWN_LINUX_MUSLEABI_RUNNER="qemu-arm -cpu arm926" \
  cargo test --release -p dvf99-css-eac --target armv5te-unknown-linux-musleabi
```
