//! The repair after a power cut in an mtd0 write sequence.  A cut that
//! still boots can leave weak cells in a page every boot reads, which no
//! check of the page's bytes finds, so each sequence sets the `odp_mtd0`
//! record before its exposed operations and clears the record after their
//! read-back.  At each Open Desk Phone start, before any other write of
//! mtd0, [`repair_mtd0`] redoes the sequence of a record that remains:
//!
//! | Record | Repair |
//! | --- | --- |
//! | `flip` | Complete H0 in block 0, with the block's later pages erased, over a page 0 that reads as H0's; otherwise erase block 0 and write H0 |
//! | `back` | Erase the front header again |
//! | `front` | Complete the front header, built from the back header and the front loader |
//! | `return` | Complete H0s at the scan's second step; for other bytes there, erase block 0 and write H0, which stops the return ([`super::restore`]) |
//!
//! To complete a program, the repair reads the block three times.  Pages
//! that hold a short or torn program of the image get the image programmed
//! again from the last page that reads programmed, which completes weak
//! cells a read cannot see.  Pages that hold other bytes, or that took the
//! 3 programs after the first that the part allows, get the block erased
//! and the image written.  Each repair first checks the boot of the flash
//! the repair would leave, as the sequence did, and writes nothing when
//! the check fails.
//!
//! A page 0 that reads as H0's page 0 under the boot ROM's read rule, at
//! each of the three reads, rules out a cut erase of stock's block 0: such
//! an erase can leave 0 bits within H0's, which pass as a torn program of
//! H0, but H0 programmed over them fails ECC.

use odp_edge_b_boot::layout::{BLOCK, LOADER, PAGE, Placement};
use odp_edge_b_boot::mtd0::{self, Header};
use odp_edge_b_boot::scan::{Page, Snapshot, State, Status};
use odp_edge_b_boot::store::Record;
use opendeskphone_hal::{Mtd, MtdPartition};

use super::LoaderHost;
use super::raw::{self, Image, Left};
use super::restore;
use super::state::BootState;
use crate::error::{Result, UpdateError};

/// What [`repair_mtd0`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Repaired {
    /// No record remained.
    Nothing,
    /// The record's value is not one this version knows; mtd0 is left as
    /// is, and so is the record.
    Unknown(String),
    /// The sequence of the record is done, and the record cleared.
    Done(Record),
}

/// Finishes the mtd0 write sequence that the `odp_mtd0` record names.
pub fn repair_mtd0(mtd: &mut dyn Mtd, host: &mut dyn LoaderHost) -> Result<Repaired> {
    let env = BootState::open(mtd)?.env();
    let record = match Record::get(&env) {
        None => return Ok(Repaired::Nothing),
        Some(None) => {
            let value = String::from_utf8_lossy(
                env.get(odp_edge_b_boot::store::RECORD).unwrap_or_default(),
            );
            log::error!(
                "{}: the record {value:?} is not one this version knows",
                LOADER.name
            );
            return Ok(Repaired::Unknown(value.into_owned()));
        }
        Some(Some(r)) => r,
    };
    log::warn!("{}: finishing {record:?}, which a restart cut", LOADER.name);
    let mut part = raw::open(mtd)?;
    let flash = raw::snapshot(part.as_mut())?;
    let p = flash.placement().ok_or_else(|| {
        UpdateError::Refused("mtd0 lacks the good blocks for the loader's copies".into())
    })?;
    raw::same_marks(&env, &p)?;
    match record {
        Record::Flip { n } => flip(mtd, part.as_mut(), &flash, &p, n, host)?,
        Record::Back => back(mtd, part.as_mut(), &flash, &p, host)?,
        Record::Front { size, crc, n } => {
            front(mtd, part.as_mut(), &flash, &p, (size, crc), n, host)?
        }
        Record::Return { n } => {
            let device = device_of_copy(&flash, &p)?;
            let h0s = restore::h0s_on(&flash, &p, &device).ok_or_else(|| {
                UpdateError::Refused("the stock copy does not read back as stock U-Boot".into())
            })?;
            let h0 = raw::header(|out| mtd0::boot_header(&device, out))?;
            // Programs complete H0s over a page holding part of H0s, after
            // which the check passes; other bytes in the page leave the
            // erase of block 0 for H0, which the copy that boots with block
            // 0 erased checks.
            let n = restore::check(&flash, &p, &h0s).is_ok().then_some(n);
            raw::held(host, |host| {
                restore::finish(mtd, part.as_mut(), &h0, &h0s, n, host)
            })?;
        }
    }
    Ok(Repaired::Done(record))
}

/// The header block of the copy the boot code loads whatever block 0
/// holds.
fn device_of_copy(flash: &Snapshot, p: &Placement) -> Result<Vec<u8>> {
    let (_, block) = raw::chosen(flash, p).ok_or_else(|| {
        UpdateError::Refused("the boot code loads neither of the loader's copies".into())
    })?;
    raw::device(flash, block)
}

