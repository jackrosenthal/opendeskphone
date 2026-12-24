//! The return to stock, in recovery, from a stock firmware file that
//! passed its checks:
//!
//! | Step | Action | If power is cut |
//! | --- | --- | --- |
//! | 1 | Check mtd0 (below).  Write H0 into a block 0 that reads erased, or erase block 0 and write H0 under a page 32 that reads programmed, each under the `flip` record; stop when block 0 never reads erased | Open Desk Phone boots; the `flip` repair finishes a cut write |
//! | 2 | Write the file's U-Boot from the block after the front loader's, skipping bad blocks, then H0s's copy page, and read back | Open Desk Phone boots |
//! | 3 | Add the one-shot and `odp_filled=1` to stock U-Boot's environment | Open Desk Phone boots |
//! | 4 | Remove `odp_a` and `odp_b` | Recovery boots, and waits for an upload |
//! | 5 | Write stock's UBI devices, and erase `fwvi` | Recovery boots, and waits for an upload |
//! | 6 | Check mtd0 again, without step 1's writes | Recovery boots |
//! | 7 | Set the `return` record; program H0s into page 32, and again, up to 2 passes, until the page reads back; else replace the record with `flip 0`, erase block 0, write H0, clear the record, and stop | By what page 32 reads as; the repair at the next Open Desk Phone start finishes the step |
//! | 8 | Clear the record | Stock boots |
//!
//! H0s is a page holding only a header, built from the device's header in
//! the header block of the copy in use, that loads stock U-Boot from its
//! copy.  Page 32 is the scan's second step: the scan meets the page after
//! block 0's H0, and the boot ROM never reads the page.
//!
//! mtd0's check refuses the return when an `odp_mtd0` record remains, when
//! mtd0's bad blocks differ from the migration's, when the boot code loads
//! neither of the loader's copies, when the U-Boot and its copy page run
//! past mtd0's end, when page 32 reads programmed and `odp_page32` is set,
//! or when, as step 1 would leave block 0, block 0 does not hold H0 with
//! page 32 erased, or the boot code, with H0s at page 32, would not load
//! the U-Boot, with block 0 as the block stands and erased.
//!
//! The one-shot, two variables in stock U-Boot's environment, programs H0s
//! into page 32 once more, from H0s's copy page, at stock U-Boot's first
//! run: a cut in step 7 that leaves page 32 decoding into H0s boots stock,
//! and Open Desk Phone never runs again to finish the step.  The one-shot
//! puts back stock's default `bootcmd` before the program, so the program
//! runs at most once.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crc::{CRC_32_ISO_HDLC, Crc};
use md5::{Digest, Md5};
use odp_edge_b_boot::layout::{BLOCK, FWVI, MTD0_BLOCKS, PAGE, Placement, RESERVED, SCAN_STEP};
use odp_edge_b_boot::mtd0::{self, Block0, HEADER_LEN, Load};
use odp_edge_b_boot::scan::{PAGES_PER_BLOCK, Snapshot, State};
use odp_edge_b_boot::store::{PAGE32, RECORD, Record};
use odp_edge_b_boot::{Slot, policy};

use crate::chip::{Chip, held};
use crate::error::{Error, Result};
use crate::raw::{self, Image, Left};
use crate::repair as flip;
use crate::ubootenv;

/// H0s's page in block 0.
pub const PAGE_32: u32 = SCAN_STEP / PAGE;

/// Programs of page 32 after the first that step 7 and its repair make:
/// the one-shot makes the last that the part allows before an erase.
const PASSES: u8 = raw::PASSES - 1;

/// Where the one-shot loads H0s's copy page, followed by the page's CRC.
const RAM: u32 = 0xcc00_0000;

const BOOTCMD: &str = "env default bootcmd; if saveenv; then run odp_p32; fi; run linux_boot";

/// The bytes of a firmware version record that stock U-Boot checks.
const FWVI_RECORD: usize = 0x400;

/// The return's progress.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Checking,
    /// The write of the file's U-Boot.
    Uboot {
        percent: u32,
    },
    /// The write of stock's UBI devices.
    Ubi {
        percent: u32,
    },
    /// The erase of `fwvi`, and the writes that point the boot at the
    /// file's U-Boot.
    Finishing,
}

/// The return's U-Boot: the stock file's U-Boot, and the boot part's load
/// fields for the U-Boot.
#[derive(Clone, Copy, Debug)]
pub struct Stock<'a> {
    pub uboot: &'a [u8],
    pub load: Load,
}

