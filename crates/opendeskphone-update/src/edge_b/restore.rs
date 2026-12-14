//! The return to stock, from Open Desk Phone, once stock's partitions
//! other than mtd0 and swap are back:
//!
//! | Step | Action | If power is cut |
//! | --- | --- | --- |
//! | 1 | Write stock U-Boot from the block after the front loader's, skipping bad blocks, and read the copy back | Open Desk Phone boots: the copy lies after the copy header in use |
//! | 2 | Check that block 0 holds H0, and that the boot code, with H0s at the scan's second step, loads stock U-Boot, with block 0 as it stands and erased | Open Desk Phone boots |
//! | 3 | Set the `return` record; program H0s into block 0's page at the scan's second step, and program the page again up to 3 passes until it reads back; then erase block 0 and write H0 | By what the page reads as; the repair at the next Open Desk Phone start redoes this step |
//!
//! H0s is a page holding only a header, built from the device's header in
//! the header block of the copy in use, that loads stock U-Boot from its
//! copy.  The scan meets the page after block 0's H0, and the boot ROM
//! never reads the page.  A block 0 that reads erased refuses the return:
//! a later migration's first phase would erase the only header block the
//! boot ROM passes.

use odp_edge_b_boot::layout::{BLOCK, MTD0_BLOCKS, PAGE, Placement, SCAN_STEP, STOCK_LOADER};
use odp_edge_b_boot::mtd0::{self, Block0, HEADER_LEN, Header};
use odp_edge_b_boot::scan::{self, Snapshot, State};
use odp_edge_b_boot::store::{RECORD, Record};
use opendeskphone_hal::{Mtd, MtdPartition};

use super::LoaderHost;
use super::raw::{self, Image};
use super::state::BootState;
use crate::error::{Result, UpdateError};

/// H0s's page in block 0.
const PAGE_32: u32 = SCAN_STEP / PAGE;

/// Writes `stock`, stock U-Boot's bytes from the backup of mtd0, after the
/// loader's copies, and points the scan's second step at the bytes, so
/// that stock boots next.  Refused when an `odp_mtd0` record remains, when
/// mtd0's bad blocks differ from the migration's, when block 0 does not
/// hold H0, when the scan's second step does not read erased, or when the
/// boot code loads neither of the loader's copies.
pub fn restore_stock(mtd: &mut dyn Mtd, stock: &[u8], host: &mut dyn LoaderHost) -> Result<()> {
    let refused = |m: String| Err(UpdateError::Refused(m));
    let env = BootState::open(mtd)?.env();
    if env.get(RECORD).is_some() {
        return refused(
            "an earlier write of mtd0 did not finish; the repair at the next start finishes it"
                .into(),
        );
    }
    let mut part = raw::open(mtd)?;
    let flash = raw::snapshot(part.as_mut())?;
    let Some(p) = flash.placement() else {
        return refused("mtd0 lacks the good blocks for the loader's copies".into());
    };
    raw::same_marks(&env, &p)?;
    match flash.block0() {
        Block0::H0 => {}
        b => return refused(format!("block 0 holds {}, not H0", b.as_str())),
    }
    if !flash.block(0)[PAGE_32 as usize].is_erased() {
        return refused(format!("block 0's page {PAGE_32} does not read erased"));
    }
    let Some((_, chosen)) = raw::chosen(&flash, &p) else {
        return refused("the boot code loads neither of the loader's copies".into());
    };
    let device = raw::device(&flash, chosen)?;
    let h0s = h0s(&device, &p, stock)?;
    let h0 = raw::header(|out| mtd0::boot_header(&device, out))?;
    let mut block = p.stock;
    for chunk in stock.chunks(BLOCK as usize) {
        while p.is_bad(block) {
            block += 1;
        }
        if block >= MTD0_BLOCKS {
            return Err(UpdateError::Layout(
                "stock U-Boot runs past the end of mtd0".into(),
            ));
        }
        raw::write_block(part.as_mut(), block, chunk, false, host)?;
        block += 1;
    }
    check(&raw::snapshot(part.as_mut())?, &p, &h0s)?;
    raw::held(host, |host| {
        raw::record(mtd, Some(Record::Return { n: 0 }))?;
        match raw::complete(part.as_mut(), &image(&h0s), 0, host)? {
            true => done(mtd),
            false => finish(mtd, part.as_mut(), &h0, &h0s, Some(0), host),
        }
    })
}