fn flip(
    mtd: &mut dyn Mtd,
    part: &mut dyn MtdPartition,
    flash: &Snapshot,
    p: &Placement,
    n: u8,
    host: &mut dyn LoaderHost,
) -> Result<()> {
    let (state, block) = raw::chosen(flash, p).ok_or_else(|| {
        UpdateError::Refused("the boot code loads neither of the loader's copies".into())
    })?;
    let device = raw::device(flash, block)?;
    let h0 = raw::header(|out| mtd0::boot_header(&device, out))?;
    let mut after = flash.clone();
    after.erase(0);
    after.write(0, &h0);
    let loader = raw::loads(&after, p)
        .filter(|(s, _)| *s == state)
        .map(|(_, l)| l);
    if !loader.is_some_and(|l| raw::boots(&after, p, state, &l)) {
        return Err(UpdateError::Verify(
            "with H0 in block 0, the boot code would not load the loader".into(),
        ));
    }
    let image = Image {
        block: 0,
        first: 0,
        data: &h0,
    };
    let page_0 = Page::programmed(&h0[..PAGE as usize]).read().data;
    let from = |reads: &[Vec<Page>], image: &Image| {
        decodes_into(reads, &page_0)
            .then(|| raw::torn_of(reads, image))
            .flatten()
    };
    let left = raw::held(host, |host| {
        complete(mtd, part, &image, n, |n| Record::Flip { n }, from, host)
    })?;
    finish(mtd, left, 0)
}

/// Whether every read of the first page decodes, cleanly or corrected,
/// into `page`.
pub(super) fn decodes_into(reads: &[Vec<Page>], page: &[u8]) -> bool {
    reads.iter().all(|read| {
        let r = read[0].read();
        matches!(r.status, Status::Clean | Status::Corrected(_)) && r.data[..] == *page
    })
}

fn back(
    mtd: &mut dyn Mtd,
    part: &mut dyn MtdPartition,
    flash: &Snapshot,
    p: &Placement,
    host: &mut dyn LoaderHost,
) -> Result<()> {
    let mut after = flash.clone();
    after.erase(p.front_header);
    let loader = raw::loads(&after, p)
        .filter(|(s, _)| *s == State::Back)
        .map(|(_, l)| l);
    if !loader.is_some_and(|l| raw::boots(&after, p, State::Back, &l)) {
        return Err(UpdateError::Verify(
            "with the front header erased, the boot code would not load the back copy".into(),
        ));
    }
    let erased = raw::held(host, |host| {
        raw::erase(part, p.front_header, raw::TRIES, host)
    })?;
    finish(
        mtd,
        if erased { Left::Erased } else { Left::Torn },
        p.front_header,
    )
}

fn front(
    mtd: &mut dyn Mtd,
    part: &mut dyn MtdPartition,
    flash: &Snapshot,
    p: &Placement,
    (size, crc): (u32, u32),
    n: u8,
    host: &mut dyn LoaderHost,
) -> Result<()> {
    let refused = |m: &str| UpdateError::Refused(format!("the front copy: {m}"));
    let device = raw::device(flash, p.back_header)?;
    let loader = flash
        .read(p.front_loader, size as usize)
        .filter(|l| !l.is_empty())
        .ok_or_else(|| refused("the front loader fails the boot ROM's read"))?;
    let header = raw::header(|out| {
        mtd0::copy_header(
            &device,
            p.meet(p.front_header),
            p.front_loader * BLOCK,
            &loader,
            out,
        )
    })?;
    if Header::parse(&header).load_crc != crc {
        return Err(refused("the front loader is not the one the update wrote"));
    }
    let mut after = flash.clone();
    after.erase(p.front_header);
    after.write(p.front_header * BLOCK, &header);
    if !raw::boots(&after, p, State::Front, &loader) {
        return Err(refused(
            "with the front header written, the boot code would not load the loader",
        ));
    }
    let image = Image {
        block: p.front_header,
        first: 0,
        data: &header,
    };
    let record = |n| Record::Front { size, crc, n };
    let left = raw::held(host, |host| {
        complete(mtd, part, &image, n, record, raw::torn_of, host)
    })?;
    finish(mtd, left, p.front_header)
}

/// Completes a program of `image`, a block's image from its first page,
/// after `n` passes that followed the first, from the page `from` picks
/// of three reads; when `from` picks none, erases the block and writes
/// the image.
fn complete(
    mtd: &mut dyn Mtd,
    part: &mut dyn MtdPartition,
    image: &Image,
    mut n: u8,
    record: impl Fn(u8) -> Record,
    from: impl Fn(&[Vec<Page>], &Image) -> Option<usize>,
    host: &mut dyn LoaderHost,
) -> Result<Left> {
    if raw::again(mtd, part, image, &mut n, &record, from, host)? {
        return Ok(Left::Written);
    }
    log::warn!(
        "{}: programs again leave block {} short of the image; erasing the block",
        LOADER.name,
        image.block
    );
    raw::rewrite(mtd, part, image.block, image.data, record(0), host)
}

/// Clears the record once `block` reads back written or erased.
fn finish(mtd: &mut dyn Mtd, left: Left, block: u32) -> Result<()> {
    match left {
        Left::Written | Left::Erased => {
            log::info!("{}: block {block} reads back {left:?}", LOADER.name);
            raw::record(mtd, None)
        }
        Left::Torn => Err(UpdateError::Verify(format!(
            "block {block} reads back neither written nor erased; the repair at the next start retries"
        ))),
    }
}
