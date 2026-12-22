---
title: "Wi-Fi adapter"
---

`wifi-adapter` is the firmware of the [Wi-Fi adapter](../wifi.md#build-a-wi-fi-adapter): an ESP32-C3 on the EHS header that carries the phone's Ethernet frames over the header's serial port to a Wi-Fi station.  The phone's side is `crates/opendeskphone-net/src/espwifi.rs`, and the link protocol is `crates/opendeskphone-espwifi`, whose protocol and adapter side are `no_std` and independent of the chip, so firmware for another ESP32, e.g., one built on ESP-IDF, can reuse them.

## Wiring

The phone link is UART1, on GPIO7 and GPIO6, not on GPIO21 and GPIO20, the pins marked TX and RX on most boards: the boot ROM and the second-stage bootloader print logs on GPIO21 at every reset, and a `u` on the EHS header's serial port stops the phone from starting.  The board's USB port stays free for flashing and logs.  See [Connecting to the EHS port](../wifi.md#2-connecting-to-the-ehs-port) for the wiring.

## Build

```sh
nix build .#wifi-adapter
```

The `link-usb` build puts the phone link on the board's USB port, for testing the phone's side on a workstation (see [Testing on a workstation](#testing-on-a-workstation)).

## Flashing

With the board on USB:

```sh
espflash flash --monitor --partition-table result/partitions.csv --erase-parts otadata \
    result/opendeskphone-wifi-adapter.elf
```

The image goes to `ota_0`, and erasing `otadata` makes the bootloader start `ota_0`, whichever slot ran before.  `cargo run --release` in `wifi-adapter/` does the same with a local build.  The flash image does the same without the ELF image or the partition table:

```sh
espflash write-bin 0x0 result/opendeskphone-wifi-adapter-flash.bin
```

A board flashed before the firmware had two app slots has one app slot, and must be flashed over USB once more before the phone can update the board.  After that, the phone keeps the adapter up to date.

## Testing on a workstation

Flash the `link-usb` build, `result/opendeskphone-wifi-adapter-usb.elf`, as above, then run the phone's side against the board:

```sh
cargo run --example esp_probe -p opendeskphone-net -- \
    --tty /dev/ttyACM0 --ssid-file ssid.txt < passphrase.txt
```

The example scans, joins the network, takes an address over DHCP, and pings the gateway, in a namespace that leaves the workstation's interfaces and routes as they are.
