---
title: "Wi-Fi"
description: Use Wi-Fi instead of Ethernet.
---

Open Desk Phone lets you connect your phone over Wi-Fi instead of Ethernet.

The D80 has a built-in Wi-Fi adapter, which Digium never enabled or advertised.  Open Desk Phone enables the adapter, so a D80 needs no extra hardware.

The D40 thru D70 need a [homemade Wi-Fi adapter](#build-a-wi-fi-adapter), built from a few dollars of parts.

## Build a Wi-Fi adapter

You'll need:

- An ESP32-C3 board with 4 MB of flash, e.g., the [Seeed Studio XIAO ESP32C3](https://wiki.seeedstudio.com/XIAO_ESP32C3_Getting_Started/)
- Four jumper wires
- A computer, to flash the board

The adapter connects to the phone's EHS port, where a wireless headset's base would normally plug in, so you can't use both at once.

### 1. Flash the board

1. Download `wifi-adapter-esp32c3.bin` from the [latest release](https://github.com/jackrosenthal/opendeskphone/releases/latest).
2. Connect the board to the computer over USB.
3. Write the file to the board at address `0x0`, with either:
    - Espressif's [browser-based flasher](https://espressif.github.io/esptool-js/), in Chrome or Edge, or
    - [espflash](https://github.com/esp-rs/espflash), from the command line:

      ```sh
      espflash write-bin 0x0 wifi-adapter-esp32c3.bin
      ```

If the computer can't connect to the board, hold the board's **BOOT** button, press and release **RESET**, release **BOOT**, and try again.

### 2. Connecting to the EHS port

![Wiring the XIAO ESP32C3 to the EHS port: GND to pin 1, 3V3 to pin 4, D4 (GPIO6) to pin 2, and D5 (GPIO7) to pin 5](assets/wifi/xiao-wiring.svg)

The diagram shows the board from the top, and the EHS port as you face the port, with the empty position at the top right.

| Board | XIAO ESP32C3 | Phone's EHS port |
| --- | --- | --- |
| GND | GND | Pin 1 or 6 |
| GPIO6 | D4 | Pin 2 |
| 3V3 | 3V3 | Pin 4 |
| GPIO7 | D5 | Pin 5 |

On another board, use GPIO6 and GPIO7, not the pins marked TX and RX.  The chip prints its startup messages on the TX pin, which can keep the phone from starting up.

If your board came with an antenna, as the XIAO does, snap the antenna onto the board.  Without the antenna, the adapter barely reaches the access point.

Within a few seconds of connecting the board, **Wi-Fi** shows up under **Settings > Network**.  Then [connect to a network](#connect-to-a-network).

If **Wi-Fi** doesn't show up and **EHS Port** on the **System** page of the web interface is **Headset**, set **EHS headset** on the **Settings** page to **Auto** or **None**.

## Connect to a network

1. On the phone, go to **Settings > Network > Wi-Fi**.

    ![The Wi-Fi screen, listing the networks found: Office, Office Guest, and Lab 5G](assets/wifi/networks.png)

2. Choose your network, and enter the passphrase.

    ![The passphrase entry for Office, with the characters of key 6 under the field](assets/wifi/passphrase.png)

The phone joins the network, and lists the network under **Saved networks**:

![The Wi-Fi screen, connected to Office, with Office under Saved networks](assets/wifi/connected.png)

If an Ethernet cable is plugged in, the phone saves the network, and joins the network once you unplug the cable.

If your network hides its name, choose **Add hidden network** instead.  A phone that starts up with no Ethernet and no saved network opens this screen for you.

You can also add networks on the **Network** page of the web interface, or from your PBX with [`opendeskphone_wifi_network`](open-dpma/opendeskphone-options.md#opendeskphone_wifi_network).

The phone joins open networks and WPA2-Personal networks.  WPA3 and WPA2-Enterprise don't work.

To give the phone a static IP address on a Wi-Fi network, go to **Settings > Network > Wi-Fi**, choose the network under **Saved networks**, then choose **IP settings**.

![The menu of the saved network Office: Status, Change passphrase, IP settings, and Forget network](assets/wifi/network-menu.png)
