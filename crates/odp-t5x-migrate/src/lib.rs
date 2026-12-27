//! Moving a Yealink T5 from its stock firmware 96.86.0.20 and later to Open
//! Desk Phone.  The installer starts `odp-t5x-migrate` as root on the stock
//! firmware, through the shell command that the phone's auto provisioning
//! runs for a config file ([`crate::protocol`]).  From 96.86.0.20 on, the
//! stock updater takes only firmware that Yealink signed, and stock's
//! U-Boot starts only systems that Yealink signed, so the installer's usual
//! way onto the phone is closed.  The program writes Open Desk Phone's boot
//! loader in front of stock's U-Boot, in the partition `uboot`, and the
//! firmware into the bank that stock does not run from.  The loader starts
//! the firmware at the next restart, and starts stock's U-Boot, which stays
//! in the partition, whenever Open Desk Phone does not come up.
//!
//! This library is what the installer and the program share; the program
//! itself is the feature `tool`.
//!
//! # Interface
//!
//! ```text
//! odp-t5x-migrate --installer URL/ --model T54W --sha256 HEX [--force]
//! ```
//!
//! - `--installer`: the visit's directory on the installer's HTTP server,
//!   ending in `/`.
//! - `--model`: the model the installer installs, such as `T54W`.  The
//!   program checks the phone's hardware version against it.  `--force`
//!   accepts a phone of another model of the series.
//! - `--sha256`: the SHA-256 of this program, in hex.  Stock's BusyBox on
//!   96.86 has no tool that checks a download, so the program checks itself
//!   before it changes anything.
//!
//! The program detaches from its session, ignores `SIGHUP` and `SIGPIPE`,
//! and refuses to run twice at once.  Over HTTP under `URL/`:
//!
//! - `GET t5x-boot0.img` and `GET firmware.rom`: the loader's image and the
//!   `.rom`, which the program reads once, in order.
//! - `PUT backup/<name>`, with a `content-length`, answered with 200 and
//!   the SHA-256 of what the installer stored, in hex.  The program checks
//!   the hash, and refuses to go on when the hash differs.  The backups:
//!   `mtd1-uboot.bin` (the 1 MiB of the partition `uboot`, as stored) and
//!   `mtd1-uboot.oob` (the 64 out-of-band bytes of each of its pages).
//! - `POST status`, a [`protocol::Status`] line as the body, answered with
//!   200 to go on, or another code, such as 409, to stop the program before
//!   its next step.  The program retries a status for 10 minutes while the
//!   installer does not answer.
//!
//! Status lines are `<step> run <permille|-> <text>`, `<step> fail <why>`,
//! and `restart done`, with the steps of [`protocol::Step`]: `check`,
//! `backup`, `loader`, `firmware`, and `restart`.  A step's first line has
//! `-`.  A failure of `check` or `backup` ends in "; flash unchanged", one
//! of `loader` in "; stock starts as before" (the program erased the first
//! block of the partition again), and one of `firmware` in "; stock starts
//! as before, and the migration can run again".  The program exits with
//! status 1.
//!
//! After `restart done` and a 200, the program restarts the phone through
//! the keypad's watchdog, as stock's updater does, and does not return.

pub mod protocol;

mod carried;

pub use carried::{Carried, CarriedError, carried};
