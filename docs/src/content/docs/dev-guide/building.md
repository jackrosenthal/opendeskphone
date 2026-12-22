---
title: "Building from source"
---

## Prerequisites

- **An x86-64 Linux machine.**  The Nix flake defines builds for `x86_64-linux` only.
- **[Nix](https://nixos.org/download/)**, with the `nix-command` and `flakes` features enabled.  Nix provides every other tool, including the Rust toolchain, the ARM C compiler for the kernel, and Node.js for the web interface.
- **A network connection for the first build.**  Nix downloads the Linux source and two stock firmware images from the vendor's server.  The voice DSP firmware is proprietary and not in the repository, so the image build extracts the DSP firmware from the stock images.  A build for the D80 downloads the stock D80 image (195 MB) for the same reason: see [The D80's image](#the-d80s-image).  A build for a VVX model downloads the stock image that holds the model's DSP firmware (35 to 54 MB): see [The VVX series' images](#the-vvx-series-images).

```sh
git clone https://github.com/jackrosenthal/opendeskphone.git
cd opendeskphone
```

## Firmware images

Each model has a flake output `eff-<model>`, where the model is `d40`, `d45`, `d50`, `d60`, `d62`, `d65`, `d70`, or `d80`.  From the root of the repository:

```sh
nix build .#eff-d60
```

The `result` link points to the image in the Nix store, named `<version>_<model>_firmware.eff`, e.g., `3_0_0_D60_firmware.eff`.  The version is the workspace version in the root `Cargo.toml`.  `nix build .#all` builds every image into one directory.

:::note[Nix builds only what git tracks]
A flake in a git repository sees only the files that git tracks, including uncommitted changes to those files.  A new file is invisible to the build until `git add`.
:::

The kernel, the root file system, and the `dphone` binary are the same for the D40 thru D70.  The images differ only in the device tree attached to the kernel and in the model name in the image header.

The D80's image is built differently: see [The D80's image](#the-d80s-image).

### Image components

Each component of an image is a separate flake output.

| Output | Result |
| --- | --- |
| `opendeskphone-d80` | The D80's firmware binary: static, for ARMv7 with hardware floating point, with the touch skin. |
| `opendeskphone-early` | The early-boot stage. |
| `kernel-bcmring` | The kernel of the D40, D45, D50, D60, D62, D65, and D70 (`zImage`), a device tree for each of those models, and the loadable modules. |
| `kernel-<model>` | `kernel.bin`: the kernel and the model's device tree, as written to a kernel partition.  `<model>` is `d40`, `d45`, `d50`, `d60`, `d62`, `d65`, or `d70`. |
| `kernel-d80` | The D80's kernel (`zImage`), its device tree, the two as one file (`zImage-dtb`), and the loadable modules.  See [The D80's kernel](kernel.md#the-d80s-kernel). |
| `kernel-edge-b` | The kernel of the Poly Edge B series (`zImage`) and its device trees.  See [The Edge B series' kernel](kernel.md#the-edge-b-series-kernel). |
| `boot-d80` | The D80's Android boot image: `zImage-dtb` with a ramdisk that offers a [rescue shell](#d80-rescue-shell) and then mounts the root file system. |
| `recovery-d80` | The D80's recovery image: `zImage-dtb` with the recovery as its ramdisk.  See [The D80's recovery](#the-d80s-recovery). |
| `opendeskphone-recovery` | The recovery program: static, for ARMv7 with hardware floating point. |
| `rootfs-tree-d80`, `rootfs-d80` | The D80's root file system as a directory, and as the SquashFS image in its OTA package. |
| `kernel-source` | The Linux tree with the ports applied and nothing built, for editing. |
| `apps` | The built-in apps, compiled for the phone. |
| `web` | The web frontend bundle that `dphone` embeds. |
| `brush-bcmring`, `coreutils-bcmring`, `sed-bcmring` | The shell and utilities of the root file system of the D40 thru D70.  `brush-d80`, `coreutils-d80`, and `sed-d80` are the D80's. |
| `rootfs-tree-bcmring`, `rootfs-bcmring` | The root file system of the D40 thru D70 as a directory, and as the JFFS2 image in the EFF image. |
| `opendeskphone-image` | The host tool that packs and unpacks EFF images, JFFS2 images, and kernel images, and makes the D80's boot image and OTA package. |

Any change under `kernel/` rebuilds every kernel: a Nix build cannot reuse object files from an earlier build.

To show the model and version of an EFF image:

```sh
nix run .#opendeskphone-image -- eff info result
```

## The D80's image

The D80 is built on Android hardware: its storage is an eMMC with the stock Android partitions, its boot loader starts an Android boot image, and a recovery installs an Android OTA package, which is a zip file.  Two outputs hold the image:

```sh
nix build .#ota-d80
nix build .#eff-d80
```

| Output | Result |
| --- | --- |
| `ota-d80` | `<version>_D80_firmware.zip`: the OTA package, signed with the key in the repository. |
| `eff-d80` | `<version>_D80_firmware.eff`: the same package in the vendor's EFF envelope. |

The package's script writes two partitions, and `dphone` writes the recovery's before it restarts the phone into the recovery.  The rest of the eMMC stays as stock made it:

| Partition | Size | Stock use | Open Desk Phone |
| --- | --- | --- | --- |
| `mmcblk0p1` | 8 MiB | Boot image | The boot image (`boot-d80`). |
| `mmcblk0p2` | 8 MiB | Recovery | The recovery image (`recovery-d80`).  Written by `dphone`, not by the package's script. |
| `mmcblk0p5` | 512 MiB | `/system` | The root file system (`rootfs-d80`), mounted read-only. |
| `mmcblk0p6` | 512 MiB | `/cache` | nvdata, on the ext4 file system that stock made.  Not written by the package.  A package to install waits here, in `recovery/`. |
| `mmcblk0p4` | The rest | `/data` | Not used.  The stock firmware's settings stay. |

The package contains `boot.img`, `rootfs.img`, the script that writes them (`META-INF/com/google/android/updater-script`), and the program that runs the script (`update-binary`).  The package's first file, `META-INF/com/android/metadata`, carries the CRC-32 and size of `boot.img` and `rootfs.img` as `opendeskphone-checksum`, which provisioning reads from the start of a download.  The program is the stock package's own, because a recovery runs whatever program a package brings.  The package also contains `recovery.img`, which the script does not write: a recovery does not replace itself while it runs.

The package is signed the way Android's `signapk -w` signs a whole file: the signature (RSA with SHA-1, as in the stock package) and the certificate are in the zip file's comment.  The key (RSA, 2048 bits, PKCS #8) and its self-signed certificate are `d80-ota.key.pem` and `d80-ota.x509.pem` in `crates/opendeskphone-image/keys`.  The private key is in the repository, so the signature does not show who built a package: anyone can make it.  The signature is provenance, not a gate: the recovery built here installs any package left for it, signed or not.  The stock recovery is different: it verifies the signature against its key list, which has the vendor's key and one other key, and does not have this key.

`opendeskphone-image d80 package` and `opendeskphone-image eff pack --model D80` sign with these files unless `--key` and `--cert` name others.  To make another pair:

```sh
openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out d80-ota.key.pem
openssl req -new -x509 -sha256 -key d80-ota.key.pem -days 36500 \
    -subj "/O=Open Desk Phone/CN=D80 OTA package key (not secret)" -out d80-ota.x509.pem
```

The EFF that wraps the package ends with a second signature, stored inside the envelope: 256 bytes of RSA over SHA-256 of the decrypted image minus those bytes.  The stock updater verifies this signature before handing the package to a recovery.  Every D80 image carries it, stock and Open Desk Phone alike, so the build signs ours with the same key used for the package (`opendeskphone-image eff pack --model D80`).  A stock D80 accepts the Open Desk Phone image once the migration has replaced the phone's updater key with ours.

The image build takes four more files from the stock D80 image, which Nix downloads from the vendor (`nix/d80-firmware.nix`): the firmware of the voice processor, the firmware and the settings file of the Wi-Fi module, and the patch file of the Bluetooth module.

A phone that runs stock firmware has the stock recovery, which installs only packages signed with a key in its key list: the vendor's key and one other.  The package built here is signed with neither key, so the stock recovery refuses the package.  While `d80_stock_firmware_migration` is on, the Open DPMA module [replaces such a phone's recovery](../open-dpma/administration.md#firmware-migration) with the recovery built here, which installs the package.

### The D80's recovery

A D80 has one kernel and one root file system, so the running system cannot replace itself.  The recovery does: a second system in `mmcblk0p2`, which the boot loader starts when `bootcmd` in its environment is `booti mmc3 recovery`.  The stock firmware installs its updates the same way.

```sh
nix build .#recovery-d80
```

The recovery image is the D80's kernel with a ramdisk, 7.3 MiB of the partition's 8 MiB.  The ramdisk holds the recovery program as `/init` (`crates/opendeskphone-recovery`), the shell, and a few utilities.  The kernel runs a ramdisk's `/init` before it mounts a root file system, so the kernel and its command line are the boot image's.

An update from [`dphone update install`](firmware-updates.mdx#dphone-update-install), the web interface, or provisioning works with the recovery as the stock firmware and the stock recovery do, with the same files in the same places:

1. `dphone` stores the package in nvdata as `recovery/update.zip`, and names it in `recovery/command`.
2. `dphone` writes the package's recovery image to `mmcblk0p2`, unless the partition holds that image already.  For a stock package, `dphone` makes the stock recovery image from the package's boot image and recovery patch.
3. `dphone` sets `bootcmd` to start the recovery.
4. After the restart, the recovery checks the package's signature, runs the package's `update-binary`, and shows the Open Desk Phone logo with a progress bar.
5. The recovery writes the result to `recovery/last_install` and its log to `recovery/last_log`, removes the command and an installed package, sets `bootcmd` back, and restarts the phone.  For a package that it installed, the recovery also writes the checksum to `recovery/installed`, which provisioning compares with the image that a DPMA server offers.

The recovery restarts into the system in every case, as the stock recovery does on this phone, which has no keys to answer a menu with.  With no command, or when a package is not installed, the screen says so for a few seconds first.  A package that fails after its program has started writing leaves a system that may not start.

The recovery differs from the stock recovery in these ways:

- It accepts packages signed with the key in the repository, and no others.
- It reads the command file only.  The stock recovery also reads the `misc` partition, which the stock firmware does not write.
- It ignores every command but `--update_package`, and a package's request to erase `/cache`, which is nvdata.
- It removes a package that it has installed.
- It has no USB debugging (`adb`).  A root shell runs on the serial console instead.

The stock `update-binary` is an Android program.  The recovery gives it what it needs of Android: the partitions under `/dev/block`, and a properties file with the stock device name, which the package's script checks.

To keep the recovery running for the shell on the serial console, create `/tmp/stay` before the recovery restarts the phone:

```sh
: > /tmp/stay
```

The recovery sets `bootcmd` back before it waits, so a power cycle starts the system.  `reboot` in that shell restarts the phone at once.

### D80 rescue shell

The boot image's ramdisk offers a root shell on a serial port before the system starts, for recovering a phone whose system does not boot or cannot be logged in to.  Its `/init` (`crates/opendeskphone-recovery/src/bin/boot-init.rs`) listens for one second on two ports, both at 115200 baud, 8N1:

| Port | Device | Connector |
| --- | --- | --- |
| Debug console | `ttymxc0` | CN1 |
| EHS port | `ttymxc1` | J508 |

To get the shell, hold Ctrl-R (0x12) in a terminal on either port while the phone powers on.  Three consecutive Ctrl-R bytes within the window start the shell on that port.  The debug console announces the window; the EHS port is written to only after it asks for the shell, so a headset adapter there is unaffected.  Once the shell is asked for, the port says to release the key, and the shell starts when the port has been quiet for 0.3 seconds.

The shell runs in the ramdisk, with `/proc`, `/sys`, `/dev`, and a RAM-backed `/tmp` mounted, the recovery's utilities, and `mount`, `umount`, and `reboot`.  No eMMC partition is mounted.  To mount nvdata:

```sh
mkdir -p /tmp/nvdata && mount -t ext4 /dev/mmcblk0p6 /tmp/nvdata
```

Exiting the shell starts the system; `reboot` restarts the phone.

If the root file system does not appear within 30 seconds or fails to mount, the shell starts on the debug console, and the boot is retried when it exits.

The D80's `dphone` differs from the other models' in these ways:

- It has no voice DSP.  The echo canceller is in the phone's voice processor, and the rest of the DSP's work runs in `dphone` (`crates/opendeskphone-media/src/softdsp.rs`).  Calls use G.711 or G.722.  G.726 is not available.
- The handset, headset, and speaker share one sound device, and a mixer control selects the path.
- The picture is drawn upside down in the frame buffer, because the panel is mounted upside down, and touch positions are turned the same way.
- A Bluetooth headset's audio does not pass through `dphone`.  The voice processor exchanges it with the Bluetooth module directly, and `dphone` selects the voice processor's Bluetooth path.  With a headset that negotiates codecs, the link carries wide-band speech (mSBC, 16 kHz).

## The Edge B series' images

The Poly Edge B10, B20, and B30 share one root file system, one loader, and one migration program.  Each model has a kernel image and an Open Desk Phone OTA package:

```sh
nix build .#ota-b10
```

| Output | Result |
| --- | --- |
| `ota-<model>` | `<version>_<MODEL>_firmware.zip`: the kernel image for `kernel_a` or `kernel_b`, the root file system for the UBI volume `rootfs_a` or `rootfs_b`, the recovery image, the loader, and the migration program.  `<model>` is `b10`, `b20`, or `b30`. |
| `kernel-<model>` | The kernel image: a uImage of the `zImage` with the model's device tree appended. |
| `rootfs-tree-edge-b`, `rootfs-edge-b` | The root file system as a directory, and as the SquashFS image in each package. |
| `opendeskphone-edge-b` | The firmware binary: static, for ARMv5TE, without the D80's touch skin. |
| `brush-edge-b`, `coreutils-edge-b`, `sed-edge-b` | The shell and utilities of the root file system. |
| `boot0-edge-b` | The loader: its ELF image, and `edge-b-boot0.bin`, the image for NAND block 0.  See [Edge B series' loader](edge-b-loader.md). |
| `loader-edge-b` | A package of `edge-b-boot0.bin` alone, for every model. |

The builds of `kernel-<model>` and `rootfs-edge-b` fail when the image does not fit its partition or volume.

## The VVX series' images

The Polycom VVX models share one migration program, and the models that run the same voice DSP image share one root file system.  The root file system has the VVX series' firmware binary, the shell and utilities of the D40 thru D70, and the DSP image.  Each model has a loader, a kernel image, a recovery image, and an Open Desk Phone OTA package, e.g., `nix build .#ota-vvx400`.  The package of the VVX 250, 350, 450, and 500 also carries the kernel images of the model's [board variants](firmware-updates.mdx#board-variants).  For the loader, see [VVX series' loader](vvx-loader.md).

The DSP image is `/lib/firmware/polycom-vpm-<image>.bin`, where `<image>` is the first eight hexadecimal digits of the image's SHA-256.  `opendeskphone-image vvx dsp-image` extracts the image from the stock application in a `.sip.ld` of Poly UC Software 5.9.8, which Nix downloads from a mirror (`nix/vendor-firmware.nix`).  Some stock applications hold several images, so `--index` picks one.  `nix/dsp-firmware.nix` lists each image's `.sip.ld` and index, and each model's image.  With a copy of the `.sip.ld`, `nix store add-file` spares the download, e.g., `nix store add-file 3111-46157-002.sip.ld`.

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

### Phone families

The `dphone` binary is built in three ways, selected by the cargo features `touch` and `d80` of the `opendeskphone` crate:

| Build | Cargo arguments | Models |
| --- | --- | --- |
| Without the touch skin | `--no-default-features --features web` | The D40 thru D70 and the Edge B series |
| With the touch skin | `--no-default-features --features web,touch` | The same, and the VVX series |
| Every model | none: `d80` is a default feature | The same, and the D80 |

The D80's image has the second build, compiled for the D80's processor:

```sh
cargo build --release -p opendeskphone --target armv7-unknown-linux-musleabihf
```

The D40 thru D70 have little flash, and the touch skin has the largest fonts and artwork of any skin, so the binary in their images is built without `touch`.  That binary lacks the touch skin's fonts, icons, and artwork, and the code that only a touchscreen uses, e.g., the on-screen keyboard.  The binary does not start as a D80: `dphone main --model d80` logs an error and exits.

With `touch` off, `Theme::touch()` is false at compile time, so the compiler removes the code behind the check.  Code that only the touch skin needs must be behind `Theme::touch()` to stay out of the small build.

A build with default features has every model.  The simulator, `cargo test`, and Clippy use the default features, so one test run covers every model.  A crate that depends on `opendeskphone-ui` outside its tests must set `default-features = false`: otherwise cargo enables `touch` in the binary of the D40 thru D70.  The Nix build fails if the D40 thru D70's binary contains the touch skin's marker string (`TOUCH_MARK` in `crates/opendeskphone-ui/build.rs`), or if the VVX's or the D80's lacks the marker.

The Nix build guards against that.  The touch skin's icon data begins with a marker string (`TOUCH_MARK` in `crates/opendeskphone-ui/build.rs`).  The build of `.#opendeskphone-bcmring` fails if the binary contains the marker, and the builds of `.#opendeskphone-vvx` and `.#opendeskphone-d80` fail if the binary lacks it.

`.#opendeskphone-d80` is built for `armv7-unknown-linux-musleabihf`, and so are the shell and the utilities in the D80's image (`brush-d80`, `coreutils-d80`, and `sed-d80`).  The image build fails if a program in an image is built for the other family's processor.

The Edge B series takes the build without the touch skin, compiled for `armv5te-odp-linux-musleabi`: `.#opendeskphone-edge-b`.  The VVX series takes the build with the touch skin, compiled for the D40 thru D70's processor: `.#opendeskphone-vvx`.  The binary is built on the D40 thru D70's dependency layer, since `touch` changes no third-party crate.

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

The Edge B's shell and utilities are built for `armv5te-unknown-linux-musleabi`.

### Web frontend

The web frontend, in `web/`, is TypeScript with React, Tailwind CSS, and Vite.  The frontend calls the phone's API with Connect (`@connectrpc/connect-web` and `@connectrpc/connect-query`), through code that buf generates from `proto/` into `web/src/gen`.

`dphone` embeds the frontend from `web/dist`, compressed with gzip and brotli (`crates/opendeskphone-web/build.rs`), or a placeholder page if `web/dist` does not exist.  The Nix build embeds the output `web`.  To build the frontend:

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

Tests that need the stock firmware images, an Asterisk server with Open DPMA, or the staged apps find them in `test-inputs/` at the top of the checkout, which is not in git.  To make it, a link to the Nix output of the same name:

```sh
nix build .#test-inputs -o test-inputs
```

A test whose input is missing, or that needs something the workstation lacks (the OpenSSH client, `qemu-arm`), prints `SKIPPED` and passes, so a passing `cargo test` does not cover everything.  The Nix check builds the tests with the feature `test-inputs/required`, which makes such a test fail instead.  To run the tests as the check does:

```sh
cargo test --workspace --exclude dpma-sys --exclude dpma-ast --exclude res_open_dpma --features test-inputs/required
```

Rebuild the link after a change to `open-dpma/` or to the apps: it holds Nix's build of them.

The built-in apps are a separate workspace.  To run the apps' unit tests on the workstation, with the alias from `apps/.cargo/config.toml`:

```sh
cd apps
cargo host-test
```

The flake's checks skip nothing except the [network namespace tests](#network-namespace-tests), and CI runs them on every push:

| Command | Description |
| --- | --- |
| `nix build .#checks.x86_64-linux.tests` | Runs the tests of every crate and of the apps, with the stock images, an Asterisk server with Open DPMA, and an SSH client, and requires the tests that need them to run. |
| `nix build .#checks.x86_64-linux.clippy` | Lints the workspace and the apps with Clippy.  Any warning fails the check. |
| `nix build .#checks.x86_64-linux.jffs2-mount` | In a virtual machine, mounts the root file system image with the kernel's JFFS2 driver, on simulated NAND flash and on a RAM device, and compares the files with the source directory.  Requires `/dev/kvm`. |
| `nix build .#checks.x86_64-linux.opendeskphone-bcmring` | Builds the `dphone` binary for the D40 thru D70, and fails if the binary contains the touch skin. |
| `nix build .#checks.x86_64-linux.opendeskphone-vvx` | Builds the `dphone` binary for the VVX series, and fails if the binary lacks the touch skin. |
| `nix build .#checks.x86_64-linux.opendeskphone-d80` | Builds the `dphone` binary for the D80, and fails if the binary lacks the touch skin. |
| `nix flake check` | Runs every check, and builds every kernel, the utilities of the D40 thru D70, and the `dphone` binaries of the D40 thru D70, the VVX series, and the D80. |

CI (`.github/workflows/ci.yml`) also uploads the firmware of every model as workflow artifacts named `firmware-<target>`, so a pushed branch's images need no local build: `firmware-<model>` for each of the D40 thru D70 and each Grandstream ATA, `firmware-d80`, `firmware-edge-b`, `firmware-vvx`, and `firmware-wifi-adapter`.  `firmware-d80` holds the D80's EFF image, OTA package, and recovery image, and a release includes the EFF image.  `firmware-edge-b` and `firmware-vvx` hold the Edge B's and the VVX's OTA packages, and a release includes them.  The raw loader `edge-b-boot0.bin` is the artifact `boot0-edge-b`, and stays out of releases.

The Open DPMA tests run in containers against each supported Asterisk version: `cargo xtask ci` in `open-dpma/`; see [Development](../open-dpma/development.md).

### Network namespace tests

CI cannot run the tests that need unprivileged network namespaces.  Run them before a release, and after changing the network, provisioning, paging, or expansion code:

```sh
cargo test -p opendeskphone-net --features netns-tests,test-inputs/required --test netns
cargo test -p opendeskphone --features netns-tests,test-inputs/required --test pcport --test staticaddr --test paging --test expansion
```

## xtask commands

| Command | Description |
| --- | --- |
| `cargo xtask deploy <phone>` | Builds `dphone` for the phone, pushes the binary, and restarts the main role.  See [Binary deploy](test-builds.md#binary-deploy). |
| `cargo xtask kernel-sync <linux tree>` | Regenerates `kernel/patches`, `kernel/files`, and `kernel/configs` from a Linux checkout that contains the port.  See [Working on the kernel](kernel.md#working-on-the-kernel). |
| `cargo xtask tz-table` | Regenerates the phone's table of time zone rules from the workstation's zone database. |
