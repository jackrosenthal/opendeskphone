# Wi-Fi adapter

Firmware for an ESP32-C3 that gives the D40, D45, D50, D60, D62, D65, and D70 Wi-Fi.  The phone carries Ethernet frames to the adapter over the serial port of its EHS header, and the adapter's Wi-Fi station sends them on.  The phone's side is `crates/opendeskphone-net/src/espwifi.rs`, and the link protocol both sides use is `crates/opendeskphone-espwifi`.

## Wiring

The phone link is UART1 of the ESP32-C3.  The EHS header's pins are in the Dev Guide's [SSH and serial console](../docs/src/content/docs/dev-guide/ssh-and-serial-console.md#wiring).

| ESP32-C3 | EHS header |
| --- | --- |
| GPIO21 (UART1 TX), marked TX | Pin 5, phone RX |
| GPIO20 (UART1 RX), marked RX | Pin 2, phone TX |
| GND | Pin 1 or 6, ground |
| 3V3 | Pin 4, 3.3 V supply from the phone |

The ESP32-C3 draws up to about 350 mA in short peaks while it transmits.  Power the board from USB instead of pin 4 until the phone's supply is known to carry that.

The boot ROM prints its log on GPIO21 at every reset; the phone ignores it.  The board's USB port, the chip's USB-Serial-JTAG, stays free for flashing and logs.

## Building

```sh
nix build .#wifi-adapter
```

The result holds two ELF images:

| File | Phone link | Logs |
| --- | --- | --- |
| `opendeskphone-wifi-adapter.elf` | UART1 | USB-Serial-JTAG |
| `opendeskphone-wifi-adapter-usb.elf` | USB-Serial-JTAG | UART0 (GPIO21) |

The USB build is for testing the phone's side on a workstation, with the board on USB in place of a phone's serial port.

With cargo, in this directory, from `nix develop`:

```sh
cargo build --release
cargo build --release --no-default-features --features link-usb
```

## Flashing

With the board on USB:

```sh
espflash flash --monitor result/opendeskphone-wifi-adapter.elf
```

`cargo run --release` in this directory builds, flashes, and shows the log.

## Testing on a workstation

Flash the USB build, then run the phone's side against the board:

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

- **Discovery.**  Without a session, the adapter sends a hello at 115200 baud every 250 ms.  The hello's payload starts with a six-byte magic that no UTF-8 text contains, followed by the protocol version, the capabilities, the station's MAC address, the adapter's highest rate, and a boot ID.  The phone sends nothing until it has seen a hello (`find_hello`), then answers with its own hello, which names the capabilities it uses, to start the session.
- **Capabilities.**  A bit field: Wi-Fi, and a reserved bit for Bluetooth HCI.  Each side uses only what both name.
- **Rate.**  The phone asks for a higher rate, the adapter acknowledges at the old rate, and both change.  Without a valid frame at the new rate within a second, both return to the old rate, and the phone tries a slower one.  The USB build reports no rate.
- **Credits.**  The port has no RTS/CTS, so flow control is in the protocol, and each channel but the link has credits of its own.  A side numbers its frames of a channel and sends one only while its number is below the receiver's last limit for that channel: the next number the receiver expects plus its free buffers.  A lost frame cannot hold a credit, because the next frame, or the sender's next credit frame, moves the expected number past it.  A full Ethernet channel leaves the other channels their credits, and each side sends frames of the other channels first, so that they wait for one Ethernet frame on the wire at most.
- **Unknown frames.**  Each side counts and ignores a frame of a channel or kind it does not know, and keeps the session.
- **Liveness.**  In a session, each side sends a frame at least every 250 ms, and ends the session after 1.5 s without a valid frame.  The adapter then returns to 115200 baud, leaves the network, and announces itself again.  A hello from the adapter during a session means the adapter has reset.
- **Station.**  The phone sends scans, joins (SSID, open or WPA2-Personal, passphrase, hidden, and optionally the access point), and leaves, each with an ID.  The adapter answers scans with one result per access point, and sends its state at every change and at least once a second: the last command and scan acted on, and whether it is disconnected, connecting, or connected.  The phone resends a command until the state shows its ID, so a lost frame costs a second and a half.  A failed join's reason tells a wrong passphrase from a network not found.

Power save stays off, so that frames to the phone are not held for a beacon interval during a call.
