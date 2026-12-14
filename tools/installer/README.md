# odp-installer

Finds devices on the local network and installs the latest Open Desk Phone release on them: several devices at once, each with its own progress.  The installer recognizes these devices on stock firmware: Digium phones, Poly Edge B10, B20, and B30 phones, and Grandstream HT502, HT503, GXW4004, and GXW4008 ATAs.

```sh
cd tools/installer
cargo run --release
```

The table lists each device found with its address, model, firmware, login, and installation.  Select devices with Space (`a` selects all), and press `i` to install.  Enter shows a device's details, e.g., why the installer cannot install on the device.  The keys are listed at the bottom of the screen.

## Options

| Option | Description |
| --- | --- |
| `--subnet 192.0.2.0/24` | Scan this subnet instead of the local interfaces' subnets. |
| `--address 192.0.2.5` | Probe this device only, or with `--subnet`, also this device.  Give a port or `https://` for a web server on another port, e.g., `192.0.2.5:8080`.  In the TUI, `m` adds an address. |
| `--release v3.3.0` | Install this release instead of the latest. |
| `--firmware FILE` | Install this file instead of a release, one file per model.  `D60=FILE` names the model of a file that the installer cannot read.  For a Poly Edge B, the installer also reads `<X_Y_Z>_EDGE_B_migrate` and `<X_Y_Z>_EDGE_B_loader.zip` of the file's version from the file's directory. |
| `--force` | Install even when a model check fails: the image is for another model than the device, `MODEL=FILE` names another model than the file's, or a Poly Edge B's manufacturing data names another model or none.  Also reinstall a device that runs the image's version already. |
| `--batch` | Print the devices found, without the TUI.  With `--install`, install on each; `--password` (or `ODP_INSTALLER_PASSWORD`) is the password for devices that refuse the default. |
| `--log FILE` | The log file.  The default is `installer.log` in the cache directory. |

## Discovery

The installer scans the IPv4 subnet of each network interface, at most the /22 around the interface's address, and asks each host that answers on TCP port 80 or 443 what it is.

## Passwords

The installer logs in with the device's default password, and asks for a password only when the device refuses it.  Trying the default counts as a failed login on a device with another password.

A stock Grandstream ATA's login ends any browser session open on the ATA, so the installer logs in to the ATA only to install.  The default password is `admin`; the user password does not work, since installing needs the admin password.

## Stock Poly Edge B

The web server of a Poly Edge B on its stock firmware logs in with HTTP Digest as `admin`, whose password is `admin` by default.  The installer lists the phone by the model name in the login challenge, and shows the firmware version and MAC address from the status page once the login works.  After five refused logins within a minute, the phone locks the admin account for a minute.

A phone that still has the default password takes no settings change, and serves its form for a new password in place of every settings page.  The installer sets a password of its own while it runs its script on the phone, and restores `admin` after.  The installer keeps its passwords out of the log.  Until it restores `admin`, the installer keeps its admin password in `admin-password.txt`, which only the user can read, in the installation's backup directory (see below).  If an installation stops before then, log in with `admin` or the password in that file, or run the installer again and give the password in that file when the installer asks for one: the installer then puts back the settings it changed.

To run a script on the phone, the installer turns on the phone's XML app pages pushed over HTTP, with a password of its own for the visit, and pushes two pages: the first makes the phone fetch the script, and the second makes it copy and run the script as root.  While the script runs, the phone's web server answers nothing, so the installer waits for the script to end before it puts the settings back.  The phone takes its settings for pushed pages only when its application restarts, so once the work the script started is over, the installer restarts the application with the phone's **Reboot** and checks that the phone refuses pushed pages and takes `admin` again.  The phone sometimes restarts altogether a while after the application does, and whenever the phone goes away, the installer waits for the phone to come back before going on.  The installer skips this restart when the migration below restarts the phone.  When the phone's web server stops answering a pushed page and does not come back within five minutes, the installer asks you to unplug the phone's power and plug the power back in, then pushes the page again.  A phone that refuses the pushed pages gets the same two steps on its two left line keys, and the installer says when to press them.  Until the phone has the old settings for pushed pages and line keys back, the installer keeps them, with its password for pushed pages, in `phone-settings.json` in the installation's backup directory.  While the phone still has the installer's settings, the next installation puts the old settings back, and until then keeps the file in the earliest failed installation's directory.  The script tells the installer that it started over TFTP, which the installer serves on a free UDP port, because the stock firmware's BusyBox has no `wget`.  A firewall on the computer must let the phone fetch from the installer over TCP and UDP.

To install, the script starts Open Desk Phone's migration program, which the installer serves over TFTP.  The program backs up the phone's flash into the installation's backup directory, named for the phone's MAC or IP address and the time, in `opendeskphone-installer/backups` in the user's data directory, e.g., `~/.local/share/opendeskphone-installer/backups/192-0-2-5-1765650000` on Linux, and sets the phone to start Open Desk Phone's recovery system.  The phone restarts into the recovery system, which shows the phone's address on its screen, and the installer installs the firmware through the recovery system at the phone's address.

## Releases

Releases are downloaded from [GitHub](https://github.com/jackrosenthal/opendeskphone/releases) into `opendeskphone-installer` in the user's cache directory, e.g., `~/.cache/opendeskphone-installer` on Linux.  Each download is checked against the size and SHA-256 digest that GitHub states, and each image is read through and checked before it is sent.

## Stock Digium phones

The D40, D45, D50, D60, D62, D65, and D70 take Open Desk Phone through their web interface without a login.  The D60, D62, and D65 name their model only after a login.

A D80 installs only firmware that Digium signed.  The installer uploads a migration kit and starts the kit with a setting in the web interface, which takes the password.  When the phone has not started the kit after three minutes, the installer restarts the phone or, failing that, asks you to power-cycle the phone.

The table warns about a phone that a PBX provisions through DPMA.  Open Desk Phone installs the firmware that the PBX names for the model, stock firmware too.  Remove the PBX's firmware entry for the model, or after the installation, turn on **Ignore DPMA firmware updates** on the **System** page of the phone's web interface.

## Stock Grandstream ATAs

The installer sets **Upgrade Via** on the ATA's **Advanced Settings** page to fetch the firmware from the installer, and restarts the ATA, which fetches and installs the firmware as it starts.  The installer serves the firmware over HTTP on TCP port 8088, or another free port when 8088 is in use, on the interface that reaches the ATA; a firewall on the computer must let the ATA connect.  When the ATA does not fetch the firmware, the installer puts the settings back and uploads the firmware on the ATA's firmware page instead.  Stock ignores an upload while it provisions, for up to about 5 minutes after it starts, so the installer waits that long, and uploads again when the ATA ignores the upload.  If the installation fails while the ATA runs stock firmware, the installer puts the settings back.

Stock installs firmware only once the ATA's WAN port has an address.

Open Desk Phone takes the device MAC address, and the stock WAN port the next one, so DHCP may give the ATA a new address.  The installer finds the ATA by its MAC address.

By default, stock firmware runs the ATA as a router, with web access from the WAN port off.  The installer lists such an ATA, found only by its MAC address, with the steps to turn the access on.

## Privileges

Installing needs no privileges.

## Development

The installer is a workspace of its own, as `tools/phone-models` is: its dependencies stay out of the firmware's `Cargo.lock` and the Nix build.  A device family implements `Family` in `src/family.rs`; `MODELS` in `src/model.rs` maps each model to its release asset.  The tests of the stock Poly Edge B family, `src/edge_b.rs`, run it against `src/mock_phone.rs`, a stand-in for the phone's web server.
