//! The return to stock, from a file that passed [`crate::plan`]:
//!
//! | Step | Action | If power is cut |
//! | --- | --- | --- |
//! | 1 | [`check`] the phone: the bad blocks below stock's UBI by both rules, `hwVar`'s `/ffs0` version, and room for each write; a file that writes no slot needs a slot that passes the stock check | As before |
//! | 2 | Remove `odp_a` and `odp_b` | Recovery starts, or stock in stock mode |
//! | 3 | Write stock's UBI device with a new `/ffs0` | As step 2 |
//! | 4 | Erase the target slot, write the element past its first page, then the SquashFS on a split slot, read back, and commit the first page with word 0 = 0 | As step 2, until the commit; stock after |
//! | 5 | Erase the other slot's first sector | Stock |
//!
//! A `bootblock.ld` and a `bootl1.ld` write their element alone, without
//! steps 2–5.  The target is the slot with the lower stock score, slot 2 on
//! a tie.  Stock's logical sectors are the good blocks of each of stock's
//! partitions, in order; no block below stock's UBI is ever marked bad,
//! since a new mark would shift the sectors.

use alloc::format;
use alloc::vec;
use alloc::vec::Vec;
use core::ops::Range;

use odp_boot_recovery::Error;
use odp_boot_slot_install::{Chip, NandMut, change_env};
use odp_boot_slots::image::uimage;
use odp_boot_slots::nand::{self, Nand, PAGE_LEN};
use odp_boot_slots::{Slot as OdpSlot, download, policy};
use odp_boot_ubi as ubi;
use odp_vvx_boot::bbm;
use odp_vvx_boot::compat;
use odp_vvx_boot::hwdesc::{self, Board, HwDesc};
use odp_vvx_boot::layout::{self as flash, BLOCK, PAGES_PER_BLOCK};
use odp_vvx_boot::stock::{self, BOOTBLOCK, BOOTL1, Element, Partition, Slot};

use crate::application::Image;
use crate::{Plan, Refusal};
use odp_boot_ubifs as ubifs;

/// `hwVar` word 0x11 of a `/ffs0` that stock's start keeps.
const FFS0_VERSION: u32 = 0xf00d_0001;
/// Writes of a block before the write fails.
const TRIES: usize = 3;

/// A flash whose bad block marks can be read one by one.
pub trait Markers: Nand {
    /// Byte 0 of the spare area of each of [`bbm::BBM_PAGES`] in `block`.
    fn markers(&mut self, block: u32) -> Result<[u8; 3], Self::Error>;
}

/// The phone, as the checks need it.
pub struct Phone {
    pub compat: compat::Phone,
    pub flash: &'static flash::Layout,
    pub stock: &'static stock::Layout,
}

impl Phone {
    /// The phone with the hardware descriptor `desc`; `None` when the
    /// descriptor names no VVX that Open Desk Phone knows.
    pub fn new(desc: &HwDesc) -> Option<Phone> {
        let board = hwdesc::board(&desc.part, &desc.revision)?;
        Some(Phone {
            flash: board.layout,
            stock: stock_layout(&board),
            compat: compat::Phone {
                flash: compat::flash_id(board.layout),
                region: compat::region(desc.region.as_str()),
                board,
            },
        })
    }
}

pub fn stock_layout(board: &Board) -> &'static stock::Layout {
    match board.name {
        "VVX101" => &stock::VVX101,
        _ if board.layout.blocks == flash::NAND_128M.blocks => &stock::VVX201,
        _ => &stock::VVX400,
    }
}

fn blocks(p: &Partition) -> Range<u32> {
    p.offset / BLOCK..(p.offset + p.size) / BLOCK
}

/// The good blocks of `p`: stock's logical sectors.
fn good<N: Nand>(nand: &mut N, p: &Partition) -> Result<Vec<u32>, N::Error> {
    let mut good = Vec::new();
    for block in blocks(p) {
        if !nand.is_bad(block)? {
            good.push(block);
        }
    }
    Ok(good)
}

