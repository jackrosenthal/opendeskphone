use alloc::format;
use alloc::vec;
use alloc::vec::Vec;
use core::ops::Range;

use odp_boot_recovery::Error;
use odp_boot_slots::cmdline::Cause;
use odp_boot_slots::nand::{self, BLOCK, PAGE_LEN, PAGES_PER_BLOCK, PartFlash};
use odp_boot_slots::staged::{self, Staged};
use odp_boot_slots::store::{self, Loaded, SaveError};
use odp_boot_slots::{Env, Partition, Slot, download, policy};
use odp_boot_ubi::{self as ubi, Image, Kind, LAYOUT_VOLUME, LEB, NewVolume, PEB, headers};
use sha2::{Digest, Sha256};

use crate::flash::{Chip, NandMut, error, read_error};
use crate::package::{Package, Part};

/// What UBI takes besides the volumes: the volume table, and a block each
/// for moves and for wear leveling.
const UBI_BLOCKS: u32 = 4;
/// The smallest useful data volume.
const DATA_MIN: u32 = 32;
/// More blocks of a kernel partition than this do not go bad at once.  The
/// chip fails as a whole, and the blocks keep their marks.
const MAX_NEW_BAD: u32 = 4;

pub struct Layout {
    /// Of the slots A and B.
    pub kernels: [Partition; 2],
    pub kernel_max: u32,
    pub ubi: Partition,
    /// The root file systems of the slots A and B, then the phone's data.
    pub volumes: [Volume; 3],
    /// The blocks that Linux's UBI keeps for bad blocks.
    pub reserve: u32,
    pub bootenv: Partition,
}

#[derive(Clone, Copy)]
pub struct Volume {
    pub name: &'static str,
    /// Of a static volume; `None` for a dynamic one in the remaining blocks.
    pub blocks: Option<u32>,
}

/// Installs `package` into the slot that is not confirmed, and sets the boot
/// state to start that slot on trial.  The phone's data stays, unless the
/// UBI device lacks the layout's volumes.  `progress` gets the percentage.
///
/// After a power cut, the other slot starts, or no slot is valid.
pub fn install<N: NandMut>(
    nand: &mut N,
    package: &Package<'_>,
    layout: &Layout,
    mut progress: impl FnMut(u32),
) -> Result<Slot, Error> {
    let mut state = store::load(&mut part(nand, layout.bootenv));
    let mut env = state.env.clone().unwrap_or_else(policy::default_env);
    let slot = policy::spare(&env);
    let kernel = layout.kernels[slot as usize];
    let root = layout.volumes[slot as usize];

    let good = good_blocks(nand, kernel)?;
    fits(&package.kernel, (good * BLOCK).min(layout.kernel_max))?;
    fits(&package.rootfs, root.blocks.unwrap_or(0) * LEB as u32)?;
    let blocks = blocks(layout.ubi);
    let needed = fixed(layout) + DATA_MIN;
    let is_formatted = is_formatted(nand, layout)?;
    if !is_formatted {
        let good = good_blocks(nand, layout.ubi)?;
        if good < needed {
            return Err(Error::BadBlocks { needed, good });
        }
    }

    let change = || {
        nand.settle(&mut env)?;
        state = store::load(&mut part(nand, layout.bootenv));
        policy::invalidate(&mut env, slot);
        if !is_formatted {
            policy::invalidate(&mut env, slot.other());
        }
        save(nand, layout.bootenv, &mut state, &env)?;

        let sizes = [package.kernel.size, package.rootfs.size].map(|s| s as u64);
        let share = (sizes[0] * 100 / (sizes[0] + sizes[1])) as u32;
        write_kernel(nand, kernel, &package.kernel, |p| progress(p * share / 100))?;
        if !is_formatted {
            let image = |good| Ok::<_, Error>(Empty::new(layout, good));
            ubi::format(&mut Chip(nand), blocks.clone(), needed, image, |_| ())
                .map_err(|e| Error::from_write(e, 0))?;
        }
        let mut reader = package.rootfs.open()?;
        let name = root.name.as_bytes();
        let size = package.rootfs.size;
        ubi::replace(
            &mut Chip(nand),
            blocks.clone(),
            name,
            size,
            |out| reader.fill(out),
            // The last percent is the read-back.
            |p| progress((share + p * (100 - share) / 100).min(99)),
        )
        .map_err(|e| Error::from_write(e, size))?;

        verify_kernel(nand, kernel, &package.kernel)?;
        verify_rootfs(nand, blocks, name, &package.rootfs)?;

        env.remove(download::VARIABLE);
        policy::install(&mut env, slot, format!("{}", package.version).as_bytes())
            .map_err(|_| Error::Invalid(layout.bootenv.name.into()))?;
        save(nand, layout.bootenv, &mut state, &env)?;
        progress(100);
        Ok(slot)
    };
    change().map_err(Error::after_change)
}

