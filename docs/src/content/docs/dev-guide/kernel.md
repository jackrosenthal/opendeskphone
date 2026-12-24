---
title: "Kernel"
---

The kernel is Linux 7.3.10 with four ports: to the Broadcom BCMRING family of processors, which the D40 thru D70 and the Polycom VVX series are built on; to the D80, which is built on the NXP i.MX 6DualLite, a processor that Linux already supports; to the DSP Group DVF99 family, which the Edge B series is built on; and to the Rockchip RK3308 in 32-bit mode, which the Yealink T5x series is built on.  The Linux source is not in the repository: the build downloads the Linux 7.3.10 release and applies `kernel/`.

All four ports are in one source tree, and the build makes five kernels of the tree: one for the seven Digium BCMRING phones, one for the VVX series, one for the D80, one for the Edge B series, and one for the T5x series.  `nix/kernel.nix` is the recipe.

## Source

| Path | Contents |
| --- | --- |
| `kernel/patches/` | Changes to files that exist in Linux 7.3.10, one patch file for each feature, applied in the order of their file names. |
| `kernel/files/` | Files that the ports add, at the paths they have in the kernel tree. |
| `kernel/configs/` | Kernel configurations.  The BCMRING phones' kernel uses `bcmring_tiny_defconfig`, the VVX's `bcmring_tiny_defconfig` with the fragment `vvx.config`, the D80's `d80_defconfig`, the Edge B series' `edge_b_defconfig`, and the T5x series' `t5x_defconfig`.  `bcmring_defconfig` is a larger configuration that the firmware build does not use. |

## The BCMRING phones' kernel

The compiled kernel is the same for all seven models, and only the device tree differs.

- **The kernel partition is 2 MiB.**  The kernel and the device tree together must fit, so several drivers are modules in the root file system, which the firmware loads from the list in `crates/opendeskphone/src/init/modules.rs`.
- **The kernel image carries the early-boot stage.**  `crates/opendeskphone-early` is the kernel's initramfs and the first program the kernel runs: the stage counts trial boots after a firmware update and selects the previous firmware bank when the new one does not come up.  A kernel configured without `CONFIG_INITRAMFS_SOURCE`, e.g., a developer's build, mounts the root file system itself.
- **The boot loader needs a prepared image.**  The boot loader reads the load address and the length to load from two words in the header of the kernel image, which a mainline `zImage` lacks.  `opendeskphone-image` fills in the two words (`crates/opendeskphone-image/src/kernel.rs`).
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

`nix build .#kernel-d80` builds the tree with `d80_defconfig`.  The port adds one driver, for the ZL38040 voice processor (`kernel/files/sound/soc/codecs/zl38040.c`), and an entry for the RTL8363NB Ethernet switch in the `rtl8365mb` driver.  The rest is the device tree and the configuration.

The kernel has no early-boot stage.  The D80 has one kernel and one root file system, read-only, in the fifth partition of the eMMC.  The boot image's ramdisk has an `/init` (`boot-init` of `crates/opendeskphone-recovery`), which offers the [rescue shell](building.md#d80-rescue-shell) for one second and then mounts the root file system that the command line names.

The recovery image has the same kernel, with the recovery program as the ramdisk's `/init`.  The build fails if the image does not fit the 8 MiB recovery partition, so a larger kernel leaves less room for the ramdisk.

For Wi-Fi, the firmware's module list (`crates/opendeskphone/src/init/modules.rs`) names `brcmfmac-cyw`, the module for the chip's firmware vendor: `brcmfmac` asks the kernel to load that module with `request_module`, which fails because the image has no `/sbin/modprobe`.

