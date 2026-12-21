//! The loader's NAND access: reads that skip bad blocks, and [`PartFlash`],
//! which erases and programs only one partition's blocks.

use core::fmt;
use core::ops::Range;

use opendeskphone_ctrl::{Flash, Geometry};

use crate::partition::Partition;

// Every NAND chip the loaders read has 2048-byte pages and 128 KiB blocks.
pub const PAGE: u32 = 2048;
pub const BLOCK: u32 = 128 * 1024;
pub const PAGE_LEN: usize = PAGE as usize;
pub const PAGES_PER_BLOCK: u32 = BLOCK / PAGE;

/// A NAND chip with ECC, addressed by block and page in the whole flash.
pub trait Nand {
    type Error;
    fn is_bad(&mut self, block: u32) -> Result<bool, Self::Error>;
    fn read_page(&mut self, page: u32, buf: &mut [u8; PAGE_LEN]) -> Result<(), Self::Error>;
    fn program_page(&mut self, page: u32, data: &[u8; PAGE_LEN]) -> Result<(), Self::Error>;
    fn erase_block(&mut self, block: u32) -> Result<(), Self::Error>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error<E> {
    /// The access lies outside the partition or is not whole pages.
    Refused,
    /// The partition's good blocks end before the read does.
    End,
    Nand(E),
}

impl<E: fmt::Debug> fmt::Display for Error<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused => f.write_str("access refused"),
            Self::End => f.write_str("too few good blocks"),
            Self::Nand(e) => write!(f, "NAND: {e:?}"),
        }
    }
}

#[cfg(feature = "std")]
impl<E: fmt::Debug> std::error::Error for Error<E> {}

/// Fills `buf` from the start of `part`, skipping bad blocks.
pub fn read<N: Nand>(
    nand: &mut N,
    part: &Partition,
    buf: &mut [u8],
) -> Result<(), Error<N::Error>> {
    let first = part.offset / BLOCK;
    let mut chunks = buf.chunks_mut(PAGE_LEN);
    let mut bounce = [0; PAGE_LEN];
    for block in first..first + part.size / BLOCK {
        if chunks.len() == 0 {
            break;
        }
        if nand.is_bad(block).map_err(Error::Nand)? {
            continue;
        }
        for (page, chunk) in
            (block * PAGES_PER_BLOCK..).zip(chunks.by_ref().take(PAGES_PER_BLOCK as usize))
        {
            match <&mut [u8; PAGE_LEN]>::try_from(&mut *chunk) {
                Ok(whole) => nand.read_page(page, whole),
                Err(_) => nand
                    .read_page(page, &mut bounce)
                    .map(|()| chunk.copy_from_slice(&bounce[..chunk.len()])),
            }
            .map_err(Error::Nand)?;
        }
    }
    match chunks.len() {
        0 => Ok(()),
        _ => Err(Error::End),
    }
}

/// `part` as [`Flash`], for [`crate::store`].  Offsets are relative to the
/// partition; reads and writes are whole pages.  Accesses outside the
/// partition's whole blocks are refused before any command reaches the
/// chip.
pub struct PartFlash<'a, N> {
    pub nand: &'a mut N,
    pub part: Partition,
}

impl<N: Nand> PartFlash<'_, N> {
    /// The pages of `len` bytes at `off`.
    fn pages(&self, off: u64, len: usize) -> Result<Range<u32>, Error<N::Error>> {
        let page = u64::from(PAGE);
        let block = u64::from(BLOCK);
        let first = u64::from(self.part.offset);
        let allowed = first / block * block..(first + u64::from(self.part.size)) / block * block;
        let start = first.checked_add(off);
        match (start, start.and_then(|s| s.checked_add(len as u64))) {
            (Some(s), Some(e))
                if s.is_multiple_of(page)
                    && e.is_multiple_of(page)
                    && allowed.start <= s
                    && e <= allowed.end =>
            {
                Ok((s / page) as u32..(e / page) as u32)
            }
            _ => Err(Error::Refused),
        }
    }
}

impl<N: Nand> Flash for PartFlash<'_, N> {
    type Error = Error<N::Error>;

    fn geometry(&self) -> Geometry {
        Geometry {
            size: self.part.size.into(),
            erase_size: BLOCK,
            write_size: PAGE,
        }
    }

    fn is_bad(&mut self, off: u64) -> Result<bool, Self::Error> {
        let page = self.pages(off - off % u64::from(BLOCK), PAGE_LEN)?.start;
        self.nand
            .is_bad(page / PAGES_PER_BLOCK)
            .map_err(Error::Nand)
    }

    fn read(&mut self, off: u64, buf: &mut [u8]) -> Result<(), Self::Error> {
        let pages = self.pages(off, buf.len())?;
        for (page, chunk) in pages.zip(buf.as_chunks_mut().0) {
            self.nand.read_page(page, chunk).map_err(Error::Nand)?;
        }
        Ok(())
    }

    fn erase(&mut self, off: u64) -> Result<(), Self::Error> {
        if !off.is_multiple_of(BLOCK.into()) {
            return Err(Error::Refused);
        }
        let page = self.pages(off, PAGE_LEN)?.start;
        self.nand
            .erase_block(page / PAGES_PER_BLOCK)
            .map_err(Error::Nand)
    }

    fn write(&mut self, off: u64, data: &[u8]) -> Result<(), Self::Error> {
        let pages = self.pages(off, data.len())?;
        for (page, chunk) in pages.zip(data.as_chunks().0) {
            self.nand.program_page(page, chunk).map_err(Error::Nand)?;
        }
        Ok(())
    }
}

