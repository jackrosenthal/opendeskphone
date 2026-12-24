use odp_boot_recovery::Error;
use odp_boot_slots::nand::{Nand, PAGE_LEN};
use odp_boot_slots::{Env, nand};
use odp_boot_ubi::{Flash, NoAnswer, Program};

pub trait NandMut: Nand {
    fn mark_bad(&mut self, block: u32) -> Result<(), Self::Error>;

    /// Whether the chip answered and reported a failure, e.g., a page
    /// beyond ECC's strength or a failed erase.
    fn answered(error: &Self::Error) -> bool;

    /// Prepares the flash for an installation, before the first write to a
    /// slot.  The installation saves `env` next, so an implementation that
    /// saves the boot state puts the saved state in `env`.
    fn settle(&mut self, env: &mut Env) -> Result<(), Error> {
        let _ = env;
        Ok(())
    }
}

pub(crate) fn error<N: NandMut>(error: N::Error, block: u32) -> Error {
    match N::answered(&error) {
        true => Error::FlashWrite { block },
        false => Error::FlashTimeout,
    }
}

pub(crate) fn read_error<N: NandMut>(error: nand::Error<N::Error>) -> Error {
    match error {
        nand::Error::Nand(e) if !N::answered(&e) => Error::FlashTimeout,
        _ => Error::Verify,
    }
}

/// The chip, for UBI.
pub struct Chip<'a, N>(pub &'a mut N);

/// `None` when the chip reports a failure.
fn answer<N: NandMut, T>(result: Result<T, N::Error>) -> Result<Option<T>, NoAnswer> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(e) if N::answered(&e) => Ok(None),
        Err(_) => Err(NoAnswer),
    }
}

impl<N: NandMut> Flash for Chip<'_, N> {
    fn is_bad(&mut self, block: u32) -> Result<bool, NoAnswer> {
        // A block without a readable mark is left alone.
        Ok(answer::<N, _>(self.0.is_bad(block))?.unwrap_or(true))
    }

    fn read(&mut self, page: u32, column: usize, buf: &mut [u8]) -> Result<(), NoAnswer> {
        let mut data = [0; PAGE_LEN];
        match answer::<N, _>(self.0.read_page(page, &mut data))? {
            Some(()) => buf.copy_from_slice(&data[column..column + buf.len()]),
            // Neither an erased page nor a header.
            None => buf.fill(0),
        }
        Ok(())
    }
}

impl<N: NandMut> Program for Chip<'_, N> {
    fn erase(&mut self, block: u32) -> Result<bool, NoAnswer> {
        Ok(answer::<N, _>(self.0.erase_block(block))?.is_some())
    }

    fn program(&mut self, page: u32, data: &[u8]) -> Result<bool, NoAnswer> {
        let mut whole = [0xff; PAGE_LEN];
        whole[..data.len()].copy_from_slice(data);
        Ok(answer::<N, _>(self.0.program_page(page, &whole))?.is_some())
    }

    fn mark_bad(&mut self, block: u32) -> Result<(), NoAnswer> {
        answer::<N, _>(self.0.mark_bad(block)).map(|_| ())
    }
}
