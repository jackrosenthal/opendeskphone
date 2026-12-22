---
title: "Kernel"
---

The kernel is Linux 7.3.10 with three ports: to the Broadcom BCMRING family of processors, which the D40 thru D70 and the Polycom VVX series are built on; to the D80, which is built on the NXP i.MX 6DualLite, a processor that Linux already supports; and to the DSP Group DVF99 family, which the Edge B series is built on.  The Linux source is not in the repository: the build downloads the Linux 7.3.10 release and applies `kernel/`.

All three ports are in one source tree, and the build makes four kernels of the tree: one for the seven Digium BCMRING phones, one for the VVX series, one for the D80, and one for the Edge B series.  `nix/kernel.nix` is the recipe.

## Source

| Path | Contents |
| --- | --- |
| `kernel/patches/` | Changes to files that exist in Linux 7.3.10, one patch file for each feature.  The build applies them in the order of their file names with `patch -p1`. |
| `kernel/files/` | Files that the ports add (drivers, device trees, device tree binding documents, and headers), at the paths they have in the kernel tree.  The build copies them into the patched tree. |
| `kernel/configs/` | Kernel configurations.  The BCMRING phones' kernel uses `bcmring_tiny_defconfig`, the VVX's `bcmring_tiny_defconfig` with the fragment `vvx.config`, the D80's `d80_defconfig`, and the Edge B series' `edge_b_defconfig`.  `bcmring_defconfig` is a larger configuration that the firmware build does not use. |

## The BCMRING phones' kernel

The compiled kernel is the same for all seven models, and only the device tree differs.

