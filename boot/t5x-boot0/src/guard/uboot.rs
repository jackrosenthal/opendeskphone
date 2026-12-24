//! The copy of U-Boot in flash, in the form that the miniloader takes.

use core::ops::Range;

use sha2::{Digest, Sha256};

use odp_boot_ubi::{BLOCK_PAGES, Flash, NoAnswer, PAGE};

/// Where U-Boot runs.
pub const LOAD: u32 = 0x0060_0000;
/// The partition `uboot`.
const BLOCKS: Range<u32> = 0x18_0000 / BLOCK..0x28_0000 / BLOCK;
const BLOCK: u32 = BLOCK_PAGES * PAGE as u32;
/// The header fills the first page.
const TAG: &[u8] = b"LOADER";
/// Where Open Desk Phone's images, with the guard itself, have a mark.
const OWN: Range<usize> = 8..12;
const OWN_MARK: &[u8] = b"ODP\0";
const HASH: Range<usize> = 32..64;
const HASH_LEN: u32 = 32;

/// Loads the first good copy to the start of `out`, and returns its length.
/// A block that does not answer can be damaged, and another copy good.
pub fn load(flash: &mut impl Flash, out: &mut [u8]) -> Option<usize> {
    BLOCKS
        .into_iter()
        .find_map(|first| load_from(flash, first, out).ok()?)
}

/// Loads the copy that starts in the block `first`.
fn load_from(
    flash: &mut impl Flash,
    first: u32,
    out: &mut [u8],
) -> Result<Option<usize>, NoAnswer> {
    if flash.is_bad(first)? {
        return Ok(None);
    }
    let mut header = [0; 64];
    flash.read(first * BLOCK_PAGES, 0, &mut header)?;
    let word = |at: usize| {
        u32::from_le_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]])
    };
    let len = word(20) as usize;
    if !header.starts_with(TAG)
        || header[OWN] == *OWN_MARK
        || word(16) != LOAD
        || word(28) != HASH_LEN
    {
        return Ok(None);
    }
    let Some(body) = out.get_mut(..len) else {
        return Ok(None);
    };

    let mut blocks = first..BLOCKS.end;
    let mut pages = 0..0;
    for data in body.chunks_mut(PAGE) {
        if pages.is_empty() {
            let block = loop {
                let Some(block) = blocks.next() else {
                    return Ok(None);
                };
                if !flash.is_bad(block)? {
                    break block;
                }
            };
            let page = block * BLOCK_PAGES;
            // The header is in the first one.
            pages = page + u32::from(block == first)..page + BLOCK_PAGES;
        }
        let Some(page) = pages.next() else {
            return Ok(None);
        };
        flash.read(page, 0, data)?;
    }

    let hash = Sha256::new()
        .chain_update(&body)
        .chain_update(&header[16..24])
        .chain_update(&header[28..32])
        .finalize();
    Ok((hash[..] == header[HASH]).then_some(len))
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::*;

    #[derive(Default)]
    struct Chip {
        pages: BTreeMap<u32, Vec<u8>>,
        bad: BTreeSet<u32>,
        /// This page does not answer.
        silent: Option<u32>,
    }

    impl Flash for Chip {
        fn is_bad(&mut self, block: u32) -> Result<bool, NoAnswer> {
            Ok(self.bad.contains(&block))
        }

        fn read(&mut self, page: u32, column: usize, buf: &mut [u8]) -> Result<(), NoAnswer> {
            if self.silent == Some(page) {
                return Err(NoAnswer);
            }
            match self.pages.get(&page) {
                Some(data) => buf.copy_from_slice(&data[column..][..buf.len()]),
                None => buf.fill(0xff),
            }
            Ok(())
        }
    }

    impl Chip {
        /// Writes `image` from the block `first` on, around the bad blocks.
        fn write(&mut self, first: u32, image: &[u8]) {
            let pages = (first..)
                .filter(|b| !self.bad.contains(b))
                .flat_map(|b| b * BLOCK_PAGES..(b + 1) * BLOCK_PAGES);
            for (page, data) in pages.zip(image.chunks(PAGE)) {
                let mut data = data.to_vec();
                data.resize(PAGE, 0xff);
                self.pages.insert(page, data);
            }
        }

        fn load(&mut self) -> Option<Vec<u8>> {
            let mut out = vec![0; 0x8_0000];
            load(self, &mut out).map(|len| out[..len].to_vec())
        }
    }

    fn body() -> Vec<u8> {
        (0..0x4_ee38u32)
            .map(|i| (i.wrapping_mul(i) >> 7) as u8)
            .collect()
    }

    fn image(body: &[u8]) -> Vec<u8> {
        let mut image = vec![0; PAGE];
        image[..6].copy_from_slice(TAG);
        image[16..20].copy_from_slice(&LOAD.to_le_bytes());
        image[20..24].copy_from_slice(&(body.len() as u32).to_le_bytes());
        image[28..32].copy_from_slice(&HASH_LEN.to_le_bytes());
        let hash = Sha256::digest([body, &image[16..24], &image[28..32]].concat());
        image[HASH].copy_from_slice(&hash);
        [&image, body].concat()
    }

    #[test]
    fn loads_around_bad_blocks() {
        for bad in [None, Some(16), Some(17), Some(18), Some(19)] {
            let mut chip = Chip::default();
            chip.bad.extend(bad);
            chip.write(16, &image(&body()));
            assert_eq!(chip.load(), Some(body()), "{bad:?}");
        }
    }

    #[test]
    fn takes_only_a_copy_with_the_right_hash() {
        let mut chip = Chip::default();
        assert_eq!(chip.load(), None);
        chip.write(16, &image(&body()));
        for page in [16 * 64, 16 * 64 + 1, 18 * 64 + 20] {
            let mut damaged = Chip {
                pages: chip.pages.clone(),
                ..Chip::default()
            };
            damaged.pages.get_mut(&page).unwrap()[40] ^= 1;
            assert_eq!(damaged.load(), None, "{page}");
        }
    }

    #[test]
    fn goes_on_after_a_block_without_an_answer() {
        let mut chip = Chip::default();
        chip.write(12, &image(&[7; 5000]));
        chip.write(16, &image(&body()));
        chip.silent = Some(12 * BLOCK_PAGES + 1);
        assert_eq!(chip.load(), Some(body()));
    }

    #[test]
    fn skips_the_image_with_the_guard() {
        let mut own = image(&[7; 5000]);
        own[OWN].copy_from_slice(OWN_MARK);
        let mut chip = Chip::default();
        chip.write(12, &own);
        assert_eq!(chip.load(), None);
        chip.write(16, &image(&body()));
        assert_eq!(chip.load(), Some(body()));
    }

    #[test]
    fn ignores_a_copy_that_does_not_fit() {
        let mut chip = Chip::default();
        chip.write(17, &image(&vec![1; 0x6_0000]));
        assert_eq!(chip.load(), None);
    }
}
