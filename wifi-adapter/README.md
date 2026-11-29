# Wi-Fi adapter

Firmware for an ESP32-C3 that gives the D40, D45, D50, D60, D62, D65, and D70 Wi-Fi.  The phone carries Ethernet frames to the adapter over the serial port of its EHS header, and the adapter's Wi-Fi station sends them on.  The phone's side is `crates/opendeskphone-net/src/espwifi.rs`, and the link protocol both sides use is `crates/opendeskphone-espwifi`.

## Wiring

The phone link is UART1 of the ESP32-C3.  The EHS header's pins are in the Dev Guide's [SSH and serial console](../docs/src/content/docs/dev-guide/ssh-and-serial-console.md#wiring).

| ESP32-C3 | EHS header |
| --- | --- |
| GPIO7 (UART1 TX) | Pin 5, phone RX |
| GPIO6 (UART1 RX) | Pin 2, phone TX |
| GND | Pin 1 or 6, ground |
| 3V3 | Pin 4, 3.3 V supply from the phone |

The link stays off GPIO21 and GPIO20, the pins marked TX and RX on most boards.  The boot ROM and the second-stage bootloader print their logs on GPIO21 at every reset, and the phone's bootloader reads the EHS header's serial port: a `u` there stops the phone from starting.  For the same reason, the firmware stays silent from the phone's bootloader's first words until boot2 skips its download prompt.  The board's USB port, the chip's USB-Serial-JTAG, stays free for flashing and logs.

## Building

```sh
nix build .#wifi-adapter
```

The result holds:

| File | What |
| --- | --- |
| `opendeskphone-wifi-adapter.elf` | The firmware: phone link on UART1, logs on USB-Serial-JTAG |
| `opendeskphone-wifi-adapter-usb.elf` | Phone link on USB-Serial-JTAG, logs on UART0 (GPIO21) |
| `opendeskphone-wifi-adapter.bin` | The app image of the first, which the phones carry |
| `opendeskphone-wifi-adapter-flash.bin` | The first as a whole flash image from offset 0, which releases carry as `wifi-adapter-esp32c3.bin` |
| `partitions.csv` | The partition table |

The USB build is for testing the phone's side on a workstation, with the board on USB in place of a phone's serial port.

With cargo, in this directory, from `nix develop`:

```sh
cargo build --release
cargo build --release --no-default-features --features link-usb
```

## Flash layout

The flash of a 4 MiB board has two app slots, so that the firmware can write the slot that is not running:

| Partition | Offset | Size |
| --- | --- | --- |
| `nvs` | `0x9000` | 16 KiB |
| `otadata` | `0xd000` | 8 KiB: which slot boots |
| `phy_init` | `0xf000` | 4 KiB |
| `ota_0` | `0x10000` | 1984 KiB |
| `ota_1` | `0x200000` | 1984 KiB |

A board flashed before this layout has one app slot, and must be flashed over USB once more before the phone can update the board.

## Flashing

With the board on USB:

```sh
espflash flash --monitor --partition-table result/partitions.csv --erase-parts otadata \
    result/opendeskphone-wifi-adapter.elf
```

Erasing `otadata` makes the board start the image just flashed, which goes to `ota_0`, whichever slot ran before.  `cargo run --release` in this directory does the same with a local build.

The flash image does the same without the ELF image or the partition table:

```sh
espflash write-bin 0x0 result/opendeskphone-wifi-adapter-flash.bin
```

## Updates from the phone

After that first flash, the phone keeps the adapter up to date.  The root file system of the D40 thru D70 carries the app image of this firmware, as `/lib/firmware/opendeskphone/wifi-adapter-esp32c3.bin`.  When the adapter's hello names another build than that image, the phone sends the image before starting Wi-Fi, or once a call ends.  The adapter writes the image to the slot not running, checks the image's SHA-256, and restarts into the image.

The new firmware keeps the slot once a session with the phone starts.  If the new firmware restarts before that, or has no session within a minute, the firmware marks the slot aborted and restarts, and the bootloader starts the slot from before.  ESP-IDF's bootloader does this when built with app rollback, but the bootloader espflash flashes is built without app rollback, so the firmware does this in `src/update.rs`.  A transfer cut off partway, or an image with the wrong hash, leaves the running slot unchanged.

The phone tries each adapter three times while `dphone` runs, and not again after the adapter came back from an installed update with the old build.

## Testing on a workstation

Flash the USB build, with the options above, then run the phone's side against the board:

```sh
cargo run --example esp_probe -p opendeskphone-net -- \
    --tty /dev/ttyACM0 --ssid-file ssid.txt < passphrase.txt
```

The example runs the network manager in a user and network namespace of its own, so the workstation's interfaces and routes stay as they are.  The example scans, joins the network, takes an address over DHCP, and pings the gateway.  Other programs, e.g., `iperf3`, join its namespace with the `nsenter` command the example prints.

## Protocol

Frames are COBS-encoded between zero bytes, and each carries a CRC-32.  A frame is a channel, a kind, a sequence number, a credit limit, and the payload.  The protocol and the adapter's side of it (`opendeskphone_espwifi::adapter`) are `no_std` and know nothing of the chip, so a firmware for another ESP32, e.g., one built on ESP-IDF, can reuse them.

| Channel | Carries |
| --- | --- |
| 0, link | Hellos, rate changes, and credits |
| 1, Wi-Fi | The station's commands, scan results, and state |
| 2, Ethernet | Ethernet frames up to 1514 bytes |
| 3, HCI | Reserved for a future Bluetooth controller |
| 4, update | A new firmware image, and the adapter's answers |

- **Discovery.**  Without a session, the adapter sends a hello at 115200 baud every 250 ms.  The hello's payload starts with a six-byte magic that no UTF-8 text contains, followed by the protocol version, the capabilities, the station's MAC address, the adapter's highest rate, a boot ID, and the firmware's build: the chip, the version, and the SHA-256 of the ELF image, which espflash writes into the app descriptor.  The first firmware's hello ends before the build; the phone reads either.  The phone sends nothing until the phone has seen a hello (`find_hello`), then answers with the phone's hello, which names the capabilities the phone uses, to start the session.
- **Capabilities.**  A bit field: Wi-Fi, firmware updates, and a reserved bit for Bluetooth HCI.  Each side uses only what both name.
- **Rate.**  The phone asks for a higher rate, the adapter acknowledges at the old rate, and both change.  Without a valid frame at the new rate within a second, both return to the old rate, and the phone tries a slower one.  The USB build reports no rate.
- **Credits.**  The port has no RTS/CTS, so flow control is in the protocol, and each channel but the link has credits of its own.  A side numbers its frames of a channel and sends one only while its number is below the receiver's last limit for that channel: the next number the receiver expects plus its free buffers.  A lost frame cannot hold a credit, because the next frame, or the sender's next credit frame, moves the expected number past it.  A full Ethernet channel leaves the other channels their credits, and each side sends frames of the other channels first, so that they wait for one Ethernet frame on the wire at most.
- **Unknown frames.**  Each side counts and ignores a frame of a channel or kind it does not know, and keeps the session.
- **Liveness.**  In a session, each side sends a frame at least every 250 ms, and ends the session after 1.5 s without a valid frame.  The adapter then returns to 115200 baud, leaves the network, and announces itself again.  A hello from the adapter during a session means the adapter has reset.
- **Station.**  The phone sends scans, joins (SSID, open or WPA2-Personal, passphrase, hidden, and optionally the access point), and leaves, each with an ID.  The adapter answers scans with one result per access point, and sends its state at every change and at least once a second: the last command and scan acted on, and whether it is disconnected, connecting, or connected.  The phone resends a command until the state shows its ID, so a lost frame costs a second and a half.  A failed join's reason tells a wrong passphrase from a network not found.

- **Update.**  The phone sends a begin with the image's size and SHA-256, the image in frames of 1 KiB, each at the offset the adapter has reached, and an end.  The adapter has one credit on this channel, so that no frame is on the wire while a flash write stops the adapter's CPU.  The adapter answers the begin, the end, and any frame at another offset with the adapter's state and the offset reached, from which the phone sends again.  The end's answer is installed, or failed with the reason.

Power save stays off, so that frames to the phone are not held for a beacon interval during a call.