- **The boot loader starts an Android boot image.**  U-Boot reads the image from the first partition of the eMMC.  The image always has a ramdisk: the stock U-Boot has not been seen to start an image without one.  U-Boot passes the memory layout and the location of the ramdisk in ATAGs, which the kernel merges into the appended device tree (`CONFIG_ARM_ATAG_DTB_COMPAT`).
- **The kernel ignores the boot loader's command line.**  U-Boot passes the command line of the stock Android system, with `init=/init` and parameters for the stock kernel's drivers.  The configuration replaces the line (`CONFIG_CMDLINE` with `CONFIG_CMDLINE_FORCE`).  To add a kernel parameter, add it to `CONFIG_CMDLINE` in `kernel/configs/d80_defconfig`.
- **The root file system is named in three places.**  To change the root file system's partition or type, change `CONFIG_CMDLINE`, the image build (`nix/image.nix`), and the partition that the firmware takes for the installed one (`D80_ROOT` in `crates/opendeskphone/src/init/nvdata.rs`).
- **Three devices need firmware files that are not in the repository.**  The image build takes them from the stock D80 image, which Nix downloads (`nix/d80-firmware.nix`):

  | Device | File |
  | --- | --- |
  | ZL38040 voice processor | `zl38040.fw`: the stock firmware (`ZLS38040App_v2.2.2.s3`, built into the stock kernel), in the form that the kernel's `ihex2fw -j` gives it.  The driver does not start without it. |
  | Wi-Fi (BCM43430 revision 0, in the AP6212 module) | `brcm/brcmfmac43430a0-sdio.bin` and the board's NVRAM file, `brcm/brcmfmac43430a0-sdio.txt`.  The firmware (version 7.10.226.49, from 2014) predates CLM blobs and has its regulatory data built in, so the driver's message that it found no `clm_blob` is harmless. |
  | Bluetooth (in the same module) | `brcm/BCM4343A0.hcd` |

- **Sound is one PCM device, and a mixer control selects the path.**  The control `Audio Path` of the ZL38040 driver selects `Speaker`, `Handset`, `Headset`, or `Bluetooth`.  `Master Playback Volume` starts at 0, which is silence.  The PCM device is stereo, with the voice in the left channel in both directions.
- **The panel is mounted upside down.**  The first line of the frame buffer is at the bottom of the screen as the phone is viewed (`rotation = <180>`).  The kernel does not rotate the picture, and the touchscreen reports positions in the frame buffer's coordinates.
- **`CONFIG_DRM_IMX_PARALLEL_DISPLAY` is on only to make the kernel link.**  In Linux 7.3.10, the LVDS driver (`CONFIG_DRM_IMX_LDB`) needs `CONFIG_DRM_DISPLAY_HELPER` and does not select it.  The parallel display driver, which the phone does not use, does.
- **`make dtbs_check` reports two problems in the device tree.**  The panel has no compatible for its part, which is unknown.  The Ethernet switch has an `mdio` node, which the driver requires and the binding allows only for a switch on the other kind of bus.

## The Edge B series' kernel

`nix build .#kernel-edge-b` builds the tree with `edge_b_defconfig`, for the Edge B10, B20, and B30.  They are built on the DSP Group DVF9918, an ARM926EJ-S processor, with 64 MiB of RAM and 128 MiB of NAND flash.  One kernel serves every model, and only the device tree differs.  The platform is `kernel/files/arch/arm/mach-dspg/`, and the device trees are in `kernel/files/arch/arm/boot/dts/dspg/`.  The B20 is a B10 with Power over Ethernet, so the B20's device tree differs from the B10's only in its name.

The kernel has no early-boot stage, so the kernel mounts the root file system that `root=` names.

