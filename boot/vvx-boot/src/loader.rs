//! Writes the loader's block: an element whose payload is `vvx-boot0`'s
//! boot image, in the first good block of `loader`
//! ([`bootblock::block`]).  The element's header comes from constants
//! ([`bootblock::element`]), so a write replaces stock U-Boot, a damaged
//! loader, and an erased block alike, once stock U-Boot's element header
//! matches the constants ([`bootblock::mismatches`]).
//!
//! No block of `loader` is ever marked bad, since a new mark would move the
//! loader's block.  The boot state records the block written
//! ([`RECORD`]), and a write is refused once the block by the rule differs.
//!
//! A power cut during a write leaves a phone that does not start.

use alloc::vec;
use alloc::vec::Vec;
use core::fmt;

use odp_boot_slots::Env;
use odp_boot_slots::env::Full;
use odp_boot_slots::nand::{Nand, PAGE_LEN};

use crate::bootblock::{self, LoaderId, Mismatch, Payload};
use crate::layout::{BLOCK, PAGES_PER_BLOCK};

/// The boot state's record of the loader's block, in decimal.
pub const RECORD: &str = "odp_bootblock";

/// Writes of the block before the write fails.
const TRIES: usize = 2;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error<E> {
    /// Every block of `loader` is bad.
    NoBlock,
    Image(bootblock::Error),
    /// The boot image has no [`LoaderId`].
    NoId,
    /// The record names another block than the rule gives.
    Moved {
        recorded: Vec<u8>,
        block: u32,
    },
    /// The header of stock U-Boot's element differs, and only that element
    /// shows what `BootL1` takes.
    Conventions(Vec<Mismatch>),
    /// The loader in flash is damaged.
    Damaged,
    Nand(E),
}

impl<E: fmt::Display> fmt::Display for Error<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoBlock => f.write_str("every block is bad"),
            Self::Image(e) => write!(f, "{e}"),
            Self::NoId => f.write_str("a boot image without a loader id"),
            Self::Moved { recorded, block } => write!(
                f,
                "the boot state records block {}, and the loader's block is now {block}",
                recorded.escape_ascii()
            ),
            Self::Conventions(list) => {
                f.write_str("stock U-Boot's element header differs: ")?;
                for (i, m) in list.iter().enumerate() {
                    let sep = if i == 0 { "" } else { "; " };
                    write!(f, "{sep}{m}")?;
                }
                Ok(())
            }
            Self::Damaged => f.write_str("the loader in flash is damaged"),
            Self::Nand(e) => write!(f, "{e}"),
        }
    }
}

/// What the loader's block holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InFlash {
    pub block: u32,
    /// `None` without a whole Open Desk Phone loader.
    pub id: Option<LoaderId>,
}

fn block<N: Nand>(nand: &mut N) -> Result<u32, Error<N::Error>> {
    let mut failed = None;
    let found = bootblock::block(|b| {
        nand.is_bad(b).unwrap_or_else(|e| {
            failed.get_or_insert(e);
            true
        })
    });
    match failed {
        Some(e) => Err(Error::Nand(e)),
        None => found.ok_or(Error::NoBlock),
    }
}

/// The block's bytes; `None` when they do not read.
fn read<N: Nand>(nand: &mut N, block: u32) -> Option<Vec<u8>> {
    let mut data = vec![0; BLOCK as usize];
    let pages = data.as_chunks_mut::<PAGE_LEN>().0;
    for (chunk, page) in pages.iter_mut().zip(block * PAGES_PER_BLOCK..) {
        nand.read_page(page, chunk).ok()?;
    }
    Some(data)
}

pub fn find<N: Nand>(nand: &mut N) -> Result<InFlash, Error<N::Error>> {
    let block = block(nand)?;
    let id = read(nand, block).and_then(|data| {
        let e = bootblock::parse_element(&data).ok()?;
        if e.commit() != 0 || e.checksum().is_none() || e.payload_sum_ok() != Some(true) {
            return None;
        }
        match bootblock::classify(e.payload()?) {
            Payload::Odp(id) => Some(id),
            _ => None,
        }
    });
    Ok(InFlash { block, id })
}

