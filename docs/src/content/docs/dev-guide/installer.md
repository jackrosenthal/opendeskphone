---
title: "Installer"
---

`odp-installer`, in `tools/installer`, finds stock devices on the network and installs Open Desk Phone on them.  See [Installer](../installer.md) for its use.

```sh
cd tools/installer
cargo run --release
```

The installer is a workspace of its own, as `tools/phone-models` is: its dependencies stay out of the firmware's `Cargo.lock` and the Nix build.

## Code

- A device family implements `Family` in `src/family.rs`: the scan's probe, the login check, and the installation.
- `MODELS` in `src/model.rs` maps each model to its release asset.
- The installer scans each interface's IPv4 subnet, at most the /22 around the interface's address, and asks each host that answers on TCP port 80 or 443 what it is.
- The tests run each family against a stand-in for the device's web server: `src/fake.rs` for the Digium phones, `src/mock_phone.rs` for the stock Edge B series, `src/mock_vvx.rs` for the stock VVX series, `src/mock_yealink.rs` for the stock T5x series, and `src/grandstream/fake.rs` for the ATAs.

## Stock Edge B series

The web server of a stock Edge B phone logs in with HTTP Digest as `admin`.  The installer lists the phone by the model name in the login challenge, and shows the firmware version and MAC address from the status page once the login works.  A phone that still has the default password takes no settings change, and serves its form for a new password in place of every settings page, so the installer sets a password of its own while it runs its script on the phone, and restores `admin` after.  The installer keeps its passwords out of the log.

To run a script on the phone, the installer turns on the phone's XML app pages pushed over HTTP, with a password of its own for the visit, and pushes two pages: the first makes the phone fetch the script, and the second makes it copy and run the script as root.  While the script runs, the phone's web server answers nothing, so the installer waits for the script to end before it puts the settings back.

- The phone takes its settings for pushed pages only when its application restarts, so once the work the script started is over, the installer restarts the application with the phone's **Reboot** and checks that the phone refuses pushed pages and takes `admin` again.  The installer skips this restart when the migration restarts the phone.
- The phone sometimes restarts altogether a while after the application does, and whenever the phone goes away, the installer waits for the phone to come back before going on.
- When the phone's web server stops answering before the script runs, and does not come back within five minutes, the installer asks for the phone's power to be unplugged and plugged back in, then sends its request again.  The installer pushes the page that runs the script again only when the script did not report and the phone answered neither that page nor anything else.  Once the script may run, the installer asks for no power cycle, which could cut short the work the script started.
- A phone that refuses the pushed pages gets the same two steps on its two left line keys, and the installer says when to press them.
- Until the phone has the old settings for pushed pages and line keys back, the installer keeps them, with its password for pushed pages, in `phone-settings.json` in the installation's backup directory.  While the phone still has the installer's settings, the next installation puts the old settings back, and until then keeps the file in the earliest failed installation's directory.
- The script tells the installer that it started over TFTP, which the installer serves on a free UDP port, because the stock firmware's BusyBox has no `wget`.

To install, the script starts the migration program, `odp-edge-b-migrate`, which the installer takes from the firmware package and serves over TFTP.  The program runs twice, with a restart into stock firmware between the runs.  The first run backs up the phone's flash into the installation's backup directory, named for the phone's MAC or IP address and the time, and arms the write of the boot loader's front copy, which the restart makes.  The second run checks the front copy and sets the phone to start Open Desk Phone's [recovery program](edge-b-loader.md#recovery-program), with the phone's address, the installer's TFTP server, and the firmware package's size and SHA-256 in `odp_tftp`.  The recovery program fetches and installs the package, and the installer waits for the new version at the phone's address.

## Stock VVX series

The web server of a stock VVX logs in as `Polycom` with the admin password.  Other Poly phones serve the same login page, so the scan lists the phone without its model, and the login check reads the model, the part number, the UC Software version, and the MAC address from the home page.  The installer starts the migration on UC Software 5.9.8 only, and lists a phone on another version, or a phone that is no VVX, with what to do about it.  After several refused logins, the phone locks the admin account for a while, so the installer tries a password once.

The VVX models share six stock software images, and each image's updater takes a different upgrade image.  The installer builds the upgrade image for the stock software image of the phone, which the part number names, whatever package the installer installs: with `--force`, a package for a model of another stock software image still reaches the phone through the upgrade image of the phone's stock software.  The installer checks that the package is for the phone's model only when installing, and `--force` overrides the check and goes to `odp-vvx-migrate` as `--force` too.

To run a program on the phone, the installer stores a command in the phone's **CPE Username**, a setting that stock uses for TR-069 only, and starts a software upgrade from the installer's HTTP server.  The phone restarts into its updater, which runs the command instead of installing the upgrade.  The command fetches a script over TFTP, which fetches `odp-vvx-migrate`, checks its SHA-1, and starts it, since the stock BusyBox has neither `wget` nor `sha256sum`.

- The program runs once, backs up the phone's flash into the installation's backup directory, and starts the boot loader from RAM, which starts the [recovery program](vvx-loader.md#recovery-program).
- The program may take five minutes from the software upgrade to its first report, and five minutes between reports.
- The recovery program has no DHCP client and no VLAN support.  The migration program therefore saves the phone's address, prefix length, and gateway in the boot state, with the address of the installer's TFTP server and the package's size and SHA-256.  After the package is sent, the installer waits until the phone answers with the new version at the same address (`src/recovery.rs`).
- Once the program is over, the installer's servers stop.  A phone that starts again asks its upgrade server for the image once more, and must not get it.

Unless the phone leaves its stock firmware, the installer puts its settings back: the old CPE Username, the old upgrade server, and no upgrade in wait.  The web interface may not come back on its own, so when it does not answer within 30 seconds, the installer asks for the phone's power to be unplugged and plugged back in, and waits up to five minutes.  The installer keeps no record of these settings across runs: when it gives up, the phone keeps the installer's settings, and the next installation replaces them.

## Stock Grandstream ATAs

A stock ATA's login ends any browser session open on the ATA, so the installer logs in to the ATA only to install.  The installer logs in as admin; the user password cannot install.

The installer sets **Upgrade Via** on the ATA's **Advanced Settings** page to fetch the firmware from the installer, and restarts the ATA, which fetches and installs the firmware as it starts.  The installer serves the firmware over HTTP on TCP port 8088, or another free port when 8088 is in use, on the interface that reaches the ATA.  When the ATA does not fetch the firmware, the installer puts the settings back and uploads the firmware on the ATA's firmware page instead.  Stock firmware ignores an upload while it provisions, for up to about 5 minutes after it starts, so the installer waits that long, and uploads again when the ATA ignores the upload.  If the installation fails while the ATA runs stock firmware, the installer puts the settings back.

## Screenshots

The screenshots of [Installer](../installer.md) are of `odp-installer` installing a release on the stand-ins in `src/demo.rs`: a stock D65, B10, and HT502, and GitHub, each in a separate network namespace on a LAN of documentation addresses.  To take them again, with Nix for [VHS](https://github.com/charmbracelet/vhs) and unprivileged user namespaces:

```sh
docs/screenshots/installer.sh
```
