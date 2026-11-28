---
title: "Wi-Fi adapter"
description: Wi-Fi for the D40, D45, D50, D60, D62, D65, and D70 through an ESP32-C3 board on the EHS port.
---

The Wi-Fi adapter is an ESP32-C3 board wired to a phone's EHS port.  The adapter gives the D40, D45, D50, D60, D62, D65, and D70 a Wi-Fi connection.  The adapter runs firmware from this repository; the README in the firmware's directory explains how to flash the adapter the first time, and the phone [updates the adapter](#firmware-updates) after that.

A phone with the adapter uses Wi-Fi the way the D80 does: the phone uses Wi-Fi only while its LAN port has no link, and goes back to Ethernet when a cable is plugged in.  Wi-Fi networks are saved on the phone, under **Settings**, **Network**, **Wi-Fi**, or on the **Network** page of the web interface, or are provisioned with [`opendeskphone_wifi_network`](open-dpma/opendeskphone-options.md#opendeskphone_wifi_network).  On a D65, the phone uses the adapter in place of the built-in Wi-Fi.

## Wiring

The adapter takes the phone's EHS port, so a phone with the adapter cannot have an EHS headset adapter or a serial console at the same time.  The EHS header has two rows of three positions on a 1 mm pitch; see [Wiring](dev-guide/ssh-and-serial-console.md#wiring) for the header as seen when attaching a cable.

![The EHS header: top row pin 1 ground, pin 2 phone TX, key; bottom row pin 4 3.3 V, pin 5 phone RX, pin 6 ground](assets/dev-guide/ehs-header.svg)

| ESP32-C3 | EHS pin | Function |
| --- | --- | --- |
| GND | 1 or 6 | Ground |
| GPIO20, marked RX | 2 | Phone TX to the adapter |
| 3V3 | 4 | 3.3 V supply from the phone (see [Power](#power)) |
| GPIO21, marked TX | 5 | Adapter to phone RX |

Both sides use 3.3 V logic, so the pins connect directly.  GPIO20 and GPIO21 are the pins most ESP32-C3 boards mark RX and TX.  The chip's boot ROM prints a few lines on GPIO21 at every reset, which the phone ignores.

### Power

While the adapter transmits, an ESP32-C3 draws about 300 to 350 mA in bursts.  How much current pin 4 of the EHS header can supply is not known.  If the adapter resets or drops off the network while transmitting, power the adapter from an external 3.3 V supply instead of pin 4, and connect the supply's ground to the phone's ground.

## Plug it in

1. Check that the serial console is off, and that the EHS headset setting is **Auto**, the default, or **None**.  In the web interface, the EHS headset setting is on the **Settings** page, and the serial console is under **EHS Port** on the **System** page.
2. Plug the adapter in.  The phone recognizes the adapter within a few seconds, and **Wi-Fi** appears in the **Network** menu.
3. Add a network under **Wi-Fi**, or provision one.

When the adapter is unplugged, the phone goes back to looking for a headset adapter on the EHS port, so an EHS headset adapter or the Wi-Fi adapter can be plugged in next.  With the EHS headset setting on **Plantronics** or **Jabra**, the phone does not look for the Wi-Fi adapter.

## Firmware updates

The phone keeps the adapter's firmware up to date.  Each firmware image of the phone carries the adapter firmware built with the phone's firmware.  When the phone finds an adapter that runs other firmware, the phone installs the phone's copy over the EHS port.  A phone that is in a call waits until the call ends.

While the update runs, the screen shows **Updating Wi-Fi adapter firmware...** with a progress bar, and the keys do nothing.  An incoming call still shows over the notice.  The update takes less than a minute, and then the adapter restarts and joins Wi-Fi again.

If the update fails, the phone shows a notice that names the cause, and the adapter keeps the old firmware.  An adapter that resets partway through an update, or that cannot start the new firmware, goes back to the firmware from before the update.

An adapter flashed before the phone could update adapters needs one more flash over USB, as the README in the firmware's directory explains.  After that flash, the phone updates the adapter.
