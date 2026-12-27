---
title: "Building from source"
---

## Prerequisites

- **An x86-64 Linux machine.**  The Nix flake defines builds for `x86_64-linux` only.
- **[Nix](https://nixos.org/download/)**, with the `nix-command` and `flakes` features enabled.  Nix provides every other tool, including the Rust toolchain, the ARM C compiler for the kernel, and Node.js for the web interface.
- **A network connection for the first build.**  Nix downloads the Linux source and two stock firmware images from the vendor's server.  The voice DSP firmware is proprietary and not in the repository, so the image build extracts the DSP firmware from the stock images.  A build for the D80 downloads the stock D80 image (195 MB) for the same reason: see [The D80's image](#the-d80s-image).  A build for a VVX model downloads the stock image that holds the model's DSP firmware (35 to 54 MB): see [The VVX series' images](#the-vvx-series-images).

## Firmware images

From the root of the repository:

```sh
nix build .#eff-d60
```

`nix flake show` lists the outputs, and `nix build .#all` builds every image into one directory.

:::note[Nix builds only what git tracks]
A flake in a git repository sees only the files that git tracks, including uncommitted changes to those files.  A new file is invisible to the build until `git add`.
:::

The kernel, the root file system, and the `dphone` binary are the same for the D40 thru D70.  The images differ only in the device tree attached to the kernel and in the model name in the image header.

Any change under `kernel/` rebuilds every kernel: a Nix build cannot reuse object files from an earlier build.

## The D80's image

The D80 is built on Android hardware: its storage is an eMMC with the stock Android partitions, its boot loader starts an Android boot image, and a recovery installs an Android OTA package, which is a zip file.  `ota-d80` is the package, and `eff-d80` the same package in the vendor's EFF envelope.

Open Desk Phone takes over three of stock's partitions and leaves the others as stock made them.  The boot image goes in `mmcblk0p1`, the recovery image in `mmcblk0p2`, and the root file system in `mmcblk0p5`, stock's `/system`.  nvdata is stock's `/cache` (`mmcblk0p6`), on the ext4 file system that stock made, where a package to install waits in `recovery/`.  Stock's `/data` (`mmcblk0p4`) is not used, and the stock firmware's settings stay there.

The package's script writes the boot image and the root file system.  The package's first file, `META-INF/com/android/metadata`, carries the CRC-32 and size of `boot.img` and `rootfs.img` as `opendeskphone-checksum`, which provisioning reads from the start of a download.  The program that runs the script (`update-binary`) comes from the stock package, because a recovery runs whatever program a package brings.  The package also contains `recovery.img`, which the script does not write: a recovery does not replace itself while it runs, so `dphone` writes the recovery image before it restarts the phone into the recovery.

The package is signed the way Android's `signapk -w` signs a whole file: the signature (RSA with SHA-1, as in the stock package) and the certificate are in the zip file's comment.  The key and its self-signed certificate are `d80-ota.key.pem` and `d80-ota.x509.pem` in `crates/opendeskphone-image/keys`.  The private key is in the repository, so the signature does not show who built a package: anyone can make it.  The signature is provenance, not a gate: the recovery built here installs any package left for it, signed or not.  The stock recovery is different: it verifies the signature against its key list, which has the vendor's key and one other key, and does not have this key.

The EFF that wraps the package ends with a second signature, stored inside the envelope: 256 bytes of RSA over SHA-256 of the decrypted image minus those bytes.  The stock updater verifies this signature before handing the package to a recovery.  Every D80 image carries it, stock and Open Desk Phone alike, so the build signs ours with the same key used for the package (`opendeskphone-image eff pack --model D80`).  A stock D80 accepts the Open Desk Phone image once the migration has replaced the phone's updater key with ours.

A phone that runs stock firmware has the stock recovery, which installs only packages signed with a key in its key list: the vendor's key and one other.  The package built here is signed with neither key, so the stock recovery refuses the package.  While `d80_stock_firmware_migration` is on, the Open DPMA module [replaces such a phone's recovery](../open-dpma/administration.md#firmware-migration) with the recovery built here, which installs the package.

### The D80's recovery

A D80 has one kernel and one root file system, so the running system cannot replace itself.  The recovery does: a second system in `mmcblk0p2`, which the boot loader starts when `bootcmd` in its environment is `booti mmc3 recovery`.  The stock firmware installs its updates the same way.  The kernel runs a ramdisk's `/init` before the kernel mounts a root file system, so the recovery image is the boot image's kernel with the recovery program (`crates/opendeskphone-recovery`) as the ramdisk's `/init`.

An update from [`dphone update install`](firmware-updates.mdx#dphone-update-install), the web interface, or provisioning uses the stock firmware's files, in nvdata's `recovery/`: `dphone` stores the package as `update.zip`, names the package in `command`, and sets `bootcmd` to start the recovery.  For a stock package, `dphone` makes the stock recovery image from the package's boot image and recovery patch.  The recovery writes the result to `last_install` and its log to `last_log`, and, for a package that the recovery installed, the checksum to `installed`, which provisioning compares with the image that a DPMA server offers.

The recovery restarts into the system in every case, as the stock recovery does on this phone, which has no keys to answer a menu with.  With no command, or when a package is not installed, the screen says so for a few seconds first.  A package that fails after its program has started writing leaves a system that may not start.

The recovery differs from the stock recovery in these ways:

- The recovery reads the command file only.  The stock recovery also reads the `misc` partition, which the stock firmware does not write.
- The recovery ignores every command but `--update_package`, and a package's request to erase `/cache`, which is nvdata.
- The recovery removes a package that the recovery has installed.
- The recovery has no USB debugging (`adb`).  A root shell runs on the serial console instead.

The stock `update-binary` is an Android program.  The recovery gives the program what the program needs of Android: the partitions under `/dev/block`, and a properties file with the stock device name, which the package's script checks.

To keep the recovery running for the shell on the serial console, create `/tmp/stay` before the recovery restarts the phone:

```sh
: > /tmp/stay
```

The recovery sets `bootcmd` back before the recovery waits, so a power cycle starts the system.  `reboot` in that shell restarts the phone at once.

### D80 rescue shell

The boot image's ramdisk offers a root shell on a serial port before the system starts, for recovering a phone whose system does not boot or cannot be logged in to.  The ramdisk's `/init` listens for one second on two ports, both at 115200 baud, 8N1:

| Port | Device | Connector |
| --- | --- | --- |
| Debug console | `ttymxc0` | CN1 |
| EHS port | `ttymxc1` | J508 |

To get the shell, hold Ctrl-R (0x12) in a terminal on either port while the phone powers on.  Three consecutive Ctrl-R bytes within the window start the shell on that port.  The debug console announces the window; the EHS port is written to only after the port asks for the shell, so a headset adapter there is unaffected.  Once the shell is asked for, the port says to release the key, and the shell starts when the port has been quiet for 0.3 seconds.

The shell runs in the ramdisk, with `/proc`, `/sys`, `/dev`, and a RAM-backed `/tmp` mounted, the recovery's utilities, and `mount`, `umount`, and `reboot`.  The eMMC partitions stay unmounted.  To mount nvdata:

```sh
mkdir -p /tmp/nvdata && mount -t ext4 /dev/mmcblk0p6 /tmp/nvdata
```

Exiting the shell starts the system; `reboot` restarts the phone.

If the root file system does not appear within 30 seconds or fails to mount, the shell starts on the debug console, and the boot is retried when the shell exits.

### The D80's `dphone`

- **The D80 has no voice DSP.**  The echo canceller is in the phone's voice processor, and the rest of the DSP's work runs in `dphone` (`crates/opendeskphone-media/src/softdsp.rs`).  Calls use G.711 or G.722.  G.726 is not available.
- **The picture is drawn upside down** in the frame buffer, because the panel is mounted upside down, and touch positions are turned the same way.
- **A Bluetooth headset's audio does not pass through `dphone`.**  The voice processor exchanges the audio with the Bluetooth module directly, and `dphone` selects the voice processor's Bluetooth path.  With a headset that negotiates codecs, the link carries wide-band speech (mSBC, 16 kHz).

## The Edge B series' images

The Poly Edge B10, B20, and B30 share one root file system, one loader, and one migration program.  Each model has a kernel image and an Open Desk Phone OTA package, e.g., `nix build .#ota-b10`.  For the loader, see [Edge B series' loader](edge-b-loader.md).

## The VVX series' images

The Polycom VVX models share one migration program, and the models that run the same voice DSP image share one root file system.  The root file system has the VVX series' firmware binary, the shell and utilities of the D40 thru D70, and the DSP image.  Each model has a loader, a recovery program, a kernel image, and an Open Desk Phone OTA package, e.g., `nix build .#ota-vvx400`.  The package of the VVX 250, 350, 450, and 500 also carries the kernel images of the model's [board variants](firmware-updates.mdx#board-variants).  For the loader, see [VVX series' loader](vvx-loader.md).

The DSP image is `/lib/firmware/polycom-vpm-<image>.bin`, where `<image>` is the first eight hexadecimal digits of the image's SHA-256.  `opendeskphone-image vvx dsp-image` extracts the image from the stock application in a `.sip.ld` of Poly UC Software 5.9.8, which Nix downloads from a mirror (`nix/vendor-firmware.nix`).  Some stock applications hold several images, so `--index` picks one.  `nix/dsp-firmware.nix` lists each image's `.sip.ld` and index, and each model's image.  With a copy of the `.sip.ld`, `nix store add-file` spares the download, e.g., `nix store add-file 3111-46157-002.sip.ld`.

The root file system of the VVX 250, 301, 311, 350, 401, 411, 450, 500, and 600 also carries the model's Opus image, which runs Opus in place of G.729 and iLBC.  The device tree names the default image, and `dphone` loads the Opus image through the remoteproc's `firmware` attribute when `audio.opus_dsp_image` is on.  `vvxOpusImages` in `nix/dsp-firmware.nix` pairs each default image with the image's Opus image.

## The T5x series' image

The Yealink T5x models share one image, `nix build .#rom-t5x`: a `.rom` file in Yealink's format, which stock firmware up to 96.86.0.5 and Open Desk Phone install, and the installer on stock 96.86.0.20 and later.  The file holds these blocks:

| Block | Contents |
| --- | --- |
| `version` | `odp-t5x-install`, the program that stock firmware runs to install the file |
| `manifest` | The models, the version, and the checksums of the blocks below |
| `t5x-boot0.img` | The [loader](t5x-loader.md) with its guard, for the partition `uboot`, which only `odp-t5x-migrate` writes |
| `odp-t5x-migrate` | The program that the installer runs on stock 96.86.0.20 and later |
| `stub` | The entry stub (`boot/t5x-stub`), which runs before the kernel |
| `kernel` | The `zImage`, with the early stage `odp-t5x-early` in the initramfs |
| `dtb-<board>` | Each model's device tree, e.g., `dtb-t54w` |
| `rootfs` | The root file system, with the D80's firmware binary, shell, and utilities |

An installation from Open Desk Phone checks the loader's and the migration program's blocks against the manifest, and writes neither.  For the loader, see [T5x series' loader](t5x-loader.md).

The ringtones and alarm tones are in Opus, because stock version 96.84 holds the whole file in RAM during the installation, and has room for about 32 MB.  The file is close to that bound.

## Cargo workspace

`nix develop` opens a shell with the Nix build's Rust toolchain, the targets for the phone and for WebAssembly, and the other tools that the build scripts and the web frontend need.

Three Open DPMA crates (`dpma-sys`, `dpma-ast`, and `res_open_dpma`) read the headers of an Asterisk source tree and build only with `ASTERISK_SOURCE_DIR` set, so exclude them from workspace-wide commands:

```sh
cargo build --workspace --exclude dpma-sys --exclude dpma-ast --exclude res_open_dpma
```

`cargo build -p opendeskphone` builds the firmware binary for the workstation, which the [simulator](simulator.md) runs.  For the D40 thru D70, `.cargo/config.toml` sets the linker and the processor flags of the `arm-unknown-linux-musleabi` target:

```sh
cargo build --release -p opendeskphone --target arm-unknown-linux-musleabi --no-default-features --features web
```

`cargo xtask --help` lists the developer commands that are not builds.

### Phone families

The `dphone` binary is built in three ways, selected by the cargo features `touch`, `d80`, and `t5x` of the `opendeskphone` crate:

| Build | Cargo arguments | Models |
| --- | --- | --- |
| Without the touch skin | `--no-default-features --features web` | The D40 thru D70 and the Edge B series |
| With the touch skin | `--no-default-features --features web,touch` | The same, and the VVX series |
| Every model | none: `d80` and `t5x` are default features | The same, the D80, and the Yealink T5x series |

The D80's and the T5x's images have the third build, compiled for ARMv7:

```sh
cargo build --release -p opendeskphone --target armv7-unknown-linux-musleabihf
```

The D40 thru D70 have little flash, and the touch skin has the largest fonts and artwork of any skin, so the binary in their images is built without `touch`.  That binary lacks the touch skin's fonts, icons, and artwork, and the code that only a touchscreen uses, e.g., the on-screen keyboard.  The binary does not start as a D80: `dphone main --model d80` logs an error and exits.

With `touch` off, `Theme::touch()` is false at compile time, so the compiler removes the code behind the check.  Code that only the touch skin needs must be behind `Theme::touch()` to stay out of the small build.

A build with default features has every model.  The simulator, `cargo test`, and Clippy use the default features, so one test run covers every model.  A crate that depends on `opendeskphone-ui` outside its tests must set `default-features = false`: otherwise cargo enables `touch` in the binary of the D40 thru D70.  The Nix build fails if the D40 thru D70's binary contains the touch skin's marker string (`TOUCH_MARK` in `crates/opendeskphone-ui/build.rs`), or if the VVX's or the D80's lacks the marker.

The Edge B series takes the build without the touch skin, compiled for `armv5te-odp-linux-musleabi`.  The VVX series takes the build with the touch skin, compiled for the D40 thru D70's processor.

`armv5te-odp-linux-musleabi` is a target of this repository, `targets/armv5te-odp-linux-musleabi.json`: Rust's `armv5te-unknown-linux-musleabi` with 64-bit atomics, which Wasmtime needs to stop an app at its time limit.  The Edge B's ARM926EJ-S has no 64-bit atomic instructions, so LLVM calls a function for each 64-bit atomic operation, and `crates/odp-atomic64` provides those functions over the kernel's `__kuser_cmpxchg64` helper.  The target has no prebuilt standard library, so cargo builds one from the toolchain's `rust-src` (`-Zbuild-std`).  Building the standard library and reading a target file are unstable cargo features, which the stable toolchain allows with `RUSTC_BOOTSTRAP=1`.  The `-L` flag finds musl's startup objects and C library, which come with the stock target:

```sh
export RUSTC_BOOTSTRAP=1
export CARGO_TARGET_ARMV5TE_ODP_LINUX_MUSLEABI_RUSTFLAGS="-L native=$(rustc --print sysroot)/lib/rustlib/armv5te-unknown-linux-musleabi/lib/self-contained"
cargo build --release -p opendeskphone --no-default-features --features web \
  --target targets/armv5te-odp-linux-musleabi.json -Zjson-target-spec -Zbuild-std=std,panic_abort
```

With the same environment, `qemu-arm` runs the tests of those functions:

```sh
CARGO_TARGET_ARMV5TE_ODP_LINUX_MUSLEABI_RUNNER="qemu-arm -cpu arm926" \
  cargo test --release -p odp-atomic64 \
  --target targets/armv5te-odp-linux-musleabi.json -Zjson-target-spec -Zbuild-std=std,panic_abort
```

### Web frontend

`dphone` embeds the frontend from `web/dist`, or a placeholder page if `web/dist` does not exist.  The Nix build embeds the output `web`.  To build the frontend:

```sh
cd web
pnpm install --frozen-lockfile
pnpm build        # type-checks, then writes dist/
```

For the development server, see [Web interface simulator](simulator.md#web-interface-simulator).

## Tests and checks

To run the tests of the firmware's crates on the workstation:

```sh
cargo test --workspace --exclude dpma-sys --exclude dpma-ast --exclude res_open_dpma
```

Tests that need the stock firmware images, an Asterisk server with Open DPMA, or the staged apps find them in `test-inputs/` at the top of the checkout, which is not in git.  To make the directory, a link to the Nix output of the same name:

```sh
nix build .#test-inputs -o test-inputs
```

A test whose input is missing, or that needs something the workstation lacks (the OpenSSH client, `qemu-arm`), prints `SKIPPED` and passes, so a passing `cargo test` does not cover everything.  The Nix check builds the tests with the feature `test-inputs/required`, which makes such a test fail instead.  To run the tests as the check does:

```sh
cargo test --workspace --exclude dpma-sys --exclude dpma-ast --exclude res_open_dpma --features test-inputs/required
```

Rebuild the link after a change to `open-dpma/` or to the apps: the link holds Nix's build of them.

The built-in apps are a separate workspace.  To run the apps' unit tests on the workstation, with the alias from `apps/.cargo/config.toml`:

```sh
cd apps
cargo host-test
```

CI runs the flake's checks (`nix flake check`) on every push.  The checks skip only the [network namespace tests](#network-namespace-tests).  The `jffs2-mount` check runs a virtual machine and requires `/dev/kvm`.

CI also uploads the firmware of every model as workflow artifacts named `firmware-<target>`, so a pushed branch's images need no local build.  The raw loader `edge-b-boot0.bin` is the artifact `boot0-edge-b`, and stays out of releases.

The Open DPMA tests run in containers against each supported Asterisk version: `cargo xtask ci` in `open-dpma/`; see [Development](../open-dpma/development.md).

### Network namespace tests

CI cannot run the tests that need unprivileged network namespaces.  Run them before a release, and after changing the network, provisioning, paging, or expansion code:

```sh
cargo test -p opendeskphone-net --features netns-tests,test-inputs/required --test netns
cargo test -p opendeskphone --features netns-tests,test-inputs/required --test pcport --test staticaddr --test paging --test expansion
```
