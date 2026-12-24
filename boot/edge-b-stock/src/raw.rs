//! mtd0 as the boot code reads it: raw pages under the boot ROM's read
//! rule, writes that program only the pages holding a byte other than
//! `0xff`, as stock U-Boot does, programs that complete a program a power
//! cut tore, and the boot checks of a flash a write leaves.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use odp_edge_b_boot::Env;
use odp_edge_b_boot::layout::{BLOCK, LOADER, MTD0_BLOCKS, PAGE, Placement};
use odp_edge_b_boot::scan::{self, PAGES_PER_BLOCK, Page, RAW, Snapshot, State};
use odp_edge_b_boot::store::{self, Record};

use crate::chip::Chip;
use crate::error::{Error, Result};

/// Tries of each block write, and of each block 0 write; also the
/// programs of a page that may follow its first before an erase.
pub const TRIES: usize = 3;

/// [`TRIES`] as a count of passes.
pub const PASSES: u8 = TRIES as u8;

/// Every page of mtd0.
pub fn snapshot(chip: &mut dyn Chip) -> Result<Snapshot> {
    Snapshot::from_blocks(LOADER.size / BLOCK, |block, raw| {
        chip.read_raw(block * BLOCK, raw)
    })
}

fn pages(chip: &mut dyn Chip, block: u32) -> Result<Vec<Page>> {
    let mut raw = vec![0; (BLOCK / PAGE) as usize * RAW];
    chip.read_raw(block * BLOCK, &mut raw)?;
    Ok(Snapshot::from_raw(&raw).block(0).to_vec())
}

/// Whether `pages` hold `image` from their first page as a write leaves
/// it ([`Page::holds`]).
pub fn holds(pages: &[Page], image: &[u8]) -> bool {
    image
        .chunks(PAGE as usize)
        .zip(pages)
        .all(|(want, page)| page.holds(want))
}

/// What a program sequence leaves: `data` from page `first` of `block`, a
/// page at a time, and the block's later pages erased.
#[derive(Clone, Copy, Debug)]
pub struct Image<'a> {
    pub block: u32,
    pub first: u32,
    pub data: &'a [u8],
}

impl Image<'_> {
    /// Page `i` from the image's first page as a program of an erased
    /// page leaves it.
    fn page(&self, i: usize) -> Page {
        match self.data.chunks(PAGE as usize).nth(i) {
            Some(c) if c.iter().any(|&b| b != 0xff) => Page::programmed(c),
            _ => Page::ERASED,
        }
    }

    /// Whether the image's pages and the block's later pages read back as
    /// a write leaves them.
    fn reads_back(&self, chip: &mut dyn Chip) -> Result<bool> {
        let pages = pages(chip, self.block)?;
        let mut padded = self.data.to_vec();
        padded.resize(((PAGES_PER_BLOCK - self.first) * PAGE) as usize, 0xff);
        Ok(holds(&pages[self.first as usize..], &padded))
    }
}

/// The image's pages and the block's later pages, read raw three times: a
/// page a cut tore can read differently at each read.
pub fn reads(chip: &mut dyn Chip, image: &Image) -> Result<Vec<Vec<Page>>> {
    (0..3)
        .map(|_| Ok(pages(chip, image.block)?[image.first as usize..].to_vec()))
        .collect()
}

/// Whether `reads` hold a short or torn program of `image`: at every
/// read, each 0 bit of a page is a 0 bit of the image's page, so the pages
/// past the image read erased.  Returns the page, from the image's first,
/// that a program again starts from: the last page that reads programmed,
/// which a cut may have torn, or the first when every page reads erased.
/// `None` for other bytes.
pub fn torn_of(reads: &[Vec<Page>], image: &Image) -> Option<usize> {
    let mut from = 0;
    for read in reads {
        for (i, page) in read.iter().enumerate() {
            let want = image.page(i);
            if page
                .0
                .iter()
                .zip(&want.0)
                .any(|(got, want)| !got & want != 0)
            {
                return None;
            }
            if !page.is_erased() {
                from = from.max(i);
            }
        }
    }
    Some(from)
}

/// The first page, from the image's first, that a read of `reads` does
/// not hold as a write leaves it.
pub fn first_wrong(reads: &[Vec<Page>], image: &Image) -> Option<usize> {
    let mut chunks: Vec<&[u8]> = image.data.chunks(PAGE as usize).collect();
    chunks.resize(reads.first().map_or(0, Vec::len), &[0xff]);
    reads
        .iter()
        .filter_map(|read| {
            read.iter()
                .zip(&chunks)
                .position(|(page, want)| !page.holds(want))
        })
        .min()
}