fn refused<T>(why: impl Into<String>) -> Result<T> {
    Err(Error::Refused(why.into()))
}

/// Refuses what mtd0's check would refuse at the return's step 1, without
/// a write; with `stock`, also what the check refuses of the file's
/// U-Boot.  Returns the phone's preloader.
pub fn check(chip: &mut dyn Chip, stock: Option<&Stock>) -> Result<Vec<u8>> {
    let m = Mtd0::open(chip)?;
    let plan = stock.map(|s| m.plan(s)).transpose()?;
    m.check(m.h0()?.as_deref(), plan.as_ref())?;
    let h = mtd0::Header::parse(&m.device);
    let at = h.pre_offset as usize;
    Ok(m.device[at..at + h.pre_size as usize].to_vec())
}

/// Returns the phone to stock with `stock`.  `ubi` writes stock's UBI devices, reporting through its
/// second argument.  Refuses, before the first write, what mtd0's check
/// refuses.  A return that stops, or that a cut stops, leaves Open Desk
/// Phone booting, or recovery once the slots are gone; once done, stock
/// boots at the next restart.
pub fn restore_stock(
    chip: &mut dyn Chip,
    stock: &Stock,
    ubi: impl FnOnce(&mut dyn Chip, &mut dyn FnMut(Phase)) -> Result<()>,
    phase: &mut dyn FnMut(Phase),
) -> Result<()> {
    log::info!("return to stock: checking mtd0");
    phase(Phase::Checking);
    let mut m = Mtd0::open(chip)?;
    let plan = m.plan(stock)?;
    let h0 = m.h0()?;
    m.check(h0.as_deref(), Some(&plan))?;
    if let Some(h0) = h0 {
        write_h0(chip, &mut m, &h0)?;
        m.check(None, Some(&plan))?;
    }

    log::info!("return to stock: writing the file's U-Boot");
    let blocks = &plan.copy.blocks;
    phase(Phase::Uboot { percent: 0 });
    for (i, (block, image)) in blocks.iter().enumerate() {
        raw::write_block(chip, *block, image, false)?;
        let percent = ((i + 1) * 100 / blocks.len()) as u32;
        phase(Phase::Uboot { percent });
    }

    log::info!("return to stock: arming stock U-Boot's environment");
    arm(chip, &plan)?;

    log::info!("return to stock: removing the slots");
    let mut env = chip.env()?;
    policy::invalidate(&mut env, Slot::A);
    policy::invalidate(&mut env, Slot::B);
    chip.save(&env)?;

    log::info!("return to stock: writing stock's UBI devices");
    ubi(chip, phase)?;
    log::info!("return to stock: erasing {}", FWVI.name);
    phase(Phase::Finishing);
    erase_fwvi(chip)?;

    log::info!("return to stock: checking mtd0 again");
    let m = Mtd0::open(chip)?;
    let plan = m.plan(stock)?;
    check_flash(&m.flash, &m.p, Some(&plan))?;

    log::info!("return to stock: pointing the boot at the file's U-Boot");
    let h0 = raw::header(|out| mtd0::boot_header(&m.device, out))?;
    let image = page_32(&plan.h0s);
    let record = record(plan.load);
    let copies = raw::copies(&m.flash, &m.p);
    held(chip, |chip| {
        raw::record(chip, Some(record(0)))?;
        let done = raw::complete(chip, &image, 0)?
            || raw::again(chip, &image, &mut 0, PASSES, &record, raw::torn_of)?;
        let done = done && boots_stock(chip, &m.p, copies)?;
        finish(chip, &h0, done)
    })
}

/// The `return` record's repair over `flash`, after `n` passes that
/// followed the first program: completes H0s in page 32, up to step 7's
/// passes, when the page holds a short or torn program of H0s and the boot
/// code would then load stock U-Boot; otherwise erases block 0, writes H0,
/// and stops the return.  Returns once page 32 holds H0s, after which
/// stock boots.
pub fn repair(
    chip: &mut dyn Chip,
    flash: &Snapshot,
    p: &Placement,
    load: Load,
    mut n: u8,
) -> Result<()> {
    let h0 = flip::h0_for(flash, p)?;
    let (_, chosen) = raw::chosen(flash, p).ok_or_else(|| {
        Error::Refused("the boot code loads neither of the loader's copies".into())
    })?;
    let h0s = h0s(&raw::device(flash, chosen)?, p, load)?;
    let mut after = flash.clone();
    after.program(PAGE_32, &h0s);
    let completes = n < PASSES
        && after.block0() == Block0::H0
        && raw::read_skipping(flash, p, p.stock, load.size as usize)
            .is_some_and(|uboot| loads_stock(flash, p, &uboot, &h0s));
    let image = page_32(&h0s);
    let record = record(load);
    let copies = raw::copies(flash, p);
    held(chip, |chip| {
        let done = completes && raw::again(chip, &image, &mut n, PASSES, &record, raw::torn_of)?;
        let done = done && boots_stock(chip, p, copies)?;
        finish(chip, &h0, done)
    })
}

