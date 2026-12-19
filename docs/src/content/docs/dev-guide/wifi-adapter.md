---
title: "Wi-Fi adapter"
---

`wifi-adapter` is the firmware of the [Wi-Fi adapter](../wifi.md#build-a-wi-fi-adapter) for the D40, D45, D50, D60, D62, D65, and D70: an ESP32-C3 on the EHS header.  The phone carries Ethernet frames to the adapter over the header's serial port, and the adapter's Wi-Fi station sends them on.  The phone's side is `crates/opendeskphone-net/src/espwifi.rs`.  Both sides speak the link protocol of `crates/opendeskphone-espwifi`, which the crate's documentation describes (`cargo doc -p opendeskphone-espwifi --open`).  The protocol and the adapter's side of it (`opendeskphone_espwifi::adapter`) are `no_std` and independent of the chip, so firmware for another ESP32, e.g., one built on ESP-IDF, can reuse them.

## Wiring

The phone link is UART1 of the ESP32-C3: GPIO7 (TX) to pin 5 of the EHS header, phone RX, and GPIO6 (RX) to pin 2, phone TX.  See [Connecting to the EHS port](../wifi.md#2-connecting-to-the-ehs-port) for the whole wiring, and [Wiring](ssh-and-serial-console.md#wiring) for the header's pins.

The link stays off GPIO21 and GPIO20, the pins marked TX and RX on most boards.  The boot ROM and the second-stage bootloader print their logs on GPIO21 at every reset, and the phone's bootloader reads the EHS header's serial port: a `u` there stops the phone from starting.  For the same reason, the firmware stays silent from the phone's bootloader's first words until boot2 skips its download prompt.  The board's USB port, the chip's USB-Serial-JTAG, stays free for flashing and logs.

## Build

```sh
nix build .#wifi-adapter
```

| File | Contents |
| --- | --- |
| `opendeskphone-wifi-adapter.elf` | The firmware: the phone link on UART1, and logs on USB-Serial-JTAG |
| `opendeskphone-wifi-adapter-usb.elf` | The phone link on USB-Serial-JTAG, and logs on UART0 (GPIO21) |
| `opendeskphone-wifi-adapter.bin` | The app image of the first, which the phones carry |
| `opendeskphone-wifi-adapter-flash.bin` | The first as a whole flash image from offset 0, which releases carry as `wifi-adapter-esp32c3.bin` |
| `partitions.csv` | The partition table |

The USB build tests the phone's side on a workstation, with the board on USB in place of a phone's serial port.

With cargo, in `wifi-adapter/`, from `nix develop`:

```sh
cargo build --release
cargo build --release --no-default-features --features link-usb
```

The flash of a 4 MiB board has two app slots, so that the firmware can write the slot that is not running:

| Partition | Offset | Size |
| --- | --- | --- |
| `nvs` | `0x9000` | 16 KiB |
| `otadata` | `0xd000` | 8 KiB: which slot boots |
| `phy_init` | `0xf000` | 4 KiB |
| `ota_0` | `0x10000` | 1984 KiB |
| `ota_1` | `0x200000` | 1984 KiB |

## Flashing

With the board on USB:

```sh
espflash flash --monitor --partition-table result/partitions.csv --erase-parts otadata \
    result/opendeskphone-wifi-adapter.elf
```

Erasing `otadata` makes the board start the image just flashed, which goes to `ota_0`, whichever slot ran before.  `cargo run --release` in `wifi-adapter/` does the same with a local build.  The flash image does the same without the ELF image or the partition table:

```sh
espflash write-bin 0x0 result/opendeskphone-wifi-adapter-flash.bin
```

A board flashed before the two slots has one app slot, and must be flashed over USB once more before the phone can update the board.

## Updates from the phone

After the first flash, the phone keeps the adapter up to date.  The root file system of the D40 thru D70 carries the app image of this firmware, as `/lib/firmware/opendeskphone/wifi-adapter-esp32c3.bin`.  When the adapter's hello names another build than that image, the phone sends the image before starting Wi-Fi, or once a call ends.  The adapter writes the image to the slot not running, checks the image's SHA-256, and restarts into the image.

The new firmware keeps the slot once a session with the phone starts.  If the new firmware restarts before that, or has no session within a minute, the firmware marks the slot aborted and restarts, and the bootloader starts the slot from before.  ESP-IDF's bootloader does this when built with app rollback, but the bootloader that espflash flashes is built without app rollback, so the firmware does this in `src/update.rs`.  A transfer cut off partway, or an image with the wrong hash, leaves the running slot unchanged.

The phone tries each adapter three times while `dphone` runs, and not again after the adapter came back from an installed update with the old build.

## Testing on a workstation

Flash the USB build, with the options above, then run the phone's side against the board:

```sh
cargo run --example esp_probe -p opendeskphone-net -- \
    --tty /dev/ttyACM0 --ssid-file ssid.txt < passphrase.txt
```

The example runs the network manager in a user and network namespace of its own, so the workstation's interfaces and routes stay as they are.  The example scans, joins the network, takes an address over DHCP, and pings the gateway.  Other programs, e.g., `iperf3`, join the example's namespace with the `nsenter` command that the example prints.