- **The device tree names the flash partitions.**  The kernel has no `mtdparts=` parser, so a command line cannot change them; a test in `boot/edge-b-boot/src/layout.rs` compares the device tree with the loader's layout.  `reserved`, the stock U-Boot environment, and `fwvi`, stock's firmware version records, are writable for the return to stock.
- **The manufacturing data gives the MAC address,** through an NVMEM cell in `factory`.
- **The boot loader's log is an NVMEM device.**  The boot loader keeps its console output in the 64 KiB at 0xc9ff0000, outside the RAM it gives the kernel, and the device tree reserves that memory too.  The `nvmem` file of the NVMEM device whose device tree node is compatible with `opendeskphone,boot-log` holds the text, up to a NUL.
- **The flash layout is the boot ROM's.**  The NAND driver keeps the page layout and the BCH-4 error correction that the processor's boot ROM and the boot loader read.
- **The serial console is `ttyS0`.**  The DVF99 UART driver names its ports as the 8250 driver does, so the two cannot register ports in one kernel.
- **The kernel feeds a running watchdog for 60 seconds.**  If the boot loader started the watchdog, the kernel feeds the watchdog from the time the watchdog driver starts until user space opens `/dev/watchdog`, for at most 60 seconds (`CONFIG_WATCHDOG_OPEN_TIMEOUT`).  The period that the boot loader set must last until the driver starts.  The watchdog keeps that period once running, so a timeout set while the watchdog runs gets the running period back.
- **The electronic hook switch is a GPIO** on these phones, not a serial port, and reports `KEY_PICKUP_PHONE` and `KEY_HANGUP_PHONE`.
- **The line key LEDs have no color in their names.**  Each line key has one LED, of a color not known, so its LED class name is `:line-<n>`.
- **The Ethernet reference clock divides the system clock or PLL2.**  The kernel sets up the Ethernet interface, RMII on the B10 and B20 and RGMII on the B30, but keeps the rates of the system clock and PLL2 that the boot loader set.  The reference clock must divide one of them exactly: 50 MHz for RMII, which a 400 MHz system clock gives, and 125 MHz for RGMII, which needs PLL2 at a multiple of 125 MHz, such as 375 MHz.  If neither divides, the Ethernet driver does not start.
- **The audio clocks divide the boot loader's audio clock.**  The kernel keeps the rate of the audio clock, PLL3 or its source, that the boot loader set, and divides the rate for the APU clock near 13.824 MHz and the DCLASS clock near 19.008 MHz, by the nearest divider.  The Edge B's PLL3, at 456.25 MHz, gives 13.826 MHz and 19.010 MHz, so audio runs 0.013% fast.
- **The audio needs the CSS firmware.**  The sound card's streams start only while the CSS runs `dvf99-css.elf` ([DVF99 CSS firmware](dvf99-css.md)), which user space starts from `/lib/firmware` by writing `start` to `/sys/class/remoteproc/*/state`.  The kernel does not start the CSS by itself, because the root file system is not mounted when the driver starts.
- **The CSS cancels the echo.**  Each DAI has `Echo Canceller` controls for the canceller of the DAI's capture stream ([Echo cancellation](dvf99-css.md#echo-cancellation)).  A stream's prepare fails with `EPROTO` while the CSS runs firmware of another version of the shared memory's layout.
- **The kernel is fully preemptible (`CONFIG_PREEMPT`).**  The audio thread must run within 10 ms of the period interrupt that wakes the thread, or playback underruns.  With voluntary preemption, a task reading the root file system kept the processor for about 44 ms for each 128 KiB SquashFS block that the task decompressed, and the streams restarted.
- **The B10's and B20's switch adds no tags.**  The RTL8304MB driver uses tag protocol `none`: every received frame arrives on `eth0`, and `lan` and `pc` report the links of the network and PC jacks.  The B30's switch tags frames (`rtl8_4`), so `lan` and `pc` carry the traffic of their jacks.
- **`make dtbs_check` reports one problem, in the B30's device tree.**  The Ethernet switch has an `mdio` node, which the driver requires and the binding allows only for a switch on the other kind of bus.

## The Yealink T5x series' kernel

