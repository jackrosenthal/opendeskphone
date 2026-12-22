---
title: "Simulator"
---

Run the commands on this page from the root of the repository, in a [`nix develop` shell](building.md#cargo-workspace).

## Phone simulator

`dphone main --sim` runs the main role on the hardware layer's simulator backend, without touching the workstation's network configuration:

```sh
cargo run -p opendeskphone -- main --sim --model d60 --nvdata /tmp/opendeskphone-sim
```

The web interface's **Screen** page mirrors the simulated display and takes key presses; a new nvdata directory has the login `admin`, password `789`.  As on a phone with an empty nvdata, the simulator starts at the menu that asks for a server, and SIP binds the workstation's port 5060.

The D80 has no keys: operate the D80 by touch, either on the **Screen** page, where a click is a tap and a drag is a finger's drag, or with `dphone touch`.  The Screen page draws the D80 schematically, since no references for the D80's look have been gathered yet.

The simulator shows no built-in apps unless `--apps-root` names a directory of [staged apps](app-runtime.md#built-in-apps).  `--ringtones` and `--alarm-tones` default to the phone's paths; on a workstation, point them at `assets/ringtones` and `assets/alarm-tones`.

### `dphone` commands

The simulator's diag socket is `diag.sock` in the run directory, `.run` in the nvdata directory, not the phone's path that `dphone` uses by default:

```sh
export DPHONE_DIAG_SOCKET=/tmp/opendeskphone-sim/.run/diag.sock
cargo run -q -p opendeskphone -- key 1 2 3
cargo run -q -p opendeskphone -- screenshot /tmp/screen.ppm
```

Commands that touch flash or the kernel, such as `dphone update` and `dphone ramboot`, require a phone.

:::note[Keep the nvdata path short]
Unix socket paths are limited to about 100 characters.  With a longer path, the main role logs an error for the diag socket and keeps running, but commands cannot reach the simulator.  Use a shorter nvdata directory or a short `--run-dir`.
:::

## Web interface simulator

The example program `sim` of `crates/opendeskphone-web` runs the real web server on mock state, for work on the web interface:

```sh
cargo run -p opendeskphone-web --example sim -- --model d60 --port 8480
```

The example's display shows the keys that are pressed, not the phone's user interface, and on a touchscreen model, a cross where the finger is.

For live reload, `pnpm dev` in `web/` proxies API requests to the example on port 8480, or to the phone that `PHONE_URL` names.

After changing the service definitions in `proto/`, run `pnpm gen` in `web/`, which needs buf, to regenerate `web/src/gen`.  The generated code is committed, so a build needs neither buf nor the buf plugin.
