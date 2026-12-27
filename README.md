<p align="center">
  <a href="https://opendeskphone.org">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="docs/src/assets/logo-dark.svg">
      <img alt="Open Desk Phone" src="docs/src/assets/logo-light.svg" width="400">
    </picture>
  </a>
</p>

<p align="center">
  <a href="https://opendeskphone.org"><b>opendeskphone.org</b></a>
  &nbsp;·&nbsp;
  <a href="https://opendeskphone.org/#installation">Install</a>
  &nbsp;·&nbsp;
  <a href="https://opendeskphone.org/open-dpma/">Open DPMA</a>
  &nbsp;·&nbsp;
  <a href="https://opendeskphone.org/app-sdk/">App SDK</a>
  &nbsp;·&nbsp;
  <a href="https://opendeskphone.org/dev-guide/">Dev Guide</a>
</p>

<p align="center">
  <img alt="The Digium D40, D50, D60, D65, D70, and D80, the Poly Edge B30, the Polycom VVX 300 and VVX 400, and the Yealink T54W, T57W, T53W, and T53C running Open Desk Phone, at their true relative sizes" src=".github/readme/phones.webp">
</p>

<p align="center">
  <img alt="The HT502 and GXW4008 running Open Desk Phone, at their true relative sizes" src=".github/readme/atas.webp" width="48%">
</p>

Open Desk Phone is open-source firmware that replaces the stock firmware of desk phones and analog telephone adapters (ATAs):

