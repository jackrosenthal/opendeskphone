---
title: "Edge B series' loader"
---

`edge-b-boot0` (`boot/edge-b-boot0`) is the loader of the Edge B10, B20, and B30: a Rust replacement for stock U-Boot.  The stock preloader copies the loader to SDRAM from the loader copy that the preloader's scan picks in `mtd0`, and starts the loader.  The drivers are `odp-smol-dvf99` (`smol/chips/dvf99`), and the slot policy is `odp_boot_slots::policy` (`boot/slots`).  `nix build .#boot0-edge-b` builds the loader.  For the slots and the updates that write them, see [Poly Edge B series](firmware-updates.mdx#poly-edge-b-series).

The loader sets PLL2 for the kernel.  When no slot passes the loader's checks, the loader boots `recovery`; when recovery fails too, the loader waits 60 s for an [XMODEM transfer](#recovery-over-the-console), then resets.

## Starting from RAM

The same image runs from RAM: load the image to 0xC8400000 and jump to the image's first byte with the MMU off, as the preloader does.  Stock U-Boot can start the image this way; `edge-b-boot0` cannot, since `edge-b-boot0` runs at 0xC8400000 and runs standalone images only from the image buffer.

## Boot state

A failed save of the boot state ends saving until the next boot and adds `odp.bootenv=ro` to the command line.  `edge-b-boot0` writes each copy of the boot state only to the first good block of the copy's range, where U-Boot and libubootenv read the copy, so a failed block stays in use until Linux marks the block bad.  Open Desk Phone does so at start-up after a boot with `odp.bootenv=ro`: the main role saves the boot state again, and a block that fails is marked bad.

## Recovery over the console

Hold Ctrl-C while the phone powers up: two Ctrl-C bytes in a row within 250 ms of the banner start an XMODEM session on UART1 at 115200 8N1.  A held key that repeats fewer than 8 times a second can miss the window; a terminal program that sends 0x03 every 10 ms from power-up until the prompt does not.  Send a kernel uImage, which boots with `odp.boot=xmodem`, or a standalone uImage, e.g., with `sx -k image < /dev/ttyUSB0 > /dev/ttyUSB0`.  A session that fails, or that receives no block within 60 s, continues the boot.

## Recovery program

The recovery program (`boot/edge-b-recovery`) installs a firmware package, or returns the phone to stock, from a file on a TFTP server, without Linux.  `nix build .#recovery-edge-b` builds `edge-b-recovery.uimage`, which the loader starts from the `recovery` partition as a kernel.  The partition holds two copies, one at the start and one at the middle, and the loader starts the first copy whose CRCs match.

Hold the speakerphone key while the phone powers up.  The B3 LED blinks while the key stays held, and after 3 s, the loader starts the recovery program.  For the steps on the computer, see [Recovery](../recovery.md).  The program:

1. Shows each step on the display.
2. Fetches `<model>.zip`, e.g., `B10.zip`, or when the server lacks that file, `<model>.ld`, from the TFTP server at 192.168.0.23.  The phone is 192.168.0.100/16.
3. Checks the model, the sizes, and the SHA-256s before the first write.
4. Writes the kernel and the root file system into the slot that is not confirmed, reads both back, and sets the slot on trial.  The settings stay.
5. Restarts the phone.

`<model>.ld` is Poly's stock firmware file under another name.  For that file, the program [returns the phone to stock](firmware-updates.mdx#returning-an-edge-b-to-stock) in place of steps 3 and 4.

The program works without the display.  A failure of the Ethernet switch shows on the display.

With `odp_tftp` in the boot state, the program tries that server first, unless the speakerphone key started the program.  The format is `<phone>/<prefix length> <gateway or -> <server>:<port> <size> <SHA-256>`, and the program refuses a file from that server with another size or hash.

## Kernel command line

| Key | Value |
| --- | --- |
| `odp.slot` | `a` or `b` |
| `odp.boot` | `good`, `trial`, `recovery`, or `xmodem` |
| `odp.bootcount` | Trial boots so far, on a trial |
| `odp.loader` | The loader's version, the Open Desk Phone version |
| `odp.log` | The RAM log's address and size: console output as NUL-terminated text |
| `odp.rollback` | The slot that the loader abandoned: the slot `bootenv` names, or an unsaved trial |
| `odp.recovery` | `key` when the speakerphone key started recovery, `request` when `odp_recovery` did |
| `odp.bootenv` | `ro` after a failed save |