`nix build .#kernel-t5x` builds the tree with `t5x_defconfig`, for the T53, T53C, T53W, T54, T54W, T57, and T57W.  The phones are built on the Rockchip RK3308, four Cortex-A35 cores, with 64 MiB of RAM and 128 MiB of SPI NAND flash.  Linux supports the RK3308 on arm64 only, but Yealink's boot loader starts a 32-bit kernel, so the port builds the RK3308's drivers for 32-bit ARM and takes the arm64 `rk3308.dtsi`.

One kernel serves the series, and only the device tree differs.  In `kernel/files/arch/arm/boot/dts/rockchip/`, `rk3308-yealink-t5x.dtsi` holds what the phones share, and each model's tree adds the display, the keymap, the line key LEDs, and the radio.

- **The boot loader starts a `uImage` with ATAGs.**  The payload is the `zImage` with the model's device tree after it, loaded and entered at 0x02008000.  The kernel merges the command line from the ATAGs into the device tree.
- **RAM starts at 2 MiB.**  The trusted firmware occupies the first 2 MiB.  `CONFIG_ARM_APPENDED_DTB_MEM_START` makes the `zImage` decompress the kernel to 0x00208000, by the device tree's memory node, instead of to the start of the trusted firmware.
- **The boot loader's command line fills the buffer.**  The command line is about 950 characters, and the kernel's limit is 1024.  The kernel drops the boot loader's part when the device tree's `bootargs` and the boot loader's command line do not fit together, so the device trees have no `bootargs`.  Set a default in `t5x_defconfig` instead, e.g., `CONFIG_PANIC_TIMEOUT`.
- **The boot loader's version adds stray words to the command line.**  `blversion=` holds unquoted spaces, so the kernel passes `(Jan`, `15`, and `2020,10:37:51)` to `init` as arguments, and `eth=`, `hwversion=`, and others as environment variables.
- **The partition table comes from the boot loader** (`mtdparts=rk_nand:...`), and has 14 partitions of size 0.  The kernel keeps the 14 as empty MTD devices (`CONFIG_MTD_CMDLINE_PARTS_YEALINK`), because the boot loader names the root file system's partition by number: `ubi.mtd=8` for the first bank, and `ubi.mtd=17` for the second.  Without `mtdparts=`, the device tree gives the same partitions without the empty ones, so user space looks partitions up by name.
- **The boot loader's partitions are read-only.**  The device tree marks `ubl`, `trust`, `uboot`, and `env` read-only, and a partition of `mtdparts=` that overlaps one of the regions is read-only too.
- **The network and PC jacks are the DSA ports `lan` and `pc`** of an Ethernet switch, behind the processor's 100 Mbit/s RMII port.
- **Yealink's firmware ciphers its UBIFS volumes** since version 96.86.0.5, with one key for all phones.  With `CONFIG_UBIFS_FS_YEALINK`, the kernel mounts such a volume, e.g., `cfg`.  Yealink's kernel reads plain and ciphered nodes side by side, so Open Desk Phone writes plain nodes and keeps only the superblock ciphered.  New volumes are plain, and have the older format that Yealink's Linux 4.9 can write: version 4, with LZO instead of zstd.
- **Units of one model can have different Ethernet switches.**  The device tree has a node for each switch that Yealink's firmware supports: the QCA8334 (`qca8k`), the AR8236 (`ar9331`), the SR8334 (`qca8k`), and the RTL8363 (`rtl8365mb`).  Each driver reads the chip's ID, and only the driver that finds its chip registers the ports.  On units without a QCA8334, `qca8k` logs `Switch id detected ... but expected 13`, which is harmless.  Only the QCA8334 has been tested on a phone.  The other three follow the register writes of Yealink's firmware.
- **`/dev/watchdog` is the processor's,** which cannot be stopped once started, and has a longest period of about 43 seconds.  The keypad's microcontroller has a second watchdog, `/dev/watchdog1`, which its driver turns off at startup.
- **The microcontroller drives the line key LEDs and part of the backlight** over three GPIOs.  A message takes about 10 ms, so the LEDs cannot blink fast.
- **Keys have the codes of the other phones,** from `digium-keys.h` with `DIGIUM_KEYS_PROPOSED`.  Line keys 7 to 10 are `BTN_TRIGGER_HAPPY7` to `BTN_TRIGGER_HAPPY10`.  The hook switch is `KEY_PHONE`, held while the handset is on the cradle.
- **The T54W's panel is mounted upside down** (`rotation = <180>`).  The kernel does not rotate the picture.
- **The T57W has a touch screen** and no line keys, and its mute and headset LEDs trade pins.  The touch driver, the module `goodix_ts`, writes the configuration table in `/lib/firmware/goodix_<id>_cfg.bin`, e.g., `goodix_911_cfg.bin`, to the controller.  Without the file, the controller keeps the table that it has.
- **The T53W has a black-and-white display and scanned line key LEDs.**  The display's DRM driver, `st7586`, turns R8 and XRGB8888 frame buffers into black and white.  `st7586.gray=1` selects four gray levels, which Yealink's firmware does not use.  Contrast goes from 0 to 10 in `/sys/class/lcd/st7586/contrast`.  The line key LEDs are a matrix of GPIOs that `leds-yealink-t53` scans.  Some board revisions wire the matrix's last row to another pin, and the driver takes the revision from the keypad's microcontroller.
- **The T53C has one of three panels.**  The driver, `panel-sitronix-st7796s`, reads a voltage on the SARADC to tell which, as the boot loader does.  The panel is portrait, and mounted on its side (`rotation = <270>`).
- **The T53, T54, and T57 are the T53W, T54W, and T57W without the radios.**
- **Sound is one PCM device.**  The card `Yealink T5x` plays the speaker on the line output, and the handset and the headset on the left and right headphone outputs.  Capture needs all eight channels: microphones 3, 4, and 5 are the headset, the handset, and the hands-free microphone.  `Yealink T5x Bluetooth` is a second card, for SCO.
- **Wi-Fi, Bluetooth, the touch screen, USB audio, and zram are modules.**  The image has no `/sbin/modprobe`, so the firmware must load each module by name.  `modules.dep` does not name the SDIO controller and its power sequence, which `ath10k_sdio` needs: load `pwrseq_simple` and `dw_mmc-rockchip` too.
- **Units of one model can have different processors.**  Some units have the RK3308C, whose pin drive strengths and temperature sensor differ from the RK3308's.  The pin control and thermal drivers read the chip ID, so one device tree serves both.  The boot loader sets the voltage of the Wi-Fi module's pins and the drive strengths of the display's pins for each board, so the device trees leave the settings alone.
- **Units of one model can have different radios.**  The SDIO ID tells which.  The module `yealink-t5x-bluetooth` reads the ID and enables the matching Bluetooth controller in the device tree, so one device tree serves all units.  The T53, T53C, T54, and T57 have no radio, and use Yealink's USB dongles.  The firmware loads the modules by the ID (`crates/opendeskphone/src/init/modules.rs`):

  | ID | Chip | Wi-Fi modules | Bluetooth modules |
  | --- | --- | --- | --- |
  | SDIO `0271:0701` | QCA9377 | `ath10k_sdio` | `hci_uart`, `yealink-t5x-bluetooth` |
  | SDIO `02d0:a804` | BCM43013 | `brcmfmac`, `brcmfmac-cyw` | `hci_uart`, `yealink-t5x-bluetooth` |
  | SDIO `024c:8733`, `024c:b821`, `024c:c80c`, `024c:c821` | RTL8821CS | `rtw88_8821cs` | `hci_uart`, `yealink-t5x-bluetooth` |
  | USB `0cf3:9378` (WF50) | QCA9377 | `ath10k_usb` | |
  | USB `148f:7601` (WF40) | MT7601U | `mt7601u` | |
  | USB `0bda:c811` (WF40) | RTL8811CU | `rtw88_8821cu` | |
  | USB `0a12:0001` (BT40, BT41, and BT42) | CSR8510 | | `btusb` |

  Only the QCA9377 on SDIO is tested on a phone.
