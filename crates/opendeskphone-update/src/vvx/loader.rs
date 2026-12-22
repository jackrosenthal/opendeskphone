//! The loader in flash: an element whose payload is `vvx-boot0`'s boot
//! image, in the first good block of `loader` by the bad block rule
//! ([`bootblock::block`]).  The element's header comes from constants
//! ([`bootblock::element`]), so a write replaces stock U-Boot, a damaged
//! loader, and an erased block alike, once stock U-Boot's element header
//! matches the constants ([`bootblock::mismatches`]).
//!
//! A write erases the block, programs every page but the first, reads them
//! back, then programs and reads back the first page, whose word 0 = 0
//! makes the element whole for `BootL1`.  A write that does not read back
//! is done once more; no block of `loader` is ever marked bad, since a new
//! mark would move the loader's block.  `odp_bootblock` in the boot state
//! records the block written, and a write is refused once the block by
//! the rule differs.

use odp_boot_slots::Env;
use odp_vvx_boot::bootblock::{self, Payload};
use odp_vvx_boot::layout::{BLOCK, LOADER, PAGE};
use opendeskphone_hal::{Mtd, MtdPartition};
use semver::Version;

use crate::error::{Result, UpdateError};
use crate::slots::host::held;
use crate::slots::state::BootState;
use crate::slots::{FlashLoader, LoaderHost};

/// The boot state's record of the loader's block, in decimal.
pub(crate) const RECORD: &str = "odp_bootblock";

/// Writes of the block before the write fails.
const TRIES: usize = 2;

/// `loader`'s first block, in the whole flash.
const FIRST: u32 = LOADER.offset / BLOCK;

fn open(mtd: &mut dyn Mtd) -> Result<Box<dyn MtdPartition>> {
    let part = mtd.open(LOADER.name)?;
    let i = part.info();
    if (i.erase_size, i.write_size) != (BLOCK, PAGE) || i.size < u64::from(LOADER.size) {
        return Err(UpdateError::Layout(format!(
            "{}: {} bytes in blocks of {} and pages of {}, not the VVX's",
            i.name, i.size, i.erase_size, i.write_size
        )));
    }
    Ok(part)
}

/// Where `block`, a block of the whole flash, starts in `loader`.
fn offset(block: u32) -> u64 {
    u64::from((block - FIRST) * BLOCK)
}

/// The loader's block, by the bad block rule, which the kernel's bad block
/// table follows.
fn block(part: &mut dyn MtdPartition) -> Result<u32> {
    let mut failed = None;
    let found = bootblock::block(|b| {
        part.is_bad(offset(b)).unwrap_or_else(|e| {
            failed.get_or_insert(e);
            true
        })
    });
    if let Some(e) = failed {
        return Err(e.into());
    }
    found.ok_or_else(|| {
        UpdateError::Refused(format!(
            "every block of {} is bad; the loader has no block",
            LOADER.name
        ))
    })
}

/// The block's bytes; `None` when they do not read.
fn read(part: &mut dyn MtdPartition, block: u32) -> Option<Vec<u8>> {
    let mut data = vec![0; BLOCK as usize];
    part.read(offset(block), &mut data).ok().map(|()| data)
}

/// The loader in the loader's block: an Open Desk Phone loader when the
/// element is whole, its checksums hold, and its payload is a boot image
/// with a [`bootblock::LoaderId`].
pub(crate) fn state(mtd: &mut dyn Mtd) -> Result<FlashLoader> {
    let mut part = open(mtd)?;
    let block = block(part.as_mut())?;
    let version = read(part.as_mut(), block).and_then(|data| {
        let e = bootblock::parse_element(&data).ok()?;
        if e.commit() != 0 || e.checksum().is_none() || e.payload_sum_ok() != Some(true) {
            return None;
        }
        match bootblock::classify(e.payload()?) {
            Payload::Odp(id) => Some(Version::new(
                id.major.into(),
                id.minor.into(),
                id.patch.into(),
            )),
            _ => None,
        }
    });
    Ok(FlashLoader { block, version })
}

/// Whether the loader's block starts with the element of `loader`.
pub(crate) fn in_use(mtd: &mut dyn Mtd, loader: &[u8]) -> Result<bool> {
    let Ok(element) = bootblock::element(loader) else {
        return Ok(false);
    };
    let mut part = open(mtd)?;
    let block = block(part.as_mut())?;
    Ok(read(part.as_mut(), block).is_some_and(|data| data.starts_with(&element)))
}

/// A write, checked: the block and the element for the block.
pub(crate) struct Planned {
    block: u32,
    element: Vec<u8>,
}