/// Whether, once page 32 holds H0s, the boot code loads stock U-Boot, and
/// the loader copies that it can load are still `copies`.
fn boots_stock(chip: &mut dyn Chip, p: &Placement, copies: [bool; 2]) -> Result<bool> {
    let flash = raw::snapshot(chip)?;
    Ok(
        raw::loads(&flash, p).is_some_and(|(state, _)| state == State::Stock)
            && raw::copies(&flash, p) == copies,
    )
}

/// Erases each good block of `fwvi`, so that stock U-Boot finds no
/// firmware version record and maps stock's default ranges.  Stops the
/// return when a block still holds a record that stock U-Boot takes;
/// other bytes that a failed erase leaves never steer stock U-Boot.
pub fn erase_fwvi(chip: &mut dyn Chip) -> Result<()> {
    let mut page = [0; PAGE as usize];
    for offset in (FWVI.offset..FWVI.offset + FWVI.size).step_by(BLOCK as usize) {
        if chip.is_bad(offset)? {
            log::warn!("{}: skipping the bad block at {offset:#x}", FWVI.name);
            continue;
        }
        chip.feed_watchdog();
        if let Err(e) = chip.erase(offset) {
            log::warn!("{}: erasing {offset:#x}: {e}", FWVI.name);
        }
        chip.read(offset, &mut page)?;
        if is_fwvi_record(&page[..FWVI_RECORD]) {
            return Err(Error::Verify(format!(
                "{}: the block at {offset:#x} still holds a firmware version record",
                FWVI.name
            )));
        }
    }
    Ok(())
}

/// Whether `record` passes stock U-Boot's check of a firmware version
/// record: the MD5 of the record, with the 16 bytes at 0x28 zeroed, equals
/// those bytes.
fn is_fwvi_record(record: &[u8]) -> bool {
    let mut zeroed = record.to_vec();
    zeroed[0x28..0x38].fill(0);
    Md5::digest(&zeroed)[..] == record[0x28..0x38]
}

/// mtd0 as the return finds it.
struct Mtd0 {
    flash: Snapshot,
    p: Placement,
    /// The header block of the copy the boot code loads whatever block 0
    /// holds.
    device: Vec<u8>,
    /// `odp_page32` is set.
    page32: bool,
}

/// What the return writes into mtd0 for a U-Boot.
struct Plan<'a> {
    uboot: &'a [u8],
    load: Load,
    h0s: Vec<u8>,
    copy: Copy,
}

impl Mtd0 {
    fn open(chip: &mut dyn Chip) -> Result<Mtd0> {
        let env = chip.env()?;
        if env.get(RECORD).is_some() {
            return refused(
                "an earlier write of mtd0 did not finish; the repair at the next start finishes it",
            );
        }
        let flash = raw::snapshot(chip)?;
        let Some(p) = flash.placement() else {
            return refused("mtd0 lacks the good blocks for the loader's copies");
        };
        raw::same_marks(&env, &p)?;
        let Some((_, chosen)) = raw::chosen(&flash, &p) else {
            return refused("the boot code loads neither of the loader's copies");
        };
        let device = raw::device(&flash, chosen)?;
        Ok(Mtd0 {
            flash,
            p,
            device,
            page32: env.get(PAGE32).is_some(),
        })
    }

