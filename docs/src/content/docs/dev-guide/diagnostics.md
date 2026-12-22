---
title: "Logs and diagnostics"
---

## Log locations

| Source | Destination | Retention |
| --- | --- | --- |
| Main role | A ring buffer in the main role's memory, which `dphone log` and the **Logs** page show | Until the main role restarts |
| Init role | The kernel log | Until the phone restarts |
| Kernel | The kernel log, and the [crash records](#crash-records) | Across a reset, but not a power loss |

On a phone, the main role logs at the info level and above; with `--verbose`, the simulator logs at the debug level.

To keep the main role's log across a restart of the main role, save the log on the workstation:

```sh
ssh root@192.0.2.20 dphone log -f | tee phone.log
```

The **Logging** card of the **System** page also sends every entry to a syslog server.

## Kernel log

The init role writes to the kernel log, so `dmesg` shows the kernel's messages and the init role's decisions in one sequence: the modules loaded, each start and failure of the main role, a start in safe mode, the trial boot, and a rollback to the previous bank.  When the main role does not stay up, check `dmesg` first: the main role's ring buffer disappears with the failed process.

## Crash records

The kernel keeps two records in memory that survives a reset:

- **The panic log.**  At the next start after a kernel panic, the main role moves the last 8 KiB of the kernel log to `/nvdata/opendeskphone/crash/`, replacing the records of any earlier panic, and logs a message.  `dphone crashlog` prints the saved records.
- **The console output.**  `/sys/fs/pstore/console-ramoops-0` holds the last 8 KiB of the kernel's console output before a restart without a power loss, e.g., a watchdog reset, until the next restart.  After an unexplained restart, the file shows what the kernel printed last.

## Runtime state

- **`dphone health`** shows why a [trial boot](firmware-updates.mdx#trial-boot) is unconfirmed: the health report that the command shows also confirms the trial.  Subsystem health shows elsewhere: a subsystem whose loop has stopped shows as degraded on the phone's **Subsystems** status screen, on the web interface's dashboard, in `dphone state health`, and in the `opendeskphone_subsystem_health` metric, and the log records the stop.
- **`dphone state`** dumps the state store, which every subsystem publishes to and the user interface, the web interface, and the commands read.  When the screen or the web interface disagrees with what the phone is doing, the dump shows whether the state or the display is wrong.

## Web interface

- **Screen** mirrors the phone's display, with clickable phone keys.  The D80 has no keys: a click on the D80's mirrored screen is a tap, and a drag is a finger's drag.
- **Shell** is a root shell in the browser, with the shell and commands of an SSH session.  The page works without an SSH key and with the SSH setting off.

## Metrics

`GET /metrics` returns metrics in the Prometheus text format, without a login.  The endpoint is on by default; turn the endpoint off with the **Prometheus metrics** switch in the **Logging** card of the **System** page, or with [`opendeskphone_metrics_enabled=no`](../open-dpma/opendeskphone-options.md#opendeskphone_metrics_enabled) on the PBX.