/// A NAND chip in memory, for tests.
#[cfg(any(feature = "testing", test))]
pub mod testing {
    use std::collections::BTreeMap;
    use std::vec::Vec;

    use super::*;

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum Op {
        Erase(u32),
        Program(u32),
    }

    /// The whole flash, erased, with pages stored sparsely.
    #[derive(Default)]
    pub struct Chip {
        pub pages: BTreeMap<u32, [u8; PAGE_LEN]>,
        pub bad: Vec<u32>,
        pub ops: Vec<Op>,
    }

    impl Chip {
        /// Stores `data` from the start of `part`, skipping bad blocks.
        pub fn put(&mut self, part: &Partition, data: &[u8]) {
            let mut page = part.offset / PAGE;
            for chunk in data.chunks(PAGE_LEN) {
                while self.bad.contains(&(page / PAGES_PER_BLOCK)) {
                    page += PAGES_PER_BLOCK;
                }
                let mut p = [0xff; PAGE_LEN];
                p[..chunk.len()].copy_from_slice(chunk);
                self.pages.insert(page, p);
                page += 1;
            }
        }
    }

    impl Nand for Chip {
        type Error = ();

        fn is_bad(&mut self, block: u32) -> Result<bool, ()> {
            Ok(self.bad.contains(&block))
        }

        fn read_page(&mut self, page: u32, buf: &mut [u8; PAGE_LEN]) -> Result<(), ()> {
            *buf = self.pages.get(&page).copied().unwrap_or([0xff; PAGE_LEN]);
            Ok(())
        }

        fn program_page(&mut self, page: u32, data: &[u8; PAGE_LEN]) -> Result<(), ()> {
            self.ops.push(Op::Program(page));
            self.pages.insert(page, *data);
            Ok(())
        }

        fn erase_block(&mut self, block: u32) -> Result<(), ()> {
            self.ops.push(Op::Erase(block));
            let pages = block * PAGES_PER_BLOCK..(block + 1) * PAGES_PER_BLOCK;
            self.pages.retain(|p, _| !pages.contains(p));
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use std::vec;
    use std::vec::Vec;

    use super::testing::{Chip, Op};
    use super::*;

    const FLASH_SIZE: u32 = 128 << 20;
    const BOOTENV: Partition = Partition {
        name: "bootenv",
        offset: 0x6d0_0000,
        size: 1 << 20,
    };
    const KERNEL_A: Partition = Partition {
        name: "kernel_a",
        offset: 0x6e0_0000,
        size: 6 << 20,
    };

    #[test]
    fn part_flash_writes_only_its_blocks() {
        let mut chip = Chip::default();
        let page = [0; PAGE_LEN];
        let blocks = BOOTENV.offset / BLOCK..(BOOTENV.offset + BOOTENV.size) / BLOCK;
        fn part(nand: &mut Chip) -> PartFlash<'_, Chip> {
            PartFlash {
                nand,
                part: BOOTENV,
            }
        }
        for block in 0..FLASH_SIZE / BLOCK {
            let off = u64::from(block * BLOCK).wrapping_sub(BOOTENV.offset.into());
            let mut env = part(&mut chip);
            let erased = env.erase(off);
            let programmed = env.write(off.wrapping_add(PAGE.into()), &page);
            if blocks.contains(&block) {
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
        let mut env = part(&mut chip);
        let last = u64::from(BOOTENV.size) - u64::from(PAGE);
        assert_eq!(env.write(last, &[0; 2 * PAGE_LEN]), Err(Error::Refused));
        assert_eq!(env.write(u64::MAX - 1, &page), Err(Error::Refused));
        assert_eq!(env.write(1, &page), Err(Error::Refused));
        assert_eq!(env.erase(u64::from(PAGE)), Err(Error::Refused));
        assert_eq!(chip.ops, []);
    }

    #[test]
    fn read_skips_bad_blocks() {
        let data: Vec<u8> = (0..3 * BLOCK + 100).map(|i| (i % 251) as u8).collect();
        let first = KERNEL_A.offset / BLOCK;
        let mut chip = Chip {
            bad: vec![first, first + 2],
            ..Chip::default()
        };
        chip.put(&KERNEL_A, &data);
        let mut buf = vec![0; data.len()];
        read(&mut chip, &KERNEL_A, &mut buf).unwrap();
        assert_eq!(buf, data);

        chip.bad = (first + 3..first + KERNEL_A.size / BLOCK).collect();
        assert_eq!(read(&mut chip, &KERNEL_A, &mut buf), Err(Error::End));
    }
}