    fn plan<'a>(&self, stock: &Stock<'a>) -> Result<Plan<'a>> {
        let h0s = h0s(&self.device, &self.p, stock.load)?;
        let Some(copy) = Copy::new(&self.p, stock.uboot, &h0s) else {
            return refused("the file's U-Boot and its copy page run past the end of mtd0");
        };
        Ok(Plan {
            uboot: stock.uboot,
            load: stock.load,
            h0s,
            copy,
        })
    }

    /// H0, when step 1 writes H0 into block 0: into a block 0 that reads
    /// erased, or over a page 32 that reads programmed.  Refused when the
    /// boot code would not load the copy in use with H0 in block 0, and
    /// when page 32 reads programmed and `odp_page32` is set.
    fn h0(&self) -> Result<Option<Vec<u8>>> {
        let page_32_erased = self.flash.block(0)[PAGE_32 as usize].is_erased();
        if self.flash.block0() != Block0::Erased && page_32_erased {
            return Ok(None);
        }
        if self.page32 && !page_32_erased {
            return refused(format!(
                "block 0's page {PAGE_32} reads programmed, and an earlier erase of block 0 did not clear the page"
            ));
        }
        flip::h0_for(&self.flash, &self.p).map(Some)
    }

    /// Checks mtd0 with `h0` written into block 0, and with `plan`'s
    /// U-Boot and copy page written.
    fn check(&self, h0: Option<&[u8]>, plan: Option<&Plan>) -> Result<()> {
        let mut after = self.flash.clone();
        if let Some(h0) = h0 {
            after.erase(0);
            after.write(0, h0);
        }
        for (block, image) in plan.iter().flat_map(|p| &p.copy.blocks) {
            after.erase(*block);
            after.write(block * BLOCK, image);
        }
        check_flash(&after, &self.p, plan)
    }
}

/// Step 1's write of `h0` into block 0, under the `flip` record, as the
/// record's repair writes H0.
fn write_h0(chip: &mut dyn Chip, m: &mut Mtd0, h0: &[u8]) -> Result<()> {
    let left = held(chip, |chip| {
        raw::record(chip, Some(Record::Flip { n: 0 }))?;
        flip::write_h0(chip, h0, 0)
    })?;
    flip::finish_h0(chip, left)?;
    m.flash = raw::snapshot(chip)?;
    Ok(())
}

/// Refuses unless block 0 holds H0 with page 32 erased in `flash`, and,
/// with `plan`, unless the boot code, with H0s at page 32, loads the
/// plan's U-Boot without a hang, with block 0 as `flash` holds the block
/// and erased.
fn check_flash(flash: &Snapshot, p: &Placement, plan: Option<&Plan>) -> Result<()> {
    match flash.block0() {
        Block0::H0 => {}
        b => return refused(format!("block 0 holds {}, not H0", b.as_str())),
    }
    if !flash.block(0)[PAGE_32 as usize].is_erased() {
        return refused(format!("block 0's page {PAGE_32} does not read erased"));
    }
    match plan {
        Some(plan) if !loads_stock(flash, p, plan.uboot, &plan.h0s) => refused(
            "with H0s at the scan's second step, the boot code would not load the file's U-Boot",
        ),
        _ => Ok(()),
    }
}

/// Whether, with `h0s` programmed into page 32, the boot code loads
/// `uboot` from the stock copy without a hang, with block 0 as `flash`
/// holds the block and erased.
fn loads_stock(flash: &Snapshot, p: &Placement, uboot: &[u8], h0s: &[u8]) -> bool {
    let mut erased = flash.clone();
    erased.erase(0);
    [flash.clone(), erased].into_iter().all(|mut f| {
        f.program(PAGE_32, h0s);
        raw::loads(&f, p).is_some_and(|(s, l)| s == State::Stock && l == uboot)
    })
}

/// H0s for `load`, from `device`, a copy's header block.
fn h0s(device: &[u8], p: &Placement, load: Load) -> Result<Vec<u8>> {
    let mut h0s =
        raw::header(|out| mtd0::load_header(device, SCAN_STEP, p.stock * BLOCK, load, out))?;
    h0s.resize(PAGE as usize, 0xff);
    h0s[HEADER_LEN..].fill(0xff);
    Ok(h0s)
}

fn page_32(h0s: &[u8]) -> Image<'_> {
    Image {
        block: 0,
        first: PAGE_32,
        data: h0s,
    }
}

fn record(load: Load) -> impl Fn(u8) -> Record {
    move |n| Record::Return {
        size: load.size,
        addr: load.addr,
        crc: load.crc,
        n,
    }
}

/// Step 2's blocks, each with its image from the block's start: the U-Boot
/// from the stock copy's block, skipping bad blocks, then H0s's copy page,
/// the first page after the U-Boot that is not a scan step.
struct Copy {
    blocks: Vec<(u32, Vec<u8>)>,
    page: u32,
}