/// Programs `image`'s pages from page `from` on, without an erase, and
/// reads the block back.  Returns whether the block holds the image.
pub fn complete(chip: &mut dyn Chip, image: &Image, from: usize) -> Result<bool> {
    chip.feed_watchdog();
    let first = (image.block * PAGES_PER_BLOCK + image.first) * PAGE;
    for (i, chunk) in image.data.chunks(PAGE as usize).enumerate().skip(from) {
        if chunk.iter().all(|&b| b == 0xff) {
            continue;
        }
        if let Err(e) = chip.program(first + i as u32 * PAGE, chunk) {
            log::warn!("{}: programming {image:?}'s page {i}: {e}", LOADER.name);
        }
    }
    image.reads_back(chip)
}

/// Programs `image` again from the page `from` picks of three reads, up
/// to `passes` passes after the first in all, each after raising `n` in
/// the record `record` makes.  Stops when the block holds the image, or
/// when `from` picks no page.  Returns whether the block holds the image.
#[allow(clippy::too_many_arguments)]
pub fn again(
    chip: &mut dyn Chip,
    image: &Image,
    n: &mut u8,
    passes: u8,
    record: impl Fn(u8) -> Record,
    from: impl Fn(&[Vec<Page>], &Image) -> Option<usize>,
) -> Result<bool> {
    while *n < passes {
        let Some(page) = from(&reads(chip, image)?, image) else {
            return Ok(false);
        };
        *n += 1;
        self::record(chip, Some(record(*n)))?;
        log::warn!(
            "{}: programming block {} again from page {}, pass {} after the first",
            LOADER.name,
            image.block,
            image.first as usize + page,
            *n
        );
        if complete(chip, image, page)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Programs `image` into the erased `block`, a page at a time, skipping
/// the pages that hold only `0xff`.
pub fn program(chip: &mut dyn Chip, block: u32, image: &[u8]) -> Result<()> {
    for (i, chunk) in image.chunks(PAGE as usize).enumerate() {
        if chunk.iter().any(|&b| b != 0xff) {
            chip.program(block * BLOCK + i as u32 * PAGE, chunk)?;
        }
    }
    Ok(())
}

/// Writes `image` into `block` and reads the block back, up to [`TRIES`]
/// times.  The first try leaves out the erase when `erased`.
pub fn write_block(chip: &mut dyn Chip, block: u32, image: &[u8], mut erased: bool) -> Result<()> {
    let mut padded = image.to_vec();
    padded.resize(BLOCK as usize, 0xff);
    for attempt in 1..=TRIES {
        chip.feed_watchdog();
        let r = (|| {
            if !erased {
                chip.erase(block * BLOCK)?;
            }
            program(chip, block, image)?;
            Ok::<_, Error>(holds(&pages(chip, block)?, &padded))
        })();
        erased = false;
        match r {
            Ok(true) => return Ok(()),
            Ok(false) => log::warn!(
                "{}: block {block} reads back wrong ({attempt})",
                LOADER.name
            ),
            Err(e) => log::warn!("{}: block {block}: {e} ({attempt})", LOADER.name),
        }
    }
    Err(Error::Verify(format!(
        "{}: block {block} did not read back after {TRIES} writes",
        LOADER.name
    )))
}

/// Erases `block` until the block reads erased, up to `tries` erases.
/// Returns whether the block reads erased.
pub fn erase(chip: &mut dyn Chip, block: u32, tries: usize) -> Result<bool> {
    for attempt in 1..=tries {
        chip.feed_watchdog();
        if let Err(e) = chip.erase(block * BLOCK) {
            log::warn!("{}: erasing block {block}: {e} ({attempt})", LOADER.name);
        }
        if pages(chip, block)?.iter().all(Page::is_erased) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// How [`write_or_erase`] left a block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Left {
    Written,
    Erased,
    /// Neither written nor erased: the block reads back as neither.
    Torn,
}

/// Erases `block` and writes `image` there, up to [`TRIES`] times; then
/// erases the block and leaves the block erased.  The first try leaves
/// out the erase when `erased`.
pub fn write_or_erase(chip: &mut dyn Chip, block: u32, image: &[u8], erased: bool) -> Result<Left> {
    match write_block(chip, block, image, erased) {
        Ok(()) => Ok(Left::Written),
        Err(e) => {
            log::warn!("{e}; erasing block {block}");
            Ok(match erase(chip, block, TRIES)? {
                true => Left::Erased,
                false => Left::Torn,
            })
        }
    }
}

/// Erases `block` until the block reads erased, then sets `record`, which
/// counts the passes since the erase, and writes `image` as
/// [`write_or_erase`] does.  A block that never reads erased is left
/// [`Left::Torn`], under the record already set.
pub fn rewrite(chip: &mut dyn Chip, block: u32, image: &[u8], record: Record) -> Result<Left> {
    if !erase(chip, block, TRIES)? {
        return Ok(Left::Torn);
    }
    self::record(chip, Some(record))?;
    write_or_erase(chip, block, image, true)
}

/// Refuses unless `p`'s bad blocks, from mtd0's marks, are those the
/// migration placed the copies from, as `env` holds them.
pub fn same_marks(env: &Env, p: &Placement) -> Result<()> {
    let placed = store::bad(env);
    if placed == Some(p.bad) {
        return Ok(());
    }
    let blocks = |bad: u32| {
        let list: Vec<String> = (0..MTD0_BLOCKS)
            .filter(|b| bad & 1 << b != 0)
            .map(|b| b.to_string())
            .collect();
        match list.is_empty() {
            true => "none".to_string(),
            false => list.join(", "),
        }
    };
    let why = format!(
        "{}'s marks give bad blocks {}, but the migration placed the copies from {}",
        LOADER.name,
        blocks(p.bad),
        placed.map_or(format!("an unknown set (no {})", store::BAD), blocks)
    );
    log::error!("{why}");
    Err(Error::Refused(why))
}

/// The copy the boot code loads from `flash`, and the loader: `None` when
/// the boot hangs or loads another copy.
pub fn loads(flash: &Snapshot, p: &Placement) -> Option<(State, Vec<u8>)> {
    let boot = scan::boot(flash);
    if boot.hangs() {
        return None;
    }
    let state = scan::state(&boot, p);
    let (_, loader) = boot.loaded()?;
    (state != State::Unknown).then(|| (state, loader.to_vec()))
}

/// Whether the boot code loads `loader` from the copy `want` without a
/// hang, with block 0 as `flash` holds it and with block 0 erased.
pub fn boots(flash: &Snapshot, p: &Placement, want: State, loader: &[u8]) -> bool {
    let mut erased = flash.clone();
    erased.erase(0);
    [flash, &erased]
        .into_iter()
        .all(|f| loads(f, p).is_some_and(|(s, l)| s == want && l == loader))
}

/// The copy the boot code loads whatever block 0 holds, and the block that
/// holds the copy's header.
pub fn chosen(flash: &Snapshot, p: &Placement) -> Option<(State, u32)> {
    let mut erased = flash.clone();
    erased.erase(0);
    match loads(&erased, p)?.0 {
        State::Front => Some((State::Front, p.front_header)),
        State::Back => Some((State::Back, p.back_header)),
        _ => None,
    }
}

/// Whether the boot code loads the front copy, and the back copy, with
/// block 0 and the other copy's header erased.
pub fn copies(flash: &Snapshot, p: &Placement) -> [bool; 2] {
    [(State::Front, p.back_header), (State::Back, p.front_header)].map(|(copy, other)| {
        let mut alone = flash.clone();
        alone.erase(0);
        alone.erase(other);
        loads(&alone, p).is_some_and(|(state, _)| state == copy)
    })
}

/// The device's header and preloader, from the header block of the
/// chosen copy.
pub fn device(flash: &Snapshot, block: u32) -> Result<Vec<u8>> {
    let data = flash
        .read(block, BLOCK as usize)
        .ok_or_else(|| Error::Refused(format!("block {block} fails the boot ROM's read")))?;
    odp_edge_b_boot::mtd0::device(&data)
        .map_err(|e| Error::Refused(format!("block {block}: {e}")))?;
    Ok(data)
}

/// `len` bytes from the start of `block`, skipping blocks marked bad as
/// the boot ROM's read service does; `None` past mtd0 or on a page that
/// fails the read rule.
pub fn read_skipping(
    flash: &Snapshot,
    p: &Placement,
    mut block: u32,
    len: usize,
) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(len);
    while out.len() < len {
        while p.is_bad(block) {
            block += 1;
        }
        if block >= MTD0_BLOCKS {
            return None;
        }
        let n = (len - out.len()).min(BLOCK as usize);
        out.extend_from_slice(&flash.read(block, n)?);
        block += 1;
    }
    Some(out)
}

/// Sets the `odp_mtd0` record, or with `None` clears the record.
pub fn record(chip: &mut dyn Chip, record: Option<Record>) -> Result<()> {
    let mut env = chip.env()?;
    match record {
        Some(r) => r
            .set(&mut env)
            .map_err(|_| Error::Layout("the boot state is full".into()))?,
        None => Record::clear(&mut env),
    }
    chip.save(&env)
}

/// Builds a header image with `build`, into a buffer of a block.
pub fn header(
    build: impl FnOnce(&mut [u8]) -> Result<usize, odp_edge_b_boot::mtd0::Error>,
) -> Result<Vec<u8>> {
    let mut out = vec![0; BLOCK as usize];
    let n = build(&mut out).map_err(|e| Error::Image(format!("a boot header: {e}")))?;
    out.truncate(n);
    Ok(out)
}
