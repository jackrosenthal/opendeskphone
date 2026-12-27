//! What the migration needs of the stock firmware, and of the installer.

use std::io::Read;

use odp_t5x_migrate::protocol::Status;
use opendeskphone_state::UpdatePhase;

use crate::uboot::Flash;

pub trait System {
    /// The kernel command line, with the running bank and the hardware
    /// version.
    fn cmdline(&mut self) -> Result<String, String>;
    /// The partition `uboot`, for reads and writes.
    fn uboot(&mut self) -> Result<Box<dyn Flash + '_>, String>;
    /// Installs the `.rom` that `rom` reads once, in order, into the bank
    /// that stock does not run from, and answers the version.  `phase` gets
    /// each phase of the installation.
    fn install(
        &mut self,
        rom: &mut dyn Read,
        phase: &mut dyn FnMut(UpdatePhase),
    ) -> Result<String, String>;
    /// Restarts the phone.
    fn restart(&mut self);
}

/// The installer's side of `odp_t5x_migrate`'s interface.
pub trait Installer {
    fn fetch(&mut self, name: &str) -> Result<Vec<u8>, String>;
    /// The `.rom`: its length in bytes, and a reader of it.
    fn rom(&mut self) -> Result<(u64, Box<dyn Read + Send>), String>;
    /// Uploads backup `name`, `len` bytes from `data`, and answers the
    /// SHA-256 the installer took of what the installer stored.
    fn backup(&mut self, name: &str, len: u64, data: &mut dyn Read) -> Result<[u8; 32], String>;
    /// Answers whether the installer lets the migration go on.
    fn report(&mut self, status: &Status) -> Result<bool, String>;
}
