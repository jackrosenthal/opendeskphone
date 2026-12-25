---
title: "Configuration reference"
---

Open DPMA reads `open_dpma.txtpb` from the Asterisk configuration directory.  The file is written in [protobuf text format](https://protobuf.dev/reference/protobuf/textformat-spec/), and a phone's settings have the same names in the file, on the wire, and on the phone.

While Open DPMA is compatible with the old `res_digium_phone.conf`, for drop-in replacement over an existing DPMA installation, `open_dpma.txtpb` is the recommended configuration format.  When both files exist, the module reads only `open_dpma.txtpb`.

## Minimal example

```txt title="open_dpma.txtpb"
general {
  config_auth: CONFIG_AUTH_MAC
  registration { server: "192.0.2.10" port: 5060 }
}

phone {
  name: "phone101"
  mac: "000fd3000001"
  line: "101"
}
```

`registration` gives every phone a network.  A phone without a network gets no SIP accounts.

## File format

The file has one `general` object and any number of `phone`, `line`, `external_line`, `network`, `firmware`, `ringtone`, `alert`, `multicastpage`, `application`, and `translation` objects.  Each object but `general` has a `name`, which other objects refer to.  For example, `line: "101"` in a phone names a PJSIP endpoint and the `line` object with `name: "101"`.

- **Nested fields.**  This reference writes a field within a message with a dot: `registration.server` is `registration { server: "192.0.2.10" }`.
- **Repeated fields.**  A repeated field appears once per value, or once with a list: `line: ["101", "102"]`.
- **Enums.**  Values are in capitals with the field's prefix, e.g., `transport: TRANSPORT_TLS`.
- **Comments.**  `#` begins a comment.
- **Special characters.**  Write text as the phone should display the text.  In a string, write `\"` for `"` and `\\` for `\`.

The schema is [`server.proto`](https://github.com/jackrosenthal/opendeskphone/blob/main/open-dpma/crates/dpma-proto/proto/opendeskphone/dpma/v1/server.proto), and the settings in `config` are [`config.proto`](https://github.com/jackrosenthal/opendeskphone/blob/main/open-dpma/crates/dpma-proto/proto/opendeskphone/config/v1/config.proto).

### Errors

- **A file that does not parse**, e.g., with an unknown field or a misspelled enum value, leaves the configuration as it was.  At startup, the module does not load.  The log has the line and column, e.g., `Invalid open_dpma.txtpb at line 3, column 3: no field named color; the configuration stays as it was`.
- **An invalid value** is left out, and the log names the object, e.g., `Invalid locked for phone 'phone101' in open_dpma.txtpb: no setting has the path display.nope`.
- **A field that Open DPMA does not use**, e.g., a firmware's `checksum` or an internal line's `server`, is logged as not used.

A reload (`module reload res_open_dpma.so`) does not reconfigure running phones, with the exceptions listed in [Configuration changes](administration.md#configuration-changes).

## `general`

| Field | Value | Default | Description |
| --- | --- | --- | --- |
| `config_auth` | `CONFIG_AUTH_DISABLED`, `CONFIG_AUTH_MAC`, `CONFIG_AUTH_PIN`, `CONFIG_AUTH_GLOBALPIN`, `CONFIG_AUTH_MAC_PIN`, or `CONFIG_AUTH_MAC_GLOBALPIN` | `CONFIG_AUTH_DISABLED` | How a phone proves which configuration the phone may get.  See [`config_auth`](#config_auth). |
| `userlist_auth` | `USERLIST_AUTH_DISABLED` or `USERLIST_AUTH_GLOBALPIN` | `USERLIST_AUTH_DISABLED` | Whether a phone needs a PIN, `globalpin` or a `group_pin`, to get the [user list](administration.md#user-list). |
| `globalpin` | Text | None | The global PIN for `config_auth` and `userlist_auth`. |
| `registration.server` | Host name or address | None | This server's address for phones.  Gives every phone a default network: named after the phone, with the alias `Default Network`, matching every address (`0.0.0.0/0`), and listed after the phone's `network` fields. |
| `registration.port` | Port | `5060` | The default network's SIP port. |
| `firmware_url_prefix` | URL | None | The default network's `file_url_prefix`: the URL where a web server serves `file_directory`.  A missing trailing `/` is added.  Without `registration.server`, also creates the default network. |
| `file_directory` | Directory | `digium_phones` in Asterisk's `astvarlibdir`, e.g., `/var/lib/asterisk/digium_phones` | The files named in the configuration: contact lists, logos, wallpapers, palette files, display rules, firmware images, and `config_file` files.  The module serves contact lists from this directory. |
| `firmware_package_directory` | Directory | None | A directory with firmware images and a `digium_phones_firmware.conf` that lists the images.  See [Firmware package](#firmware-package). |
| `service_discovery_enabled` | `true` or `false` | `true` | Announces the server over mDNS as `_digiumproxy._udp`, so phones on the same network segment find the server without an address. |
| `service_name` | Text, at most 63 bytes | `Digium Phone Config Server` | The announced service name, shown in the phones' list of servers.  A longer name is not announced. |
| `mdns.server` | Host name or address | The value of `registration.server` | The server address in the announcement.  Without an address, the announcement has no SIP URL. |
| `mdns.port` | Port | The value of `registration.port`, or else `5060` | The port in the announcement. |
| `mdns.transport` | [Transport](#transports) | None | The transport in the announced SIP URL. |
| `satellite_url` | `https` URL | None | The URL at which [satellite phones](administration.md#satellite-phones) reach the server.  Without the field, satellite phones cannot connect. |
| `satellite_bind` | IP address and port, e.g., `192.0.2.10:8090` or `[::1]:8090` | `127.0.0.1:8090` | Where the module listens for the web proxy that serves `satellite_url`. |
| `server_uuid` | Text | None | A server identifier, sent with every internal line account and app account. |
| `pjsip_message_context` | Dialplan context name | `dpma_pjsip_message_context` | The dialplan context that the module creates for messages from phones.  Change only if another context uses the name. |
| `transaction_initial_threads` | Number, at least 1 | `1` | Initial number of threads for phone requests.  Capped at `transaction_max_threads`. |
| `transaction_max_threads` | Number, at least 1 | `4` | Maximum number of threads for phone requests. |
| `message_delay` | Milliseconds | `5` | Delay between the SIP messages of a multi-message reply. |
| `appserver_certificate` | Path to a PEM file | A certificate built into the module | The server certificate sent to phones in the handshake. |
| `phone_ca_file` | Path to a PEM file with one or more CA certificates | The CA certificates built into the module | The CA certificates that verify a phone's certificate in the handshake. |
| `d80_stock_firmware_migration` | `true` or `false` | `true` | [Re-keys](administration.md#firmware-migration) a D80 that contacts the server running stock firmware, when the firmware package contains an Open Desk Phone image for the D80. |

The built-in certificates are the original module's, which D-series phones trust.  If the file named by `appserver_certificate` or `phone_ca_file` is unreadable, the module does not load at startup.

:::caution[An unreadable certificate file refuses handshakes]
After a reload that cannot read the file named by `appserver_certificate` or `phone_ca_file`, the module answers no phone handshake until a reload reads the file.  Phones keep established sessions; a phone that handshakes, e.g., after a restart, gets no configuration.  The module logs an error, e.g., `Cannot read phone_ca_file '<file>': No such file or directory (os error 2): every phone handshake is refused until a reload reads the file`.
:::

### `config_auth`

| Value | The phone presents | The server checks |
| --- | --- | --- |
| `CONFIG_AUTH_DISABLED` | The user chosen from the user list. | Nothing. |
| `CONFIG_AUTH_MAC` | The phone's MAC address.  The phone shows no user list. | A phone object has that `mac`. |
| `CONFIG_AUTH_PIN` | The chosen user and a PIN. | The PIN matches the phone object's `pin`. |
| `CONFIG_AUTH_GLOBALPIN` | The chosen user and a PIN. | The PIN matches `globalpin` or the phone object's `group_pin`. |
| `CONFIG_AUTH_MAC_PIN` | The MAC address, the chosen user, and a PIN. | The phone object has that `mac`, and the PIN matches the object's `pin`. |
| `CONFIG_AUTH_MAC_GLOBALPIN` | The MAC address, the chosen user, and a PIN. | The phone object has that `mac`, and the PIN matches `globalpin` or the object's `group_pin`. |

To choose a value, see [Authentication](administration.md#authentication).

:::caution[A phone object without a PIN accepts an empty PIN]
A phone object without a PIN (no `pin`, or `pin: "voicemail"` with no voicemail password) accepts an empty PIN.  Under `CONFIG_AUTH_PIN`, a phone that sends no PIN gets the object's configuration; under `CONFIG_AUTH_MAC_PIN`, a phone that sends the object's MAC address and no PIN does.  Under every `config_auth` value, the object's app account accepts an empty password.  `USERLIST_AUTH_GLOBALPIN` with no `globalpin` gives the list of all phone objects to a phone that sends no PIN.
:::

### Transports

A `transport` is `TRANSPORT_UDP`, `TRANSPORT_TCP`, or `TRANSPORT_TLS`.

## `phone`

A phone object describes one phone, or, when `config_auth` does not include `MAC`, one user: any phone can take the object's configuration when the user picks the object from the user list.

### Identity

| Field | Value | Default | Description |
| --- | --- | --- | --- |
| `name` | Text | Required | The object's name. |
| `mac` | MAC address, with or without colons | None | The object's phone, for the `config_auth` values with `MAC`. |
| `pin` | Text, or `voicemail` | None | The object's PIN, for the `config_auth` values with `PIN`, and the password of the phone's app account, which apps send with every request.  With `voicemail`, the PIN is the voicemail password of the primary line's mailbox in `voicemail.conf`, and a password change reconfigures the phone. |
| `group_pin` | Text | None | A PIN shared by several phone objects, e.g., one tenant's, and accepted instead of `globalpin` for this object.  See [`config_auth`](#config_auth) and [`userlist_auth`](#general). |
| `full_name` | Text | The object's name | Shown in the user list and in the module's contact list of internal extensions, and recorded as the author of app data. |
| `satellite` | `true` or `false` | `false` | Whether the phone may connect to `satellite_url`.  The phone's configuration then includes the URL and the phone's credentials.  The ATAs ignore the field.  See [Satellite phones](administration.md#satellite-phones). |
| `app_data_tenant` | 1 to 32 lowercase letters, digits, `.`, and `-` | The store shared by all phones without a tenant | The tenant whose [app data](administration.md#multi-tenant-servers) the phone reads and writes.  With an invalid value, the module refuses the phone's app data requests. |
| `config_file` | File name in `file_directory`{ .nowrap } | None | A complete stock firmware document to send to a stock phone instead of the generated one. |

### Lines and linked objects

| Field | Value | Default | Description |
| --- | --- | --- | --- |
| `line` | Name of a PJSIP endpoint, or of an `external_line` | None | Repeated.  A line.  The first line is the primary line, which serves the phone's voicemail, parking, and status, and supplies the extension in the user list.  At most 12 lines; more are dropped.  A [`line`](#line) object named after the endpoint adds settings. |
| `network` | Name of a `network` | None | Repeated.  A network that the phone can be on.  The phone gets each account once per network and selects a network by `cidr`. |
| `firmware` | Name of a `firmware` | None | Repeated.  A firmware image.  See [Firmware](administration.md#firmware). |
| `application` | Name of an `application` | None | Repeated.  Settings for one app. |
| `alert` | Name of an `alert` | None | Repeated.  An alert. |
| `multicastpage` | Name of a `multicastpage` | None | Repeated.  A multicast page that the phone listens for. |
| `ringtone` | Name of a `ringtone`, or a built-in ringtone | None | Repeated.  A ringtone file to load onto the phone.  The first built-in ringtone is instead the active ringtone, unless `config` sets `audio.ringtone`.  Built-in ringtones: `Alarm`, `Chimes`, `Digium`, `GuitarStrum`, `Jingle`, `Office`, `Office2`, `RotaryPhone`, `SteelDrum`, `Techno`, `Theme`, `Tweedle`, `Twinkle`, and `Vibe`. |

### Contacts, files, and features

| Field | Value | Default | Description |
| --- | --- | --- | --- |
| `contact` | File name or URL | An empty list | Repeated.  A contact list.  The module serves a file in `file_directory`; another name is fetched from the network's `file_url_prefix`; a full URL is used as written. |
| `blf_items` | File name or URL | None | An XML file that assigns contacts to line keys.  Stock firmware fetches the file from the network's `file_url_prefix`; for Open Desk Phone, the file must be in `file_directory`. |
| `wallpaper_file` | File name or URL | None | A wallpaper, located like a contact list.  Replaces the theme. |
| `palette_file` | File name or URL, e.g., `lobby.txtpb` | The phone's current palette | The colors of every screen while `wallpaper_file` is the wallpaper, located like a contact list.  See [Palette files](opendeskphone-options.md#palette-files). |
| `use_local_storage` | `true` or `false` | `false` | Lets the Contacts app store contacts on the phone. |
| `send_to_vm` | `true` or `false` | `true` | Enables the softkey that sends an incoming call to voicemail, and transfer to voicemail. |
| `show_call_parking` | `true` or `false` | `true` | Enables the Parking app. |

### `config` and `locked` {#settings}

`config` holds the phone's settings, and `locked` lists the settings that the phone's user may not change.  For example, this phone starts with brightness 8, which the user may change, and always has the theme `deep-sea`:

```txt
phone {
  name: "phone101"
  line: "101"
  config {
    display { brightness: 8 theme: "deep-sea" }
  }
  locked: "display.theme"
}
```

- **A phone's `config`** applies over what the phone's other fields give the phone, e.g., accounts from `line`.
- **A network's `config`** applies over the phone's `config` while the phone is on that network.
- **`locked`** names a setting by path, e.g., `display.brightness` or `apps.calendar.disabled`, or a group of settings, e.g., `display`.  The phone's web interface shows a locked setting as a disabled control labeled "Configured via DPMA".
- **A setting that is not in `config`** has the value set on the phone, or else the default below.

These settings apply to phones on stock firmware and on Open Desk Phone.  For the settings that only Open Desk Phone has, e.g., SSH, Wi-Fi, and themes, see [Open Desk Phone settings](opendeskphone-options.md).

| Setting | Value | Default | Description |
| --- | --- | --- | --- |
| `access.web_ui_enabled` | `true` or `false` | `false` | Enables the phone's web interface. |
| `access.admin_password` | Text | Not sent | The web interface password. |
| `codecs` | See [Codecs](#codecs) | Not sent | The phone's codecs, in order of preference. |
| `contacts.blf_contact_group` | Name of a contact group | Not sent | The contact group for busy lamp field keys. |
| `contacts.max_subscriptions` | Number | Not sent | Maximum number of contacts whose state the phone subscribes to. |
| `contacts.name_format` | `NAME_FORMAT_FIRST_LAST` or `NAME_FORMAT_LAST_FIRST` | Not sent | Order of the parts of a contact's name. |
| `blf.unused_line_keys` | `true` or `false` | `false` | Shows contacts on unused line keys. |
| `blf.page_return_seconds` | Seconds | `0` | Time after which the line keys return to the first page.  `0`: never. |
| `parking.extension` | Extension | None | The parking extension.  Setting a value adds the Park softkey. |
| `parking.blind_transfer` | `true` or `false` | Not sent | Whether the phone parks a call with a blind transfer, rather than an attended one. |
| `sip.accept_local_calls` | `ACCEPT_LOCAL_CALLS_ANY`, `ACCEPT_LOCAL_CALLS_HOST`, or `ACCEPT_LOCAL_CALLS_NONE` | Not sent | Which calls the phone accepts that do not come through a registrar: any, those from a line's server, or none. |
| `sip.check_sync` | `true` or `false` | `false` | Makes the phone act on SIP `check-sync` notifications. |
| `sip.tls_enabled` | `true` or `false` | Not sent | Allows TLS for SIP. |
| `sip.allow_insecure_tls` | `true` or `false` | `false` | Makes the phone accept TLS certificates that fail verification. |
| `time.time_zone` | Time zone name, e.g., `America/Denver`{ .nowrap } | Not sent | Time zone. |
| `time.ntp_server` | Host name or address | Not sent | NTP server. |
| `time.ntp_resync_seconds` | Seconds | Not sent | Interval between NTP queries. |
| `audio.ringtone` | Name of a ringtone | `Digium` | The ringtone for normal calls. |
| `audio.ringer_volume` | Number | Not sent | Ringer volume. |
| `audio.speaker_volume`, `audio.handset_volume`, `audio.headset_volume` | Number | Not sent | Call volume of each output. |
| `audio.call_waiting_tone` | `true` or `false` | `true` | Plays a tone when a second call arrives. |
| `audio.ehs` | `EHS_AUTO`, `EHS_PLANTRONICS`, or `EHS_JABRA_IQ` | Not sent | Type of electronic hook switch (EHS) headset adapter. |
| `display.locale` | Locale name, e.g., `en_US` | Not sent | Language. |
| `display.brightness` | Number | Not sent | Display brightness. |
| `display.contrast` | Number | Not sent | Display contrast of a gray display: 0 to 10, or 0 to 32 on the VVX 300, 301, 310, and 311. |
| `display.dim_backlight` | `true` or `false` | `true` | Dims the backlight when idle. |
| `display.backlight_timeout_seconds` | Seconds | Not sent | Idle time before the backlight dims.  `0`: never. |
| `display.backlight_dim_level` | Number | Not sent | Brightness of the dimmed backlight. |
| `expansion.enabled` | `true` or `false` | `false` | Enables an expansion module. |
| `expansion.module` | `EXP100` or `EXP150` | Not sent | The expansion module's model. |
| `network.lan_port_mode`, `network.pc_port_mode` | `PORT_MODE_AUTO`, `PORT_MODE_10_HALF`, `PORT_MODE_10_FULL`, `PORT_MODE_100_HALF`, `PORT_MODE_100_FULL`, `PORT_MODE_1000_FULL`, or `PORT_MODE_OFF` | Not sent | Speed and duplex of the LAN port and PC port. |
| `network.dot1x.passthrough` | `true` or `false` | Not sent | Whether the phone passes 802.1X frames to the PC port. |
| `network.dot1x.eapol_on_disconnect` | `true` or `false` | `false` | Whether the phone sends an EAPOL logoff when the PC port's device disconnects. |

A network's `config` usually has the [settings that depend on the network](#network), e.g., VLANs and logging.

### Codecs

Each item of `codecs` names a codec: `PCMU`, `PCMA`, `G722`, `G7221`, `G726-32`, `opus`, `G729`, `iLBC`, `L16`, or `L16-256`.  `enabled: false` disables the codec, and `packetization_ms` sets the packet length, by default 20 ms.  For example:

```txt
config {
  codecs {
    items { name: "opus" enabled: true }
    items { name: "G722" enabled: true }
    items { name: "PCMU" enabled: true }
    items { name: "G729" enabled: false }
  }
}
```

### `stock` {#stock}

`stock` holds the options that only stock firmware reads.  Open Desk Phone ignores them.

| Field | Value | Default | Description |
| --- | --- | --- | --- |
| `lock_preferences` | `true` or `false` | `false` | Hides the display, sound, answering, localization, and network selection menus. |
| `logout_enabled` | `true` or `false` | `false` | Adds the Log Out app. |
| `can_forward_calls` | `true` or `false` | `true` | Enables call forwarding. |
| `record_own_calls` | `true` or `false` | `false` | Enables the softkey that records the call. |
| `show_call_log` | `true` or `false` | `true` | Enables the call log. |
| `headset_answer` | `true` or `false` | `false` | Answers calls on the headset. |
| `ring_headset_only` | `true` or `false` | `false` | Rings on the headset only. |
| `reset_call_volume` | `true` or `false` | `false` | Resets the call volume to the default after each call. |
| `handset_sidetone_db` | Decibels | `-25` | Handset sidetone level.  `0` keeps the phone's value. |
| `headset_sidetone_db` | Decibels | `-15` | Headset sidetone level.  `0` keeps the phone's value. |
| `handshake_timeout` | Seconds | `946080000` (30 years) | Lifetime of the phone's handshake with the server. |
| `default_fontsize` | Number | Not sent | Font size. |
| `small_clock` | `true` or `false` | `false` | Shows the small clock on the idle screen. |
| `idle_company_text` | Text | Not sent | Text on the idle screen. |
| `display_mc_notification` | `true` or `false` | `true` | Shows a notification for missed calls. |
| `expansion_page_indicators_enabled` | `true` or `false` | `false` | Shows page indicators on the expansion module. |
| `contacts_display_rules` | File name in `file_directory`{ .nowrap } | None | An XML file of display rules for the Contacts app. |
| `logo` | `{ model: "D65" file: "logo.png" }` | None | Repeated.  A logo for one model.  `file` is a file name or URL, located like a contact list. |
| `dot1x` | See below | None | 802.1X authentication. |
| `openvpn` | See below | None | OpenVPN. |

`dot1x` has these fields:

| Field | Description |
| --- | --- |
| `method` | The authentication method. |
| `identity`, `anonymous_identity`, `password` | The credentials. |
| `client_cert_url`, `root_cert_url` | Where the phone downloads the client certificate and root certificate. |
| `client_cert_value`, `root_cert_value` | The file name under which the phone stores each certificate, by default the file name at the end of the URL. |
| `debug` | Logging. |

`openvpn` has these fields:

| Field | Description |
| --- | --- |
| `enable` | `true` connects the phone to an OpenVPN server. |
| `config_file_url`, `root_cert_url`, `client_cert_url`, `client_key_url` | Where the phone downloads each file. |
| `config_file_value`, `root_cert_value`, `client_cert_value`, `client_key_value` | The file name under which the phone stores each file, by default the file name at the end of the URL. |
| `logging` | Logging. |

The module passes text values to the phone unchanged; the firmware defines which values are valid.

## `line` and `external_line` {#line}

A phone's `line` names a PJSIP endpoint on this server.  The module reads these settings from `pjsip.conf` and tracks later changes:

| Line setting | Source in `pjsip.conf` |
| --- | --- |
| Context and caller ID | The endpoint's `context` and `callerid`. |
| User name and password | The `username` and `password` of the endpoint's first `auth` section. |
| Mailbox | The endpoint's `mailboxes`, or else the `mailboxes` of the endpoint's first AOR that has the option.  Only the first mailbox is used. |

As with the original module, a `users.conf` user with `hasvoicemail` gives a mailbox to the line of the same name.

A `line` object named after the endpoint is optional and sets what PJSIP does not provide.  The object's fields override the PJSIP values, also after the endpoint changes.

A line on another SIP server requires an `external_line` object with all of the line's settings.

Both objects have these fields:

| Field | Value | Default | Description |
| --- | --- | --- | --- |
| `name` | Text | Required | For a `line`, the endpoint's name. |
| `exten` | Extension | The line's name | The number that reaches the line, shown in the user list and in the module's contact list of internal extensions. |
| `line_label` | Text | The line's name | Line key label. |
| `callerid` | Caller ID | From PJSIP | The caller ID that the phone shows for the line. |
| `first_name`, `last_name`, `title`, `location` | Text | None | The line user's details, shown in the phone's account and in the module's contact list of internal extensions. |
| `digit_map` | Digit map | None | The dial plan that decides when a dialed number is complete. |
| `mailbox` | `mailbox@context`{ .nowrap } | From PJSIP or `users.conf` | The line's mailbox.  The context defaults to `default`.  Of a list, only the first mailbox is used. |
| `voicemail_uri` | SIP URI or number | None | A number that the phone calls for voicemail instead of opening the Voicemail app. |
| `context` | Dialplan context | `default`, or from PJSIP | The context of the line's hint when `subscribecontext` is not set. |
| `subscribecontext` | Dialplan context | The value of `context` | The context of the hint `auto_hint_<line>`, which other phones subscribe to for the line's state. |
| `register` | `true` or `false` | `true` | Whether the phone registers the line. |
| `outboundproxy_address` | Host name or address | None | Outbound proxy. |
| `outboundproxy_port` | Port | `5060` | Outbound proxy port. |
| `plar_number` | Number | None | A number that the phone dials when the line goes off hook. |
| `secret` | Text | From PJSIP | SIP password.  Required for an external line. |
| `authname` | Text | From PJSIP.  For an external line, `userid`, or else the line's name. | SIP authentication user name. |
| `userid` | Text | The line's name | External lines only: SIP user name. |
| `primary.server`, `alternate.server` | Host name or address | None | External lines only: SIP server and alternate SIP server. |
| `primary.port`, `alternate.port` | Port | `5060` | External lines only: port of each server. |
| `primary.transport`, `alternate.transport` | [Transport](#transports) | The network's | SIP transport to each server. |
| `primary.media_encryption`, `alternate.media_encryption` | `MEDIA_ENCRYPTION_SDES` | Not sent | Media encryption with each server. |
| `primary.reregister_seconds` | Seconds | Not sent | Registration lifetime. |
| `primary.retry_seconds` | Seconds | Not sent | Delay before the phone retries a failed registration. |
| `primary.retries` | Number | Not sent | Maximum retries of a failed registration. |

An internal line takes the server address, port, and alternate server from the phone's [networks](#network).

Example:

```txt
external_line {
  name: "answering-service"
  userid: "5550100"
  secret: "change-me"
  primary { server: "sip.example.com" transport: TRANSPORT_TLS port: 5061 }
}
```

## `network`

A network object gives the server addresses that a phone uses while the phone's address is within `cidr`.  A phone that moves between networks, e.g., an office and a VPN, needs an object for each.

| Field | Value | Default | Description |
| --- | --- | --- | --- |
| `name` | Text | Required | The object's name. |
| `cidr` | Network in CIDR notation, e.g., `10.10.0.0/16` | None | Addresses for which the phone uses this network. |
| `alias` | Text | None | The network's name on the phone. |
| `registration.server` | Host name or address | None | This server's address on the network. |
| `registration.port` | Port | `5061` with TLS, otherwise `5060` | This server's SIP port.  The default follows the transport sent for the line: the line's, or else the network's. |
| `registration.transport` | [Transport](#transports) | None | SIP transport for lines without one. |
| `alternate_registration.server` | Host name or address | None | A second server, for when the first does not answer. |
| `alternate_registration.port` | Port | None | The second server's SIP port. |
| `alternate_registration.transport` | [Transport](#transports) | None | SIP transport to the second server. |
| `file_url_prefix` | URL | None | The URL where a web server serves `file_directory` to this network.  A missing trailing `/` is added.  Ringtones, custom apps, `blf_items`, and firmware are offered only with this field. |
| `public_firmware_url_prefix` | URL | `http://dphone.dl.digium.com/firmware/asterisk/` | Where phones find the images of firmware objects with `public: true`. |
| `config`, `locked` | See [Settings](#settings) | None | The settings of phones on this network. |

These settings usually belong in a network's `config`:

| Setting | Value | Default | Description |
| --- | --- | --- | --- |
| `time.ntp_server` | Host name or address | Not sent | NTP server. |
| `logging.enabled` | `true` or `false` | `false` | Sends the phone's log to `logging.server`. |
| `logging.server` | Host name or address | None | Syslog server. |
| `logging.port` | Port | Not sent | Syslog server port. |
| `logging.level` | `LOG_LEVEL_ERROR`, `LOG_LEVEL_WARNING`, `LOG_LEVEL_INFORMATION`, or `LOG_LEVEL_DEBUG` | Not sent | Lowest level that the phone logs. |
| `network.vlan.discovery` | `VLAN_DISCOVERY_NONE`, `VLAN_DISCOVERY_LLDP`, or `VLAN_DISCOVERY_MANUAL` | Not sent | How the phone finds the VLAN. |
| `network.vlan.id` | VLAN number | Not sent | The phone's VLAN, with `VLAN_DISCOVERY_MANUAL`. |
| `network.vlan.pc_id` | VLAN number | `0` | VLAN of the PC port. |
| `network.vlan.pc_priority` | `0` to `7` | `0` | 802.1p priority of the PC port's packets. |
| `network.qos.sip_priority`, `network.qos.rtp_priority` | `0` to `7` | Not sent | 802.1p priority of SIP and RTP packets on the VLAN. |
| `network.qos.sip_dscp`, `network.qos.rtp_dscp` | Number | `0` | DSCP value of SIP and RTP packets. |
| `sip.udp_keepalive_seconds` | Seconds | `0` | Interval between the phone's UDP keep-alive packets. |

Example:

```txt
network {
  name: "office"
  cidr: "192.0.2.0/24"
  registration { server: "192.0.2.10" port: 5060 transport: TRANSPORT_UDP }
  file_url_prefix: "http://192.0.2.10/digium_phones/"
  config {
    time { ntp_server: "192.0.2.1" }
    logging { enabled: true server: "192.0.2.5" level: LOG_LEVEL_WARNING }
    network { vlan { discovery: VLAN_DISCOVERY_MANUAL id: 20 } }
  }
}
```

## `firmware`

A firmware object describes one image.  A phone lists images with `firmware`; only the first entry for each model applies.  For when a phone installs an image, see [Firmware](administration.md#firmware).

| Field | Value | Default | Description |
| --- | --- | --- | --- |
| `name` | Text | Required | The object's name. |
| `firmware.model` | Model name, e.g., `D65` | None | The image's phone model, converted to uppercase. |
| `firmware.version` | Version text, e.g., `3_0_0` | None | The image's version.  Stock firmware installs the image when this text differs from the running version. |
| `firmware.url` | File name or URL | None | The image.  A file name is fetched from the network's `file_url_prefix`; a full URL is used as written.  When the file is in `file_directory`, the entry includes the image's checksum. |
| `firmware.public` | `true` or `false` | `false` | Lets the phone also fetch the image from the network's `public_firmware_url_prefix`, as `<version>/<version>_<model>_firmware.eff`. |

An entry is sent only to a network with a `file_url_prefix`, and only for an object with both `version` and `url`.

Example:

```txt
firmware {
  name: "fw-d65"
  firmware { model: "D65" version: "3_0_0" url: "3_0_0_D65_firmware.eff" }
}
```

### Firmware package

A phone without `firmware` gets the images of the firmware package: the directory named by `firmware_package_directory`, with the images and a `digium_phones_firmware.conf` whose sections are named after phone models:

```ini title="digium_phones_firmware.conf"
[D65]
version=3_0_0
file=3_0_0_D65_firmware.eff
```

| Option | Value | Description |
| --- | --- | --- |
| `version` | Version text | As in a firmware object. |
| `file` | File name or URL | As a firmware object's `url`.  The checksum comes from the file in the package directory. |

## `application`

An application object holds the settings of one app, in the field named after the app: `queue`, `status`, `parking`, `voicemail`, or `custom`.  For example:

```txt
application {
  name: "support-queue"
  queue {
    queue: "support"
    location: "PJSIP/101"
    permission: QUEUE_PERMISSION_DETAILS
  }
}
```

### `queue`

Shows one `app_queue` queue in the Queues app, and logs the user in and out.

| Field | Value | Default | Description |
| --- | --- | --- | --- |
| `queue` | Queue name | None | The queue. |
| `member` | `true` or `false` | `true` | Whether the user is a member.  With `false`, the user only monitors the queue. |
| `location` | Interface, e.g., `PJSIP/101` | None | The member interface for adding the user and for finding the user among the members. |
| `membername` | Text | None | The member name for adding the user. |
| `permission` | `QUEUE_PERMISSION_STATUS`, `QUEUE_PERMISSION_OVERVIEW`, or `QUEUE_PERMISSION_DETAILS` | `QUEUE_PERMISSION_STATUS` | What the phone shows: `STATUS`, the user's status; `OVERVIEW`, also the number of members; `DETAILS`, also the logged-in members and the waiting callers. |
| `login_exten` | `extension@context`{ .nowrap } | None | An extension that the module calls from the phone to log the user in, instead of adding the member directly. |
| `logout_exten` | `extension@context`{ .nowrap } | None | An extension that the module calls from the phone to log the user out, instead of removing the member directly. |

### `status`

Adds one presence state to the Status app.  A phone with `status` applications offers only their states.

| Field | Value | Default | Description |
| --- | --- | --- | --- |
| `status` | `available`, `unavailable`, `away`, `xa`, `chat`, or `dnd` | None | The presence state.  Required. |
| `substatus` | Text | None | Repeated.  A sub-state to choose with the state, e.g., `Out to lunch`. |
| `send486` | `true` or `false` | `true` for `dnd` and `xa`, otherwise `false` | Whether the phone rejects calls as busy in this state. |

### `parking`

| Field | Value | Default | Description |
| --- | --- | --- | --- |
| `parkinglot` | Parking lot name | None | Repeated.  A parking lot that the Parking app shows.  Without a `parking` application, the app shows every lot. |

### `voicemail`

| Field | Value | Default | Description |
| --- | --- | --- | --- |
| `translation` | Name of a `translation` | None | Display names for the voicemail folders. |
| `require_password` | `true` or `false` | `false` | Whether the Voicemail app asks for the voicemail password. |

### `custom`

Loads an app package onto phones running stock firmware.  Open Desk Phone skips the package, because Open Desk Phone apps use another format; see the [App SDK](../app-sdk/index.md).

| Field | Value | Default | Description |
| --- | --- | --- | --- |
| `name` | Text | None | The app's identifier on the phone. |
| `filename` | File name or URL | None | The app package, fetched from the network's `file_url_prefix`. |
| `md5sum` | MD5 digest | Not sent | The package's digest. |
| `autostart` | `true` or `false` | `false` | Starts the app with the phone. |
| `idlescreen_softkey` | `true` or `false` | `false` | Adds an idle screen softkey for the app. |
| `setting` | `{ name: "..." value: "..." }` | None | Repeated.  A setting passed to the app. |

## `ringtone`

| Field | Value | Default | Description |
| --- | --- | --- | --- |
| `name` | Text | Required | The object's name. |
| `tone.file.url` | File name or URL | None | The sound file, fetched from the network's `file_url_prefix`. |
| `tone.display` | Text | The object's name | The ringtone's name on the phone. |

## `alert`

| Field | Value | Default | Description |
| --- | --- | --- | --- |
| `name` | Text | Required | The object's name. |
| `alert.alert_info` | Text | None | The `Alert-Info` value that selects the alert.  Required. |
| `alert.ring_type` | `RING_TYPE_NORMAL`, `RING_TYPE_RING_ANSWER`, `RING_TYPE_VISUAL`, or `RING_TYPE_ANSWER` | `RING_TYPE_NORMAL` | How the phone alerts the user: rings, rings once and answers, shows the call without ringing, or answers at once. |
| `alert.ringtone` | Name of a ringtone | None | The alert's ringtone. |

Every phone also has four built-in alerts:

| `Alert-Info` | Ring type |
| --- | --- |
| `normal` | `RING_TYPE_NORMAL` |
| `ring-answer` | `RING_TYPE_RING_ANSWER` |
| `visual` | `RING_TYPE_VISUAL` |
| `intercom` | `RING_TYPE_ANSWER` |

## `multicastpage`

| Field | Value | Default | Description |
| --- | --- | --- | --- |
| `name` | Text | Required | The object's name. |
| `listener.address` | Multicast address | None | The address that the phone listens on. |
| `listener.port` | Port | None | The port that the phone listens on. |
| `listener.name` | Text | The object's name | The page's name on the phone. |
| `listener.priority` | Number | None | Priority relative to other pages. |
| `listener.interrupt_calls` | `PAGE_INTERRUPT_NO`, `PAGE_INTERRUPT_HOLD`, or `PAGE_INTERRUPT_DROP` | `PAGE_INTERRUPT_NO` | What a page does during a call: with `HOLD`, the phone holds the call and plays the page; with `DROP`, the phone drops the page. |

## `translation`

Each `folder` gives a voicemail folder the name that the phone displays:

```txt
translation {
  name: "de_DE"
  folder { folder: "INBOX" name: "Eingang" }
  folder { folder: "Work" name: "Arbeit" }
}
```