/// A write, checked: the block and the element for the block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub block: u32,
    element: Vec<u8>,
    /// Whether the block starts with the element already.
    pub in_use: bool,
}

/// Checks that `image` is an Open Desk Phone boot image whose element fits
/// a block, and that the write may replace what the block holds.
pub fn plan<N: Nand>(nand: &mut N, env: &Env, image: &[u8]) -> Result<Plan, Error<N::Error>> {
    if bootblock::check_boot_image(image)
        .map_err(Error::Image)?
        .is_none()
    {
        return Err(Error::NoId);
    }
    let element = bootblock::element(image).map_err(Error::Image)?;
    let block = block(nand)?;
    if let Some(recorded) = env.get(RECORD)
        && recorded != alloc::format!("{block}").as_bytes()
    {
        let recorded = recorded.into();
        return Err(Error::Moved { recorded, block });
    }
    let data = read(nand, block);
    if let Some(data) = &data {
        check_conventions(data, &element)?;
    }
    Ok(Plan {
        block,
        in_use: data.is_some_and(|data| data.starts_with(&element)),
        element,
    })
}

fn check_conventions<E>(data: &[u8], element: &[u8]) -> Result<(), Error<E>> {
    let Ok(stock) = bootblock::parse_element(data) else {
        return Ok(());
    };
    let u_boot = stock.payload().map(bootblock::classify) == Some(Payload::UBoot);
    if !u_boot || stock.checksum().is_none() || stock.payload_sum_ok() != Some(true) {
        return Ok(());
    }
    let ours = bootblock::parse_element(element).map_err(Error::Image)?;
    match bootblock::mismatches(&stock, &ours) {
        list if list.is_empty() => Ok(()),
        list => Err(Error::Conventions(list)),
    }
}

impl Plan {
    /// Writes the element, unless the block holds the element already, and
    /// reads the block back.
    pub fn write<N: Nand>(&self, nand: &mut N) -> Result<(), Error<N::Error>> {
        if self.in_use || (0..TRIES).any(|_| self.program(nand)) {
            Ok(())
        } else {
            Err(Error::Damaged)
        }
    }

    /// Sets the boot state's record of the block.
    pub fn record(&self, env: &mut Env) -> Result<(), Full> {
        env.set(RECORD, alloc::format!("{}", self.block).as_bytes())
    }

    /// The first page goes last: its word 0 = 0 makes the element whole for
    /// `BootL1`.
    fn program<N: Nand>(&self, nand: &mut N) -> bool {
        let first = self.block * PAGES_PER_BLOCK;
        let pages: Vec<_> = (first..).zip(self.element.chunks(PAGE_LEN)).collect();
        nand.erase_block(self.block).is_ok()
            && pages[1..].iter().all(|p| program(nand, p))
            && pages[1..].iter().all(|p| is_written(nand, p))
            && program(nand, &pages[0])
            && is_written(nand, &pages[0])
    }
}

fn whole(data: &[u8]) -> [u8; PAGE_LEN] {
    let mut page = [0xff; PAGE_LEN];
    page[..data.len()].copy_from_slice(data);
    page
}

fn program<N: Nand>(nand: &mut N, &(page, data): &(u32, &[u8])) -> bool {
    nand.program_page(page, &whole(data)).is_ok()
}