- **The radios need firmware files that are not in the repository.**  Some are in linux-firmware, and the others are on the stock root file system, in `/phone/boot/firmware`, where the installer copies them from (`crates/opendeskphone-update/src/t5x/firmware.rs`):

  | File in `/lib/firmware` | Source |
  | --- | --- |
  | `ath10k/QCA9377/hw1.0/firmware-sdio-5.bin` | linux-firmware |
  | `ath10k/QCA9377/hw1.0/board.bin` | `bdwlan30.bin` |
  | `qca/rampatch_00230302.bin` | `qca/rampatch_tlv_tf_1.1.tlv` |
  | `qca/nvm_00230302.bin` | `qca/nvm_tlv_tf_1.1_master.bin` |
  | `brcm/brcmfmac43012-sdio.bin` | `fw_bcm43013c1_ag.bin` |
  | `brcm/brcmfmac43012-sdio.txt` | `nvram_ap6203bm.txt` |
  | `brcm/brcmfmac43012-sdio.clm_blob` | `clm_bcm43013c1_ag.blob` |
  | `brcm/BCM.hcd` | `bcm/BCM43013A0.hcd` |
  | `rtw88/rtw8821c_fw.bin` | linux-firmware |
  | `rtl_bt/rtl8821cs_fw.bin` | linux-firmware |
  | `rtl_bt/rtl8821cs_config.bin` | `rtl/rtl8821cs_config` |
  | `ath10k/QCA9377/hw1.1/firmware-usb-5.bin` | `otp.bin` and `athwlan.bin`, packed into ath10k's container |
  | `ath10k/QCA9377/hw1.1/board.bin` | `fakeboar.bin` |
  | `mediatek/mt7601u.bin` | linux-firmware |