/// Step 1: refuses what the return cannot write as stock would.
pub fn check<N: Markers>(
    nand: &mut N,
    p: &Phone,
    file: &[u8],
    plan: &Plan,
) -> Result<(), crate::Error<N::Error>> {
    let mut disagree = Vec::new();
    for block in 0..p.stock.ubi().offset / BLOCK {
        let markers = nand.markers(block).map_err(crate::Error::Nand)?;
        if bbm::is_bad(markers) != (markers[0] != 0xff) {
            disagree.push(block);
        }
    }
    if !disagree.is_empty() {
        return Err(Refusal::Refused(format!(
            "Bad block marks differ from stock's in blocks {disagree:?}"
        ))
        .into());
    }
    if plan.writes_stock_system() {
        let config = Partition {
            offset: 4 * BLOCK,
            size: p.flash.factory.offset + p.flash.factory.size - 4 * BLOCK,
            ..p.flash.factory
        };
        let config = good(nand, &config).map_err(crate::Error::Nand)?;
        let block = config.get((p.flash.hwvar_sector - 4) as usize);
        let mut page = [0; PAGE_LEN];
        if let Some(block) = block {
            let read = nand.read_page(block * PAGES_PER_BLOCK, &mut page);
            read.map_err(crate::Error::Nand)?;
        }
        let version = stock::word(&page, 0x44);
        if version != FFS0_VERSION {
            return Err(Refusal::Refused(format!(
                "hwVar: /ffs0 version {version:#x}, expected {FFS0_VERSION:#x}"
            ))
            .into());
        }
    }
    let mut room = |p: &Partition| -> Result<usize, crate::Error<N::Error>> {
        let good = good(nand, p).map_err(crate::Error::Nand)?;
        Ok(good.len() * BLOCK as usize)
    };
    let fits = |p: &Partition, len: usize, room: usize| match len <= room {
        true => Ok(()),
        false => Err(Refusal::Layout(format!(
            "{}: {len} bytes required, {room} available",
            p.name
        ))),
    };
    if let Some(r) = &plan.boot_rom {
        let (kernel, fs) = split(&file[r.clone()], p.stock);
        for slot in Slot::BOTH {
            let part = p.stock.kernel(slot);
            fits(&part, kernel.len(), room(&part)?)?;
            if let (Some(part), Some(fs)) = (p.stock.fs(slot), fs) {
                fits(&part, fs.len(), room(&part)?)?;
            }
        }
    }
    if let Some(r) = &plan.boot_block {
        fits(&BOOTBLOCK, r.len(), room(&BOOTBLOCK)?)?;
    }
    if plan.boot_l1.is_some() && room(&BOOTL1)? != BOOTL1.size as usize {
        return Err(Refusal::Refused("Bad block in BootL1".into()).into());
    }
    if plan.needs_stock_slot() {
        let mut buf = vec![0; p.stock.kernels[0].size as usize];
        if stock::find(nand, p.stock, &mut buf, |_, _| ()).is_none() {
            return Err(
                Refusal::Refused("No stock kernel in the file or in the flash".into()).into(),
            );
        }
    }
    Ok(())
}

/// The number of good blocks for `/ffs0`.
pub(crate) fn ffs0_blocks<N: Nand>(nand: &mut N, p: &Phone) -> Result<u32, N::Error> {
    Ok(good(nand, &p.stock.ubi())?.len() as u32)
}

/// The bytes of `element` for a slot's first half, the header and the
/// uImage, and on a split layout the SquashFS for the second half.
fn split<'a>(element: &'a [u8], layout: &stock::Layout) -> (&'a [u8], Option<&'a [u8]>) {
    let e = Element::parse(element).expect("checked");
    let payload = e.payload().unwrap_or_default();
    let image = uimage::Header::parse(payload).expect("checked");
    let kernel = e.header().len() + uimage::HEADER_LEN + image.size as usize;
    match layout.fs {
        Some(_) => (&element[..kernel], Some(&element[kernel..])),
        None => (element, None),
    }
}

/// The chip for the writes, with the errors for the display.
struct Writer<'a, N>(&'a mut N);

