# odp-installer

Finds devices on the local network and installs the latest Open Desk Phone release on them: several devices at once, each with its own progress.

```sh
cd tools/installer
cargo run --release
```

The table lists each device found with its address, model, firmware, login, and installation.  Select devices with Space (`a` selects all), and press `i` to install.  The keys are listed at the bottom of the screen.

## Options

| Option | Description |
| --- | --- |
| `--subnet 192.0.2.0/24` | Scan this subnet instead of the local interfaces' subnets. |
| `--address 192.0.2.5` | Probe this device only, or with `--subnet`, also this device.  Give a port or `https://` for a web server on another port, e.g., `192.0.2.5:8080`.  In the TUI, `m` adds an address. |
| `--release v3.3.0` | Install this release instead of the latest. |
| `--firmware FILE` | Install this file instead of a release, one file per model.  `D60=FILE` names the model of a file that the installer cannot read. |
| `--batch` | Print the devices found, without the TUI.  With `--install`, install on each; `--password` (or `ODP_INSTALLER_PASSWORD`) is the password for devices that refuse the default. |
| `--log FILE` | The log file.  The default is `installer.log` in the cache directory. |

## Discovery

The installer scans the IPv4 subnet of each network interface, at most the /22 around the interface's address, and asks each host that answers on TCP port 80 what it is.

## Passwords

The installer logs in with the device's default password, and asks for a password only when the device refuses it.  Trying the default counts as a failed login on a device with another password.

## Releases

Releases are downloaded from [GitHub](https://github.com/jackrosenthal/opendeskphone/releases) into `opendeskphone-installer` in the user's cache directory, e.g., `~/.cache/opendeskphone-installer` on Linux.  Each download is checked against the size and SHA-256 digest that GitHub states, and each image is read through and checked before it is sent.

## Privileges

For devices that fetch their firmware from the installer, the installer serves the firmware over HTTP on the interface that reaches the device.  A port below 1024 needs root or Administrator, or on Linux, the capability:

```sh
sudo setcap cap_net_bind_service=+ep odp-installer
```

## Development

The installer is a workspace of its own, as `tools/phone-models` is: its dependencies stay out of the firmware's `Cargo.lock` and the Nix build.  A device family implements `Family` in `src/family.rs`; `MODELS` in `src/model.rs` maps each model to its release asset.
