//! The loader's NAND access ([`odp_boot_slots::nand`]), and [`Bootenv`],
//! which erases and programs only `bootenv`'s blocks.

use core::ops::Range;

pub use odp_boot_slots::nand::{Error, Nand, PAGE_LEN, PAGES_PER_BLOCK, PartFlash, read};
use opendeskphone_ctrl::{Flash, Geometry};

use crate::layout::{BLOCK, BOOTENV, PAGE};

const _: () = assert!(PAGE == odp_boot_slots::nand::PAGE && BLOCK == odp_boot_slots::nand::BLOCK);

/// The only blocks that [`Bootenv`] erases or programs.
pub const BOOTENV_BLOCKS: Range<u32> =
    BOOTENV.offset / BLOCK..(BOOTENV.offset + BOOTENV.size) / BLOCK;

/// The `bootenv` partition as [`Flash`], for [`crate::store`]: a
/// [`PartFlash`] of [`BOOTENV`].
pub struct Bootenv<'a, N>(pub &'a mut N);

impl<N: Nand> Bootenv<'_, N> {
    fn part(&mut self) -> PartFlash<'_, N> {
        PartFlash {
            nand: self.0,
            part: BOOTENV,
        }
    }
}

impl<N: Nand> Flash for Bootenv<'_, N> {
    type Error = Error<N::Error>;

    fn geometry(&self) -> Geometry {
        Geometry {
            size: BOOTENV.size.into(),
            erase_size: BLOCK,
            write_size: PAGE,
        }
    }

    fn is_bad(&mut self, off: u64) -> Result<bool, Self::Error> {
        self.part().is_bad(off)
    }

    fn read(&mut self, off: u64, buf: &mut [u8]) -> Result<(), Self::Error> {
        self.part().read(off, buf)
    }

    fn erase(&mut self, off: u64) -> Result<(), Self::Error> {
        self.part().erase(off)
    }

    fn write(&mut self, off: u64, data: &[u8]) -> Result<(), Self::Error> {
        self.part().write(off, data)
    }
}

#[cfg(test)]
mod tests {
    use odp_boot_slots::nand::testing::{Chip, Op};

    use super::*;
    use crate::layout::FLASH_SIZE;

    #[test]
    fn bootenv_writes_only_its_blocks() {
        let mut chip = Chip::default();
        let page = [0; PAGE_LEN];
        for block in 0..FLASH_SIZE / BLOCK {
            let off = u64::from(block * BLOCK).wrapping_sub(BOOTENV.offset.into());
            let mut env = Bootenv(&mut chip);
            let erased = env.erase(off);
            let programmed = env.write(off.wrapping_add(PAGE.into()), &page);
            if BOOTENV_BLOCKS.contains(&block) {
                assert_eq!((erased, programmed), (Ok(()), Ok(())), "block {block}");
                let first = block * PAGES_PER_BLOCK;
                assert_eq!(chip.ops, [Op::Erase(block), Op::Program(first + 1)]);
            } else {
                assert_eq!(
                    (erased, programmed),
                    (Err(Error::Refused), Err(Error::Refused)),
                    "block {block}"
                );
                assert_eq!(chip.ops, [], "block {block}");
            }
            chip.ops.clear();
        }
        let mut env = Bootenv(&mut chip);
        let last = u64::from(BOOTENV.size) - u64::from(PAGE);
        assert_eq!(env.write(last, &[0; 2 * PAGE_LEN]), Err(Error::Refused));
        assert_eq!(env.write(u64::MAX - 1, &page), Err(Error::Refused));
        assert_eq!(env.write(1, &page), Err(Error::Refused));
        assert_eq!(env.erase(u64::from(PAGE)), Err(Error::Refused));
        assert_eq!(chip.ops, []);
    }
}