impl<N: NandMut> Writer<'_, N> {
    fn error(e: N::Error, block: u32) -> Error {
        match N::answered(&e) {
            true => Error::FlashWrite { block },
            false => Error::FlashTimeout,
        }
    }

    fn good(&mut self, p: &Partition) -> Result<Vec<u32>, Error> {
        good(self.0, p).map_err(|e| Self::error(e, p.offset / BLOCK))
    }

    fn erase(&mut self, block: u32) -> Result<(), Error> {
        self.0.erase_block(block).map_err(|e| Self::error(e, block))
    }

    /// Writes `data`, of whole pages, from the page `first` of `block`, and
    /// returns whether the pages read back.
    fn write(&mut self, block: u32, first: u32, data: &[u8]) -> Result<bool, Error> {
        let pages = || (block * PAGES_PER_BLOCK + first..).zip(data.as_chunks().0);
        let mut read = [0; PAGE_LEN];
        let mut written = || {
            for (page, data) in pages() {
                self.0.program_page(page, data)?;
            }
            for (page, data) in pages() {
                self.0.read_page(page, &mut read)?;
                if read != *data {
                    return Ok(false);
                }
            }
            Ok(true)
        };
        match written() {
            Ok(same) => Ok(same),
            Err(e) if N::answered(&e) => Ok(false),
            Err(_) => Err(Error::FlashTimeout),
        }
    }

    /// Writes `data` over erased `sectors` from the page `skip`, and zeros
    /// up to the end of the last page.  A block that does not read back is
    /// erased and written again, up to [`TRIES`] writes.
    fn write_sectors(
        &mut self,
        sectors: &[u32],
        data: &[u8],
        skip: usize,
        progress: &mut dyn FnMut(usize),
    ) -> Result<(), Error> {
        let data = whole_pages(data, 0);
        let chunks = data.chunks(BLOCK as usize);
        if chunks.len() > sectors.len() {
            return Err(Error::BadBlocks {
                needed: chunks.len() as u32,
                good: sectors.len() as u32,
            });
        }
        for (i, (&block, chunk)) in sectors.iter().zip(chunks).enumerate() {
            let skip = if i == 0 { skip } else { 0 };
            let part = &chunk[(skip * PAGE_LEN).min(chunk.len())..];
            let mut tries = 1;
            while !self.write(block, skip as u32, part)? {
                if tries == TRIES {
                    return Err(Error::FlashWrite { block });
                }
                tries += 1;
                self.erase(block)?;
            }
            progress(chunk.len());
        }
        Ok(())
    }

    /// Programs the first page of `element` with word 0 = 0, and reads back
    /// the first two pages; on a mismatch, erases the first sector when
    /// `erase`.
    fn commit(&mut self, first: u32, element: &[u8], erase: bool) -> Result<(), Error> {
        let mut want = whole_pages(&element[..element.len().min(2 * PAGE_LEN)], 0);
        want[..4].fill(0);
        let mut same = self.write(first, 0, &want[..PAGE_LEN])?;
        if let (true, Some(second)) = (same, want.as_chunks::<PAGE_LEN>().0.get(1)) {
            let mut read = [0; PAGE_LEN];
            let page = first * PAGES_PER_BLOCK + 1;
            same = self.0.read_page(page, &mut read).is_ok() && read == *second;
        }
        if same {
            return Ok(());
        }
        if erase {
            self.erase(first)?;
        }
        Err(Error::FlashWrite { block: first })
    }
}

fn whole_pages(data: &[u8], fill: u8) -> Vec<u8> {
    let mut whole = data.to_vec();
    whole.resize(data.len().next_multiple_of(PAGE_LEN), fill);
    whole
}

/// Steps 2–5, after [`check`] and [`crate::check_application`].
/// `progress` gets the percentage.
pub fn restore<N: NandMut>(
    nand: &mut N,
    p: &Phone,
    file: &[u8],
    plan: &Plan,
    progress: impl FnMut(u32),
) -> Result<(), Error> {
    write(nand, p, file, plan, progress).map_err(Error::after_change)
}

