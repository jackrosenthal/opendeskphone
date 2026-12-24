//! What the readers and the writers of a flash chip need from its driver.

pub const PAGE: usize = 2048;
pub const BLOCK_PAGES: u32 = 64;

/// The flash does not answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NoAnswer;

pub trait Flash {
    fn is_bad(&mut self, block: u32) -> Result<bool, NoAnswer>;
    /// Reads from the byte `column` of `page`.  Success tells only that the
    /// chip answered: the data can be corrupt.
    fn read(&mut self, page: u32, column: usize, buf: &mut [u8]) -> Result<(), NoAnswer>;
}

pub trait Program: Flash {
    /// Returns whether the chip reports success.
    fn erase(&mut self, block: u32) -> Result<bool, NoAnswer>;
    /// Writes an erased page.  Returns whether the chip reports success.
    fn program(&mut self, page: u32, data: &[u8]) -> Result<bool, NoAnswer>;
    fn mark_bad(&mut self, block: u32) -> Result<(), NoAnswer>;
}
