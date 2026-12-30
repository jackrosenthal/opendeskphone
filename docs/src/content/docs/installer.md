---
title: "Installer"
description: Install Open Desk Phone on the phones and ATAs on your network with odp-installer.
---

`odp-installer` finds the devices on your network and installs Open Desk Phone on the ones you choose, several at once.  The installer installs on these devices running stock firmware:

- Digium D40, D45, D50, D60, D62, D65, D70, and D80
- Poly Edge B10, B20, and B30
- Poly VVX 101, 150, 201, 250, 300, 301, 310, 311, 350, 400, 401, 410, 411, 450, 500, and 600 on UC Software 5.9.8
- Yealink T53, T53C, T53W, T54, T54W, T57, and T57W
- Grandstream HT502, HT503, GXW4004, and GXW4008

## Download

Download the installer for your computer from the [latest release](https://github.com/jackrosenthal/opendeskphone/releases/latest), where `<version>` is the release's version, e.g., `3_5_1`:

| Computer | File |
| --- | --- |
| Linux, x86_64 | `<version>_odp-installer_linux-x86_64` |
| Linux, ARM64 | `<version>_odp-installer_linux-aarch64` |
| macOS, Apple silicon | `<version>_odp-installer_macos-aarch64` |
| Windows, x86_64 | `<version>_odp-installer_windows-x86_64.exe` |

On Linux and macOS, make the file executable, then run it in a terminal:

```sh
chmod +x 3_5_1_odp-installer_linux-x86_64
./3_5_1_odp-installer_linux-x86_64
```

On Windows, run the `.exe` file in a terminal.

The installer is not signed.  On macOS, Gatekeeper may refuse to open the file: click **Open Anyway** under **System Settings** > **Privacy & Security**, or run `xattr -d com.apple.quarantine <file>`.  On Windows, SmartScreen may warn about the file: click **More info**, then **Run anyway**.

Run the installer on a computer on the devices' network, as a regular user.  A firewall on the computer must let the devices connect to the installer: the ATAs fetch the firmware over HTTP, on TCP port 8088 or another free port, and the Edge B, VVX, and T5x series fetch files over TCP and UDP.

## Install

![The installer's table: a stock HT502, a stock B10 that needs a password, and a stock D65 with the default password](assets/installer/devices.png)

The installer scans the subnet of each network interface, at most the /22 around the computer's address, and lists the devices found.  To add a device on another subnet, press `m` and enter the device's address.

![The Install window: three devices to install on, and a notice for the Grandstream ATA](assets/installer/confirm.png)

Press Space to select a device, or `a` to select all, then `i`.  Press `y` to install.

![The Password window for the B10](assets/installer/password.png)

The installer logs in with each device's default password, and asks for the password of a device that refuses the default.

![The Install column: the HT502 and D65 installed, and the B10 backing up](assets/installer/progress.png)

The Install column shows each device's progress.  When a device needs you, e.g., to press a line key or to unplug the power and plug the power back in, the line under the table says so while the device's row is selected.  Enter shows a device's details, e.g., why the installer cannot install on the device.

![The Summary window: the HT502, B10, and D65 installed](assets/installer/summary.png)

The summary shows how each installation ended.  Press `q` to quit.

## Edge B series

The admin password of a stock Edge B phone is `admin` by default.  After five refused logins within a minute, the phone locks the admin account for a minute.

The installer backs up the phone's flash to the computer, in `opendeskphone-installer/backups` in the user's data directory, e.g., `~/.local/share/opendeskphone-installer/backups/` on Linux.  The phone then restarts twice: into stock firmware, then into Open Desk Phone's recovery, which fetches the firmware from the installer by TFTP, and shows each step on the screen.  Keep the installer running until the phone starts Open Desk Phone.  When the installer stops before then, the recovery also takes the firmware from a TFTP server at 192.168.0.23: see [Recovery over TFTP](recovery.md#recovery-over-tftp).

The installer changes the phone's settings while it runs a script on the phone, and puts the settings back after.  If an installation stops before then, run the installer again: the installer puts back the settings it changed.  Until the phone has the `admin` password back, the installer's admin password for the phone is in `admin-password.txt` in the installation's backup directory.

## VVX series

The admin password of a stock VVX is `456` by default.  After several refused logins, the phone locks the admin account for a while.

The installer installs from UC Software 5.9.8 only, and lists a phone on another version with a note: put 5.9.8 on the phone first, e.g., from its **Software Upgrade** page, then run the installer again.

The installer backs up the phone to the computer, in `opendeskphone-installer/backups` in the user's data directory, as for the Edge B series.  The phone then restarts into Open Desk Phone's recovery, which downloads the firmware from the installer, installs the firmware, and shows the progress on the screen.  Keep the installer running and the phone powered until the phone restarts.  When the recovery cannot reach the installer, install the package with [recovery over TFTP](recovery.md#recovery-over-tftp).

To start the migration, the installer changes two settings of the phone, and puts them back unless the phone leaves its stock firmware.  After a failed migration, the phone's web interface may not come back until you unplug the phone's power and plug the power back in: the installer says so, then puts the settings back.  If an installation stops before then, run the installer again.

## Yealink T5x series

On stock 96.84, 96.85.0.5, and 96.86.0.5, the installer logs in with the password `admin` by default, and uploads `<version>_T5X_firmware.rom` as the phone's web interface does.  On stock 96.86.0.20 and later, Yealink's boot loader starts only systems that Yealink signed, so the installer needs no password there: it starts the installation through the phone's auto provisioning, which is on by default, and UDP port 5059 on the phone has to be open to the installer.

The installer backs up Yealink's boot loader to the computer, in `opendeskphone-installer/backups` in the user's data directory, then puts Open Desk Phone's boot loader in front of Yealink's and the firmware into the phone's other bank.  The phone restarts into Open Desk Phone, and back into stock firmware when Open Desk Phone does not come up within five minutes: run the installer again in that case.

## Digium D series

The D80 installs only firmware that Digium signed, so the installer starts a migration kit on the D80.  When the D80 has not started the kit after three minutes, the installer restarts the phone, or failing that, asks you to unplug the phone's power and plug the power back in.

The table warns about a phone that a PBX provisions through DPMA.  The phone installs the firmware that the PBX names for the model, stock firmware too.  Remove the PBX's firmware entry for the model, or after the installation, turn on **Ignore DPMA firmware updates** on the **System** page of the phone's web interface.

## Grandstream ATAs

- Stock firmware installs firmware only once the ATA's WAN port has an address.
- By default, stock firmware runs the ATA as a router, with web access from the WAN port off.  The installer lists such an ATA, found only by the ATA's MAC address, with the steps to turn web access on.
- Open Desk Phone takes the MAC address of the WAN port, one above the device MAC address on the stock status page.  Versions before 3.5.1 take the device MAC address, so after an update from one of them, DHCP may give the ATA a new address, and `mac` in the DPMA server's configuration needs the new MAC address.  The installer finds the ATA by either MAC address.

## Options

| Option | Description |
| --- | --- |
| `--subnet 192.0.2.0/24` | Scan this subnet instead of the local interfaces' subnets. |
| `--address 192.0.2.5` | Probe this device only, or with `--subnet`, also this device.  Give a port or `https://` for a web server on another port, e.g., `192.0.2.5:8080`. |
| `--release v3.3.0` | Install this release instead of the latest. |
| `--firmware FILE` | Install this file instead of a release, one file per model.  `D60=FILE` names the model of a file that the installer cannot read. |
| `--force` | Install even when a model check fails, and reinstall a device that runs the image's version already. |
| `--batch` | Print the devices found, without the table.  With `--install`, install on each; `--password` (or `ODP_INSTALLER_PASSWORD`) is the password for devices that refuse the default. |
| `--log FILE` | The log file.  The default is `installer.log` in the cache directory. |

The installer downloads releases into `opendeskphone-installer` in the user's cache directory, e.g., `~/.cache/opendeskphone-installer` on Linux, and checks each download against the size and SHA-256 digest that GitHub states.
