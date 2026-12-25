---
title: "Open Desk Phone settings"
---

These settings in the [`config`](configuration.md#settings) of a phone configure features that only Open Desk Phone has.  Stock firmware ignores the settings, so one phone object serves a phone before and after a firmware change.  For example:

```txt title="open_dpma.txtpb"
phone {
  name: "phone101"
  mac: "000fd3000001"
  line: "101"
  config {
    access {
      ssh_enabled: true
      ssh_keys { items { key: "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa alice@laptop" } }
    }
    display { theme: "deep-sea" }
    apps { items { id: "boxpusher" disabled: true } }
  }
  locked: "access.ssh_enabled"
}
```

- **A setting in `config`** is the phone's value until the user sets another on the phone.  To keep the server's value, add the setting's path to [`locked`](configuration.md#settings).
- **An omitted setting** has the value set on the phone, or else the default listed below.
- **An invalid value** is left out, and the module logs an error.

## Remote access

### `access.ssh_enabled` {#ssh_enabled}

Turns the phone's SSH server on or off.

- **Value:** `true` or `false`.
- **Default:** `false`.

The SSH server gives a root shell and accepts public keys only.  Nobody can log in until the phone has a key, from [`access.ssh_keys`](#ssh_keys) or added on the phone.

### `access.ssh_keys` {#ssh_keys}

The SSH public keys that may log in to the phone.

- **Value:** `items { key: "..." }` for each key, in `authorized_keys` format, `<type> <base64 key> [comment]`, e.g., `ssh-ed25519 AAAA... alice@laptop`.  The type must begin with `ssh-`, `ecdsa-sha2-`, or `sk-`.  A key with `authorized_keys` options, e.g., `command="..."`, or longer than 8192 bytes is rejected.
- **Default:** no keys.

The phone accepts these keys in addition to keys added on the phone, and drops a removed key at the next configuration fetch.

### `access.serial_console` {#serial_console}

Makes the serial port on the EHS connector a console.

- **Value:** `true` or `false`.
- **Default:** `false`.

The console and an electronic hook switch (EHS) headset adapter share the port.  With the console on, the phone cannot use an EHS adapter, and `audio.ehs` has no effect.

### `access.metrics_enabled` {#metrics_enabled}

Turns the phone's Prometheus endpoint, `GET /metrics`, on or off.

- **Value:** `true` or `false`.
- **Default:** `true`.

The endpoint requires no login and does not depend on `access.web_ui_enabled`.  Set `metrics_enabled: false` to keep the metrics unreadable from the phones' network.

### `access.mcp_enabled` {#mcp_enabled}

Turns the phone's [MCP server](../mcp.md) on or off.  An MCP (Model Context Protocol) client, e.g., an AI assistant, reads and changes alarms and phone settings through the server at `/mcp`.

- **Value:** `true` or `false`.
- **Default:** `false`.

The server does not depend on `access.web_ui_enabled`.  Set [`access.mcp_password`](#mcp_password) in the same `config`: without a password, the server accepts every client that reaches the phone.

### `access.mcp_password` {#mcp_password}

The password an MCP client sends to the phone's MCP server, as `Authorization: Bearer <password>`.

- **Value:** text of at most 128 bytes, without control characters.  An empty value is the same as omitting the setting.
- **Default:** no password.

An invalid value turns the MCP server off: the module sends `mcp_enabled: false` and logs an error.

Example:

```txt
config {
  access { mcp_enabled: true mcp_password: "correct-horse-battery-staple" }
}
locked: "access.mcp_enabled"
locked: "access.mcp_password"
```

## Network address

### `network.static_ipv4` {#static_ipv4}

The phone's static IPv4 address, which the phone uses with `network.dhcp: false`.

| Field | Value |
| --- | --- |
| `address` | Required.  An IPv4 host address: not the network or broadcast address of the prefix, and not a loopback, multicast, or reserved address. |
| `prefix_length` | Required.  1 to 30. |
| `gateway` | The default gateway.  Default: no gateway. |
| `dns` | `items: "..."` for each DNS server's IPv4 address.  Default: no DNS server; `registration.server` and the URL prefixes must then use addresses, not host names. |

With an invalid address or prefix length, the phone keeps the address that the phone has.

:::caution[Check the address before reconfiguring the phone]
A phone with a wrong address, prefix length, or gateway cannot reach the server to fetch a corrected configuration.
:::

Example:

```txt
config {
  network {
    dhcp: false
    static_ipv4 {
      address: "192.0.2.20"
      prefix_length: 24
      gateway: "192.0.2.1"
      dns { items: ["192.0.2.53", "198.51.100.53"] }
    }
  }
}
locked: "network.dhcp"
locked: "network.static_ipv4"
```

## Wi-Fi

### `wifi.networks` {#wifi_networks}

A Wi-Fi network for the phone to join when the LAN port has no link.  When the LAN port has link again, the phone keeps using Wi-Fi until Ethernet has an address.

- **Repeated:** one `networks` for each network.  A network that has an invalid field, or the SSID of an earlier one, is left out.
- **Default:** no networks.
- **Models:** the D80, and the D40 thru D70 with a [Wi-Fi adapter](../wifi.md#build-a-wi-fi-adapter).

| Field | Value |
| --- | --- |
| `ssid` | Required.  The network name: 1 to 32 bytes of UTF-8 text, without control characters. |
| `security` | `WIFI_SECURITY_OPEN` or `WIFI_SECURITY_WPA2_PERSONAL`. |
| `passphrase` | The WPA2-Personal passphrase: 8 to 63 printable ASCII characters, or the key as 64 hex digits. |
| `hidden` | `true` or `false`: whether the network does not broadcast its SSID.  Default: `false`. |
| `static_ipv4` | A static address on this network, written as for [`network.static_ipv4`](#static_ipv4).  Default: DHCP. |

Example:

```txt
config {
  wifi {
    networks { ssid: "Office" security: WIFI_SECURITY_WPA2_PERSONAL passphrase: "correct horse battery staple" }
    networks { ssid: "Lab" security: WIFI_SECURITY_OPEN hidden: true }
  }
}
```

The phone tries the networks saved on the phone first, then these, in order.  A network saved on the phone with the same SSID replaces the server's.  The phone cannot forget a network from the server; the network goes when the setting is removed or the phone forgets the server.

## Display and apps

### `display.idle_softkeys` {#idle_softkeys}

The idle screen softkeys, from the left.

- **Value:** `items` for each softkey: `function` with a value from the table below, or `app` with an app's name, to open the app.
- **Default:** `CALL_LOG`, `CONTACTS`, `VOICEMAIL`, `REDIAL`, `DND`, `FORWARD`, `APPS`, and `MENU` on the D80.  On the other models, `CALL_LOG`, `CONTACTS`, `STATUS`, `MENU`, `APPS`, `DND`, and `FORWARD`, then `THEME` on the color models (D60, D62, and D65).

Each function has the prefix `SOFTKEY_FUNCTION_`, e.g., `SOFTKEY_FUNCTION_REDIAL`.

| Function | Softkey |
| --- | --- |
| `CALL_LOG` | The call log.  Shows missed calls while unseen missed calls exist. |
| `CONTACTS` | The Contacts app. |
| `STATUS` | Information about the phone. |
| `MENU` | The menu. |
| `APPS` | The list of apps. |
| `DND` | Toggles Do Not Disturb. |
| `FORWARD` | The call forwarding menu. |
| `REDIAL` | Redial. |
| `THEME` | The theme selector.  Color models only. |
| `VOICEMAIL` | Voicemail, as the Messages key opens it: the Voicemail app when the app has its account on the server, or else a call to the voicemail number. |

Use `SOFTKEY_FUNCTION_VOICEMAIL` rather than `app: "voicemail"`, which opens the Voicemail app even when the app has no account to reach the server with.

Example:

```txt
config {
  display {
    idle_softkeys {
      items { function: SOFTKEY_FUNCTION_CALL_LOG }
      items { function: SOFTKEY_FUNCTION_CONTACTS }
      items { app: "parking" }
      items { function: SOFTKEY_FUNCTION_MENU }
    }
  }
}
```

The stock firmware's idle screen options (`stock`'s `show_call_log` and `can_forward_calls`, `show_call_parking`, and a custom application's `idlescreen_softkey`) do not affect Open Desk Phone's idle softkeys.

### `apps` {#apps}

Built-in apps to hide.  A disabled app is missing from the list of apps and cannot be opened.

- **Value:** `items { id: "<name>" disabled: true }` for each app.  To lock the setting, use the path `apps.<name>.disabled`.
- **Default:** all apps are enabled.

Built-in app names: `alarms`, `boxpusher`, `calendar`, `contacts`, `desksparrow`, `diagnostics`, `hotdesking`, `lightup`, `parking`, `queues`, `status`, `timer`, and `voicemail`.  Disable apps for services that the server lacks, e.g., `queues` without `app_queue`.

### `display.theme` {#theme}

The built-in theme: a wallpaper and the color palette for every screen.

- **Value:** a theme name, e.g., `dusk`: 1 to 32 letters, digits, `_`, and `-`.  The phone's theme selector and web interface list the themes by category: Gradients, Modern, Solid Colors, Motion Wallpapers, and Patterns.  For an unknown name, the phone shows the default theme.
- **Default:** the theme chosen on the phone, or else Tides.
- **Models:** D60, D62, D65, and D80.

The phone's [`wallpaper_file`](configuration.md#phone) replaces the theme.

### Palette files

A palette file is the phone's [`palette_file`](configuration.md#phone): the colors of every screen while the `wallpaper_file` picture is the wallpaper.  The file is an `opendeskphone.palette.v1` message in protobuf text format, at most 16 KiB, defined in `proto/opendeskphone/palette/v1/palette.proto` in the repository.

- **Models:** D60, D62, D65, and D80.

## Sound

### `region.tone_set` {#tone_set}

The call progress tones: the dial tone, ringback, busy, and reorder tones, and an ATA's permanent signal tone and off-hook warning.

- **Value:** `TONE_SET_UNSPECIFIED`, North America's Precise Tone Plan, or `TONE_SET_5XB`, the tones of a Bell System No. 5 crossbar office of the 1950s and 1960s.
- **Default:** the tone set chosen on the phone, or else the Precise Tone Plan.

The two sets:

| Tone | Precise Tone Plan | `TONE_SET_5XB` |
|---|---|---|
| Dial | 350 + 440 Hz | 600 Hz modulated by 120 Hz |
| Ringback | 440 + 480 Hz, 2 s on, 4 s off | 420 Hz modulated by 40 Hz, 2 s on, 4 s off |
| Busy | 480 + 620 Hz, 0.5 s on, 0.5 s off | 600 Hz modulated by 120 Hz, 0.5 s on, 0.5 s off |
| Reorder | 480 + 620 Hz, 0.25 s on, 0.25 s off | 600 Hz modulated by 120 Hz, 0.3 s on, 0.2 s off |
| Permanent signal | Reorder | 500 Hz, steady |
| Off-hook warning | 1400 + 2060 + 2450 + 2600 Hz, 0.1 s on, 0.1 s off | Same as the Precise Tone Plan |

On an ATA, a telephone left off-hook without dialing hears, until hang-up, the permanent signal tone for 10 s, a recording asking the caller to hang up, and the off-hook warning for a minute.  The same cycle follows a minute of busy or reorder tone after a call.

The recall dial and confirmation tones of an ATA are bursts of the set's dial tone.  The call waiting tone is 440 Hz in both sets.

Example:

```txt
config {
  region { tone_set: TONE_SET_5XB }
}
```

## Firmware

### `provisioning.ignore_firmware` {#ignore_firmware}

Makes the phone ignore the configuration's firmware entries, e.g., to keep a development phone on a test build.

- **Value:** `true` or `false`.
- **Default:** `false`: the phone installs the image of the matching entry when that image differs from the running firmware.

See [Firmware](administration.md#firmware).