/// Checks that `loader` is an Open Desk Phone boot image whose element
/// fits a block, and that the loader's block is the one `odp_bootblock`
/// records, if `env` records one.
pub(crate) fn plan(mtd: &mut dyn Mtd, env: &Env, loader: &[u8]) -> Result<Planned> {
    let image = |e: bootblock::Error| UpdateError::Image(format!("the loader: {e}"));
    if bootblock::check_boot_image(loader)
        .map_err(image)?
        .is_none()
    {
        return Err(UpdateError::Image(
            "the loader: a boot image without a loader id".into(),
        ));
    }
    let element = bootblock::element(loader).map_err(image)?;
    let mut part = open(mtd)?;
    let block = block(part.as_mut())?;
    if let Some(r) = env.get(RECORD)
        && r != block.to_string().as_bytes()
    {
        return Err(UpdateError::Refused(format!(
            "the boot state records the loader in block {}, but the loader's block is now \
             {block}; the loader in flash is left as is",
            String::from_utf8_lossy(r)
        )));
    }
    if let Some(data) = read(part.as_mut(), block) {
        refuse_other_conventions(&data, &element)?;
    }
    Ok(Planned { block, element })
}

/// Refuses to replace stock U-Boot in `data`, the loader's block, by
/// `element` whose header differs from stock's, since only stock's element
/// shows what `BootL1` takes.
fn refuse_other_conventions(data: &[u8], element: &[u8]) -> Result<()> {
    let Ok(stock) = bootblock::parse_element(data) else {
        return Ok(());
    };
    let u_boot = stock.payload().map(bootblock::classify) == Some(Payload::UBoot);
    if !u_boot || stock.checksum().is_none() || stock.payload_sum_ok() != Some(true) {
        return Ok(());
    }
    let ours = bootblock::parse_element(element).expect("an element of one block");
    let mismatches = bootblock::mismatches(&stock, &ours);
    if mismatches.is_empty() {
        return Ok(());
    }
    let list: Vec<String> = mismatches.iter().map(ToString::to_string).collect();
    Err(UpdateError::Refused(format!(
        "the loader's block is left as is, since stock U-Boot's element header differs from \
         the loader's: {}; set the element constants in odp_vvx_boot::bootblock from the \
         BootBlock element in mtd0-boot.bin, the mtd0 boot dump in the phone's backup, then \
         rebuild and install again",
        list.join("; ")
    )))
}

/// Writes `loader` into the loader's block, unless the block starts with
/// its element already, and records the block in the boot state.
pub(crate) fn write(mtd: &mut dyn Mtd, loader: &[u8], host: &mut dyn LoaderHost) -> Result<()> {
    let env = BootState::open(mtd)?.env();
    let Planned { block, element } = plan(mtd, &env, loader)?;
    let mut part = open(mtd)?;
    if read(part.as_mut(), block).is_some_and(|data| data.starts_with(&element)) {
        log::info!("{}: block {block} holds the loader already", LOADER.name);
    } else {
        held(host, |host| {
            for n in 1..=TRIES {
                host.feed_watchdog();
                match program(part.as_mut(), block, &element) {
                    Ok(()) => return Ok(()),
                    Err(e) => log::warn!("{}: write {n} of block {block}: {e}", LOADER.name),
                }
            }
            Err(UpdateError::Verify(
                "the loader in flash is damaged: keep the phone powered and install the \
                 package again; once the phone restarts, it needs JTAG on J204"
                    .into(),
            ))
        })?;
        log::info!("{}: block {block} holds the new loader", LOADER.name);
    }
    let mut state = BootState::open(mtd)?;
    let mut env = state.env();
    let value = block.to_string();
    if env.get(RECORD) != Some(value.as_bytes()) {
        env.set(RECORD, value.as_bytes())
            .map_err(|e| UpdateError::Layout(format!("the boot state: {e}")))?;
        state.save(&env)?;
    }
    Ok(())
}

/// Erases `block` and writes `element`, the first page last, each part
/// read back.
fn program(part: &mut dyn MtdPartition, block: u32, element: &[u8]) -> Result<()> {
    let page = PAGE as usize;
    let mut data = element.to_vec();
    data.resize(data.len().next_multiple_of(page), 0xff);
    let at = offset(block);
    part.erase(at)?;
    if data.len() > page {
        part.write(at + page as u64, &data[page..])?;
        compare(part, at + page as u64, &data[page..])?;
    }
    part.write(at, &data[..page])?;
    compare(part, at, &data[..page])
}

fn compare(part: &mut dyn MtdPartition, at: u64, want: &[u8]) -> Result<()> {
    let mut got = vec![0; want.len()];
    part.read(at, &mut got)?;
    if got != want {
        return Err(UpdateError::Verify(format!(
            "{}: the pages at {at:#x} do not read back as written",
            LOADER.name
        )));
    }
    Ok(())
}
