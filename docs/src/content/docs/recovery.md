---
title: "Recovery"
description: Install firmware over TFTP on an Edge B or VVX phone that no longer starts.
---

Phones of the Poly Edge B and Polycom VVX series have a *recovery program*, which the boot loader starts from a separate part of the flash.  The program downloads firmware from a TFTP server on your computer, and installs the firmware without a login.  The phone starts recovery when neither of the phone's two banks holds firmware that starts, or when you hold the speakerphone key while the phone powers up.

An installation keeps the phone's settings.  Phones with Open Desk Phone 3.4.4 or earlier do not have recovery over TFTP.

## Recovery over TFTP

The addresses and the file names are fixed:

| | |
| --- | --- |
| Phone | 192.168.0.100, netmask 255.255.0.0 |
| Computer | 192.168.0.23, netmask 255.255.0.0 |
| Firmware package | `<model>.zip`, e.g., `B10.zip` or `VVX400.zip` |
| Stock firmware file | `<model>.ld`, e.g., `B10.ld` or `VVX400.ld` |

1. Connect the phone's LAN port to the computer's Ethernet port, directly or through a switch.  The PC port does not work during recovery.  Without Power over Ethernet, power the phone with a power adapter.
2. Give the computer's Ethernet port the address 192.168.0.23.  On Linux, where `eth0` is the port:

    ```sh
    sudo ip address add 192.168.0.23/16 dev eth0
    ```

3. Download the model's firmware package, `<version>_<model>_firmware.zip`, from the [latest release](https://github.com/jackrosenthal/opendeskphone/releases/latest), and save the package in an empty directory under the name in the table.  Do not unpack the zip file.
4. Serve the directory over TFTP.  For example, with dnsmasq on Linux:

    ```sh
    chmod -R a+rX /srv/tftp
    sudo dnsmasq --no-daemon --port=0 --enable-tftp --tftp-root=/srv/tftp
    ```

    A firewall on the computer must let the phone connect to UDP port 69 and to the ports that the server answers from.
5. Press the speakerphone key, connect the phone's power, and hold the key until the screen shows **Recovery**, after 3 seconds.

The screen shows the files that the phone asks for, then the progress.  The phone restarts into the new firmware.  While the server or the files are missing, the phone tries again.  When the phone refuses a file, e.g., a file for another model, the screen shows the reason, and the flash stays as before; replace the file on the server, and the phone tries again.

## Return to stock firmware

Serve Poly's `<part number>.sip.ld` file for the phone, e.g., `3111-46157-002.sip.ld`, as `<model>.ld`, and remove `<model>.zip`, which the phone asks for first.  Then follow the steps above.  The return erases the settings.

## When recovery does not start

Recovery needs the boot loader and one of the recovery program's two copies in flash.  Without them, the phone takes firmware only over the serial console: see the boot loader's page for the [Edge B series](dev-guide/edge-b-loader.md#recovery-over-the-console) or the [VVX series](dev-guide/vvx-loader.md#recovery-over-the-console).