fn is_written<N: Nand>(nand: &mut N, &(page, data): &(u32, &[u8])) -> bool {
    let mut got = [0; PAGE_LEN];
    nand.read_page(page, &mut got).is_ok() && got == whole(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::sample::{self, VVX400};
    use crate::sim::{self, Cut, Dead, Outcome, Recorder, Snapshot, Torn, cuts};
    use crate::stock::{Checksum, Slot};

    const ID: LoaderId = LoaderId {
        major: 3,
        minor: 5,
        patch: 1,
    };

    /// A stock phone whose U-Boot has the header of ODP's elements.
    fn stock_phone(bad: &[u32]) -> Snapshot {
        let mut flash = sample::stock(VVX400, bad, Slot::Two);
        let block = find(&mut flash).unwrap().block;
        flash.erase(block);
        let u_boot = bootblock::element(&sample::u_boot_image()).unwrap();
        flash.put(&sample::at(block), &u_boot);
        flash
    }

    #[test]
    fn replaces_u_boot() {
        let start = stock_phone(&[4, 5]);
        let mut flash = start.clone();
        assert_eq!(find(&mut flash), Ok(InFlash { block: 6, id: None }));
        let mut nand = Recorder::new(&mut flash);
        let plan = plan(&mut nand, &Env::default(), &sample::loader(ID)).unwrap();
        plan.write(&mut nand).unwrap();
        let ops = nand.ops;
        let id = Some(ID);
        assert_eq!(find(&mut flash), Ok(InFlash { block: 6, id }));

        for (cut, flash) in cuts(&start, &ops) {
            let outcome = sim::boot(&VVX400.layouts(), &flash);
            match cut {
                Cut { done: 0, torn } if !torn => {
                    assert_eq!(outcome, Outcome::Stock(Some(Slot::Two)))
                }
                // Stock mode.
                Cut { done, .. } if done == ops.len() => {
                    assert_eq!(outcome, Outcome::Stock(Some(Slot::Two)))
                }
                _ => assert!(
                    matches!(outcome, Outcome::Dead(d) if d != Dead::Recovery),
                    "{cut:?}: {outcome:?}"
                ),
            }
        }
    }

    #[test]
    fn leaves_the_block_alone() {
        let mut flash = sample::stock_mode(VVX400, &[], Slot::One, ID);
        let image = sample::loader(ID);
        let mut env = Env::default();
        let same = plan(&mut flash, &env, &image).unwrap();
        assert!(same.in_use);
        let mut nand = Recorder::new(&mut flash);
        same.write(&mut nand).unwrap();
        assert_eq!(nand.ops, []);

        same.record(&mut env).unwrap();
        assert!(plan(&mut flash, &env, &image).is_ok());
        flash.mark_bad(4);
        let moved = Error::Moved {
            recorded: b"4".into(),
            block: 5,
        };
        assert_eq!(plan(&mut flash, &env, &image), Err(moved));

        let mut flash = sample::stock(VVX400, &[], Slot::One);
        flash.erase(4);
        let other = sample::element("BootBlock", &sample::u_boot_image(), Checksum::Words);
        flash.put(&sample::at(4), &other);
        assert!(matches!(
            plan(&mut flash, &Env::default(), &image),
            Err(Error::Conventions(_))
        ));
    }

    /// Fails the first `.1` programs.
    struct Failing<'a>(&'a mut Snapshot, u32);

    impl Nand for Failing<'_> {
        type Error = Torn;

        fn is_bad(&mut self, block: u32) -> Result<bool, Torn> {
            self.0.is_bad(block)
        }

        fn read_page(&mut self, page: u32, buf: &mut [u8; PAGE_LEN]) -> Result<(), Torn> {
            self.0.read_page(page, buf)
        }

        fn program_page(&mut self, page: u32, data: &[u8; PAGE_LEN]) -> Result<(), Torn> {
            match self.1.checked_sub(1) {
                Some(left) => {
                    self.1 = left;
                    Err(Torn)
                }
                None => self.0.program_page(page, data),
            }
        }

        fn erase_block(&mut self, block: u32) -> Result<(), Torn> {
            self.0.erase_block(block)
        }
    }

    #[test]
    fn tries_twice() {
        for (failures, result) in [(1, Ok(())), (2, Err(Error::Damaged))] {
            let mut flash = stock_phone(&[]);
            let plan = plan(&mut flash, &Env::default(), &sample::loader(ID)).unwrap();
            assert_eq!(plan.write(&mut Failing(&mut flash, failures)), result);
        }
    }
}
