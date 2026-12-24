//! The return to stock, in recovery, from a file that passed
//! [`sip::plan`], with the file in memory:
//!
//! | Step | Action | If power is cut |
//! | --- | --- | --- |
//! | 1 | Check the phone: `hwDesc`'s board, `hwVar`'s `/ffs0` version, the bad blocks below stock's UBI by both rules, and room for each write; a file that writes no slot needs a slot that passes the stock check | As before |
//! | 2 | Remove `odp_a` and `odp_b` | Recovery boots, or stock in stock mode |
//! | 3 | Detach ODP's UBI, and write `/ffs0` ([`ffs0`]) | As step 2 |
//! | 4 | Erase the target slot, write the element past its first page, then the SquashFS on a split slot, read back, and commit the first page with word 0 = 0 | As step 2, until the commit; stock after |
//! | 5 | Erase the other slot's first sector | Stock |
//!
//! A `bootblock.ld` and a `bootl1.ld` write their element alone, without
//! steps 2–5.  The target is the slot with the lower stock score, slot 2 on
//! a tie.  Stock's logical sectors are the good blocks of each of stock's
//! partitions, in order; no block below stock's UBI is ever marked bad,
//! since a new mark would shift the sectors.

use odp_boot_slots::image::uimage;
use odp_boot_slots::policy;
use odp_vvx_boot::bbm;
use odp_vvx_boot::compat::{self, Phone};
use odp_vvx_boot::hwdesc::{self, Board};
use odp_vvx_boot::layout::{self as flash, BLOCK, PAGE};
use odp_vvx_boot::stock::{self, BOOTBLOCK, BOOTL1, Element, Partition, Slot};
use opendeskphone_hal::Mtd;
use opendeskphone_state::UpdatePhase;

use super::chip::Chip;
use super::ffs0;
use super::sip::Plan;
use crate::edge_b::StockSystem;
use crate::error::{Result, UpdateError};
use crate::flash::percent;
use crate::slots::state::BootState;
use crate::slots::{Slot as OdpSlot, UBI};

/// `hwVar` word 0x11 of a `/ffs0` that stock's start keeps.
const FFS0_VERSION: u32 = 0xf00d_0001;
/// Writes of a block before the write fails.
const TRIES: usize = 3;
/// Where `BootL1`'s copies and the elements' first writes start: page 1.
const PAGE_1: usize = PAGE as usize;

/// The phone, as the checks read it.
pub(crate) struct Phoned {
    pub phone: Phone,
    pub flash: &'static flash::Layout,
    pub stock: &'static stock::Layout,
}

/// The board of the phone's `hwDesc`, and the board's layouts.
pub(crate) fn phone(mtd: &mut dyn Mtd) -> Result<Phoned> {
    let desc = super::read_hwdesc(mtd)
        .map_err(|e| UpdateError::Refused(format!("the hardware descriptor does not read: {e}")))?;
    let board = hwdesc::board(&desc.part, &desc.revision).ok_or_else(|| {
        UpdateError::Refused(format!(
            "part number {} revision {} is no VVX that Open Desk Phone knows",
            desc.part.as_str(),
            desc.revision.as_str()
        ))
    })?;
    Ok(Phoned {
        phone: Phone {
            board,
            flash: compat::flash_id(board.layout),
            region: compat::region(desc.region.as_str()),
        },
        flash: board.layout,
        stock: stock_layout(&board),
    })
}

pub(super) fn stock_layout(board: &Board) -> &'static stock::Layout {
    match board.name {
        "VVX101" => &stock::VVX101,
        _ if board.layout.blocks == flash::NAND_128M.blocks => &stock::VVX201,
        _ => &stock::VVX400,
    }
}

fn blocks(p: &Partition) -> core::ops::Range<u32> {
    p.offset / BLOCK..(p.offset + p.size) / BLOCK
}

