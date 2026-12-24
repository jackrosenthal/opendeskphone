---
title: "VVX series' loader"
---

`vvx-boot0` (`boot/vvx-boot0`) is the loader of the Polycom VVX series: a Rust replacement for stock U-Boot, in the first good block of the `loader` partition, where stock's `BootBlock` was.  Stock `BootL1` loads and starts the loader.  The flash layout, the boot formats, and the memory map are in `odp-vvx-boot` (`boot/vvx-boot`); the slot policy, the boot state, and the command line are in `odp-boot-slots` (`boot/slots`), which [`edge-b-boot0`](edge-b-loader.md) shares.  `nix build .#boot0-<model>`, e.g., `.#boot0-vvx400`, builds the loader and runs the host tests.  For the slots and the updates that write them, see [Polycom VVX series](firmware-updates.mdx#polycom-vvx-series).

The loader enables PLL2, which the display's and the audio's clocks need.  When no slot passes the loader's checks, the loader starts the [recovery program](#recovery-program); when both copies of the program are damaged, the loader waits 60 s for an [XMODEM transfer](#recovery-over-the-console), then resets.

## Stock mode

*Stock mode* is the loader booting a stock kernel as stock U-Boot would.  A [return to stock](firmware-updates.mdx#returning-a-vvx-to-stock) keeps `vvx-boot0` in `BootBlock`, so the loader boots the stock kernel that the return wrote.  For example, after a return from a `.sip.ld` file, the phone runs stock firmware under `vvx-boot0` until a `bootblock.ld` file puts stock U-Boot back.

- **Stock mode wins over `bootenv`.**  When a stock kernel slot passes the stock check (`odp_vvx_boot::stock::check`), the loader boots the stock kernel, so a stock kernel written by stock's updater also boots.
- **The loader stops the watchdog,** because stock's userland never feeds the watchdog.
- **The speakerphone key skips stock mode** and starts the recovery program, as long as stock's updater has not overwritten `recovery`.

## Recovery over the console

Hold Ctrl-C while the phone powers up: two Ctrl-C bytes in a row within 250 ms of the banner start an XMODEM session on UART A, the EHS port (J200), at 115200 8N1.  A held key that repeats fewer than 8 times a second can miss the window; a terminal program that sends 0x03 every 10 ms from power-up until the prompt does not.  Send a kernel uImage, which boots with `odp.boot=xmodem`, or a standalone uImage, e.g., with `sx -k image < /dev/ttyUSB0 > /dev/ttyUSB0`.  A session that fails, or that receives no block within 60 s, continues the boot.

## Recovery program

The recovery program (`boot/vvx-recovery`) installs firmware from a TFTP server, without Linux.  The `loader` partition is too small for the program, so each half of `recovery` holds a copy: a uImage with a CRC-32, which `vvx-boot0` loads as a kernel.  The loader starts the first copy that passes the check, and the start of a slot never reads `recovery`.  `nix build .#recovery-<model>`, e.g., `.#recovery-vvx400`, builds the program.

The program starts when no slot starts, when the boot state has `odp_recovery=1`, or when the speakerphone key is held for 3 s while the phone powers up.  The message waiting LED blinks while the key stays held, and releasing the key earlier continues the boot.  On the VVX 250, 350, and 450, the loader takes the Headset key for the speakerphone key too, because the loader does not know which boards have the keys swapped (see [Board variants](firmware-updates.mdx#board-variants)).

The program turns on the display first and then fetches a file, from the first server in this order that has one:

| Boot state | Server | File |
| --- | --- | --- |
| `odp_tftp`, from the [migration](firmware-updates.mdx#polycom-vvx-series) | The [installer](installer.md), with the phone's address and gateway from the variable | `<model>.zip`, of the size and SHA-256 in the variable |
| Any | 192.168.0.23, with the phone at 192.168.0.100/16 | `<model>.zip`, then `<model>.ld` |

- **Checks.**  The whole file is in RAM and passes every check before the first erase: the package's manifest and hashes, the model, the minimum loader version, and the sizes.
- **Installation.**  A package goes into the slot other than the last confirmed one, which the next boot starts on trial, as with the updater.  The settings stay.  The program does not write a package's loader and recovery program, which the updater writes from a confirmed slot.  The exception is a phone whose loader's block holds no `vvx-boot0`, as after the migration: there, the package's loader goes first.
- **Stock firmware.**  A `.ld` file [returns the phone to stock](firmware-updates.mdx#returning-a-vvx-to-stock).
- **Power cuts.**  Until the boot state names the new slot, the other slot starts, or the recovery program when there is no other.  Only a cut in the write of the loader leaves a phone that does not start; see [Loader write](firmware-updates.mdx#loader-write).
- **Hardware that fails.**  Every wait has a limit.  When the display's setup hangs, the watchdog resets the phone, and the next recovery runs without the display.  The console shows the same errors.

With the key held, the program ignores `odp_tftp`.

## Kernel command line

The `odp.*` keys are the Edge B's: see [Kernel command line](edge-b-loader.md#kernel-command-line).  The loader also passes `amba_pl011.console_output=1` to kernels received by XMODEM, so those write to UART A from the start of the boot; see [Early kernel messages](ssh-and-serial-console.md#early-kernel-messages).

The loader boots the kernel image in a slot as is: where the boards of one model differ, the updater picked the image for the board when installing (see [Board variants](firmware-updates.mdx#board-variants)).
