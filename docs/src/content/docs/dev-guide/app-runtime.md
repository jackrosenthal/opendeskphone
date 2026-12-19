---
title: "App runtime"
---

The app runtime, `crates/opendeskphone-apps`, runs apps as WebAssembly components on Wasmtime's Pulley interpreter.  The runtime holds the host side of the app interface, the reading of app files, and the `AppManager` that the main role runs.  For what an app sees, see the [App SDK](../app-sdk/index.md).

- The interface is defined once, in `crates/opendeskphone-app-sdk/wit/app.wit`.  The SDK generates the guest side from the file, and the runtime the host side.  The built-in apps are in `apps/`.
- An app is one file: a WebAssembly component with the app's manifest in the custom section `opendeskphone-app`, which the SDK's `export_app!` writes and `src/manifest.rs` reads.  The app's data is in the app's code (`include_bytes!`), so the phone keeps the app as the one file.
- An app gets the host interfaces that its component imports, and no others: an app declares no capabilities.

## Built-in apps

The host tool `opendeskphone-apps-build` (feature `build-tool`) makes a component of each built-in app's module (`src/build.rs`), and compiles the component to Pulley bytecode for the phone:

```sh
cd apps && cargo build --release      # modules in <target>/wasm32-unknown-unknown/release
opendeskphone-apps-build stage --wasm-dir <that dir> --out <root> [--no-wasm]
```

`stage` writes `<root>/<name>/{app.pb,<name>.cwasm,<name>.wasm}` for every module that is an app, and the image build puts `<root>` in the root file system as `/usr/share/opendeskphone/apps`.  `--no-wasm` leaves the components out, so the image has compiled code only.  `opendeskphone-apps-build build --apps apps --out <root>` runs cargo itself.  The [simulator](simulator.md) runs the staged apps that `--apps-root` names.

The `.cwasm` files are tied to the Wasmtime version and to the settings in `src/engine.rs`: build them from the same `opendeskphone-apps` source as the phone binary.  A mismatch fails cleanly at load.

## On the phone

| Path | Contents |
| --- | --- |
| `/usr/share/opendeskphone/apps/<name>/` | Built-in apps: `app.pb` and `<name>.cwasm` |
| `/nvdata/opendeskphone/wasmapps/<name>/` | Installed apps, beside the stock `/nvdata/jsapps`, which the runtime leaves unchanged: `app.pb`, `<name>.wasm`, and `.code.cwasm` |
| `/nvdata/appdata/<name>/` | The app's store (the interface `storage`): a file for each key, removed with the app |

`app.pb` is the phone's record of an app: the manifest (the message `opendeskphone.app.v1.Manifest` of `crates/opendeskphone-app-sdk/proto/manifest.proto`, icons included), with the interfaces that the app's component imports.  The launcher's icon comes from there: the icon for the phone's model if the manifest has one, else the app's icon, else the icon of the phone that the manifest names.  `<name>.wasm` is the component as installed.

## Installing

An app file holds a component, never compiled code: Wasmtime trusts the compiled code it loads, so the phone compiles every installed app itself and keeps the result in `.code.cwasm`.  The compiler is Cranelift with the Pulley back end, the feature `compile`, which `crates/opendeskphone` requires.

Measured on a D60 (ARM1176, 2026-11-15), installing with the web interface's **Install App** while a dial tone plays on the handset:

| App | Component | Compile time | Main role's peak memory, over the memory before | Audio ticks a second during |
| --- | --- | --- | --- | --- |
| `hello`, the example in the SDK crate's README | 24 KiB | 5.2 s | 3.7 MB | 100 |
| Status | 50 KiB | 7.9 s | 2.3 MB | 100 |
| Light Up | 119 KiB | 16.4 s | 6.2 MB | 100 |

A compilation takes about 2 s and 0.12 s for every KiB, far too long for the manager's thread: the running apps would stand still, and the liveness check would report the subsystem dead.  So a worker thread (`src/prepare.rs`) compiles, at the lowest priority (nice 19; the audio thread is `SCHED_FIFO`), one app at a time.  The command `InstallApp` is answered when the compilation is done, and the web interface waits up to ten minutes.  An app file may be 8 MiB with 1 MiB of code (`MAX_COMPONENT`, which counts the code sections, since the compiler only copies data): about three minutes by these figures.  Under `qemu-arm`, the phone's binary takes 11 times as long for a 1,011 KiB component as for Light Up; such a component has not been timed on a phone.

After a firmware update that changes the engine, the compiled code of the installed apps no longer loads.  The manager finds that when it starts, and has the worker compile each such app again.

The compiler grows the phone binary from 12.99 MB to 17.65 MB, and the D60 image's root file system (JFFS2) from 18.4 MB to 20.9 MB of the 45 MiB partition.

## Engine

Wasmtime with Pulley is the engine: Wasmtime builds for `arm-unknown-linux-musleabi` without C, has the component model, and is small enough.  Wasmtime 50 with only the `runtime`, `component-model`, and `std` features compiles no C: its build script compiles `helpers.c` only on hosts that have a native Cranelift back end.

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

## Tests

`cargo test -p opendeskphone-apps` builds the apps and a misbehaving test guest, stages them for the 64-bit interpreter, and runs them under the real manager with a fake screen and a scripted PBX.  In `testutil`, `FakePbx` answers PBX requests, and `FakeStore` is the PBX's store of app data, which several rigs can share as the phones of one PBX.  The Nix check, whose sandbox cannot build the apps, uses `test-inputs/apps-staged` instead (see [Tests and checks](building.md#tests-and-checks)).  With that directory and an Asterisk in `test-inputs/`, `cargo test -p opendeskphone --test asterisk` installs the guest `storeprobe` on simulated phones.

The apps' unit tests, including those of a game's library in the app's directory, e.g., `apps/lightup/game`, are in the `apps/` workspace: run them with `cargo host-test` in `apps/`.
