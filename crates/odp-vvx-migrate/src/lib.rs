//! Moving a Polycom VVX from its stock firmware to Open Desk Phone.  The
//! installer starts `odp-vvx-migrate` as root on the stock firmware (Linux
//! 2.6.27.18).  The program checks the phone, backs it up to the installer,
//! writes the recovery program and the boot state where stock does not boot
//! from, and starts the loader from RAM with the RAM-boot module
//! ([`ramboot`]).  The loader starts the recovery program, which fetches
//! the firmware package from the installer by TFTP and installs the package,
//! the loader in `BootBlock` first.  `odp-vvx-migrate` never writes
//! `BootBlock`.
//!
//! This library is what the installer and the program share; the program
//! itself is the feature `tool`.
//!
//! # Interface
//!
//! ```text
//! odp-vvx-migrate --installer URL/ --model VVX400 --loader-sha256 HEX --recovery-sha256 HEX [--package PACKAGE] [--force]
//! ```
//!
//! - `--installer`: the visit's directory on the installer's HTTP server,
//!   ending in `/`.
//! - `--model`: the model the installer installs, such as `VVX400`, whose
//!   flash layout the program writes.  `--force` accepts a phone of another
//!   of these models with the same flash size, never a board Open Desk
//!   Phone does not support.
//! - `--loader-sha256` and `--recovery-sha256`: the SHA-256 of
//!   [`protocol::LOADER`] (`vvx-boot0.img`) and of
//!   [`protocol::RECOVERY`] (the model's recovery uImage), in hex.
//! - `--package`: the firmware package, as `<server>:<port>/<size>/<SHA-256>`.
//!   The program saves this with the phone's address, prefix length, and
//!   gateway in the boot state, and the recovery takes no other file from that
//!   server.  Without `--package`, the recovery waits for a server at the
//!   recovery's usual address.
//!
//! The program detaches from its session, ignores `SIGHUP` and `SIGPIPE`,
//! sets its `oom_adj` to −17, and refuses to run twice at once.  Over HTTP
//! under `URL/`:
//!
//! - `GET loader.img` and `GET recovery.uimage`, answered with 200.
//! - `PUT backup/<name>`, with a `content-length`, answered with 200 and
//!   the SHA-256 of what the installer stored, in hex.  The program checks
//!   the hash, and refuses to go on when the hash differs.  The backups:
//!   `mtd0-boot.bin` (`uboot-config-nand` from 0 to 0x280000, or 0x2a0000
//!   on 128 MiB of flash, through the ECC), `mtd0-boot.oob` (the 64
//!   out-of-band bytes of each of its pages, raw), `stock-kernel.bin` (the
//!   stock slot's element, then, on the VVX 101, the slot's second half,
//!   at the offset and length of the manifest's `stock-fs` line), `ffs0.tar`
//!   (every file of `/ffs0`), `regs` (ChipC's words from 0x80000000 to
//!   0x80000100, `address value` per line), `bootrom.bin` (64 KiB from
//!   0x30000000, when the bus allows the read), `cmdline`, `mtd`,
//!   `cpuinfo`, `uname`, and `kallsyms`, and `manifest` last, which lists
//!   each file's length and SHA-256, the hardware descriptor, the bad
//!   blocks, and the hashes of `BootL1` and `BootBlock`.
//! - `POST status`, a [`protocol::Status`] line as the body, answered with
//!   200 to go on, or another code, such as 409, to stop the program before
//!   its next step.  The program retries a status for 10 minutes while the
//!   installer does not answer.
//!
//! Status lines are `<step> run <permille|-> <text>`, `<step> fail <why>`,
//! and `ramboot done`, with the steps of [`protocol::Step`]: `check`,
//! `backup`, `normalize`, `recovery`, `bootenv`, and `ramboot`.  A step's
//! first line has `-`.  A failure of `check` or `backup` ends in "; flash
//! unchanged", a later one in "; stock starts as before, and the migration
//! can run again", and the program exits with status 1.  From `normalize`
//! on, stock's `polylauncher`, `polyupdater`, and `polyapp` are stopped,
//! and they go on after a failure.
//!
//! After `ramboot done` and a 200, the program loads the RAM-boot module
//! and does not return: the phone leaves Linux, and the loader starts the
//! recovery program, which asks for the package.  A `ramboot fail` after
//! `ramboot done` means the kernel refused the module.  Until the recovery
//! writes the loader, a power cycle starts stock.

pub mod protocol;
pub mod ramboot;