fn part<N: NandMut>(nand: &mut N, part: Partition) -> PartFlash<'_, N> {
    PartFlash { nand, part }
}

fn blocks(part: Partition) -> Range<u32> {
    part.offset / BLOCK..(part.offset + part.size) / BLOCK
}

fn good_blocks<N: NandMut>(nand: &mut N, part: Partition) -> Result<u32, Error> {
    let mut good = 0;
    for block in blocks(part) {
        good += u32::from(!nand.is_bad(block).map_err(|e| error::<N>(e, block))?);
    }
    Ok(good)
}

fn fits(part: &Part<'_>, limit: u32) -> Result<(), Error> {
    let (limit, got) = (limit as usize, part.size);
    match got <= limit {
        true => Ok(()),
        false => Err(Error::TooLarge { limit, got }),
    }
}

/// Saves the boot state in `bootenv` after `change`.
pub fn change_env<N: NandMut>(
    nand: &mut N,
    bootenv: Partition,
    change: impl FnOnce(&mut Env),
) -> Result<(), Error> {
    let mut state = store::load(&mut part(nand, bootenv));
    let mut env = state.env.clone().unwrap_or_else(policy::default_env);
    change(&mut env);
    save(nand, bootenv, &mut state, &env)
}

/// Takes the request for a return to stock out of the boot state.  `None`
/// without one, or when `cause` is not a request: then the variable is from
/// a request that a power cut stopped, or that the key for recovery
/// replaces.
pub fn take_staged<N: NandMut>(
    nand: &mut N,
    bootenv: Partition,
    cause: Cause,
) -> Option<Result<Staged, Error>> {
    let env = store::load(&mut part(nand, bootenv)).env?;
    let staged = Staged::parse(env.get(staged::VARIABLE)?);
    // One try only: the return erases the file.
    let taken = change_env(nand, bootenv, policy::withdraw_return);
    let staged = staged.ok_or_else(|| Error::Invalid(staged::VARIABLE.into()));
    (cause == Cause::Request).then(|| taken.and(staged))
}

/// Saves the boot state, around blocks that fail.
fn save<N: NandMut>(
    nand: &mut N,
    bootenv: Partition,
    state: &mut Loaded,
    env: &Env,
) -> Result<(), Error> {
    let first = bootenv.offset / BLOCK;
    loop {
        let mut flash = part(nand, bootenv);
        let next = store::next_block(&mut flash, state).map_err(read_error::<N>)?;
        let block = first + next.unwrap_or(0) as u32 / BLOCK;
        match store::save(&mut flash, state, env) {
            Ok(()) => return Ok(()),
            Err(SaveError::NoGoodBlock) => return Err(Error::FlashWrite { block }),
            Err(SaveError::Flash(nand::Error::Nand(e))) if !N::answered(&e) => {
                return Err(Error::FlashTimeout);
            }
            Err(SaveError::Flash(_) | SaveError::Mismatch) => {
                nand.mark_bad(block).map_err(|e| error::<N>(e, block))?;
            }
        }
    }
}

/// Erases the whole partition and writes the image, around blocks that are
/// bad or fail.
fn write_kernel<N: NandMut>(
    nand: &mut N,
    part: Partition,
    image: &Part<'_>,
    mut progress: impl FnMut(u32),
) -> Result<(), Error> {
    progress(0);
    let mut new_bad = 0;
    let mut mark_bad = |nand: &mut N, block| {
        new_bad += 1;
        match new_bad > MAX_NEW_BAD {
            true => Err(Error::FlashWrite { block }),
            false => nand.mark_bad(block).map_err(|e| error::<N>(e, block)),
        }
    };
    let mut good = Vec::new();
    for block in blocks(part) {
        if !nand.is_bad(block).map_err(|e| error::<N>(e, block))? {
            match nand.erase_block(block) {
                Ok(()) => good.push(block),
                Err(e) if N::answered(&e) => mark_bad(nand, block)?,
                Err(_) => return Err(Error::FlashTimeout),
            }
        }
    }
    let needed = image.size.div_ceil(BLOCK as usize) as u32;
    let count = good.len() as u32;
    let mut good = good.into_iter();
    let mut reader = image.open()?;
    let mut data = vec![0; BLOCK as usize];
    let mut done = 0;
    while done < image.size {
        let len = data.len().min(image.size - done);
        data.fill(0xff);
        reader.fill(&mut data[..len])?;
        loop {
            let block = good.next().ok_or(Error::BadBlocks {
                needed,
                good: count,
            })?;
            match write_block(nand, block, &data) {
                Ok(true) => break,
                Err(e) if !N::answered(&e) => return Err(Error::FlashTimeout),
                Ok(false) | Err(_) => mark_bad(nand, block)?,
            }
        }
        done += len;
        progress((done as u64 * 100 / image.size as u64) as u32);
    }
    Ok(())
}

