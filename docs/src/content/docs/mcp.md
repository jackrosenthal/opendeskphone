---
title: "MCP server"
description: Let an AI assistant manage the phone's alarms and settings.
---

The phone can run an MCP (Model Context Protocol) server, through which an AI assistant such as Claude reads and changes the phone's alarms and settings.  For example, you can ask your assistant to set a wake-up alarm for weekdays at 6:30, or to change the phone's ringtone.

The MCP server is off by default.  When on, the server answers at `http://<phone>/mcp`, whether or not the web interface is enabled.

## Turn on the MCP server

In the web interface, go to the **System** page, and use the **MCP Server** card to turn the server on and set a password.

Or, from DPMA, set [`opendeskphone_mcp_enabled`](open-dpma/opendeskphone-options.md#opendeskphone_mcp_enabled) and [`opendeskphone_mcp_password`](open-dpma/opendeskphone-options.md#opendeskphone_mcp_password).

Without a password, anyone who can reach the phone over the network can change the phone's settings through the MCP server.  Set a password unless the phone's network is trusted.

Over plain HTTP, the password crosses the network in the clear.  HTTPS (`https://<phone>/mcp`) encrypts the password, but uses the phone's self-signed certificate, which most MCP clients refuse until you trust the certificate.

## Connect a client

Give your client the server's address, and the password as a bearer token.  For example, with Claude Code:

```sh
claude mcp add --transport http phone http://<phone>/mcp --header "Authorization: Bearer <password>"
```

Without a password, leave out `--header`.

## Tools

| Tool | What it does |
| --- | --- |
| `get_alarms` | Lists the alarms, the tones they can ring with, and the next time an alarm rings. |
| `set_alarm` | Adds an alarm, or changes an alarm's time, days, tone, or whether the alarm is on. |
| `remove_alarm` | Removes an alarm. |
| `snooze_alarm` | Snoozes the ringing alarm. |
| `dismiss_alarm` | Ends the ringing or snoozed alarm. |
| `list_settings` | Lists the phone's settings, by the stock firmware's setting IDs.  Passwords come back empty. |
| `set_settings` | Changes settings by ID. |

The tools check changes the way the web interface does: a setting that the provisioning server froze can't be changed.  The tools change only the stock settings, so the Open Desk Phone settings (`opendeskphone_*`), including the MCP server's switch and password, and the web interface's password can't be changed through the tools.
