---
title: "Protobuf text configuration"
---

`open_dpma.txtpb` configures Open DPMA in [protobuf text format](https://protobuf.dev/reference/protobuf/textformat-spec/) in place of `res_digium_phone.conf`.  A phone's settings are written in the schema that Open Desk Phone devices keep, so a setting has the same name in the server's file, on the wire, and on the phone.

## File selection

When the Asterisk configuration directory has `open_dpma.txtpb`, the module reads that file and not `res_digium_phone.conf`; otherwise the module reads `res_digium_phone.conf`.  Each load and reload logs the file, e.g., `Reading the configuration from open_dpma.txtpb (res_digium_phone.conf is not read)`.

## Objects

The file's fields are the objects of `res_digium_phone.conf`: `general`, and any number of `phone`, `line`, `external_line`, `network`, `firmware`, `ringtone`, `alert`, `multicastpage`, `application`, and `translation`.  Each object but `general` has a `name`, the section name of `res_digium_phone.conf`.  The objects' fields are the options of the [configuration reference](configuration.md), with these differences:

- **Lines.**  A phone's `line` names a `line` or an `external_line`.  A line's `primary` and `alternate` servers have its `transport`, `media_encryption`, and registration timers (`reregister_seconds`, `retry_seconds`, and `retries`, from `primary`); an external line's also have `server` and `port`.
- **Networks.**  A network's `registration` and `alternate_registration` have the `server`, `port`, and `transport` of its phones' registration.  So does `general`'s `registration`, and `general`'s `mdns` has those of service discovery.
- **Firmware, ringtones, alerts, and multicast pages.**  Each holds the device message of the same thing: `firmware` (`model`, `version`, `url`, and `public`), `tone` (`display` and `file { url: "..." }`), `alert`, and `listener` (`name`, `address`, `port`, `priority`, and `interrupt_calls`).
- **Applications.**  An application's type is a field that holds the application's options: `queue`, `status`, `parking`, `voicemail`, or `custom`.  A custom application's settings are `setting { name: "..." value: "..." }`.
- **Translations.**  A folder is `folder { folder: "INBOX" name: "Posteingang" }`.
- **Enums.**  Values are written in capitals with the field's prefix, e.g., `transport: TRANSPORT_TLS` and `config_auth: CONFIG_AUTH_MAC`.
- **Phone settings.**  A phone's stock options that Open Desk Phone devices share, e.g., `brightness`, `timezone`, `name_format`, and `codecs`, and the [Open Desk Phone options](opendeskphone-options.md) are settings in `config`, except `opendeskphone_palette_file` and `opendeskphone_app_data_tenant`, which are the phone's `palette_file` and `app_data_tenant`.  The active ringtone is `config`'s `audio.ringtone`, or else the phone's first built-in `ringtone`.  A network's `ntp_server`, `syslog_*`, `network_vlan_*`, `*_qos`, `*_dscp`, `pc_vlan_id`, and `udp_ka_interval` are settings in the network's `config`.
- **Stock options.**  What only stock firmware reads, e.g., `show_call_log`, `idle_company_text`, the `<model>_logo_file` options (`logo`), the 802.1X certificates (`dot1x`), and OpenVPN (`openvpn`), is in the phone's `stock`.

These fields have no option in `res_digium_phone.conf`:

| Field | Value | Default | Effect |
|---|---|---|---|
| `general`'s `satellite_url` | `https` URL | None | The URL at which [satellite phones](administration.md#satellite-phones) reach the server.  Without the field, satellite phones cannot connect. |
| `general`'s `satellite_bind` | IP address and port, e.g., `192.0.2.10:8090` or `[::1]:8090` | `127.0.0.1:8090` | Where the module listens for the web proxy that serves `satellite_url`. |
| A phone's `satellite` | `true` or `false` | `false` | Whether the phone may connect to `satellite_url`.  The phone's configuration then includes the URL and the phone's credentials.  The ATAs ignore the field. |

The schema is [`server.proto`](https://github.com/jackrosenthal/opendeskphone/blob/main/open-dpma/crates/dpma-proto/proto/opendeskphone/dpma/v1/server.proto); the settings are [`config.proto`](https://github.com/jackrosenthal/opendeskphone/blob/main/open-dpma/crates/dpma-proto/proto/opendeskphone/config/v1/config.proto).

## Settings

- **A phone's `config`** applies over what the phone's fields give the phone, e.g., accounts from `line` and contact lists from `contact`.
- **A network's `config`** applies over the phone's `config` while the phone is on that network.
- **`locked`** lists the settings that the phone may not change, by path, e.g., `display.brightness` or `apps.calendar.disabled`.
- **Invalid values are left out**, as with the Open Desk Phone options: an MCP password, SSH key, theme, static address, Wi-Fi network, idle softkey, or app that the phone would refuse, and a locked path that names no setting.

## Stock phones

A phone on stock firmware gets the XML configuration that the same phone of `res_digium_phone.conf` gets.  The settings that Open Desk Phone devices share come from the phone's settings, so `config` applies to stock phones too, and a locked setting is frozen.  The XML configuration also carries the settings of the [Open Desk Phone options](opendeskphone-options.md) for Open Desk Phone 3.2.0 and earlier, which read the XML configuration; stock firmware ignores them.  A `firmware` with an Open Desk Phone image moves a stock phone to Open Desk Phone.

## Errors

- **A file that does not parse** leaves the configuration as it was.  The module logs the line and column, e.g., `Invalid open_dpma.txtpb at line 3, column 3: no field named color; the configuration stays as it was`.
- **An invalid value** is left out, and the module logs the object, e.g., `Invalid locked for phone 'phone101' in open_dpma.txtpb: no setting has the path display.nope`.
- **A field that Open DPMA does not use**, e.g., a firmware's `checksum` or an internal line's `server`, is logged as not used.

`module reload res_open_dpma.so` rereads the file, with the effects described in [Configuration changes](administration.md#configuration-changes).

## Example

```txt title="open_dpma.txtpb"
general {
  config_auth: CONFIG_AUTH_MAC
  service_name: "Office PBX"
}

network {
  name: "office"
  cidr: "192.0.2.0/24"
  registration { server: "192.0.2.10" port: 5060 transport: TRANSPORT_UDP }
  file_url_prefix: "http://192.0.2.10/digium_phones/"
  config {
    time { ntp_server: "192.0.2.1" }
  }
}

phone {
  name: "phone101"
  mac: "000fd3000001"
  network: "office"
  line: "101"
  contact: "contacts.xml"
  config {
    time { time_zone: "America/Denver" }
    display { brightness: 8 theme: "deep-sea" }
    access {
      ssh_enabled: true
      ssh_keys { items { key: "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa alice@laptop" } }
    }
    apps { items { id: "boxpusher" disabled: true } }
  }
  locked: "display.theme"
  locked: "access.ssh_enabled"
}

line {
  name: "101"
  secret: "change-me"
  callerid: "Reception <101>"
  mailbox: "101@default"
}
```
