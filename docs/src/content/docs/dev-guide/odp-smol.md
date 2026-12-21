---
title: "odp-smol on the ATAs"
---

odp-smol is the bare-metal operating system that runs Open Desk Phone on the Grandstream HT502, HT503, GXW4004, and GXW4008 analog telephone adapters, where the D-series phones run Linux.  The application is the shared code that the D-series firmware also runs: the FXS lines register with Asterisk through the shared SIP user agent, the settings come from Open DPMA (the official DPMA does not serve them), and the web interface is the shared one.  odp-smol supplies what Linux supplies on the phones: the network stack, the settings storage on flash, the boot chain, firmware installs, and recovery.

The board crate, `smol/boards/ht5xx`, builds for all four, which share the HT502's board: a Cargo feature, `ht502`, `ht503`, `gxw4004`, or `gxw4008`, chooses the model, and each model's firmware file is named after the model, e.g., `gxw4004fw.bin`.  A build refuses another model's files, and on another model's board runs only the recovery web interface.

The HT503, GXW4004, and GXW4008 have a lifeline relay: while no account has been registered for 3 s, the relay hands FXS port 1 to the PSTN jack.

## Source

The application is in the shared `opendeskphone-*` crates, e.g., `opendeskphone-fxs` for the lines' call control, `opendeskphone-sip`, `opendeskphone-dpma`, and `opendeskphone-web-services`.  odp-smol's crates are the platform:

| Crate | Role |
| --- | --- |
| `crates/odp-smol-app` | Starts the shared application on a board, and runs firmware installs, recovery, the console, and housekeeping |
| `crates/odp-smol-net` | The IPv4 network stack on smoltcp, with DHCP, DNS, mDNS, and SNTP |
| `crates/odp-smol-nvram` | The settings store's records on NOR flash |
| `crates/odp-smol-image` | The A/B slot format, slot choice, and updater |
| `crates/odp-smol-sim` | The firmware on the host, with simulated lines, for tests |
| `smol/chips/adm5120` | The ADM5120 SoC |
| `smol/boards/ht5xx` | The HT5xx board's drivers and firmware binaries |

## Images

The board crate builds two programs:

| Program | Role | Where it lives |
| --- | --- | --- |
| `odp-smol-ht5xx` | The application: both lines, DPMA, SIP, and the web interface | An A/B slot |
| `odp-smol-ht5xx-golden` | Recovery: installs boot0 over stock U-Boot, starts the newest good slot under stock U-Boot, else serves a web interface that installs slots | The golden partition at 0x020000, which boot0 or stock U-Boot boots |

