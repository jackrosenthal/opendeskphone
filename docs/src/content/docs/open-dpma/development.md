---
title: "Development"
---

Open DPMA is in `open-dpma/` of the Open Desk Phone repository:

| Path | Contents |
| --- | --- |
| `open-dpma/crates/` | The module (`res_open_dpma`) and its libraries.  The firmware uses two of them, `dpma-proto` and `dpma-bytes`. |
| `open-dpma/tests/` | The crate `dpma-tests`: the test suites and their tools, which `cargo doc -p dpma-tests --open` documents. |
| `open-dpma/tools/` | The crate `dpma-xtask`, run as `cargo xtask` in `open-dpma/`, and the test image, `tools/Containerfile`: the suites run in a container that holds one pinned Asterisk release. |

The crates are members of the repository's Cargo workspace, which also holds the firmware, and take their version from it, so Cargo commands name the packages of Open DPMA.  Run the commands on this page in `open-dpma/`, where `cargo xtask` is Open DPMA's (`open-dpma/.cargo/config.toml`) and not the firmware's.  Paths on this page are in `open-dpma/`, except `target/`, which is the repository's.  To build the module, see [Building from source](installation.md#building-from-source).

## Tests

The crates' tests run on the host:

```sh
cargo test -p dpma-bytes -p dpma-proto -p dpma-tests -p dpma-xtask
```

With `ASTERISK_SOURCE_DIR` set, add `-p dpma-sys -p dpma-ast`; the module's test binary cannot link outside Asterisk.  On the host, the suites are skipped, since they need the test container.  The container needs podman or docker; Asterisk and its build dependencies are in the image.

```sh
cargo xtask test                     # every suite against the newest release
cargo xtask test --asterisk 22 -j 2  # every suite against Asterisk 22, two at a time
cargo xtask test session ami         # two suites
cargo xtask ci --asterisk 23         # what each CI job runs
```

Runs for different releases can run at the same time.

## `cargo xtask`

| Command | Description |
| --- | --- |
| `cargo xtask test [--asterisk VERSION] [-j N] [SUITE...\|all]` | Runs suites, each in a fresh container of the release's [test image](#test-image), which is built first if the engine does not have it, several at a time.  The suites need the container's Asterisk. |
| `cargo xtask ci [--asterisk VERSION] [-j N]` | The CI job of `.github/workflows/ci.yml`, in fresh containers of the release's image, so that CI is one command that also runs locally. |
| `cargo xtask headers [--asterisk VERSION]` | Copies the configured Asterisk headers out of the release's image into `target/container/<release>/asterisk-headers`, once per image, and prints that directory.  A build on the host needs the headers for bindgen (`ASTERISK_SOURCE_DIR`), and these match the images exactly. |
| `cargo xtask majors` | Prints the pinned major versions as a JSON array, for the CI matrix. |

| Option | Description |
| --- | --- |
| `--asterisk VERSION` | The release: a major version (`22`) or a release (`22.11.0`) pinned in `tools/asterisk-versions`.  The default is the newest.  Each release has its own image. |
| `-j N`, `--jobs N` | How many suites run at the same time, each in its own container, to limit the load.  The default is the number of CPUs. |
| `SUITE...` or `all` (`test`) | The [suites](#suites) to run; without any, or with `all`, every suite. |

`$DPMA_ENGINE` names the container engine, as a command name or path, for machines that have both engines; without it, the xtask uses `podman` when it is on the `PATH`, else `docker`.  `cargo xtask <command> --help` describes each command.  `cargo xtask inside` is the part of `test` and `ci` that runs in the container, not for direct use.

## Test image {#test-image}

`tools/Containerfile` builds one image per pinned release:

| Path | Contents |
| --- | --- |
| `/opt/asterisk` | Asterisk, installed with `--prefix=/opt/asterisk`: the test instance.  Writable by every user, since the tests run as the host user's user ID. |
| `/opt/asterisk-conf` | The scratch configuration: the samples with `tools/asterisk-conf/` on top.  Each suite's preparation copies it into `/opt/asterisk/etc/asterisk`. |
| `/opt/asterisk-headers` | The configured headers that bindgen reads (`ASTERISK_SOURCE_DIR`). |
| `/usr/local/rustup`, `/usr/local/cargo` | Rust. |

The menuselect option BUILD_NATIVE (`-march=native`) is off, so that an image built on one machine runs on any CPU of its architecture.

The image's tag is `open-dpma-asterisk:<release>-<hash>`, where the hash covers the Containerfile, the pin, and `tools/asterisk-conf/`: a change to any of them builds a new image, and anything else reuses the image that the engine has.  Remove old images with the engine's `image prune` or `rmi`.

The Asterisk releases are pinned, with their tarballs' SHA-256 checksums, in `tools/asterisk-versions`, and bumped there by hand.  bindgen generates the same bindings from the headers of every pinned release.  The module carries no build options checksum, as the original module does not, so Asterisk loads it whatever its build options.

## Test container

`test` and `ci` start fresh containers of the image and remove each one when it is done:

- **Network:** `--network none`, a network namespace of its own whose only interface is `lo`.  The tests and Asterisk run in it together, as on one machine; no traffic reaches a real network, and runs for different releases never clash.  The xtask turns multicast on for `lo`, as root in the container (`--cap-add NET_ADMIN`), for the mDNS checks of `apps-discovery`.
- **Mounts:** the repository, with the work in its `open-dpma/`; `target/container/<release>/` for what the run writes; and `target/container/cargo/` as `CARGO_HOME`, the crates cache that the releases share.  The container has no network, so the xtask fetches the crates into that cache on the host first.
- **User:** the work runs as the container user that is you: the owner of `target/container/<release>/` as the container sees it.  That is root for a rootless engine, and your user and group IDs for a rootful one or for a rootless podman with `--userns=keep-id`.  So every file that the run writes into the repository and `target/` is yours.  `--cap-drop DAC_OVERRIDE` makes root respect file permissions as your user would (`methods-calls` checks that a read-only phonebook file cannot be written).
- **SELinux:** `--security-opt label=disable`, so that the container can use the mounts without relabeling them.

A run has two steps.  First, one container (`cargo xtask inside build`) builds the devtest module and the suites' test binaries.  Then every suite runs in a fresh container, up to `-j` at a time: the suite's prebuilt binary runs directly, not through Cargo, so that the suites do not wait on the target directory's lock.

The suites reach Asterisk only through `dpma_tests::harness::Instance`, the installation in `/opt/asterisk`.  SIP listens on 127.0.0.1:15060 (UDP and, with the simulator setup, TCP), and AMI on 127.0.0.1:15038 (user `test`, secret `test`); the CLI goes through the control socket.  Asterisk's console output goes to `/opt/asterisk/ast-console.log`, and its log to `/opt/asterisk/var/log/asterisk/messages.log`.

## Suites

Most suites install their own configuration into the instance, and several cannot share it, so each suite prepares the instance itself.

| Suite | Checks |
| --- | --- |
| `session` | Sessions and the phone protocol, with the phone simulator |
| `config-xml` | The configuration, contacts, and user list documents |
| `config-proto` | The protobuf configuration and contact lists of Open Desk Phone devices, and the XML of the phones that do not ask for them |
| `config-txtpb` | `open_dpma.txtpb`: the phones get the same configurations and stock documents as in `config-xml`, and the settings that only this format has |
| `users-runtime` | Tokens, lookups, presence, and authentication incidents |
| `methods-vm` | The voicemail methods |
| `methods-calls` | The queue, parking, recording, phonebook, and echo methods |
| `pjsip-helpers` | The module's PJSIP side: the endpoint identifier, the dialog-info supplement, and line locking |
| `request-handlers` | Every request type in every authentication mode, and the phone users' runtime over real sessions |
| `ami` | The DPMAMessage actions, requests forwarded to AMI, and reconfigure |
| `apps-discovery` | The dialplan applications, the mDNS responder, and unloading and loading the module |
| `app-data` | The app data of Open Desk Phone phones: the store, its tenants, simultaneous writers, and who hears of a change |
| `ata` | ATA provisioning through the DPMA client: by MAC, by a user and PIN, with a saved token, after a configuration update, and with no server; and the firmware offered to each model |

Each suite is the test target of its name, and keeps its output in `target/container/<release>/logs/<suite>.log`.  The rustdoc at the top of each suite's `tests/suites/<suite>/main.rs` describes what the suite checks.

Timing that the original module defines is tested with test-only knobs of the devtest build (`dpmadev`) rather than by waiting.  Otherwise the suites wait for events rather than for fixed times, except where they check that an event does not happen.

After the suites pass, `cargo xtask ci` builds the module as it is published (the Cargo profile `module`, without devtest), checks that the module needs no newer glibc than the minimum that [Requirements](installation.md#requirements) states (`GLIBC_BASELINE` in `tools/src/ci.rs`), and smoke-tests the module in the container's Asterisk.

## Simulator and AMI client

The binaries of `dpma-tests` talk to the test instance by default, so they work inside the test container.  `cargo run -p dpma-tests --bin <name> -- --help` describes their options.

| Binary | Description |
| --- | --- |
| `dpma-sim` | The phone simulator (`dpma_tests::sim`) |
| `dpma-ami` | Sends an AMI action and prints the response and the events that follow it, or listens for events (`dpma_tests::ami`) |

The simulator speaks the protocol with `dpma-proto`.  The simulator mints its identity as the phones do, with the provisioning CA's key, so the module trusts it without setup.  Real phones do not accept the test AppServer certificate, but the simulator checks the module's certificate against the CAs that the original module trusts.  The rustdoc of `dpma_tests::harness::fixtures::SIM_CONF` describes the simulator's test configuration and its phones.

## CI and releases

`.github/workflows/ci.yml` runs `cargo xtask ci` for each pinned major version, natively on x86_64 and aarch64, with the test images kept in the Actions cache.  A pushed tag `vX.Y.Z` that names the workspace version publishes a GitHub Release of the firmware images and the modules.
