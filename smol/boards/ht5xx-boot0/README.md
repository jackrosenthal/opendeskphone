# HT5xx boot0

boot0 is the first stage of the HT5xx boards (the Grandstream HT502, HT503, GXW4004, and GXW4008): a Rust replacement for stock stage 1 and U-Boot in the 64 KiB boot sector at flash 0x0.  From reset, boot0 drives the watchdog, sets up the caches and SDRAM, and starts the newest good A/B slot, or, without one, the golden image at flash 0x20000.

## Build

```
cargo build --release --features ht502
```

builds `odp-smol-ht5xx-boot0` for the HT502, which the board build (`smol/boards/ht5xx`) with the same feature embeds in the golden image and the application as a boot sector image (see [Image](#image)).  The features `ht502`, `ht503`, `gxw4004`, and `gxw4008` choose the model.  Build boot0 before the board.

## Boot

Each model has its own build of boot0.  boot0 starts only slots built for the board's model, whose key boot0 reads from the factory record, or from the golden image's trailer, as the golden image does.

boot0 chooses a slot as the golden image does under stock U-Boot (`odp_smol_image::slot::choose`): the slot with the highest install counter whose header and payload check out, and that is confirmed or has failed fewer than three boots.  boot0 records a try in an unconfirmed slot before starting the slot.  boot0 then copies or decompresses the slot's payload to the slot's load address and jumps to the slot's entry point with `a0` = `ODPS` and `a1` = the slot index.

When no slot is bootable, or the chosen slot does not load, boot0 checks the golden image (a legacy uImage, LZMA or uncompressed, as stock U-Boot boots), decompresses the image, and jumps to the image's entry point.  boot0 starts the golden image as stock U-Boot does (WDI floating, Status = CU0 | BEV, `a0`–`a3` zero), so one golden image boots under either.  When the golden image fails its checks too, boot0 enters [recovery](#recovery).

## Install

The golden image installs boot0, and the application upgrades boot0:

- **Install:** at boot, the golden image writes boot0 to the boot sector when the sector holds no boot0 (no `ODP0` identification block, see [Image](#image)), as after an install of `<stem>fw.bin`, e.g., `ht502fw.bin`, over stock firmware: stock U-Boot starts the golden image, which replaces stock U-Boot and then starts slot A itself.
- **Upgrade:** once the running slot is confirmed, 60 seconds after boot with an address, the application writes boot0 to the boot sector when the installed boot0's code differs from the code of the boot0 the application carries.  The comparison covers the whole image except the version word (see [Image](#image)), so a release that leaves boot0 unchanged leaves the boot sector as it is.  The recovery image and an unconfirmed slot never write boot0.

A power cut during the half-second write leaves a board that does not boot.

## Console

The console is J2 at 115200 8N1.  Without a bootable slot, boot0 prints:

```
odp-smol boot0 3.2.0
no bootable slot
loading ADM5120 Linux Kernel(2.4.31)
1830912 bytes at 0x80002000 in 1274 ms
starting 0x80192040 at 1351 ms
```

Before a slot, boot0 prints the slot, e.g., `slot A, version 3.2.0, seq 1`, in place of the `no bootable slot` and `loading` lines.

## Recovery

Hold Ctrl-C while the board powers up.  boot0 also enters recovery by itself when no slot boots and the golden image fails its checks.  boot0 then waits for an XMODEM transfer:

```
recovery: send the golden image by XMODEM
```

Send a bare uImage or a whole 640 KiB golden partition image, such as a dump of the stock core partition, for example with `sx -k golden.bin < /dev/ttyUSB0 > /dev/ttyUSB0`.  boot0 checks the uImage's CRCs, erases the golden partition, writes the image, verifies the image, and boots the image.  A transfer of 640 KiB takes about a minute.

## Image

The boot sector image is the `.reset`, `.text`, `.rodata`, and `.data` sections of the ELF, at most 64 KiB.  Offset 0x10 holds an identification block of three little-endian words: `ODP0`, the odp-smol version (`major << 24 | minor << 16 | patch << 8`), and the image length.  The banner prints the version from the identification block, so the version word is the only part of the image that a new version alone changes.