| Family | Models | Installation |
| --- | --- | --- |
| Digium D series desk phones | D40, D45, D50, D60, D62, D65, D70, and D80 | [Installer](#install), or a [firmware update](#digium-d-series) |
| Poly Edge B series desk phones | B10, B20, and B30 | [Installer](#install) |
| Polycom VVX series desk phones | VVX 101, 150, 201, 250, 300, 301, 310, 311, 350, 400, 401, 410, 411, 450, 500, and 600 | [Installer](#install) |
| Yealink T5x series desk phones | T53, T53C, T53W, T54, T54W, T57, and T57W | [Installer](#install), or a [firmware update](#yealink-t5x-series) |
| Grandstream ATAs | HT502, HT503, GXW4004, and GXW4008 | [Installer](#install), or a [firmware update](#atas) |

Open Desk Phone is not affiliated with or endorsed by Digium, Sangoma, Poly, Polycom, Yealink, or Grandstream.

On Asterisk, phones can be provisioned over DPMA.  Open Desk Phone includes an [open-source DPMA re-write](#open-dpma) in this repository.  Without DPMA provisioning, Open Desk Phone can work like a standard SIP phone, with accounts added in the web interface.

## Install

Download the installer for your computer from [Releases](https://github.com/jackrosenthal/opendeskphone/releases), e.g., `3_5_0_odp-installer_linux-x86_64`, and run it on a computer on the devices' network.  The installer finds the devices, and installs Open Desk Phone on the ones you select.  See [Installer](https://opendeskphone.org/installer/).

<p align="center">
  <img alt="The installer's table: a stock HT502, a stock B10 that needs a password, and a stock D65 with the default password" src="docs/src/content/docs/assets/installer/devices.png">
</p>

### Digium D series

Put the `.eff` file for each phone model from [Releases](https://github.com/jackrosenthal/opendeskphone/releases) where phones download firmware (`file_url_prefix`), and add a firmware entry for each model to the DPMA server's configuration.  With [Open DPMA](#open-dpma), in `open_dpma.txtpb`:

```txt
firmware {
  name: "fw-d65"
  firmware { model: "D65" version: "3_0_0" url: "3_0_0_D65_firmware.eff" }
}

phone {
  name: "phone101"
  # ...the phone's existing fields...
  firmware: "fw-d65"
}
```

```sh
asterisk -rx 'module reload'
asterisk -rx 'digium_phones reconfigure all'
```

Phones install Open Desk Phone when they fetch the new configuration.  A D80 on stock firmware installs Open Desk Phone only from [Open DPMA](#open-dpma), which must reach the phone's web server on TCP port 80, or with the installer.

### Poly Edge B series

The Edge B series installs Open Desk Phone only with the installer, which downloads `<version>_<model>_firmware.zip` for the model, e.g., `3_5_0_B10_firmware.zip`.  See [Edge B series installation](https://opendeskphone.org/#edge-b-series-installation).

To go back to stock firmware, upload Poly's firmware file for the model on the **System** page of the phone's web interface.

### Polycom VVX series

The VVX series installs Open Desk Phone only with the installer, which downloads `<version>_<model>_firmware.zip` for the model, e.g., `<version>_VVX400_firmware.zip`.  See [VVX series installation](https://opendeskphone.org/#vvx-series-installation).

A VVX cannot go back to stock firmware from Open Desk Phone.  The installer keeps a backup of the phone's boot flash and stock data on the computer.

### Yealink T5x series

Download `<version>_T5X_firmware.rom`, one file for every model, from [Releases](https://github.com/jackrosenthal/opendeskphone/releases), and upload the file under **Settings** > **Upgrade** in the stock web interface on stock versions 96.84 thru 96.86.0.5.  On stock 96.86.0.20 and later, whose boot loader starts only systems that Yealink signed, the [installer](https://opendeskphone.org/#installation) installs without a password, and puts Open Desk Phone's boot loader in front of Yealink's.  See [T5x series installation](https://opendeskphone.org/#t5x-series-installation) for the details.

To go back to stock firmware, upload Yealink's `.rom` file for the model on the **System** page of the phone's web interface.

### ATAs

Download `<model>fw.bin` for the ATA's model, e.g., `ht502fw.bin`, from [Releases](https://github.com/jackrosenthal/opendeskphone/releases), and put the file on a web server.  In the stock web interface, at `192.168.2.1` on the LAN port, open **Advanced Settings**, set **Upgrade Via** to HTTP and **Firmware Server Path** to the file's server and directory, then select **Update** and **Reboot**.

To provision ATAs, use [Open DPMA](#open-dpma); the original DPMA module does not serve ATAs.  Add a phone object with the ATA's MAC address to `open_dpma.txtpb`:

```txt
firmware {
  name: "fw-ht502"
  firmware { model: "HT502" version: "3.5.0" url: "ht502fw.bin" }
}

phone {
  name: "lobby-ata"
  mac: "000b82000001"
  line: "2001"
  line: "2002"
  firmware: "fw-ht502"
}
```

To go back to stock firmware, upload Grandstream's firmware file for the model on the **System** page of the ATA's web interface.  See [ATA installation](https://opendeskphone.org/#ata-installation) for the details.

## Open DPMA

Open DPMA is a drop-in replacement, written in Rust, for Digium's closed-source DPMA module, with fixes for several bugs and security issues.  Open DPMA supports Asterisk 22, 23, and 24, and registers the same CLI commands and AMI actions.  Phones on stock firmware and phones on Open Desk Phone both work with Open DPMA.

While Open DPMA is compatible with the old `res_digium_phone.conf`, for drop-in replacement over an existing DPMA installation, [`open_dpma.txtpb`](https://opendeskphone.org/open-dpma/configuration/) is the recommended configuration format.

To switch from Digium's module, download Open DPMA for your Asterisk version and architecture:

| | x86_64 | aarch64 |
|---|---|---|
| Asterisk 22 | [res_open_dpma-asterisk22-x86_64.so](https://github.com/jackrosenthal/opendeskphone/releases/latest/download/res_open_dpma-asterisk22-x86_64.so) | [res_open_dpma-asterisk22-aarch64.so](https://github.com/jackrosenthal/opendeskphone/releases/latest/download/res_open_dpma-asterisk22-aarch64.so) |
| Asterisk 23 | [res_open_dpma-asterisk23-x86_64.so](https://github.com/jackrosenthal/opendeskphone/releases/latest/download/res_open_dpma-asterisk23-x86_64.so) | [res_open_dpma-asterisk23-aarch64.so](https://github.com/jackrosenthal/opendeskphone/releases/latest/download/res_open_dpma-asterisk23-aarch64.so) |
| Asterisk 24 | [res_open_dpma-asterisk24-x86_64.so](https://github.com/jackrosenthal/opendeskphone/releases/latest/download/res_open_dpma-asterisk24-x86_64.so) | [res_open_dpma-asterisk24-aarch64.so](https://github.com/jackrosenthal/opendeskphone/releases/latest/download/res_open_dpma-asterisk24-aarch64.so) |

Then, replace Digium's module and restart Asterisk:

```sh
cp res_open_dpma-asterisk*.so /usr/lib/asterisk/modules/res_open_dpma.so
cd /usr/lib/asterisk/modules
rm res_digium_phone.so res_pjsip_endpoint_identifier_dpma.so res_pjsip_dialog_info_digium_body_supplement.so
systemctl restart asterisk
```

## Web interface

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset=".github/readme/web-dashboard-dark.webp">
    <img alt="The dashboard: accounts, calls, network, and provisioning" src=".github/readme/web-dashboard-light.webp" width="400">
  </picture>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset=".github/readme/web-screen-dark.webp">
    <img alt="The Screen page: the phone's display and keys, mirrored" src=".github/readme/web-screen-light.webp" width="400">
  </picture>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset=".github/readme/web-calls-dark.webp">
    <img alt="The Calls page: dialing, paging, and an active call" src=".github/readme/web-calls-light.webp" width="400">
  </picture>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset=".github/readme/web-apps-dark.webp">
    <img alt="The Apps page: the installed apps" src=".github/readme/web-apps-light.webp" width="400">
  </picture>
</p>

Open Desk Phone includes a web interface in the firmware which manages calls, Bluetooth headsets (D65, D80, VVX 600, and T5x series), alarms, apps, and firmware, and can mirror the phone screen, with keys you can click to operate the phone.

## Apps

<p align="center">
  <img alt="Contacts: six contacts with presence" src="docs/src/content/docs/assets/app-sdk/examples/contacts.webp" width="260">
  <img alt="Voicemail: the inbox" src="docs/src/content/docs/assets/app-sdk/examples/voicemail.webp" width="260">
  <img alt="Parking: three parked calls" src="docs/src/content/docs/assets/app-sdk/examples/parking.webp" width="260">
  <img alt="Light Up: a puzzle with one bulb placed" src="docs/src/content/docs/assets/app-sdk/examples/lightup.webp" width="260">
  <img alt="Box Pusher: level 1" src="docs/src/content/docs/assets/app-sdk/examples/boxpusher.webp" width="260">
  <img alt="Calendar: a month with today marked" src="docs/src/content/docs/assets/app-sdk/examples/calendar.webp" width="260">
</p>

Open Desk Phone supports [WASM-based applications](https://opendeskphone.org/app-sdk/).  Several examples are included in this repository under [`apps/`](apps/).  With Open DPMA, apps can keep data on the PBX that every phone shares.

## Development

See the [Dev Guide](https://opendeskphone.org/dev-guide/) to build Open Desk Phone from source.
