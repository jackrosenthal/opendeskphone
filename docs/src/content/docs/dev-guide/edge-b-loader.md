---
title: "Edge B series' loader"
---

`edge-b-boot0` (`boot/edge-b-boot0`) is the loader of the Edge B10, B20, and B30: a Rust replacement for stock U-Boot.  The stock preloader copies the loader to SDRAM at 0xC8400000 from the loader copy that the preloader's scan picks in `mtd0`, and starts the loader.  The loader boots kernel slot A or B by the boot state in `bootenv`, the recovery kernel, or an image received by XMODEM.  For the slots and the updates that write them, see [Poly Edge B series](firmware-updates.mdx#poly-edge-b-series).

## Build

From `boot/edge-b-boot0`:

```sh
cargo build --release
```

The build makes `odp-edge-b-boot0`, an ELF linked at 0xC8400000 with the entry at its first byte.  The image is the ELF's loaded bytes, at most 131,072 bytes, the room in a loader copy's block; the link fails on a larger image.  To extract the image:

```sh
opendeskphone-image edge-b loader ../target/armv5te-dvf99-none-eabi/release/odp-edge-b-boot0 --out edge-b-boot0.bin
```

`nix build .#boot0-edge-b` builds both the ELF and `edge-b-boot0.bin`.

`edge-b-boot0.bin` has the same bytes from any checkout path, from Cargo or Nix, with the toolchain that `rust-toolchain.toml` pins.  The image of each release:

| `odp.loader` | Bytes | `edge-b-boot0.bin` SHA-256 |
| --- | --- | --- |
| 3.4.2 | 40,088 | `5e82369b463b53d611190f0f28aec32cf14fee75240cc7247b1806abd003350c` |

The same image runs from RAM: load the image to 0xC8400000 and jump to its first byte with the MMU off, as the preloader does.  Stock U-Boot can start the image this way; `edge-b-boot0` cannot, since `edge-b-boot0` runs at 0xC8400000 and runs standalone images only from the image buffer.

The loader's drivers are `odp-smol-dvf99` (`smol/chips/dvf99`), whose crate documentation gives the state that the drivers expect at entry and the order to start them in.  The crate's host tests, among them a trace of the register writes up to the banner, run from `smol/`:

```sh
cargo test -p odp-smol-dvf99
```

## Boot

`edge-b-boot0` starts as U-Boot did from the preloader's handoff, and touches only the timer and UART1 until the [Ctrl-C window](#recovery-over-the-console) ends.  Then `edge-b-boot0`:

1. arms the watchdog at 100 s, feeding a running watchdog first;
2. sets PLL2 for the kernel;
3. boots recovery when Select and Page stay held for 3 s, with the B3 LED blinking;
4. reads the boot state from `bootenv` and picks a slot as `odp_edge_b_boot::policy` (`boot/edge-b-boot`) describes, checking each slot's uImage;
5. saves the state when the policy changed the state, and starts the kernel with ATAGs.

When no slot passes its checks, `edge-b-boot0` boots `recovery`.  When recovery fails too, `edge-b-boot0` waits 60 s for an XMODEM transfer, then resets.

A failed save ends saving until the next boot and adds `odp.bootenv=ro` to the command line.  A trial boots only after its count is saved: when that save fails, `edge-b-boot0` boots the confirmed slot instead, as a rollback, or recovery when no slot is confirmed (`odp_edge_b_boot::policy::unsaved_trial`).  `edge-b-boot0` writes each copy only to the first good block of the copy's range, where U-Boot and libubootenv read the copy, so a failed block stays in use until Linux marks the block bad.  Open Desk Phone does so at start-up after a boot with `odp.bootenv=ro`: the main role saves the boot state again, and a block that fails is marked bad.

`odp_standalone=kernel_a` or `kernel_b` runs the standalone uImage in that partition once: `edge-b-boot0` clears the key, saves, and jumps to the image's entry point.  The image's data must lie in the image buffer (see [Memory](#memory)).

## Recovery over the console

Hold Ctrl-C while the phone powers up: two Ctrl-C bytes in a row within 250 ms of the banner start an XMODEM session on UART1 at 115200 8N1.  A held key that repeats fewer than 8 times a second can miss the window; a terminal program that sends 0x03 every 10 ms from power-up until the prompt does not.  Send a kernel uImage, which boots with `odp.boot=xmodem`, or a standalone uImage, e.g., with `sx -k image < /dev/ttyUSB0 > /dev/ttyUSB0`.  A session that fails, or that receives no block within 60 s, continues the boot.

## Kernel command line

For slot A on trial:

```text
ubi.mtd=ubi ubi.block=0,rootfs_a root=/dev/ubiblock0_0 rootfstype=squashfs ro rootwait panic=10 odp.slot=a odp.boot=trial odp.bootcount=1 odp.loader=3.4.2 odp.log=0xc9ff0000,0x10000
```

| Key | Value |
| --- | --- |
| `odp.slot` | `a` or `b` |
| `odp.boot` | `good`, `trial`, `recovery`, or `xmodem` |
| `odp.bootcount` | Trial boots so far, on a trial |
| `odp.loader` | `edge-b-boot0`'s version, the Open Desk Phone version |
| `odp.log` | The RAM log's address and size: console output as NUL-terminated text |
| `odp.rollback` | The slot that `edge-b-boot0` abandoned: the slot `bootenv` names, or an unsaved trial |
| `odp.bootenv` | `ro` after a failed save |

`odp_args` from `bootenv` goes last when the line still fits in 1023 bytes.  Recovery and XMODEM kernels get `panic=10`, `odp.boot`, `odp.loader`, `odp.log`, and `odp.bootenv`, without `odp_args`.

## Memory

| Address | Use |
| --- | --- |
| 0xC8000100 | ATAG list |
| 0xC8100000 | Top of the stack |
| 0xC8400000 | `edge-b-boot0`, then `.bss` |
| 0xC9FF0000 | RAM log, 64 KiB |
| 0xCC000000 | Kernel image data, 16 MiB |
| 0xCD000000 | Image buffer, 10 MiB: XMODEM and NAND reads, and standalone programs |
