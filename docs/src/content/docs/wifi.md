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
- A computer with the [Open Desk Phone build setup](dev-guide/building.md#prerequisites), to flash the board

The adapter connects to the phone's EHS port, where a wireless headset's base would normally plug in, so you can't use both at once.

### 1. Flash the board

You only do this once.  After that, the phone keeps the adapter up to date.

Connect the board to the computer over USB, then, in the Open Desk Phone source, run:

```sh
nix build .#wifi-adapter
espflash flash --partition-table result/partitions.csv --erase-parts otadata \
    result/opendeskphone-wifi-adapter.elf
```

If [espflash](https://github.com/esp-rs/espflash) can't connect, hold the board's **BOOT** button, press and release **RESET**, release **BOOT**, and try again.

### 2. Wire the board

The diagram shows the EHS port as you face the port to attach the wires, with the empty position at the top right.

![The EHS header: top row pin 1 ground, pin 2 phone TX, key; bottom row pin 4 3.3 V, pin 5 phone RX, pin 6 ground](assets/dev-guide/ehs-header.svg)

| Board | XIAO ESP32C3 | Phone's EHS port |
| --- | --- | --- |
| GND | GND | Pin 1 or 6 |
| GPIO20 (RX) | D7 | Pin 2 |
| 3V3 | 3V3 | Pin 4 |
| GPIO21 (TX) | D6 | Pin 5 |

If your board came with an antenna, as the XIAO does, snap the antenna onto the board.  Without the antenna, the adapter barely reaches the access point.

The phone powers the board through pin 4.  If the adapter keeps restarting or dropping off Wi-Fi, power the board from USB instead, and leave pin 4 unconnected.

### 3. Plug it in

Connect the board to the phone.  Within a few seconds, **Wi-Fi** shows up under **Settings > Network**.  Then [connect to a network](#connect-to-a-network).

If **Wi-Fi** doesn't show up, check two settings in the web interface: **EHS Port** on the **System** page must be **Headset**, and **EHS headset** on the **Settings** page must be **Auto** or **None**.

## Connect to a network

1. On the phone, go to **Settings > Network > Wi-Fi**.
2. Choose your network, and enter the passphrase.

If an Ethernet cable is plugged in, the phone saves the network, and joins the network once you unplug the cable.

If your network hides its name, choose **Add hidden network** instead.  A phone that starts up with no Ethernet and no saved network opens this screen for you.

You can also add networks on the **Network** page of the web interface, or from your PBX with [`opendeskphone_wifi_network`](open-dpma/opendeskphone-options.md#opendeskphone_wifi_network).

The phone joins open networks and WPA2-Personal networks, the kind with one shared passphrase.  WPA3 and WPA2-Enterprise don't work.

The phone gets an address by DHCP.  To set a static address instead, choose the saved network, then **IP settings**.

## Adapter updates

When a phone update brings new adapter firmware, the phone updates the adapter by itself.  The screen shows a progress bar for about 15 seconds.  If a call is going on, the update waits until the call ends.