/// Returns whether the block, which is erased, reads back as `data`.
fn write_block<N: NandMut>(nand: &mut N, block: u32, data: &[u8]) -> Result<bool, N::Error> {
    let pages = || (block * PAGES_PER_BLOCK..).zip(data.as_chunks::<PAGE_LEN>().0);
    for (page, data) in pages().filter(|(_, data)| data.iter().any(|&b| b != 0xff)) {
        nand.program_page(page, data)?;
    }
    let mut read = [0; PAGE_LEN];
    for (page, data) in pages() {
        nand.read_page(page, &mut read)?;
        if read != *data {
            return Ok(false);
        }
    }
    Ok(true)
}

fn verify_kernel<N: NandMut>(nand: &mut N, part: Partition, image: &Part<'_>) -> Result<(), Error> {
    let mut data = vec![0; image.size];
    nand::read(nand, &part, &mut data).map_err(read_error::<N>)?;
    match Sha256::digest(&data)[..] == *image.sha256 {
        true => Ok(()),
        false => Err(Error::Verify),
    }
}

/// Reads the first bytes of the volume `name` of the UBI device in `ubi`.
pub fn read_volume<N: NandMut>(
    nand: &mut N,
    ubi: Partition,
    name: &str,
    out: &mut [u8],
) -> Result<(), Error> {
    let mut chip = Chip(nand);
    let volume = ubi::Volume::attach(&mut chip, blocks(ubi), name.as_bytes());
    let volume = volume.map_err(|_| Error::Verify)?;
    for (leb, data) in out.chunks_mut(LEB).enumerate() {
        let read = volume.read(&mut chip, leb as u32, 0, data);
        read.map_err(|_| Error::Verify)?;
    }
    Ok(())
}

fn verify_rootfs<N: NandMut>(
    nand: &mut N,
    blocks: Range<u32>,
    name: &[u8],
    image: &Part<'_>,
) -> Result<(), Error> {
    let mut chip = Chip(nand);
    let volume = ubi::Volume::attach(&mut chip, blocks, name).map_err(|_| Error::Verify)?;
    let mut hash = Sha256::new();
    let mut data = vec![0; LEB];
    for leb in 0..image.size.div_ceil(LEB) {
        let len = LEB.min(image.size - leb * LEB);
        let read = volume.read(&mut chip, leb as u32, 0, &mut data[..len]);
        read.map_err(|_| Error::Verify)?;
        hash.update(&data[..len]);
    }
    match hash.finalize()[..] == *image.sha256 {
        true => Ok(()),
        false => Err(Error::Verify),
    }
}

/// Whether the UBI device has the layout's volumes.
fn is_formatted<N: NandMut>(nand: &mut N, layout: &Layout) -> Result<bool, Error> {
    let found = match ubi::volumes(&mut Chip(nand), blocks(layout.ubi)) {
        Ok(found) => found,
        Err(ubi::Error::Flash) => return Err(Error::FlashTimeout),
        Err(_) => return Ok(false),
    };
    let mut pairs = layout.volumes.iter().zip(&found).zip(0..);
    let is_same = |((v, f), id): ((&Volume, &ubi::VolumeInfo), u32)| {
        f.id == id
            && f.name == v.name.as_bytes()
            && f.kind == kind(v)
            && v.blocks.is_none_or(|b| b == f.blocks)
    };
    Ok(found.len() == layout.volumes.len() && pairs.all(is_same))
}

fn kind(volume: &Volume) -> Kind {
    match volume.blocks {
        Some(_) => Kind::Static,
        None => Kind::Dynamic,
    }
}

/// The blocks of the volumes with a fixed size, and UBI's.
fn fixed(layout: &Layout) -> u32 {
    let volumes = layout.volumes.iter().filter_map(|v| v.blocks);
    volumes.sum::<u32>() + UBI_BLOCKS
}

/// A UBI device with empty volumes: the volume table's two blocks.
struct Empty {
    table: Vec<u8>,
    next: u32,
}

impl Empty {
    /// The data volume gets the blocks that Linux would give, of `good` ones.
    fn new(layout: &Layout, good: u32) -> Empty {
        let usable = good.min(blocks(layout.ubi).len() as u32 - layout.reserve);
        let data = usable - fixed(layout);
        let volumes = layout.volumes.each_ref().map(|v| NewVolume {
            name: v.name.as_bytes(),
            blocks: v.blocks.unwrap_or(data),
            kind: kind(v),
        });
        Empty {
            table: ubi::table(&volumes),
            next: 0,
        }
    }
}

impl Image for Empty {
    type Error = Error;

    fn blocks(&self) -> u32 {
        2
    }

    fn next(&mut self, block: &mut [u8]) -> Result<bool, Error> {
        if self.next == self.blocks() {
            return Ok(false);
        }
        block.fill(0xff);
        let (head, data) = block.split_at_mut(PEB - LEB);
        headers(head, LAYOUT_VOLUME, self.next, self.next.into(), 0);
        data[..self.table.len()].copy_from_slice(&self.table);
        self.next += 1;
        Ok(true)
    }
}
