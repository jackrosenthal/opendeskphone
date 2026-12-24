//! What the migration needs of the stock firmware, and of the installer.

use std::io::{self, Read};
use std::net::Ipv4Addr;

use odp_vvx_migrate::protocol::Status;
use opendeskphone_hal::Mtd;

/// A regular file under a directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// The path from the directory.
    pub path: String,
    pub len: u64,
    pub mode: u32,
    pub mtime: u64,
}

pub trait System {
    fn mtd(&mut self) -> &mut dyn Mtd;
    /// The out-of-band bytes of the page at `offset` in partition `mtdN`,
    /// as stored.
    fn oob(&mut self, index: u32, offset: u64) -> io::Result<[u8; 64]>;
    fn read(&mut self, path: &str) -> io::Result<Vec<u8>>;
    /// The regular files under `dir`, by path.
    fn files(&mut self, dir: &str) -> io::Result<Vec<Entry>>;
    fn open(&mut self, path: &str) -> io::Result<Box<dyn Read>>;
    /// Reads 32-bit registers by physical address.
    fn peek(&mut self, addr: u32, words: usize) -> io::Result<Vec<u32>>;
    /// Reads `len` bytes of physical memory from `addr`, without the
    /// program failing when the bus refuses the read.
    fn phys(&mut self, addr: u32, len: usize) -> io::Result<Vec<u8>>;
    /// Stops the processes whose name is `name` or starts with `name-`,
    /// and answers how many.
    fn stop(&mut self, name: &str) -> io::Result<usize>;
    /// Lets the processes [`System::stop`] stopped go on.
    fn resume(&mut self);
    /// Feeds the SoC's watchdog from now on, if the watchdog runs, and
    /// answers whether the watchdog runs.
    fn feed_watchdog(&mut self) -> io::Result<bool>;
    /// The phone's address towards `server`.
    fn address(&mut self, server: Ipv4Addr) -> io::Result<Ipv4Addr>;
    fn sync(&mut self);
    /// Loads the RAM-boot module, which does not return when the module
    /// starts the loader.
    fn init_module(&mut self, module: &[u8]) -> io::Result<()>;
}

/// The installer's side of [`odp_vvx_migrate::protocol`].
pub trait Installer {
    fn fetch(&mut self, name: &str) -> Result<Vec<u8>, String>;
    /// Uploads backup `name`, `len` bytes from `data`, and answers the
    /// SHA-256 the installer took of what the installer stored.
    fn backup(&mut self, name: &str, len: u64, data: &mut dyn Read) -> Result<[u8; 32], String>;
    /// Answers whether the installer lets the migration go on.
    fn report(&mut self, status: &Status) -> Result<bool, String>;
}
