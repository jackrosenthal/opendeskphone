---
title: "App runtime"
---

The app runtime, `crates/opendeskphone-apps`, runs apps as WebAssembly components on Wasmtime's Pulley interpreter.  For what an app sees, see the [App SDK](../app-sdk/index.md); the built-in apps are in `apps/`.

## Built-in apps

To stage the built-in apps, e.g., for the [simulator](simulator.md):

```sh
cd apps && cargo build --release      # modules in <target>/wasm32-unknown-unknown/release
opendeskphone-apps-build stage --wasm-dir <that dir> --out <root>
```

The apps' unit tests run on the build machine, with `cargo host-test` in `apps/`, not with `cargo test` at the root.

## Installing

Measured on a D60 (ARM1176, 2026-11-15), installing with the web interface's **Install App** while a dial tone plays on the handset:

| App | Component | Compile time | Main role's peak memory, over the memory before | Audio ticks a second during |
| --- | --- | --- | --- | --- |
| `hello`, the example in the SDK crate's README | 24 KiB | 5.2 s | 3.7 MB | 100 |
| Status | 50 KiB | 7.9 s | 2.3 MB | 100 |
| Light Up | 119 KiB | 16.4 s | 6.2 MB | 100 |

The largest component the phone takes, 1 MiB of code, needs about three minutes by these figures.  Under `qemu-arm`, the phone's binary takes 11 times as long for a 1,011 KiB component as for Light Up.

The compiler, the feature `compile`, grows the phone binary from 12.99 MB to 17.65 MB, and the D60 image's root file system (JFFS2) from 18.4 MB to 20.9 MB of the 45 MiB partition.

## Engine

Wasmtime with Pulley is the engine because Wasmtime builds for `arm-unknown-linux-musleabi` without C, has the component model, and is small enough.  With only the `runtime`, `component-model`, and `std` features, Wasmtime compiles no C: the build script compiles `helpers.c` only on hosts that have a native Cranelift back end.

Measured on 2026-11-13 (spike S1), with stripped ARMv6 binaries at `opt-level = "s"` with LTO, and times under `qemu-arm` on a workstation, which compare engines but do not predict the phone:

| | Wasmtime with Pulley | wasmi 2.0 |
| --- | --- | --- |
| Engine in a minimal program (core modules only) | 0.89 MB | 1.30 MB |
| `opendeskphone-apps-s1` (runtime, component model, manager, and fakes) | 1.64 MB | Not built |
| The same with the compiler (`compile`) | 5.62 MB | Includes the compiler |
| Host call, bare `i32 -> i32` | 0.9 to 1.2 µs | 0.22 to 0.24 µs |
| `fib(27)` | 172 to 252 ms | 94 to 114 ms |
| Component model | Yes | No: needs a hand-written ABI |

With the real apps, loading, instantiating, and starting the precompiled Status app takes 32 to 37 ms, and rebuilding a screen (about 12 host calls with strings and lists) about 0.2 ms.  One instance adds about 1.8 MiB of resident memory, measured natively with the 64-bit interpreter; under `qemu-arm`, the figure (5 to 7 MiB) includes the emulator's translation cache.

wasmi interprets about twice as fast in this test and needs no compiler for installed apps, so wasmi remains the fallback.  Pulley is markedly slower at `opt-level = "s"`, so the root `Cargo.toml` builds the `pulley-interpreter` package at `opt-level = 3`, which the figures above have.  To measure again on a phone, run `opendeskphone-apps-s1 <apps root>` (features `test-util` and `cli`).