impl Copy {
    /// `None` past mtd0's end.
    fn new(p: &Placement, uboot: &[u8], h0s: &[u8]) -> Option<Copy> {
        let mut blocks = Vec::new();
        let mut block = p.stock;
        for chunk in uboot.chunks(BLOCK as usize) {
            while p.is_bad(block) {
                block += 1;
            }
            blocks.push((block, chunk.to_vec()));
            block += 1;
        }
        let (last, len) = blocks.last().map(|(b, image)| (*b, image.len()))?;
        let mut page = last * PAGES_PER_BLOCK + len.div_ceil(PAGE as usize) as u32;
        while page.is_multiple_of(PAGES_PER_BLOCK) && p.is_bad(page / PAGES_PER_BLOCK) {
            page += PAGES_PER_BLOCK;
        }
        if (page * PAGE).is_multiple_of(SCAN_STEP) {
            page += 1;
        }
        let block = page / PAGES_PER_BLOCK;
        if block >= MTD0_BLOCKS {
            return None;
        }
        if block != last {
            blocks.push((block, Vec::new()));
        }
        let image = &mut blocks.last_mut()?.1;
        image.resize(((page % PAGES_PER_BLOCK) * PAGE) as usize, 0xff);
        image.extend_from_slice(h0s);
        Some(Copy { blocks, page })
    }
}

/// Step 3: the one-shot's variables in stock U-Boot's environment, and
/// `odp_filled=1`, which lets a later migration over the factory layout
/// count its armings from 0.  An environment that fails its CRC, which
/// stock U-Boot runs as its default environment, gives way to the default
/// environment with the variables and `odp_runs=2`, which keeps a later
/// migration over this layout from programming the filler again.
fn arm(chip: &mut dyn Chip, plan: &Plan) -> Result<()> {
    let copy = ubootenv::read(chip)?;
    let crc = Crc::<u32>::new(&CRC_32_ISO_HDLC).checksum(&plan.h0s);
    let (at, word) = (plan.copy.page * PAGE, RAM + PAGE);
    let odp_p32 = format!(
        "nand read {RAM:#x} {at:#x} {PAGE:#x} && crc32 {RAM:#x} {PAGE:#x} {word:#x} && \
         itest.l *{word:#x} == {crc:#010x} && nand write {RAM:#x} {SCAN_STEP:#x} {PAGE:#x}"
    );
    let mut set = vec![
        ("odp_p32", Some(odp_p32.as_str())),
        ("bootcmd", Some(BOOTCMD)),
        ("odp_filled", Some("1")),
    ];
    if ubootenv::parse(&copy).is_none() {
        log::warn!(
            "{}: stock U-Boot's environment fails its CRC; saving the default environment",
            RESERVED.name
        );
        set.push(("odp_runs", Some("2")));
    }
    let (vars, _) = ubootenv::set(&copy, &set);
    ubootenv::save(chip, &vars)
}

/// Clears the record once page 32 holds H0s (`done`).  Otherwise replaces
/// the record with `flip 0`, erases block 0 and writes `h0` as the `flip`
/// repair does, and stops the return.
fn finish(chip: &mut dyn Chip, h0: &[u8], done: bool) -> Result<()> {
    if done {
        raw::record(chip, None)?;
        log::info!("block 0's page {PAGE_32} holds H0s: stock boots next");
        return Ok(());
    }
    log::warn!("block 0's page {PAGE_32} does not take H0s; erasing block 0 for H0");
    raw::record(chip, Some(Record::Flip { n: 0 }))?;
    let left = match raw::erase(chip, 0, raw::TRIES)? {
        true => raw::write_or_erase(chip, 0, h0, true)?,
        false => Left::Torn,
    };
    flip::finish_h0(chip, left)?;
    Err(Error::Verify(match left {
        Left::Written => {
            "block 0's page for H0s did not read back; block 0 holds H0, and recovery boots".into()
        }
        _ => {
            "block 0's page for H0s did not read back, and block 0 did not take H0; block 0 is erased, and recovery boots from the loader's copy".into()
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_u_boots_blocks_are_never_block_0_or_a_loader_copys() {
        let uboot = vec![1; 0x6_bb1c];
        let mut checked = 0;
        for bad in (1..16).flat_map(|a| (a..16).map(move |b| [a, b])) {
            let Some(p) = Placement::new(|b| bad.contains(&b)) else {
                continue;
            };
            let Some(copy) = Copy::new(&p, &uboot, &[0; PAGE as usize]) else {
                continue;
            };
            checked += 1;
            let loader = [p.front_header, p.front_loader, p.back_header, p.back_loader];
            for (block, _) in copy.blocks {
                assert!(
                    block != 0 && !bad.contains(&block) && !loader.contains(&block),
                    "bad {bad:?}: block {block}"
                );
            }
        }
        assert!(checked > 0);
    }
}