- **The kernel partition is 2 MiB.**  The kernel and the device tree together must fit, and the build fails if they do not.  So several drivers (the grayscale display, the sound drivers, the DMA controller driver, the voice processor driver, and TUN/TAP) are modules in the root file system.  The firmware loads them when it starts, from the list in `crates/opendeskphone/src/init/modules.rs`.
- **The kernel image carries the early-boot stage.**  The build puts `crates/opendeskphone-early` into the kernel as its initramfs (`CONFIG_INITRAMFS_SOURCE`, from `crates/opendeskphone-early/initramfs.list`).  The stage is the first program the kernel runs: it counts trial boots after a firmware update, selects the previous firmware bank when the new one does not come up, and otherwise mounts the root file system named by `root=` and runs its `/sbin/init`.  A kernel configured without `CONFIG_INITRAMFS_SOURCE`, e.g., a developer's build, mounts the root file system itself.
- **The boot loader needs a prepared image.**  The boot loader reads the load address and the length to load from two words in the header of the kernel image, which a mainline `zImage` lacks.  The `kernel-<model>` outputs hold the `zImage` followed by the model's device tree, with the two words filled in by `opendeskphone-image` (`crates/opendeskphone-image/src/kernel.rs`).
- **The boot loader adds to the kernel command line.**  The command line starts with the `bootargs` property of the device tree (`kernel/files/arch/arm/boot/dts/broadcom/bcmring-digium-common.dtsi`).  The boot loader then appends the flash partition table (`mtdparts=`), the root file system (`root=`), and a few more words, which cannot be changed.  To add a kernel parameter, add it to `bootargs`.
- **Flash partitions must be found by name.**  The partition table comes from the boot loader, and offsets differ between phones, so user space looks partitions up by name in `/proc/mtd`, never by number.
- **The serial console is silent by default,** because the serial port is also the port for an EHS headset adapter.  See [Early kernel messages](ssh-and-serial-console.md#early-kernel-messages).
- **The kernel log survives a reset.**  The kernel keeps the last 8 KiB of its console output, and the last 8 KiB of the kernel log from a panic, in a memory that keeps its contents across a reset.  After the next boot, mount `pstore` on `/sys/fs/pstore` to read them.
- **The boot loader has no watchdog and no fallback.**  A kernel in flash that stops before the firmware starts stops at every power-on, until the flash is rewritten through a JTAG adapter.  [Boot a new kernel from RAM](test-builds.md#ram-boot) before installing the kernel.

## The VVX series' kernel

`nix build .#kernel-vvx` builds the kernel for the Polycom VVX 101, 150, 201, 250, 300, 301, 310, 311, 350, 400, 401, 410, 411, 450, 500, and 600.  All sixteen are built on the Broadcom BCM11186, a BCMRING processor, with 256 MiB of RAM.  The VVX 101, 150, and 201 have 128 MiB of NAND flash, and the others 256 MiB.  The device trees are `bcm11186*` and `bcmring-poly-vvx*` in `kernel/files/arch/arm/boot/dts/broadcom/`.

The fragment `vvx.config` builds in every driver that the recovery system uses, because the recovery image's initramfs holds only the recovery program, without modules.  The kernel has no early-boot stage, so the kernel mounts the root file system that `root=` names.

- **The kernel is not limited to 2 MiB.**  Open Desk Phone's [boot loader for the VVX](vvx-loader.md) sets the size of the kernel partitions.
- **The boot loader starts the `zImage` with a device tree.**  The device tree follows the `zImage` (`CONFIG_ARM_APPENDED_DTB`), or r2 holds its address.  The kernel ignores the machine number in r1.  With an appended device tree, r2 may hold ATAGs instead, and the kernel merges their memory and command line into the device tree.
- **RAM starts at 2 MiB,** as in the stock kernel, which leaves the first 2 MiB to the voice DSP.  Load the `zImage` below 128 MiB and clear of the decompressed kernel at 0x00208000.  From an address at or above 128 MiB, such as the stock boot loader's 0x0d000000, the kernel takes 128 MiB as the start of RAM and leaves the RAM below unused.
- **The voice DSP runs Polycom's images.**  Every model's device tree enables the DSP node and names the image that the model's stock application carries, `polycom-vpm-<image>.bin` in `/lib/firmware` ([The VVX series' images](building.md#the-vvx-series-images)).  Each image's acoustic path, client 10, has the echo canceller, the echo suppressor, and the noise suppressor; the job interface is `kernel/files/include/uapi/linux/bcmring_vpm.h`.  The VVX 500 and 600 run the acoustic path and ALSA at 48 kHz, with the image's resampler, client 11, between 48 kHz and the engine's 16 kHz.  The others run at 16 kHz.
- **The boot loader adds to the kernel command line.**  The command line starts with the `bootargs` property of the device tree (`kernel/files/arch/arm/boot/dts/broadcom/bcmring-poly-vvx-common.dtsi`), which names the console.  The boot loader appends the root file system and the partition table (`mtdparts=bcm_umi-nand:...`).  Without `mtdparts=`, the partitions are the stock layout.  The whole flash is also an MTD device, `bcm_umi-nand` (`CONFIG_MTD_PARTITIONED_MASTER`), through which a [return to stock](firmware-updates.mdx#returning-a-vvx-to-stock) writes stock's regions.
- **Bad blocks follow the first-stage loader's rule.**  A block is bad when OOB byte 0 of page 0, 1, or 63 is not 0xff, the rule of the loader in `bootl1` (`brcm,boot1-bbm`), and a new mark goes to all three pages.  Open Desk Phone's boot loader uses the same rule, so the kernel and the boot loaders skip the same blocks.
- **The kernel never marks blocks 0 to 63 bad,** or 0 to 31 on the VVX 101, 150, and 201 (`brcm,no-markbad-blocks`).  The loaders find the boot loader and the hardware descriptor there by counting good blocks, so a new mark would move them.  `MEMSETBADBLOCK` on `loader` fails with `EPERM`; `bootl1` and `factory` are read-only.
- **The boot loader's log is an NVMEM device,** as on the Edge B.  The boot loader keeps its console output in the 64 KiB at 0x0fff0000, outside the RAM it passes in ATAGs, and the device tree reserves that memory too.  The `nvmem` file of the NVMEM device whose device tree node is compatible with `opendeskphone,boot-log` holds the text, up to a NUL.
- **The serial console is silent by default,** as on the Digium phones, because the serial port is also the port for an EHS headset adapter.  The boot loader turns the console on for the recovery kernel and for kernels received by XMODEM; see [Kernel command line](vvx-loader.md#kernel-command-line).
- **The kernel log survives a reset,** as on the Digium phones, in 0x4000c000 to 0x4000ffff of the voice DSP's shared RAM, above the rings of the DSP's jobs.  The boot loader must leave that RAM alone.
- **User space sets the MAC address.**  The address is the first six bytes of the hardware descriptor in `factory` (`uboot-config-nand` in the stock layout), whose place moves past bad blocks.
- **Keys have the codes of the other phones,** from `digium-keys.h` with `DIGIUM_KEYS_PROPOSED`.  Home is `KEY_MENU`, line keys 7 to 12 are `BTN_TRIGGER_HAPPY7` to `BTN_TRIGGER_HAPPY12`, and Back is `KEY_CANCEL`.  The hook switch is `KEY_PHONE`, held while the handset is on the cradle.
- **The indicator LEDs have no color in their names,** because their colors are not known: `:mail`, `:headset`, `:speaker`, `:mute`, and, on the VVX 600, `:bluetooth`.  Each line key has a red and a green LED, `red:line-<n>` and `green:line-<n>` with `<n>` from 0, which together make amber.
- **The handset and the headset share one channel** of the processor's audio front end, so only one of their PCM devices can be open at a time.  On the VVX 300 and 400, whose handset lacks a separate microphone input and output driver, the kernel switches the channel between the jacks.  The VVX 310's and 410's trees put the handset on port B, as the stock application does, although the stock kernel's board data is the VVX 300's and 400's.
- **The UC1698's contrast is an LCD class device.**  `/sys/class/lcd/display/contrast` is the UC1698's VBIAS potentiometer, 0 to 255, and starts at 58, the stock application's default.  The stock application sets 52 to 68.
- **The ST7567's contrast is an LCD class device.**  `/sys/class/lcd/30580000.bus:display@10/contrast` is the ST7567's electronic volume, 0 to 63, and starts at 25, the stock kernel's value.  The stock firmware never changes the value.
- **The VVX 101 has no PC jack,** so the switch's port `pc` is disabled.
- **USB ports have power while the host controllers run.**  The VVX 500's second port has no power switch.
- **The VVX 250's display is portrait.**  The panel's mode is 240x320, and the connector's `panel orientation` property is `Left Side Up`: user space turns its frames by 270 degrees.
- **Some boards swap the Speaker and Headset keys and LEDs:** the VVX 250's revision 1, and the VVX 350's and 450's revision 3, by the hardware descriptor.  Their `-swapped` trees swap the two, and the updater installs the kernel image with the board's tree ([Board variants](firmware-updates.mdx#board-variants)).
- **The VVX 500's revisions 6 and 7 have the VVX 400's panel,** LCD version 0x17 in the hardware descriptor, in place of the Wintek WM-F3224VT.  Their tree is the `-fx03056` one, which the updater installs the same way.
- **The touchscreen is uncalibrated, and absent controllers log errors.**  The touchscreen is an input device of one contact, from the Himax HX852x, the Leadis LDS7000, or, on the VVX 500 only, the Novatek NT11x, by the controller that the board carries.  The device tree lists all three, which share an interrupt and a reset line.  The driver of an absent controller backs out with `-ENODEV`, or, once the present controller's driver holds the reset line, fails to get the line and logs an error.  The trees set each controller's range and axes as the stock calibration files have them.
- **The VVX 600's Bluetooth audio is a second sound card,** `VVX Bluetooth`, with one PCM device for SCO, 8 or 16 kHz, on the processor's PCM interface.  The controller is `hci0`, through `hci_ll` in `hci_uart.ko`.
- **`make dtbs_check` reports only what it reports for every BCMRING phone:** processor nodes without a schema, and pin groups that span two registers.

## The D80's kernel

`nix build .#kernel-d80` builds the tree with `d80_defconfig`:

| Path | Contents |
| --- | --- |
| `zImage` | The compressed kernel. |
| `dtbs/imx6dl-digium-d80.dtb` | The device tree (`kernel/files/arch/arm/boot/dts/nxp/imx/imx6dl-digium-d80.dts`). |
| `zImage-dtb` | `zImage` followed by the device tree, the form that the boot loader starts. |
| `lib/modules/7.3.10/` | The loadable modules (sound, Wi-Fi, Bluetooth, and some file systems), and `modules.dep`, from which the firmware takes the order to load them in. |
| `config` | The full configuration that was used. |

The port adds one driver, for the ZL38040 voice processor (`kernel/files/sound/soc/codecs/zl38040.c`), and an entry for the RTL8363NB Ethernet switch in the `rtl8365mb` driver.  The rest is the device tree and the configuration.

`nix build .#boot-d80` wraps `zImage-dtb` as the boot image, with `opendeskphone-image d80 boot-image`, and fails if the image does not fit the 8 MiB partition.

The kernel has no early-boot stage.  The D80 has one kernel and one root file system, read-only, in the fifth partition of the eMMC (`root=/dev/mmcblk0p5 rootfstype=squashfs` in `CONFIG_CMDLINE`).  The boot image's ramdisk has an `/init` (`boot-init` of `crates/opendeskphone-recovery`), which the kernel runs in place of mounting the root file system.  For one second, `/init` offers the [rescue shell](building.md#d80-rescue-shell); then it mounts the root file system that `root=`, `rootfstype=`, and `ro` name, and runs its `/sbin/init`.

The recovery image has the same kernel, with the recovery program (`crates/opendeskphone-recovery`) as the ramdisk's `/init`.  The ramdisk is an XZ-compressed archive (`CONFIG_RD_XZ`).  The build fails if the image does not fit the 8 MiB recovery partition, so a larger kernel leaves less room for the ramdisk.

The firmware loads the sound, Bluetooth, and Wi-Fi modules when it starts, from the lists in `crates/opendeskphone/src/init/modules.rs`.  For Wi-Fi, the list names `brcmfmac-cyw`, the module for the chip's firmware vendor: `brcmfmac` asks the kernel to load that module with `request_module`, which fails because the image has no `/sbin/modprobe`.

- **The boot loader starts an Android boot image.**  U-Boot reads the image from the first partition of the eMMC, which is 8 MiB.  The image has a version 0 header and 2048-byte pages.  The image's kernel is `zImage-dtb`, loaded at 0x10808000, and its ramdisk is loaded at 0x11800000.  The image always has a ramdisk: the stock U-Boot has not been seen to start an image without one.  U-Boot passes the memory layout and the location of the ramdisk in ATAGs, which the kernel merges into the appended device tree (`CONFIG_ARM_ATAG_DTB_COMPAT`).
- **The kernel ignores the boot loader's command line.**  U-Boot passes the command line of the stock Android system, with `init=/init` and parameters for the stock kernel's drivers.  The configuration replaces it (`CONFIG_CMDLINE` with `CONFIG_CMDLINE_FORCE`).  To add a kernel parameter, add it to `CONFIG_CMDLINE` in `kernel/configs/d80_defconfig`.
- **The root file system must be SquashFS.**  `CONFIG_CMDLINE` names the file system type, and `CONFIG_SQUASHFS` is built in for it.  To change the root file system's partition or type, change `CONFIG_CMDLINE`, the image build (`nix/image.nix`), and the partition that the firmware takes for the installed one (`D80_ROOT` in `crates/opendeskphone/src/init/nvdata.rs`).
- **Three devices need firmware files that are not in the repository.**  The image build takes them from the stock D80 image, which Nix downloads (`nix/d80-firmware.nix`).  The kernel loads them from `/lib/firmware`:

  | Device | File |
  | --- | --- |
  | ZL38040 voice processor | `zl38040.fw`: the stock firmware (`ZLS38040App_v2.2.2.s3`, built into the stock kernel), in the form that the kernel's `ihex2fw -j` gives it.  `opendeskphone-image d80 zl38040-firmware` makes it from the stock boot image.  The driver does not start without it. |
  | Wi-Fi (BCM43430 revision 0, in the AP6212 module) | `brcm/brcmfmac43430a0-sdio.bin` and the board's NVRAM file, `brcm/brcmfmac43430a0-sdio.txt`.  The firmware (version 7.10.226.49, from 2014) predates CLM blobs and has its regulatory data built in, so the driver's message that it found no `clm_blob` is harmless. |
  | Bluetooth (in the same module) | `brcm/BCM4343A0.hcd` |

  `cfg80211` also loads `regulatory.db` and its signature, `regulatory.db.p7s`, which the image build takes from nixpkgs' `wireless-regdb`.

- **Sound is one PCM device, and a mixer control selects the path.**  The control `Audio Path` of the ZL38040 driver selects `Speaker`, `Handset`, `Headset`, or `Bluetooth`.  `Master Playback Volume` is 0 to 10 and starts at 0, which is silence.  The PCM device is stereo at 8 or 16 kHz, with the voice in the left channel in both directions.
- **The panel is mounted upside down.**  The first line of the frame buffer is at the bottom of the screen as the phone is viewed, and the device tree says so (`rotation = <180>`).  The kernel does not rotate the picture, and the touchscreen reports positions in the frame buffer's coordinates.
- **`CONFIG_DRM_IMX_PARALLEL_DISPLAY` is on only to make the kernel link.**  In Linux 7.3.10, the LVDS driver (`CONFIG_DRM_IMX_LDB`) needs `CONFIG_DRM_DISPLAY_HELPER` and does not select it.  The parallel display driver, which the phone does not use, does.
- **`make dtbs_check` reports two problems in the device tree.**  The panel has no compatible for its part, which is unknown.  The Ethernet switch has an `mdio` node, which the driver requires and the binding allows only for a switch on the other kind of bus.

## The Edge B series' kernel

`nix build .#kernel-edge-b` builds the tree with `edge_b_defconfig`, for the Edge B10, B20, and B30.  They are built on the DSP Group DVF9918, an ARM926EJ-S processor, with 64 MiB of RAM and 128 MiB of NAND flash.  One kernel serves every model, and only the device tree differs:

| Path | Contents |
| --- | --- |
| `zImage` | The compressed kernel. |
| `dtbs/` | One device tree for each model: `dvf9918-poly-edge-b10.dtb`, `dvf9918-poly-edge-b20.dtb`, and `dvf9918-poly-edge-b30.dtb`. |
| `lib/modules/7.3.10/` | The lists of built-in modules.  Every driver is built in. |
| `config` | The full configuration that was used. |

The port adds the DVF99 platform (`kernel/files/arch/arm/mach-dspg/`), with drivers for the processor's interrupt controller, timers, clock and reset controller, pins, UARTs, NAND controller, keypad, SPI controller, watchdog, Ethernet MAC, and the random number generator of its crypto engine.  The port also adds drivers for the DVF9A companion chip, its backlight output, and its codec; for the SEC mailbox and the CSS, the processor's audio core, with an ASoC platform driver for the CSS's audio streams; for the RTL8304MB Ethernet switch of the B10 and B20; and for the electronic hook switch.  The port extends the `st7571` display driver for the ST7567 panel and the `i2c-pnx` driver for the DVF99.  The B30's RTL8363NB Ethernet switch uses the `rtl8365mb` driver.  The device trees are in `kernel/files/arch/arm/boot/dts/dspg/`: `dvf99.dtsi` for the processor, `dvf9918-poly-edge-b.dtsi` for what the models share, and one `.dts` for each model.  The B20 is a B10 with Power over Ethernet, so the B20's device tree differs from the B10's only in its name.

For a root file system in flash, the kernel has UBI with `ubiblock`, UBIFS, and SquashFS with XZ and zstd.  The kernel has no early-boot stage, so it mounts the root file system that `root=` names.

- **The RAM is two banks.**  The 64 MiB are two 32 MiB banks, at 0xc8000000 and 0xcc000000, with a gap between them, and the device tree lists both.
- **The device tree names the flash partitions.**  The partitions are `loader`, `reserved`, `factory`, `fwvi`, `ubi`, `bootenv`, `kernel_a`, `kernel_b`, and `recovery`, the layout of `boot/edge-b-boot/src/layout.rs`, and a test there compares the two.  The kernel has no `mtdparts=` parser, so a command line cannot change them.  `factory`, the manufacturing data, is read-only.  `reserved`, the stock U-Boot environment, and `fwvi`, stock's firmware version records, are writable for the return to stock.
- **The manufacturing data gives the MAC address.**  NVMEM cells in `factory` hold the model string (`model`) and the MAC address (`mac-address`), and the Ethernet MAC takes its address from the second.
- **The boot loader's log is an NVMEM device.**  The boot loader keeps its console output in the 64 KiB at 0xc9ff0000, outside the RAM it gives the kernel, and the device tree reserves that memory too.  The `nvmem` file of the NVMEM device whose device tree node is compatible with `opendeskphone,boot-log` holds the text, up to a NUL.
- **The kernel appends `earlycon` to the boot loader's command line** (`CONFIG_CMDLINE` with `CONFIG_CMDLINE_EXTEND`).
- **The flash layout is the boot ROM's.**  The NAND driver keeps the page layout and the BCH-4 error correction that the processor's boot ROM and the boot loader read.
- **The serial console is `ttyS0`.**  The DVF99 UART driver names its ports as the 8250 driver does, so the two cannot register ports in one kernel.
- **The kernel feeds a running watchdog for 60 seconds.**  If the boot loader started the watchdog, the kernel feeds it from the time the watchdog driver starts until user space opens `/dev/watchdog`, for at most 60 seconds (`CONFIG_WATCHDOG_OPEN_TIMEOUT`).  The period that the boot loader set must last until the driver starts.  The watchdog keeps that period once running, so a timeout set while the watchdog runs gets the running period back.
- **The panel's contrast is an LCD class device.**  `/sys/class/lcd/*/contrast` is the ST7567's electronic volume, 0 to 63, and starts at the device tree's `sitronix,contrast`.
- **Keys have the codes of the other phones.**  The keypad map takes its codes from `kernel/files/arch/arm/boot/dts/broadcom/digium-keys.h` with `DIGIUM_KEYS_PROPOSED`, and the hook switch is `KEY_PHONE`.  The electronic hook switch is a GPIO on these phones, not a serial port, and reports `KEY_PICKUP_PHONE` and `KEY_HANGUP_PHONE`.
- **The line key LEDs have no color in their names.**  Each line key has one LED, of a color not known, so its LED class name is `:line-<n>`.  The other LEDs are `red:mute`, `green:speaker`, `green:headset`, and `red:status`, the status lightbar.
- **The Ethernet reference clock divides the system clock or PLL2.**  The kernel sets up the Ethernet interface, RMII on the B10 and B20 and RGMII on the B30, but keeps the rates of the system clock and PLL2 that the boot loader set.  The reference clock must divide one of them exactly: 50 MHz for RMII, which a 400 MHz system clock gives, and 125 MHz for RGMII, which needs PLL2 at a multiple of 125 MHz, such as 375 MHz.  If neither divides, the Ethernet driver does not start.
- **The audio clocks divide the boot loader's audio clock.**  The kernel keeps the rate of the audio clock, PLL3 or its source, that the boot loader set, and divides it for the APU clock near 13.824 MHz and the DCLASS clock near 19.008 MHz, by the nearest divider.  The Edge B's PLL3, at 456.25 MHz, gives 13.826 MHz and 19.010 MHz, so audio runs 0.013% fast.
- **The audio needs the CSS firmware.**  The sound card, `Poly Edge B`, has PCM devices 0, 1, and 2 for the loudspeaker, the handset, and the headset, each mono S16_LE at 8 or 16 kHz.  Its streams start only while the CSS runs `dvf99-css.elf` ([DVF99 CSS firmware](dvf99-css.md)), which user space starts from `/lib/firmware` by writing `start` to `/sys/class/remoteproc/*/state`.  The kernel does not start the CSS by itself, because the root file system is not mounted when the driver starts.
- **The CSS cancels the echo.**  Each DAI has `Echo Canceller` controls for the canceller of the DAI's capture stream ([Echo cancellation](dvf99-css.md#echo-cancellation)).  A stream's prepare fails with `EPROTO` while the CSS runs firmware of another version of the shared memory's layout.
- **The kernel is fully preemptible (`CONFIG_PREEMPT`).**  The audio thread must run within 10 ms of the period interrupt that wakes it, or playback underruns.  With voluntary preemption, a task reading the root file system kept the processor for about 44 ms for each 128 KiB SquashFS block that the task decompressed, and the streams restarted.
- **The B10's and B20's switch adds no tags.**  The RTL8304MB driver uses tag protocol `none`: every received frame arrives on `eth0`, and `lan` and `pc` report the links of the network and PC jacks.  The B30's switch tags frames (`rtl8_4`), so `lan` and `pc` carry the traffic of their jacks.
- **`make dtbs_check` reports one problem, in the B30's device tree.**  The Ethernet switch has an `mdio` node, which the driver requires and the binding allows only for a switch on the other kind of bus.

## Working on the kernel

The ports are developed in a git checkout of the Linux `v7.3.10` tag, outside the repository, and `kernel/patches`, `kernel/files`, and `kernel/configs` are generated from that checkout.  To create the checkout with the ports applied:

```sh
git clone --depth 1 --branch v7.3.10 https://git.kernel.org/pub/scm/linux/kernel/git/stable/linux.git ~/linux-bcmring
cp -r --no-preserve=mode "$(nix build .#kernel-source --no-link --print-out-paths)"/. ~/linux-bcmring/
```

The checkout's `HEAD` stays at `v7.3.10`, so `git status` and `git diff` in it show exactly the ports.

After editing the checkout, write the changes to a patch and build:

```sh
cargo xtask kernel-sync ~/linux-bcmring 0037-drm-st7571-contrast
nix build .#kernel-bcmring
```

Each patch in `kernel/patches/` holds one feature.  `kernel-sync` leaves every existing patch as it is, except the one named on its command line:

- A new name, such as `0037-drm-st7571-contrast`, writes the checkout's changes beyond the existing patches to a new patch.  The number must be higher than the last patch's, so the new patch applies last.
- The name of an existing patch amends that patch with the changes and keeps the text before its first diff.  `kernel-sync` refuses when a later patch changes one of the same files.
- When the checkout has no changes beyond the existing patches, `kernel-sync` writes no patch, and the name may be left out.

`kernel-sync` also replaces `kernel/files/` with the checkout's untracked files, except those under `arch/arm/configs/`, which replace `kernel/configs/`.  The checkout's `HEAD` must be `v7.3.10`.

To try a kernel on a BCMRING phone without writing the kernel to flash, see [RAM boot](test-builds.md#ram-boot).
