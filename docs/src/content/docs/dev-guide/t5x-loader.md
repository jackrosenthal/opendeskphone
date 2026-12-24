---
title: "T5x series' loader"
---

`t5x-boot0` (`boot/t5x-boot0`) is a loader for the Yealink T5x series, for the place of stock's U-Boot in the partition `uboot`.  **No release has the loader yet.**  Open Desk Phone runs under stock's U-Boot, and no installation replaces U-Boot.  `nix build .#boot0-t5x` builds the loader and runs the host tests.

The loader starts the bank that [`userenv` selects](firmware-updates.mdx#yealink-t5x-series), Open Desk Phone's or stock's, and the other bank when the first one does not load.  When neither loads, the loader starts [recovery](#recovery).  Only recovery writes the flash.

## Recovery

*Recovery* installs a `.rom` file from a TFTP server, Open Desk Phone's from a release, or Yealink's for the model.  The loader does all the work, so recovery also helps a phone without any system in flash.

1. Rename the `.rom` file to `<model>.rom`, e.g., `T54W.rom`.  The models are `T53`, `T53W`, `T53C`, `T54`, `T54W`, `T57`, and `T57W`.
2. Connect the phone's Internet jack to the same network as a computer.  Give the computer the address `192.168.0.23` with the netmask `255.255.0.0`, and serve the file with a TFTP server.
3. Unplug the phone's power.  Hold the speakerphone key while you plug the power back in, until the speakerphone key stays lit, about 3 seconds.  Releasing the key earlier starts the phone as usual.
4. Wait until the display shows **Restarting**.  The phone restarts into the new system.

The display shows each step and the last error, e.g., `File not found: T54W.rom`.  The phone takes the address `192.168.0.100`, and asks for the file again until the installation works.  After an error of the flash, e.g., `Flash write failed at block 123`, the display shows **Stopped**, and the phone waits for a power cycle.

The lights of two keys show the progress too:

| Speakerphone key | Mute key | Meaning |
| --- | --- | --- |
| Blinks | Off | Keep holding the key |
| On | Blinks twice a second | Waiting for the network or the TFTP server |
| On | Flickers | Loading the file |
| On | Stays on | The file or the flash is bad.  The loader tries a bad file again after 10 seconds. |

### Installation

Recovery checks the whole file before the first erase: the checksums, the model, the parts, the sizes, and in Yealink's file, the volume table and the presence of the kernel.  A damaged file, or a file for another model, leaves the flash as it is.

The system goes into the selected bank, or into bank A when no copy of `userenv` is readable.  The other bank and `userenv`, with the phone's TLS key, stay as they are.  After an installation of Yealink's firmware, the phone may need a factory reset, since that firmware adds the new version's default settings only after a normal update.  The loader ignores the blocks of the file for other partitions, above all `bootloader`.

A bank is one UBI device.  The loader erases the volume table first and writes the table last, so a power cut leaves a bank that holds the old system, no system, or the new system.  A bank without a system leads to the other bank, and without another system, to recovery.  A restart after a crash of the loader during the writes does the same.  The loader reads each block back, and marks a block as bad after three failed attempts.

### Crates

The loaders share these crates, which run without `std`:

| Crate | Contents |
| --- | --- |
| `boot/tftp` | The addresses, and the download of one file |
| `boot/recovery` | The network, the order of the steps, the messages, and the picture |
| `boot/ubi` | Reading and writing UBI devices |
| `boot/dwmac` | The driver of the Ethernet controller |
