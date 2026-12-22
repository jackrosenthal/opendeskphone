---
title: "dphone command"
---

The firmware's program, `dphone`, is also the phone's command-line tool.  Run the commands in a shell on the phone: over [SSH or the serial console](ssh-and-serial-console.md), or on the **Shell** page of the web interface.  `dphone --help` lists the commands; `dphone <command> --help` shows one command's arguments and options.

## Local and remote commands

- **Local commands** run in the calling process and work while the main role is down or in safe mode.  The end of `dphone --help` lists them.
- **Remote commands** go over a local socket to the main role, which does the work and returns the output.  Safe mode starts only the network of the subsystems, so `dphone net` works there, and `audio`, `dsp`, `hal`, `ehs`, and `expansion` report the subsystem unavailable.

The root file system has no separate programs for the system commands: `reboot`, `dmesg`, `ps`, `mount`, `modprobe`, and the rest are links to `dphone`, so `dmesg` and `dphone dmesg` are the same command.

On a phone, the init role starts the main role; run `dphone main` directly only for the [simulator](simulator.md).

`dphone update recovery` works on the VVX series too, although the command's help names only the Edge B.

## Configuration

A setting is named by the setting's path, e.g., `network.dhcp` or `wifi.Office.passphrase`.  A list of values, such as the static DNS servers, is one setting, whose value is a list in the protobuf text format:

```sh
dphone config set network.static_ipv4.dns '["192.0.2.53", "192.0.2.54"]'
```

## Screenshots

To view a phone's screen on the workstation:

```sh
ssh root@192.0.2.20 dphone screenshot /tmp/screen.ppm
scp root@192.0.2.20:/tmp/screen.ppm .
```

## New commands

A remote command is a `clap` type that a subsystem defines and registers a handler for at startup.  To add the command to the command tree and to `dphone --help`, list the type in the `Remote` enumeration in `crates/opendeskphone/src/cli.rs`, whose top comments describe the design.
