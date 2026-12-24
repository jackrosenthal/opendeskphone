//! What the migration needs of the stock firmware, and of the installer.

use std::io::{self, Read};
use std::net::Ipv4Addr;

use odp_edge_b_migrate::protocol::Status;
use opendeskphone_hal::Mtd;

pub trait System {
    fn mtd(&mut self) -> &mut dyn Mtd;
    fn read(&mut self, path: &str) -> io::Result<Vec<u8>>;
    /// Writes `data` to `path` and waits until the data is on storage.
    fn write(&mut self, path: &str, data: &[u8]) -> io::Result<()>;
    /// As [`System::write`], but a cut leaves `path` holding the old data or
    /// `data`, and the new data is on storage when the call returns.
    fn replace(&mut self, path: &str, data: &[u8]) -> io::Result<()>;
    /// The regular files under `dir`, by path from `dir`.
    fn files(&mut self, dir: &str) -> io::Result<Vec<String>>;
    /// Bytes free for an unprivileged user in the file system of `dir`.
    fn free(&mut self, dir: &str) -> io::Result<u64>;
    /// The SoC's boot ROM.
    fn bootrom(&mut self) -> io::Result<Vec<u8>>;
    /// The raw out-of-band bytes of partition `mtdN`'s pages, in order,
    /// and their length.
    fn oob(&mut self, index: u32) -> io::Result<(u64, Box<dyn Read + '_>)>;
    /// Runs a program and answers its output; fails when the program does.
    fn run(&mut self, program: &str, args: &[&str]) -> io::Result<String>;
    /// The phone's address towards `server`.
    fn address(&mut self, server: Ipv4Addr) -> io::Result<Ipv4Addr>;
    fn reboot(&mut self) -> io::Result<()>;
}

/// The installer's side of [`odp_edge_b_migrate::protocol`].
pub trait Installer {
    fn fetch(&mut self, name: &str) -> Result<Vec<u8>, String>;
    /// Uploads backup `name`, `len` bytes from `data`, and answers the
    /// SHA-256 the installer took of what the installer stored.
    fn backup(&mut self, name: &str, len: u64, data: &mut dyn Read) -> Result<[u8; 32], String>;
    /// Answers whether the installer lets the migration go on.
    fn report(&mut self, status: &Status) -> Result<bool, String>;
}