fn image(h0s: &[u8]) -> Image<'_> {
    Image {
        block: 0,
        first: PAGE_32,
        data: h0s,
    }
}

/// H0s for `stock`, from `device`, a copy's header block.
fn h0s(device: &[u8], p: &Placement, stock: &[u8]) -> Result<Vec<u8>> {
    let mut h0s =
        raw::header(|out| mtd0::copy_header(device, SCAN_STEP, p.stock * BLOCK, stock, out))?;
    let h = Header::parse(&h0s);
    if (h.load_size, h.load_crc) != (STOCK_LOADER.size, STOCK_LOADER.crc) {
        return Err(UpdateError::Image(format!(
            "{} bytes with CRC {:#010x}, not stock U-Boot",
            h.load_size, h.load_crc
        )));
    }
    h0s.truncate(PAGE as usize);
    h0s[HEADER_LEN..].fill(0xff);
    Ok(h0s)
}

/// H0s for the stock copy `flash` holds; `None` when the copy does not
/// read back as stock U-Boot.
pub(crate) fn h0s_on(flash: &Snapshot, p: &Placement, device: &[u8]) -> Option<Vec<u8>> {
    let stock = raw::read_skipping(flash, p, p.stock, STOCK_LOADER.size as usize)?;
    h0s(device, p, &stock).ok()
}

/// Checks that block 0 holds H0, and that, with `h0s` programmed at the
/// scan's second step, the boot code loads stock U-Boot without a hang,
/// with block 0 as `flash` holds it and with block 0 erased.
pub(crate) fn check(flash: &Snapshot, p: &Placement, h0s: &[u8]) -> Result<()> {
    if flash.block0() != Block0::H0 {
        return Err(UpdateError::Verify(format!(
            "block 0 holds {}, not H0",
            flash.block0().as_str()
        )));
    }
    let mut erased = flash.clone();
    erased.erase(0);
    let stock = [flash, &erased].into_iter().all(|f| {
        let mut after = f.clone();
        after.program(PAGE_32, h0s);
        let boot = scan::boot(&after);
        !boot.hangs() && scan::state(&boot, p) == State::Stock
    });
    match stock {
        true => Ok(()),
        false => Err(UpdateError::Verify(
            "with H0s at the scan's second step, the boot code would not load stock U-Boot".into(),
        )),
    }
}

fn done(mtd: &mut dyn Mtd) -> Result<()> {
    raw::record(mtd, None)?;
    log::info!("block 0's page {PAGE_32} holds H0s: stock boots next");
    Ok(())
}

/// Programs H0s again, after `n` passes that followed the first, until
/// the page reads back; with `n` `None`, or when the page still does not
/// read back, erases block 0 and writes `h0`, and stops the return.
/// Clears the record once block 0 reads back as H0s, H0, or erased.
pub(crate) fn finish(
    mtd: &mut dyn Mtd,
    part: &mut dyn MtdPartition,
    h0: &[u8],
    h0s: &[u8],
    n: Option<u8>,
    host: &mut dyn LoaderHost,
) -> Result<()> {
    let image = image(h0s);
    let record = |n| Record::Return { n };
    if let Some(mut n) = n
        && raw::again(mtd, part, &image, &mut n, record, raw::torn_of, host)?
    {
        return done(mtd);
    }
    log::warn!("block 0's page {PAGE_32} does not take H0s; erasing block 0 for H0");
    let left = raw::rewrite(mtd, part, 0, h0, record(0), host)?;
    if left != raw::Left::Torn {
        raw::record(mtd, None)?;
    }
    Err(UpdateError::Verify(match left {
        raw::Left::Written => {
            "block 0's page for H0s did not read back; block 0 holds H0, and Open Desk Phone boots"
                .into()
        }
        raw::Left::Erased => {
            "block 0's page for H0s did not read back, and block 0 did not take H0; block 0 is erased, and Open Desk Phone boots from its copy".into()
        }
        raw::Left::Torn => {
            "block 0 reads back neither as H0 nor erased; the repair at the next start retries"
                .into()
        }
    }))
}