/// Step 1: refuses what the return cannot write as stock would.
pub(crate) fn check(mtd: &mut dyn Mtd, p: &Phoned, file: &[u8], plan: &Plan) -> Result<()> {
    let mut chip = Chip::open(mtd, p.flash)?;
    let below = p.stock.ubi().offset / BLOCK;
    let mut disagree = Vec::new();
    for b in 0..below {
        let markers = bbm::BBM_PAGES.map(|page| chip.marker(b, page));
        let markers = [
            markers[0].as_ref(),
            markers[1].as_ref(),
            markers[2].as_ref(),
        ];
        let markers = match markers {
            [Ok(a), Ok(b), Ok(c)] => [*a, *b, *c],
            _ => {
                return Err(UpdateError::Refused(format!(
                    "block {b}'s marks do not read"
                )));
            }
        };
        let odp = bbm::is_bad(markers);
        if odp != (markers[0] != 0xff) || odp != chip.is_bad(b)? {
            disagree.push(b);
        }
    }
    if !disagree.is_empty() {
        return Err(UpdateError::Refused(format!(
            "stock's and Open Desk Phone's bad block rules disagree on blocks {disagree:?}, which \
             would shift stock's sectors"
        )));
    }
    if plan.writes_stock_system() {
        let config = chip.good(4..p.flash.factory.offset / BLOCK + p.flash.factory.size / BLOCK)?;
        let block = config
            .get((p.flash.hwvar_sector - 4) as usize)
            .copied()
            .ok_or_else(|| {
                UpdateError::Refused("hwVar's sector lies past the factory data".into())
            })?;
        let mut page = vec![0; PAGE as usize];
        chip.read(block, 0, &mut page)?;
        let version = stock::word(&page, 0x44);
        if version != FFS0_VERSION {
            return Err(UpdateError::Refused(format!(
                "hwVar gives /ffs0 version {version:#x}, not {FFS0_VERSION:#x}, and stock would format /ffs0"
            )));
        }
    }
    if let Some(r) = &plan.boot_rom {
        let (kernel, fs) = split(&file[r.clone()], p.stock);
        for slot in Slot::BOTH {
            let room = chip.good(blocks(&p.stock.kernel(slot)))?.len() * BLOCK as usize;
            let fs_room = match p.stock.fs(slot) {
                Some(f) => chip.good(blocks(&f))?.len() * BLOCK as usize,
                None => 0,
            };
            if kernel.len() > room || fs.is_some_and(|f| f.len() > fs_room) {
                return Err(UpdateError::Layout(format!(
                    "stock slot {} lacks the good blocks for the BootRom element",
                    slot.number()
                )));
            }
        }
    }
    if let Some(r) = &plan.boot_block {
        let room = chip.good(blocks(&BOOTBLOCK))?.len() * BLOCK as usize;
        if r.len() > room {
            return Err(UpdateError::Layout(format!(
                "BootBlock's good blocks hold {room} bytes, and the element takes {}",
                r.len()
            )));
        }
    }
    if plan.boot_l1.is_some() && chip.good(blocks(&BOOTL1))?.len() != 4 {
        return Err(UpdateError::Refused(
            "a block of BootL1's is bad, which shifts stock's BootL1 copies".into(),
        ));
    }
    if plan.needs_stock_slot() {
        let mut buf = vec![0; p.stock.kernels[0].size as usize];
        if stock::find(&mut chip, p.stock, &mut buf, |_, _| ()).is_none() {
            return Err(UpdateError::Refused(
                "the file writes no stock kernel, and neither stock slot holds one, so the phone \
                 would boot neither stock nor Open Desk Phone"
                    .into(),
            ));
        }
    }
    Ok(())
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

/// Steps 2–5, after [`check`].
pub(crate) fn run(
    mtd: &mut dyn Mtd,
    p: &Phoned,
    file: &[u8],
    plan: &Plan,
    sys: &StockSystem,
    phase: &mut dyn FnMut(UpdatePhase),
) -> Result<()> {
    if plan.writes_stock_system() {
        log::info!("return to stock: removing the slots");
        let mut state = BootState::open(mtd)?;
        let mut env = state.env();
        policy::invalidate(&mut env, OdpSlot::A);
        policy::invalidate(&mut env, OdpSlot::B);
        state.save(&env)?;
        mtd.ubi_detach(UBI)?;
        log::info!("return to stock: writing /ffs0");
        let app = plan.application.clone().map(|r| &file[r]);
        ffs0::write(mtd, p, &sys.scratch, file, app, phase)?;
    }
    let mut chip = Chip::open(mtd, p.flash)?;
    if let Some(r) = &plan.boot_rom {
        boot_rom(&mut chip, p.stock, &file[r.clone()], phase)?;
    }
    if let Some(r) = &plan.boot_block {
        log::info!("return to stock: writing BootBlock");
        let sectors = chip.good(blocks(&BOOTBLOCK))?;
        phase(UpdatePhase::Erasing { percent: 0 });
        for &b in &sectors {
            chip.erase(b)?;
        }
        phase(UpdatePhase::WritingKernel { percent: 0 });
        write(&mut chip, &sectors, &file[r.clone()], phase)?;
        commit(&mut chip, &sectors, &file[r.clone()], false)?;
    }
    if let Some(r) = &plan.boot_l1 {
        log::info!("return to stock: writing BootL1");
        boot_l1(&mut chip, &file[r.clone()], phase)?;
    }
    phase(UpdatePhase::Committing);
    log::info!("return to stock: done with {}", plan.version);
    Ok(())
}

/// Steps 4 and 5.
fn boot_rom(
    chip: &mut Chip,
    layout: &stock::Layout,
    element: &[u8],
    phase: &mut dyn FnMut(UpdatePhase),
) -> Result<()> {
    let heads = Slot::BOTH.map(|s| {
        let mut head = vec![0; stock::HEADER_MAX];
        odp_boot_slots::nand::read(chip, &layout.kernel(s), &mut head)
            .ok()
            .map(|()| head)
    });
    let scores = stock::scores(
        heads
            .each_ref()
            .map(|h| h.as_deref().and_then(|h| Element::parse(h).ok())),
    );
    let target = match scores[0] < scores[1] {
        true => Slot::One,
        false => Slot::Two,
    };
    let other = match target {
        Slot::One => Slot::Two,
        Slot::Two => Slot::One,
    };
    log::info!("return to stock: writing stock slot {}", target.number());
    let (kernel, fs) = split(element, layout);
    let sectors = chip.good(blocks(&layout.kernel(target)))?;
    let fs_sectors = match layout.fs(target) {
        Some(f) => chip.good(blocks(&f))?,
        None => Vec::new(),
    };
    phase(UpdatePhase::Erasing { percent: 0 });
    let all = sectors.len() + fs_sectors.len();
    for (i, &b) in sectors.iter().chain(&fs_sectors).enumerate() {
        chip.erase(b)?;
        phase(UpdatePhase::Erasing {
            percent: percent(i as u64 + 1, all as u64),
        });
    }
    phase(UpdatePhase::WritingKernel { percent: 0 });
    if let Some(fs) = fs.filter(|f| !f.is_empty()) {
        write_from(chip, &fs_sectors, fs, 0, phase)?;
    }
    write(chip, &sectors, kernel, phase)?;
    commit(chip, &sectors, kernel, true)?;
    if let Some(&first) = chip.good(blocks(&layout.kernel(other)))?.first() {
        chip.erase(first)?;
    }
    Ok(())
}

/// Writes `data` over erased `sectors` past its first page, and reads the
/// bytes back.
fn write(
    chip: &mut Chip,
    sectors: &[u32],
    data: &[u8],
    phase: &mut dyn FnMut(UpdatePhase),
) -> Result<()> {
    write_from(chip, sectors, data, PAGE_1, phase)
}

/// Writes `data` over erased `sectors` from byte `from`, zero-padding the
/// last page, and reads each block back; a block that does not read back
/// is erased and written again, up to [`TRIES`] writes.
fn write_from(
    chip: &mut Chip,
    sectors: &[u32],
    data: &[u8],
    from: usize,
    phase: &mut dyn FnMut(UpdatePhase),
) -> Result<()> {
    let block = BLOCK as usize;
    let mut padded = data.to_vec();
    padded.resize(data.len().next_multiple_of(PAGE as usize), 0);
    let chunks: Vec<&[u8]> = padded.chunks(block).collect();
    if chunks.len() > sectors.len() {
        return Err(UpdateError::Layout(format!(
            "{} bytes take {} blocks; {} are good",
            data.len(),
            chunks.len(),
            sectors.len()
        )));
    }
    for (i, (&b, chunk)) in sectors.iter().zip(&chunks).enumerate() {
        let skip = if i == 0 { from.min(chunk.len()) } else { 0 };
        let part = &chunk[skip..];
        let mut done = false;
        for n in 1..=TRIES {
            if n > 1 {
                chip.erase(b)?;
            }
            let ok = chip.write(b, skip as u32, part).is_ok() && {
                let mut got = vec![0; part.len()];
                chip.read(b, skip as u32, &mut got).is_ok() && got == part
            };
            if ok {
                done = true;
                break;
            }
            log::warn!("return to stock: write {n} of block {b} does not read back");
        }
        if !done {
            return Err(UpdateError::Verify(format!(
                "block {b} does not read back after {TRIES} writes"
            )));
        }
        phase(UpdatePhase::WritingKernel {
            percent: percent(i as u64 + 1, chunks.len() as u64),
        });
    }
    Ok(())
}

/// Programs the first page of `element` with word 0 = 0, and reads back
/// the first two pages; on a mismatch, erases the first sector when
/// `erase`.
fn commit(chip: &mut Chip, sectors: &[u32], element: &[u8], erase: bool) -> Result<()> {
    let first = sectors[0];
    let page = PAGE as usize;
    let mut want = element[..element.len().min(2 * page)].to_vec();
    want.resize(want.len().next_multiple_of(page), 0);
    want[..4].fill(0);
    chip.write(first, 0, &want[..page])?;
    let mut got = vec![0; want.len()];
    let read = chip.read(first, 0, &mut got);
    if read.is_err() || got != want {
        if erase {
            chip.erase(first)?;
        }
        return Err(UpdateError::Verify(format!(
            "the element's first pages in block {first} do not read back"
        )));
    }
    Ok(())
}

/// `BootL1`'s four copies, the last first, each at +0x800 of its block;
/// in block 0, page 1 goes last.  Succeeds when a copy reads back.
fn boot_l1(chip: &mut Chip, payload: &[u8], phase: &mut dyn FnMut(UpdatePhase)) -> Result<()> {
    let mut buf = vec![0xff; payload.len().next_multiple_of(PAGE as usize)];
    buf[..payload.len()].copy_from_slice(payload);
    let mut good = 0;
    for (i, b) in [3u32, 2, 1, 0].into_iter().enumerate() {
        chip.erase(b)?;
        let written = match b {
            0 if buf.len() > PAGE as usize => chip
                .write(0, 2 * PAGE, &buf[PAGE as usize..])
                .and_then(|()| chip.write(0, PAGE, &buf[..PAGE as usize])),
            _ => chip.write(b, PAGE, &buf),
        };
        let mut got = vec![0; buf.len()];
        if written.is_ok() && chip.read(b, PAGE, &mut got).is_ok() && got == buf {
            good += 1;
        } else {
            log::warn!("return to stock: BootL1's copy in block {b} does not read back");
        }
        phase(UpdatePhase::WritingKernel {
            percent: percent(i as u64 + 1, 4),
        });
    }
    match good {
        0 => Err(UpdateError::Verify("no copy of BootL1 reads back".into())),
        _ => Ok(()),
    }
}
