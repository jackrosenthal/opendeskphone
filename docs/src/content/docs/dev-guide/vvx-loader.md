---
title: "VVX series' loader"
---

`vvx-boot0` (`boot/vvx-boot0`) is the loader of the Polycom VVX series: a Rust replacement for stock U-Boot, in the first good block of the `loader` partition, where stock's `BootBlock` was.  Stock `BootL1` loads and starts the loader.  The flash layout, the boot formats, and the memory map are in `odp-vvx-boot` (`boot/vvx-boot`); the slot policy, the boot state, and the command line are in `odp-boot-slots` (`boot/slots`), which [`edge-b-boot0`](edge-b-loader.md) shares.  `nix build .#boot0-<model>`, e.g., `.#boot0-vvx400`, builds the loader and runs the host tests.  For the slots and the updates that write them, see [Polycom VVX series](firmware-updates.mdx#polycom-vvx-series).

The loader enables PLL2, which the display's and the audio's clocks need.  When no slot passes the loader's checks, the loader boots `recovery`; when recovery fails too, the loader waits 60 s for an [XMODEM transfer](#recovery-over-the-console), then resets.

## Stock mode

*Stock mode* is the loader booting a stock kernel as stock U-Boot would.  A [return to stock](firmware-updates.mdx#returning-a-vvx-to-stock) keeps `vvx-boot0` in `BootBlock`, so the loader boots the stock kernel that the return wrote.  For example, after a return from a `.sip.ld` file, the phone runs stock firmware under `vvx-boot0` until a `bootblock.ld` file puts stock U-Boot back.

- **Stock mode wins over `bootenv`.**  When a stock kernel slot passes the stock check (`odp_vvx_boot::stock::check`), the loader boots the stock kernel, so a stock kernel written by stock's updater also boots.
- **The loader stops the watchdog,** because stock's userland never feeds the watchdog.
- **The recovery keys skip stock mode** and boot Open Desk Phone's recovery, as long as stock's updater has not overwritten `recovery`.

## Recovery over the console

Hold Ctrl-C while the phone powers up: two Ctrl-C bytes in a row within 250 ms of the banner start an XMODEM session on UART A, the EHS port (J200), at 115200 8N1.  A held key that repeats fewer than 8 times a second can miss the window; a terminal program that sends 0x03 every 10 ms from power-up until the prompt does not.  Send a kernel uImage, which boots with `odp.boot=xmodem`, or a standalone uImage, e.g., with `sx -k image < /dev/ttyUSB0 > /dev/ttyUSB0`.  A session that fails, or that receives no block within 60 s, continues the boot.

## Recovery keys

Hold Home and Select, or Home and Mute on the VVX 500 and 600, while the phone powers up.  The message waiting LED blinks while the keys stay held, and after 3 s, `vvx-boot0` boots `recovery`.  Releasing either key earlier continues the boot.

## Kernel command line

The `odp.*` keys are the Edge B's: see [Kernel command line](edge-b-loader.md#kernel-command-line).  The loader also passes `amba_pl011.console_output=1` to recovery kernels and kernels received by XMODEM, so those write to UART A from the start of the boot; see [Early kernel messages](ssh-and-serial-console.md#early-kernel-messages).

The loader boots the kernel image in a slot as is: where the boards of one model differ, the updater picked the image for the board when installing (see [Board variants](firmware-updates.mdx#board-variants)).
