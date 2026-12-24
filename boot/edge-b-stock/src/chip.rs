use odp_edge_b_boot::Env;

use crate::error::Result;

/// The phone's NAND flash and boot state.  Offsets count from the chip's
/// start.
pub trait Chip {
    fn is_bad(&mut self, offset: u32) -> Result<bool>;
    fn mark_bad(&mut self, offset: u32) -> Result<()>;
    /// Reads with ECC.  `offset` and `buf` are whole pages.
    fn read(&mut self, offset: u32, buf: &mut [u8]) -> Result<()>;
    /// Reads pages as stored, without ECC: each page's data, then the
    /// page's out-of-band bytes.
    fn read_raw(&mut self, offset: u32, buf: &mut [u8]) -> Result<()>;
    /// Programs a page with `data`, at most a page, padded with `0xff`.
    fn program(&mut self, offset: u32, data: &[u8]) -> Result<()>;
    /// Erases the block at `offset`.
    fn erase(&mut self, offset: u32) -> Result<()>;

    fn env(&mut self) -> Result<Env>;
    fn save(&mut self, env: &Env) -> Result<()>;

    fn feed_watchdog(&mut self);
    /// Whether [`Chip::hold`] can succeed.
    fn can_hold(&self) -> bool {
        true
    }
    /// Keeps the process from being stopped until [`Chip::release`].
    fn hold(&mut self) -> Result<()> {
        Ok(())
    }
    fn release(&mut self) {}
}

/// Runs `f` with the process held, and releases the process after.
pub fn held<T>(chip: &mut dyn Chip, f: impl FnOnce(&mut dyn Chip) -> Result<T>) -> Result<T> {
    chip.hold()?;
    let result = f(chip);
    chip.release();
    result
}