fn write<N: NandMut>(
    nand: &mut N,
    p: &Phone,
    file: &[u8],
    plan: &Plan,
    mut progress: impl FnMut(u32),
) -> Result<(), Error> {
    let slot = plan.boot_rom.clone().map_or(0, |r| r.len());
    let app = plan.application.clone().map_or(0, |r| r.len());
    // The files take a multiple of the packed size.
    let app = app * 3;
    let share = (app as u64 * 100 / (app + slot).max(1) as u64) as u32;
    if plan.writes_stock_system() {
        change_env(nand, p.flash.bootenv, |env| {
            policy::invalidate(env, OdpSlot::A);
            policy::invalidate(env, OdpSlot::B);
            env.remove(download::VARIABLE);
        })?;
        let part = p.stock.ubi();
        let image = |good| Image::new(file, plan.application.clone(), p, good);
        // UBI's blocks, and the smallest volume.
        let needed = 4 + ubifs::LEBS_MIN;
        ubi::format(&mut Chip(nand), blocks(&part), needed, image, |percent| {
            progress(percent * share / 100);
        })
        .map_err(|e| Error::from_write(e, app))?;
    }
    let mut writer = Writer(nand);
    if let Some(r) = &plan.boot_rom {
        let mut done = 0;
        boot_rom(&mut writer, p.stock, &file[r.clone()], &mut |len| {
            done += len;
            let part = (done as u64 * u64::from(100 - share) / slot as u64) as u32;
            progress((share + part).min(99));
        })?;
    }
    if let Some(r) = &plan.boot_block {
        let element = &file[r.clone()];
        let sectors = writer.good(&BOOTBLOCK)?;
        for &block in &sectors {
            writer.erase(block)?;
        }
        writer.write_sectors(&sectors, element, 1, &mut |_| ())?;
        writer.commit(sectors[0], element, false)?;
    }
    if let Some(r) = &plan.boot_l1 {
        boot_l1(&mut writer, &file[r.clone()])?;
    }
    progress(100);
    Ok(())
}

/// Steps 4 and 5.
fn boot_rom<N: NandMut>(
    writer: &mut Writer<'_, N>,
    layout: &stock::Layout,
    element: &[u8],
    progress: &mut dyn FnMut(usize),
) -> Result<(), Error> {
    let heads = Slot::BOTH.map(|slot| {
        let mut head = vec![0; stock::HEADER_MAX];
        let read = nand::read(writer.0, &layout.kernel(slot), &mut head);
        read.ok().map(|()| head)
    });
    let scores = stock::scores(
        heads
            .each_ref()
            .map(|h| h.as_deref().and_then(|h| Element::parse(h).ok())),
    );
    let (target, other) = match scores[0] < scores[1] {
        true => (Slot::One, Slot::Two),
        false => (Slot::Two, Slot::One),
    };
    let (kernel, fs) = split(element, layout);
    let sectors = writer.good(&layout.kernel(target))?;
    let fs_sectors = match layout.fs(target) {
        Some(part) => writer.good(&part)?,
        None => Vec::new(),
    };
    for &block in sectors.iter().chain(&fs_sectors) {
        writer.erase(block)?;
    }
    if let Some(fs) = fs {
        writer.write_sectors(&fs_sectors, fs, 0, progress)?;
    }
    writer.write_sectors(&sectors, kernel, 1, progress)?;
    writer.commit(sectors[0], kernel, true)?;
    if let Some(&first) = writer.good(&layout.kernel(other))?.first() {
        writer.erase(first)?;
    }
    Ok(())
}

/// `BootL1`'s four copies, the last first, each from page 1 of its block;
/// in block 0, page 1 goes last.  Succeeds when a copy reads back.
fn boot_l1<N: NandMut>(writer: &mut Writer<'_, N>, payload: &[u8]) -> Result<(), Error> {
    let data = whole_pages(payload, 0xff);
    let mut good = 0;
    for block in (0..4).rev() {
        writer.erase(block)?;
        let same = match block {
            0 => {
                let (first, rest) = data.split_at(PAGE_LEN);
                writer.write(0, 2, rest)? && writer.write(0, 1, first)?
            }
            _ => writer.write(block, 1, &data)?,
        };
        good += u32::from(same);
    }
    match good {
        0 => Err(Error::FlashWrite { block: 0 }),
        _ => Ok(()),
    }
}