`ht502fw.bin` is a stock update bundle that holds both programs, each compressed with LZMA.  Stock firmware installs the golden image, and the application in slot A, from `ht502fw.bin`; odp-smol installs the application in a slot, and the golden image (see [Updates](#updates)).

## boot0

boot0 is the first stage, which replaces stock stage 1 and U-Boot in the 64 KiB boot sector at flash 0x0.  The golden image and the application carry boot0.  From reset, boot0 drives the watchdog, sets up the caches and SDRAM, and starts the newest good A/B slot, or, without one, the golden image at flash 0x20000.  Open Desk Phone's loaders are in `boot/`: boot0 is `boot/ht5xx-boot0`, on the board-independent `boot/boot0` (slot and golden image boot, and recovery over XMODEM).

Each model has a build of boot0, which starts only slots built for the board's model.  boot0 reads the model's key from the factory record, or from the golden image's trailer, as the golden image does.

boot0 chooses a slot as the golden image does under stock U-Boot (`odp_smol_image::slot::choose`): the slot with the highest install counter whose header and payload check out, and that is confirmed or has failed fewer than three boots.  boot0 records a try in an unconfirmed slot before starting the slot.  boot0 then copies or decompresses the slot's payload to the slot's load address, and jumps to the slot's entry point with `a0` = `ODPS` and `a1` = the slot index.

When no slot is bootable, or the chosen slot does not load, boot0 checks the golden image (a legacy uImage, LZMA or uncompressed, as stock U-Boot boots), decompresses the image, and jumps to the image's entry point.  boot0 starts the golden image as stock U-Boot does (WDI floating, Status = CU0 | BEV, `a0`–`a3` zero), so one golden image boots under either.  When the golden image fails its checks too, boot0 waits for a golden image over the console (see [Recovery](#recovery)).

On the console, boot0 prints a banner with the version, and the slot or image that boot0 starts, e.g., without a bootable slot:

```text
odp boot0 3.4.3
no bootable slot
loading ADM5120 Linux Kernel(2.4.31)
1830912 bytes at 0x80002000 in 1274 ms
starting 0x80192040 at 1351 ms
```

Before a slot, boot0 prints the slot, e.g., `slot A, version 3.4.3, seq 1`, in place of the `no bootable slot` and `loading` lines.

The boot sector image is the `.reset`, `.text`, `.rodata`, and `.data` sections of the ELF, at most 64 KiB.  Offset 0x10 holds an identification block of three little-endian words: `ODP0`, the odp-smol version (`major << 24 | minor << 16 | patch << 8`), and the image length.  The banner prints the version from the identification block, so the version word is the only part of the image that a new version alone changes, and the application's comparison of the installed boot0 with the boot0 that the application carries (see [Updates](#updates)) leaves the word out.

## Prerequisites

- The [Nix](https://nixos.org/download/) development shell, or a Rust nightly toolchain with `rust-src`.  `smol/boards/ht5xx/rust-toolchain.toml` names the toolchain.
- For the console: a USB serial adapter on J2 (115200 8N1).

## Build

The firmware embeds the [VINETIC DSP image](vinetic.md), which is not in the repository.  Build the DSP image once:

```sh
cd dsp/vinetic
cargo run --release
```

The firmware also embeds the web interface.  Build the web interface once, and again after changes to `web/`:

```sh
cd web
pnpm install
pnpm build:compact
```

Without `web/dist-compact`, the firmware serves a placeholder page.  `ODP_COMPACT_WEB_DIST` points the build at another directory.

Then build boot0 and the firmware:

```sh
cd boot/ht5xx-boot0
cargo build --release --features ht502
cd ../../smol/boards/ht5xx
cargo build --release --features ht502
```

`ODP_SMOL_DSP_DIR` points the build at another directory holding `pram.bin` and `dram.bin`, and `ODP_SMOL_BOOT0` at another boot0 ELF.

Nix builds the programs and `ht502fw.bin`, with boot0 from `boot0-ht502`:

```sh
nix build .#smol-ht502
ls result/
# ht502fw.bin  odp-smol-ht502.elf  odp-smol-ht502-golden.elf
```

`nix build .#boot0-ht502` builds boot0 alone, as `odp-ht502-boot0.elf`.

`smol-ht503`, `smol-gxw4004`, and `smol-gxw4008` build the other models.

## Run

Builds run from flash, as shipped: install `ht502fw.bin` over stock firmware once, then install each new `ht502fw.bin` through the web interface or as the firmware that the DPMA server offers.

## Install over stock firmware

Stock firmware serves its web interface on the LAN jack, at 192.168.2.1, and hands out addresses there by DHCP.  Stock rejects web access from the WAN jack unless **WAN side HTTP/Telnet access** is Yes on **Basic Settings**.  On the WAN jack, stock uses the MAC address one above the device MAC on its status page.

The stock firmware installs `ht502fw.bin` from an HTTP server:

1. Put `ht502fw.bin` in a directory named `odp`, and serve the directory above that one, for example with `nix run nixpkgs#darkhttpd -- . --port 8088`.
2. Log in to the stock web interface (default password `admin`), and open **Advanced Settings**.
3. Set **Upgrade Via** to HTTP and **Firmware Server Path** to the server and directory, for example `192.0.2.10:8088/odp`.  Clear the firmware file prefix and postfix, and select **Always Check for New Firmware at Boot up**.
4. Select **Update**, then **Reboot**.

The board fetches `ht502fw.bin` as it boots, installs the bundle, and about two minutes later boots the application.  The application uses the device MAC address, so DHCP may give the board a new address; the console prints that address.  The web interface is at `https://<address>/`, with a self-signed certificate that the browser asks to accept, and its default password is `789`.

When stock instead requests `ht502corea.bin` and the other single partition files, stock rejected the bundle.

## Updates

The **System** page takes an uploaded `ht502fw.bin`, writes the application in the file to a slot without the slot's header, and checks the slot.  The card then shows the upload's version.  **Install** writes the header and reboots into the slot; **Discard** leaves the slot without a header, so the slot does not boot.  The application goes to the slot that is not running, or, while the running slot is unconfirmed, to the running slot, so a confirmed slot stays.  At boot, boot0 starts the newest slot that is confirmed, or that has failed fewer than three boots.  The application confirms its slot after 60 seconds of running.  With no good slot, boot0 starts the golden image, which serves the recovery web interface.

The application installs the firmware that the DPMA server offers for the model when the firmware differs from the running firmware and from each installed slot.  Each slot header records the CRC-32 and length of the application and of the golden image in the `ht502fw.bin` that installed the slot, numbers that Open DPMA states as the firmware entry's `checksum` when `ht502fw.bin` is in its `file_directory`.  Without a matching checksum, the application reads the start of the offered file to compare.  The application remembers a file that failed to install, or that did not become the running firmware, and installs the file again only after the server offers a different one.

Downloads over https check the server's certificate against the trusted certificates in the settings, unless the configuration sets `allow_insecure_ssl`.

After the slot, an install writes the golden image in `ht502fw.bin` to the golden partition, when the partition differs and the running application's slot is confirmed.  The recovery program and an unconfirmed slot leave the golden image as it is, since the golden image may be what rescues them.  A power cut during the write leaves a damaged golden image, and boot0 still starts the slots.  At boot, the application checks the golden image; a damaged golden image shows a banner in the web interface.  On a confirmed slot, a damaged golden image also makes the firmware that the DPMA server offers install even when the device runs that firmware, which repairs the golden image.

On the first boot after the install over stock firmware, stock U-Boot starts the golden image, which finds no boot0 in the boot sector, writes boot0 over stock U-Boot, and starts slot A without a reboot.  After that, the application keeps boot0 matched to the release: at each boot, once the running slot is confirmed, the application writes the boot0 the application carries to the boot sector when the installed boot0's code differs.  The recovery program and an unconfirmed slot leave boot0 as it is.  A power cut during the half-second write of either program leaves a board that does not boot.

## Stock firmware

Grandstream's firmware file for the model, e.g., `ht502fw.bin` for the HT502, takes the board back to stock firmware, through the **System** page or as the firmware that the DPMA server offers.  odp-smol checks the whole file, holding the file in RAM, before the first erase.  An upload then waits for **Install**, which writes each stock partition, replaces boot0 with stock U-Boot, erases odp-smol's settings, and reboots into stock.  Open DPMA offers a stock file from its `file_directory`; the device reads the whole file to compare before the install.

A power cut while the core partition is written leaves a board that waits for a golden image over the console (see [Recovery](#recovery)).  A power cut during the last write, of stock U-Boot, leaves a board that does not boot.

## Coin telephones

A coin telephone on an FXS port announces each coin with a coin deposit tone: bursts of 1700 Hz and 2200 Hz, one 66 ms burst for a nickel, two for a dime, and five 33 ms bursts for a quarter.  During a call, the ATA recognizes the tone and sends an RFC 4733 telephone event 120, North American Coin Deposit, for each burst, with the burst's length, so the far end receives one event for a nickel, two for a dime, and five for a quarter.  The tone also stays in the audio.

The ATA sends the events with every codec, when the far end's SDP lists event 120 for its telephone events, e.g., `a=fmtp:101 0-16,120`.  It recognizes tones from -38 dBm0 per frequency up.

## Metrics

`GET /metrics` serves the phones' [Prometheus metrics](diagnostics.md#metrics), without a login, on port 80 and over HTTPS.  The ATA reports the metrics that the ATA measures; the WAN jack is `port="lan"` and the LAN jack is `port="pc"`.  `process_cpu_seconds_total` counts the time the CPU is not asleep waiting for work, so the counter's rate is the CPU load.  To turn the endpoint off, use the **Prometheus metrics** switch in the **Logging** card of the **System** page, or `set access.metrics_enabled false` on the console.

## Recovery

- **A bad slot:** boot0 starts the other slot, or the golden image, which serves the recovery web interface.
- **A damaged golden image:** install `ht502fw.bin` from the application.
- **A bad golden image and no good slot:** boot0 waits for a golden image over the console.  To enter this recovery by hand, hold Ctrl-C on the console while the board powers up.  boot0 prints `recovery: send the golden image by XMODEM`.  Send a bare uImage or a whole 640 KiB golden partition image, such as a dump of the stock core partition, e.g., with `sx -k golden.bin < /dev/ttyUSB0 > /dev/ttyUSB0`.  boot0 checks the uImage's CRCs, erases the golden partition, writes the image, verifies the image, and boots the image.  A transfer of 640 KiB takes about a minute.
