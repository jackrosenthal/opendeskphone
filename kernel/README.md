# Kernel

This directory holds the Open Desk Phone kernel: Linux 7.3.8 with three ports.  One is to the Broadcom BCMRING family of system-on-chip processors, which the Digium D40, D45, D50, D60, D62, D65, and D70 phones are built on.  Another is to the Digium D80, which is built on the NXP i.MX 6DualLite, a processor that Linux already supports.  The third is to the DSP Group DVF99 family, which the Poly Edge B series phones are built on.  The Linux source itself is not in this repository.  The build downloads the Linux 7.3.8 release and applies what is here.

All three ports are in one source tree, and the build makes three kernels of it: one for the seven BCMRING phones, one for the D80, and one for the Edge B phones.  Except for [The D80's kernel](#the-d80s-kernel) and [The Edge B's kernel](#the-edge-bs-kernel), the sections below describe the kernel of the BCMRING phones.

## What is in this directory

| Path | Contents |
| --- | --- |
| `patches/` | Changes to files that exist in Linux 7.3.8, with one patch file for each feature.  The build applies them in the order of their file names with `patch -p1`. |
| `files/` | Files that the port adds (drivers, device trees, device tree binding documents, and headers), stored at the paths they have in the kernel tree.  The build copies them into the patched tree. |
| `configs/` | Kernel configurations.  The build copies them to `arch/arm/configs/`.  The firmware of the BCMRING phones uses `bcmring_tiny_defconfig`.  `bcmring_defconfig` is a larger configuration that the firmware build does not use.  The D80's kernel uses `d80_defconfig`, and the Edge B's kernel uses `edge_b_defconfig`. |

## Building

Nix builds the kernel, and `nix/kernel.nix` is the recipe.

| Command | Result |
| --- | --- |
| `nix build .#kernel-bcmring` | The compressed kernel (`zImage`), one device tree for each model (`dtbs/`), the loadable modules (`lib/modules/7.3.8/`), and the full configuration that was used (`config`). |
| `nix build .#kernel-d60` | `kernel.bin`, the file that is written to the kernel partition of a D60.  There is one such output for each model. |
| `nix build .#kernel-d80` | The D80's kernel.  See [The D80's kernel](#the-d80s-kernel). |
| `nix build .#kernel-edge-b` | The Edge B's kernel.  See [The Edge B's kernel](#the-edge-bs-kernel). |
| `nix build .#boot-d80` | The D80's Android boot image, which is written to the first partition of its eMMC. |
| `nix build .#recovery-d80` | The D80's recovery image, which is written to the second partition of its eMMC: the same kernel, with the recovery program in its ramdisk. |
| `nix build .#kernel-source` | The Linux 7.3.8 tree with all three ports applied and nothing built. |
| `nix build .#eff-d60` | The complete firmware image for a D60, which contains `kernel.bin`. |

The compiled kernel is the same for all seven BCMRING models, and only the device tree differs.  Any change under `kernel/` makes Nix build every kernel again, because a Nix build cannot reuse object files from an earlier build.

## Constraints to know about

- **The kernel partition is 2 MiB.**  The kernel and the device tree together must fit in it, and the build fails if they do not.  This is why several drivers (the grayscale display, the sound drivers, the DMA controller driver, the voice processor driver, and TUN/TAP) are built as modules and stored in the root file system.  The firmware loads them when it starts, from the list in `crates/opendeskphone/src/init/modules.rs`.
- **The kernel image carries the early-boot stage.**  The build puts one program, `crates/opendeskphone-early`, into the kernel as its initramfs (`CONFIG_INITRAMFS_SOURCE`, from `crates/opendeskphone-early/initramfs.list`).  It is the first program the kernel runs: it counts trial boots after a firmware update, selects the previous firmware bank when the new one does not come up, and otherwise mounts the root file system named by `root=` and runs its `/sbin/init`.  The kernel does not mount the root file system by itself any more.  A kernel configured without `CONFIG_INITRAMFS_SOURCE` (a developer's own build) mounts the root file system as before.
- **The boot loader needs a prepared image.**  The phone's boot loader reads the address to load the kernel at, and the length to load, from two words in the header of the kernel image.  A mainline `zImage` does not have these values.  The `kernel-<model>` outputs do: they hold the `zImage` followed by the model's device tree, with the two header words filled in by `opendeskphone-image` (`crates/opendeskphone-image/src/kernel.rs`).
- **The boot loader adds its own kernel command line.**  The command line starts with the `bootargs` property of the device tree (`files/arch/arm/boot/dts/broadcom/bcmring-digium-common.dtsi`).  The boot loader then appends the flash partition table (`mtdparts=`), the root file system (`root=`), and a few more words, and those cannot be changed.  To add a kernel parameter, add it to `bootargs`.
- **Flash partitions must be found by name.**  The partition table comes from the boot loader, and partition offsets differ between phones, so user space looks partitions up by name in `/proc/mtd` and never by number.
- **The serial console is silent by default.**  The phone's serial port is also the port for an electronic hook switch headset adapter, so the kernel writes no messages to it unless it is told to.  To see kernel messages on the serial port, add `amba_pl011.console_output=1` to the kernel command line, or write 1 to `/sys/module/amba_pl011/parameters/console_output` on a running phone.
- **The kernel log survives a reset.**  The kernel keeps the last 8 KiB of its console output, and the last 8 KiB of the kernel log from a panic, in a small memory that keeps its contents across a reset.  After the next boot, mount the `pstore` file system on `/sys/fs/pstore` to read them.
- **The boot loader has no watchdog and no fallback.**  It starts the kernel of the selected firmware bank with the watchdog timer switched off.  If a kernel in flash stops before the firmware starts, nothing resets the phone, and every later power-on starts the same kernel again.  The phone then does not boot until its flash is rewritten through a JTAG adapter.  Try a new kernel from RAM before installing it, as described below.

## The D80's kernel

`nix build .#kernel-d80` builds the same source tree with `d80_defconfig`.  The result holds:

| Path | Contents |
| --- | --- |
| `zImage` | The compressed kernel. |
| `dtbs/imx6dl-digium-d80.dtb` | The device tree (`files/arch/arm/boot/dts/nxp/imx/imx6dl-digium-d80.dts`). |
| `zImage-dtb` | `zImage` followed by the device tree, which is the form the boot loader starts. |
| `lib/modules/7.3.8/` | The loadable modules (sound, Wi-Fi, Bluetooth, and some file systems), and `modules.dep`, from which the firmware takes the order to load them in. |
| `config` | The full configuration that was used. |

The port adds one driver, for the ZL38040 voice processor (`files/sound/soc/codecs/zl38040.c`), and an entry for the RTL8363NB Ethernet switch in the `rtl8365mb` driver.  Everything else is the device tree and the configuration.

`nix build .#boot-d80` wraps `zImage-dtb` as the boot image, with `opendeskphone-image d80 boot-image`.  The build fails if the image does not fit the 8 MiB partition.

The kernel has no early-boot stage.  The D80 has one kernel and one root file system, so there is no firmware bank to select: the root file system is read-only, in the fifth partition of the eMMC (`root=/dev/mmcblk0p5 rootfstype=squashfs` in `CONFIG_CMDLINE`).  The boot image's ramdisk has an `/init` (`boot-init` of `crates/opendeskphone-recovery`), which the kernel runs in place of mounting the root file system.  For one second it offers a root shell on the serial ports ([D80 rescue shell](../docs/src/content/docs/dev-guide/building.md#d80-rescue-shell)); then it mounts the root file system that `root=`, `rootfstype=`, and `ro` name, and runs its `/sbin/init`, as the kernel would.

The recovery image has the same kernel.  Its ramdisk has an `/init`, the recovery program (`crates/opendeskphone-recovery`), which the kernel runs in place of mounting the root file system.  The ramdisk is an XZ-compressed archive (`CONFIG_RD_XZ`).  The build fails if the image does not fit the 8 MiB recovery partition, so a larger kernel leaves less room for the ramdisk.

The firmware loads the sound, Bluetooth, and Wi-Fi modules when it starts, from the lists in `crates/opendeskphone/src/init/modules.rs`.  For Wi-Fi, the list names `brcmfmac-cyw`, the module for the chip's firmware vendor: `brcmfmac` asks the kernel to load that module with `request_module`, which fails because the image has no `/sbin/modprobe`.

### Constraints to know about

- **The boot loader starts an Android boot image.**  The phone's U-Boot reads the image from the first partition of the eMMC, which is 8 MiB.  The image has a version 0 header and 2048-byte pages.  Its kernel is `zImage-dtb`, loaded at 0x10808000, and its ramdisk is loaded at 0x11800000.  The image always has a ramdisk: the stock U-Boot has not been seen to start an image without one.  U-Boot passes the memory layout and the location of the ramdisk in ATAGs, which the kernel merges into the appended device tree (`CONFIG_ARM_ATAG_DTB_COMPAT`).
- **The kernel ignores the boot loader's command line.**  U-Boot passes the command line of the stock Android system, which has `init=/init` and parameters for the stock kernel's drivers.  The configuration replaces it with its own (`CONFIG_CMDLINE` with `CONFIG_CMDLINE_FORCE`).  To add a kernel parameter, add it to `CONFIG_CMDLINE` in `configs/d80_defconfig`.
- **The root file system must be SquashFS.**  `CONFIG_CMDLINE` names the file system type, and `CONFIG_SQUASHFS` is built in for it.  To change the root file system's partition or type, change `CONFIG_CMDLINE`, the image build (`nix/image.nix`), and the partition that the firmware takes for the installed one (`D80_ROOT` in `crates/opendeskphone/src/init/nvdata.rs`).
- **Three devices need firmware files that are not in the repository.**  The image build takes them from the vendor's stock D80 image, which Nix downloads (`nix/d80-firmware.nix`).  The kernel loads them from `/lib/firmware`:

  | Device | File |
  | --- | --- |
  | ZL38040 voice processor | `zl38040.fw`: the stock firmware (`ZLS38040App_v2.2.2.s3`, built into the stock kernel), in the form that the kernel's `ihex2fw -j` gives it.  `opendeskphone-image d80 zl38040-firmware` makes it from the stock boot image.  The driver does not start without it. |
  | Wi-Fi (BCM43430 revision 0, in the AP6212 module) | `brcm/brcmfmac43430a0-sdio.bin` and the board's NVRAM file, `brcm/brcmfmac43430a0-sdio.txt`.  The firmware (version 7.10.226.49, from 2014) predates CLM blobs and has its regulatory data built in, so the driver's message that it found no `clm_blob` is harmless. |
  | Bluetooth (in the same module) | `brcm/BCM4343A0.hcd` |

  `cfg80211` also loads `regulatory.db` and its signature, `regulatory.db.p7s`, which the image build takes from nixpkgs' `wireless-regdb`.

- **Sound is one PCM device, and a mixer control selects the path.**  The control `Audio Path` of the ZL38040 driver selects `Speaker`, `Handset`, `Headset`, or `Bluetooth`.  `Master Playback Volume` is 0 to 10 and starts at 0, which is silence.  The PCM device is stereo at 8 or 16 kHz, with the voice in the left channel in both directions.
- **The panel is mounted upside down.**  The first line of the frame buffer is at the bottom of the screen as the phone is viewed, and the device tree says so (`rotation = <180>`).  The kernel does not rotate the picture, and the touchscreen reports positions in the frame buffer's coordinates.
- **`CONFIG_DRM_IMX_PARALLEL_DISPLAY` is on only to make the kernel link.**  In Linux 7.3.8, the LVDS driver (`CONFIG_DRM_IMX_LDB`) needs `CONFIG_DRM_DISPLAY_HELPER` and does not select it.  The parallel display driver, which the phone does not use, does.
- **`make dtbs_check` reports two problems in the device tree.**  The panel has no compatible for its part, which is unknown.  The Ethernet switch has an `mdio` node, which the driver requires and the binding allows only for a switch on the other kind of bus.

## The Edge B's kernel

`nix build .#kernel-edge-b` builds the same source tree with `edge_b_defconfig`, for the Poly Edge B series phones.  They are built on the DSP Group DVF9918, an ARM926EJ-S processor, with 64 MiB of RAM and 128 MiB of NAND flash.  One kernel serves every model, and only the device tree differs.  The result holds:

| Path | Contents |
| --- | --- |
| `zImage` | The compressed kernel. |
| `dtbs/` | One device tree for each model: `dvf9918-poly-edge-b10.dtb`, `dvf9918-poly-edge-b20.dtb`, and `dvf9918-poly-edge-b30.dtb`. |
| `lib/modules/7.3.8/` | The lists of built-in modules.  Every driver is built in. |
| `config` | The full configuration that was used. |

The port adds the DVF99 platform (`files/arch/arm/mach-dspg/`), with drivers for the processor's interrupt controller, timers, clock and reset controller, pins, UARTs, NAND controller, keypad, SPI controller, watchdog, Ethernet MAC, and the random number generator of its crypto engine.  It also adds drivers for the DVF9A companion chip, its backlight output, and its codec, for the SEC mailbox and the CSS, the processor's audio core, with an ASoC platform driver for the CSS's audio streams, and for the RTL8304MB Ethernet switch of the B10 and B20, and the electronic hook switch, and it extends the `st7571` display driver for the ST7567 panel and the `i2c-pnx` driver for the DVF99.  The B30's RTL8363NB Ethernet switch uses the `rtl8365mb` driver.  The device trees are in `files/arch/arm/boot/dts/dspg/`: `dvf99.dtsi` for the processor, `dvf9918-poly-edge-b.dtsi` for what the models share, and one `.dts` for each model.  The B20 is a B10 with Power over Ethernet, so its device tree differs from the B10's only in its name.

For a root file system in flash, the kernel has UBI with `ubiblock`, UBIFS, and SquashFS with XZ and zstd.  The kernel has no early-boot stage, so it mounts the root file system that `root=` names.

### Constraints to know about

- **The RAM is two banks.**  The 64 MiB are two 32 MiB banks, at 0xc8000000 and 0xcc000000, with a gap between them, and the device tree lists both.
- **The device tree names the flash partitions.**  The partitions are `loader`, `reserved`, `factory`, `fwvi`, `ubi`, `bootenv`, `kernel_a`, `kernel_b`, and `recovery`, the layout of `boot/edge-b-boot/src/layout.rs`, and a test there compares the two.  The kernel has no `mtdparts=` parser, so a command line cannot change them.  `factory`, the manufacturing data, is read-only.  `reserved`, the stock U-Boot environment, and `fwvi`, stock's firmware version records, are writable for the return to stock.
- **The manufacturing data gives the MAC address.**  NVMEM cells in `factory` hold the model string (`model`) and the MAC address (`mac-address`), and the Ethernet MAC takes its address from the second.
- **The boot loader's log is an NVMEM device.**  The boot loader keeps its console output in the 64 KiB at 0xc9ff0000, outside the RAM it gives the kernel, and the device tree reserves that memory too.  The `nvmem` file of the NVMEM device whose device tree node is compatible with `opendeskphone,boot-log` holds the text, up to a NUL.
- **The kernel appends `earlycon` to the boot loader's command line** (`CONFIG_CMDLINE` with `CONFIG_CMDLINE_EXTEND`).
- **The flash layout is the boot ROM's.**  The NAND driver keeps the page layout and the BCH-4 error correction that the processor's boot ROM and the boot loader read.
- **The serial console is `ttyS0`.**  The DVF99 UART driver names its ports as the 8250 driver does, so the two cannot register ports in one kernel.
- **The kernel feeds a running watchdog for 60 seconds.**  If the boot loader started the watchdog, the kernel feeds it from the time the watchdog driver starts until user space opens `/dev/watchdog`, for at most 60 seconds (`CONFIG_WATCHDOG_OPEN_TIMEOUT`).  The period that the boot loader set must last until the driver starts.  The watchdog keeps that period once running, so a timeout set while the watchdog runs gets the running period back.
- **The panel's contrast is an LCD class device.**  `/sys/class/lcd/*/contrast` is the ST7567's electronic volume, 0 to 63, and starts at the device tree's `sitronix,contrast`.
- **Keys have the codes of the other phones.**  The keypad map takes its codes from `files/arch/arm/boot/dts/broadcom/digium-keys.h` with `DIGIUM_KEYS_PROPOSED`, and the hook switch is `KEY_PHONE`.  The electronic hook switch is a GPIO on these phones, not a serial port, and reports `KEY_PICKUP_PHONE` and `KEY_HANGUP_PHONE`.
- **The line key LEDs have no color in their names.**  Each line key has one LED, of a color not known, so its LED class name is `:line-<n>`.  The other LEDs are `red:mute`, `green:speaker`, `green:headset`, and `red:status`, the status lightbar.
- **The Ethernet reference clock divides the system clock or PLL2.**  The kernel sets up the Ethernet interface, RMII on the B10 and B20 and RGMII on the B30, but keeps the rates of the system clock and PLL2 that the boot loader set.  The reference clock must divide one of them exactly: 50 MHz for RMII, which a 400 MHz system clock gives, and 125 MHz for RGMII, which needs PLL2 at a multiple of 125 MHz, such as 375 MHz.  If neither divides, the Ethernet driver does not start.
- **The audio clocks divide the boot loader's audio clock.**  The kernel keeps the rate of the audio clock, PLL3 or its source, that the boot loader set, and divides it for the APU clock near 13.824 MHz and the DCLASS clock near 19.008 MHz, by the nearest divider.  The Edge B's PLL3, at 456.25 MHz, gives 13.826 MHz and 19.010 MHz, so audio runs 0.013% fast.
- **The audio needs the CSS firmware.**  The sound card, `Poly Edge B`, has PCM devices 0, 1, and 2 for the loudspeaker, the handset, and the headset, each mono S16_LE at 8 or 16 kHz.  Its streams start only while the CSS runs `dvf99-css.elf` (`dsp/dvf99-css`), which user space starts from `/lib/firmware` by writing `start` to `/sys/class/remoteproc/*/state`.  The kernel does not start the CSS by itself, because the root file system is not mounted when the driver starts.
- **The kernel is fully preemptible (`CONFIG_PREEMPT`).**  The audio thread must run within 10 ms of the period interrupt that wakes it, or playback underruns.  With voluntary preemption, a task reading the root file system kept the processor for about 44 ms for each 128 KiB SquashFS block that the task decompressed, and the streams restarted.
- **The B10's and B20's switch adds no tags.**  The RTL8304MB driver uses tag protocol `none`: every received frame arrives on `eth0`, and `lan` and `pc` report the links of the network and PC jacks.  The B30's switch tags frames (`rtl8_4`), so `lan` and `pc` carry the traffic of their jacks.
- **`make dtbs_check` reports one problem, in the B30's device tree.**  The Ethernet switch has an `mdio` node, which the driver requires and the binding allows only for a switch on the other kind of bus.

## Working on the kernel

The ports are developed in an ordinary git checkout of the Linux `v7.3.8` tag, outside this repository.  The `patches/`, `files/`, and `configs/` directories are generated from that checkout.

To create the checkout with the ports applied:

```text
git clone --depth 1 --branch v7.3.8 https://git.kernel.org/pub/scm/linux/kernel/git/stable/linux.git ~/linux-bcmring
cp -r --no-preserve=mode "$(nix build .#kernel-source --no-link --print-out-paths)"/. ~/linux-bcmring/
```

The checkout's `HEAD` stays at `v7.3.8`, so `git status` and `git diff` in it show exactly the ports.

After editing the checkout, write the changes to a patch and build:

```text
cargo xtask kernel-sync ~/linux-bcmring 0037-drm-st7571-contrast
nix build .#kernel-bcmring
```

Each patch in `patches/` holds one feature.  `kernel-sync` leaves every existing patch as it is, except the one named on its command line:

- A new name, such as `0037-drm-st7571-contrast`, writes the checkout's changes beyond the existing patches to a new patch.  The number must be higher than the last patch's, so the new patch applies last.
- The name of an existing patch amends that patch with the changes and keeps the text before its first diff.  `kernel-sync` refuses when a later patch changes one of the same files.
- When the checkout has no changes beyond the existing patches, `kernel-sync` writes no patch, and the name may be left out.

`kernel-sync` also replaces `files/` with the checkout's untracked files, except those under `arch/arm/configs/`, which replace `configs/`.  The checkout's `HEAD` must be `v7.3.8`.

## Trying a kernel without installing it

On a phone that runs Open Desk Phone, this command starts the kernel, the device tree, and the root file system of a firmware image from RAM and writes nothing to flash:

```text
dphone ramboot IMAGE.eff
```

`IMAGE.eff` is the firmware image that `nix build .#eff-<model>` produces.  A reboot or a power cycle brings the installed firmware back.  If the new kernel stops, the watchdog timer resets the phone, and the installed firmware starts.  `dphone ramboot --help` lists the options, and `crates/opendeskphone-update/src/ramboot.rs` explains how the command works.

The command depends on the following parts of the kernel:

- The running kernel must be built with `CONFIG_KEXEC`, which lets one kernel start another.
- The new kernel must be built with `CONFIG_MTD_PHRAM`, which presents a range of RAM as a flash device.  The command places the image's root file system in RAM and passes its location in the `phram.phram=` kernel parameter.
- The watchdog timer keeps running while the new kernel starts.  The new kernel keeps it from expiring for 120 seconds (`CONFIG_WATCHDOG_OPEN_TIMEOUT`).  After that, the firmware must have opened `/dev/watchdog`, or the phone resets.
- The command passes the kernel parameter `bcmring.coldsim` to the new kernel.  With it, the kernel resets the peripherals and stops their clocks early in its start, so that the drivers find the peripherals as they are after a power-on, and not as the running system left them.
