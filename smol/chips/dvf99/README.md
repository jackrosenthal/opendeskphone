# DVF99

SoC support for the DSP Group DVF9918 (Poly Edge B10, B20, and B30): the drivers a polled loader needs.  See the crate documentation for the state the crate expects at entry and the order to start the drivers in.

## Build

From this directory, for the ARM926EJ-S core:

```
cargo build --release
```

## Test

The host tests, among them a trace of the register writes up to the banner, run from the smol workspace root:

```
cargo test -p odp-smol-dvf99
```