- **The BCM43013 and QCA9377 can lack a Bluetooth address.**  The firmware loads `yealink-t5x-bluetooth` with the phone's address, e.g., `bdaddr=00:11:22:33:44:55`.
- **The BCM43013's Bluetooth audio starts at 16 kHz.**  Before each voice connection, `opendeskphone-bt` sets the rate, 8 kHz for a narrowband call, with vendor commands.
- **Wi-Fi uses one data line at 50 MHz.**  Transfers on four lines fail with CRC errors.
- **The kernel keeps its log for `pstore`** in the 64 KiB at 0x02f00000.

## Working on the kernel

The ports are developed in a git checkout of the Linux `v7.3.10` tag, outside the repository, and `kernel/patches`, `kernel/files`, and `kernel/configs` are generated from that checkout.  To create the checkout with the ports applied:

```sh
git clone --depth 1 --branch v7.3.10 https://git.kernel.org/pub/scm/linux/kernel/git/stable/linux.git ~/linux-bcmring
cp -r --no-preserve=mode "$(nix build .#kernel-source --no-link --print-out-paths)"/. ~/linux-bcmring/
```

The checkout's `HEAD` stays at `v7.3.10`, so `git status` and `git diff` in the checkout show exactly the ports.

After editing the checkout, write the changes to a patch and build:

```sh
cargo xtask kernel-sync ~/linux-bcmring 0037-drm-st7571-contrast
nix build .#kernel-bcmring
```

`kernel-sync` leaves every patch but the named one as it is.  Amending a patch keeps the text before the patch's first diff, and `kernel-sync` refuses when a later patch changes one of the same files.  `kernel-sync` also replaces `kernel/files/` with the checkout's untracked files, except those under `arch/arm/configs/`, which replace `kernel/configs/`.

To try a kernel on a BCMRING phone without writing the kernel to flash, see [RAM boot](test-builds.md#ram-boot).
