---
title: "odp-smol on the ATAs"
---

odp-smol is the bare-metal operating system that runs Open Desk Phone on the Grandstream HT502, HT503, GXW4004, and GXW4008 analog telephone adapters.  The application is the shared `opendeskphone-*` code that the phones also run, and odp-smol supplies what Linux supplies on the phones: the network stack, the settings storage on flash, the boot chain, firmware installs, and recovery.  The settings come from Open DPMA, since the official DPMA does not serve them.

odp-smol's crates are `crates/odp-smol-*`, `smol/chips/adm5120`, and the board crate `smol/boards/ht5xx`.  The four models share the HT502's board, and a Cargo feature of the board crate chooses the model, e.g., `gxw4004`, whose firmware file is `gxw4004fw.bin`.  A build on another model's board runs only the recovery web interface.

## Images

The board crate builds two programs: `odp-smol-ht5xx`, the application, which lives in an A/B slot, and `odp-smol-ht5xx-golden`, the recovery program, which lives in the golden partition at 0x020000.

`ht502fw.bin` is a stock update bundle that holds both programs, each compressed with LZMA.  Stock firmware installs the golden image, and the application in slot A, from `ht502fw.bin`; odp-smol installs the application in a slot, and the golden image (see [Updates](#updates)).

## boot0

boot0, in `boot/ht5xx-boot0`, replaces stock stage 1 and U-Boot in the 64 KiB boot sector, and starts the newest good A/B slot, else the golden image, else waits for a golden image over the console (see [Recovery](#recovery)).  boot0 starts the golden image as stock U-Boot does, so one golden image boots under either.

On the console, J2 at 115200 8N1, boot0 prints a banner and the image that boot0 starts, e.g., without a bootable slot:

```text
odp boot0 3.5.0
no bootable slot
loading ADM5120 Linux Kernel(2.4.31)
1830912 bytes at 0x80002000 in 1274 ms
starting 0x80192040 at 1351 ms
```

With a bootable slot, boot0 prints the slot, e.g., `slot A, version 3.5.0, seq 1`, in place of the `no bootable slot` and `loading` lines.

## Build

Build the [VINETIC DSP image](vinetic.md), which is not in the repository, and the compact web interface, once and again after changes to `web/`:

```sh
(cd dsp/vinetic && cargo run --release)
(cd web && pnpm install && pnpm build:compact)
```

Without `web/dist-compact`, the firmware builds and serves a placeholder page.

Then build boot0 and the firmware for a model:

```sh
(cd boot/ht5xx-boot0 && cargo build --release --features ht502)
(cd smol/boards/ht5xx && cargo build --release --features ht502)
```

Nix builds `ht502fw.bin` with `nix build .#smol-ht502`, and the other models with `smol-ht503`, `smol-gxw4004`, and `smol-gxw4008`.

Builds run from flash, as shipped: install `ht502fw.bin` over stock firmware once, then install each new `ht502fw.bin` through the web interface or as the firmware that the DPMA server offers.

## Install over stock firmware

Stock firmware serves its web interface on the LAN jack, at 192.168.2.1, and hands out addresses there by DHCP.  Stock rejects web access from the WAN jack unless **WAN side HTTP/Telnet access** is Yes on **Basic Settings**.  On the WAN jack, stock uses the MAC address one above the device MAC on its status page.

The stock firmware installs `ht502fw.bin` from an HTTP server:

1. Put `ht502fw.bin` in a directory named `odp`, and serve the directory above that one, for example with `nix run nixpkgs#darkhttpd -- . --port 8088`.
2. Log in to the stock web interface (default password `admin`), and open **Advanced Settings**.
3. Set **Upgrade Via** to HTTP and **Firmware Server Path** to the server and directory, for example `192.0.2.10:8088/odp`.  Clear the firmware file prefix and postfix, and select **Always Check for New Firmware at Boot up**.
4. Select **Update**, then **Reboot**.

The board fetches `ht502fw.bin` as it boots, installs the bundle, and about two minutes later boots the application.  The application uses the MAC address that stock uses on the WAN jack, on both jacks.  The console prints the board's IP address.  The web interface is at `https://<address>/`, with a self-signed certificate that the browser asks to accept, and its default password is `789`.

When stock instead requests `ht502corea.bin` and the other single partition files, stock rejected the bundle.

## Updates

After the slot, an install writes the golden image in `ht502fw.bin` to the golden partition, when the partition differs and the running application's slot is confirmed.  A power cut during the write leaves a damaged golden image, and boot0 still starts the slots; installing `ht502fw.bin` again repairs the golden image.

On the first boot after the install over stock firmware, stock U-Boot starts the golden image, which finds no boot0 in the boot sector, writes boot0 over stock U-Boot, and starts slot A without a reboot.  After that, the application keeps boot0 matched to the release: at each boot, once the running slot is confirmed, the application writes the boot0 the application carries to the boot sector when the installed boot0's code differs.  The recovery program and an unconfirmed slot leave boot0 as it is.  A power cut during the half-second write of either program leaves a board that does not boot.

## Stock firmware

Grandstream's firmware file for the model, e.g., `ht502fw.bin` for the HT502, takes the board back to stock firmware, through the **System** page or as the firmware that the DPMA server offers.  A power cut while the core partition is written leaves a board that waits for a golden image over the console (see [Recovery](#recovery)).  A power cut during the last write, of stock U-Boot, leaves a board that does not boot.

## Recovery

- **A bad slot:** boot0 starts the other slot, or the golden image, which serves the recovery web interface.
- **A damaged golden image:** install `ht502fw.bin` from the application.
- **A bad golden image and no good slot:** boot0 waits for a golden image over the console.  To enter this recovery by hand, hold Ctrl-C on the console while the board powers up.  boot0 prints `recovery: send the golden image by XMODEM`.  Send a bare uImage or a whole 640 KiB golden partition image, such as a dump of the stock core partition, e.g., with `sx -k golden.bin < /dev/ttyUSB0 > /dev/ttyUSB0`.  boot0 checks the uImage's CRCs, erases the golden partition, writes the image, verifies the image, and boots the image.  A transfer of 640 KiB takes about a minute.
