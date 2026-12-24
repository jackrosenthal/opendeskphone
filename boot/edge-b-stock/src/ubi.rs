//! Stock's UBI devices in the `ubi` partition, where stock's U-Boot and
//! Linux look for them:
//!
//! | Range | From the partition's start | Content |
//! | --- | --- | --- |
//! | `rootfs` | 24 MiB from 0 | The dynamic volume `rootfs` with the root file system image |
//! | `scratch` | 36 MiB from 48 MiB | The dynamic volume `scratch` with a UBIFS that holds the phone application's image as `obifs.squashfs.0` |
//!
//! The rest of the partition is erased.

use alloc::format;
use alloc::vec;
use alloc::vec::Vec;
use core::ops::Range;

use odp_boot_ubi::{
    self as ubi, Flash, Kind, LAYOUT_VOLUME, LEB, NewVolume, NoAnswer, PEB, Program,
};
use odp_boot_ubifs::{self as ubifs, Entry, Files};
use odp_edge_b_boot::layout::{BLOCK, PAGE, UBI};

use crate::chip::Chip;
use crate::error::{Error, Result};
use crate::file::{Checked, Payload};

/// A UBI device with one volume.
struct Device {
    name: &'static str,
    blocks: Range<u32>,
    /// The size of the volume in stock's partitions.  Bad blocks can leave
    /// less.
    volume: u32,
    number: u32,
}

impl Device {
    /// The size of the volume with `good` good blocks.
    fn lebs(&self, good: u32) -> u32 {
        self.volume.min(good.saturating_sub(RESERVED))
    }
}

const FIRST: u32 = UBI.offset / BLOCK;
const END: u32 = FIRST + UBI.size / BLOCK;
const ROOTFS: Device = Device {
    name: "rootfs",
    blocks: FIRST..FIRST + 192,
    volume: 182,
    number: 0x4f44_5001,
};
const SCRATCH: Device = Device {
    name: "scratch",
    blocks: FIRST + 384..FIRST + 672,
    volume: 256,
    number: 0x4f44_5002,
};
const REST: [Range<u32>; 2] = [
    ROOTFS.blocks.end..SCRATCH.blocks.start,
    SCRATCH.blocks.end..END,
];
/// UBI's blocks besides the volume's: two for the volume table, one for
/// wear leveling, and one for atomic changes.
const RESERVED: u32 = 4;
const OBIFS: &str = "obifs.squashfs.0";
/// The table's two header pages.
const DATA: usize = PEB - LEB;

/// Refuses the images of a checked file that stock's UBI devices do not
/// hold, with the partition's bad blocks.
pub fn check(chip: &mut dyn Chip, file: &Checked) -> Result<()> {
    let lebs = ROOTFS.lebs(good_blocks(chip, &ROOTFS)?);
    let needed = file.rootfs.lebs();
    if needed > lebs {
        return Err(Error::Layout(format!(
            "{}: UBI has {lebs} logical erase blocks, and the image needs {needed}",
            ROOTFS.name
        )));
    }
    let lebs = SCRATCH.lebs(good_blocks(chip, &SCRATCH)?);
    let mut image = scratch(file.obifs_len as usize, |_: &mut [u8]| Ok(()), lebs)?;
    let mut leb = vec![0; LEB];
    while image.next(&mut leb).map_err(full)?.is_some() {
        chip.feed_watchdog();
    }
    Ok(())
}

fn good_blocks(chip: &mut dyn Chip, device: &Device) -> Result<u32> {
    let mut good = 0;
    for block in device.blocks.clone() {
        good += u32::from(!chip.is_bad(block * BLOCK)?);
    }
    Ok(good)
}

/// The file system with the phone application's image, whose bytes `read`
/// gives in order.
struct Obifs<R> {
    len: Option<u32>,
    read: R,
}

impl<R: FnMut(&mut [u8]) -> Result<()>> Files for Obifs<R> {
    type Error = Error;

    fn next(&mut self) -> Result<Option<Entry>> {
        Ok(self.len.take().map(|len| Entry {
            path: OBIFS.into(),
            kind: ubifs::Kind::File(len),
            mode: 0o644,
            mtime: 0,
        }))
    }

    fn read(&mut self, buf: &mut [u8]) -> Result<()> {
        (self.read)(buf)
    }
}

fn scratch<R: FnMut(&mut [u8]) -> Result<()>>(
    len: usize,
    read: R,
    lebs: u32,
) -> Result<ubifs::Image<Obifs<R>>> {
    let len = Some(len as u32);
    ubifs::Image::new(Obifs { len, read }, lebs, false).map_err(full)
}

fn full(e: ubifs::Error<Error>) -> Error {
    match e {
        ubifs::Error::Files(e) => e,
        _ => Error::Layout(format!(
            "{}: the phone application does not fit",
            SCRATCH.name
        )),
    }
}

/// Erases the partition, and writes and reads back stock's UBI devices.
/// `rootfs_lebs` is from [`crate::file::Ubifs::lebs`].  `progress`
/// gets the percentage.  Marks failing blocks bad.
pub fn write(
    chip: &mut dyn Chip,
    rootfs: Payload<'_>,
    rootfs_lebs: u32,
    obifs: Payload<'_>,
    progress: &mut dyn FnMut(u32),
) -> Result<()> {
    for block in REST.into_iter().flatten() {
        let offset = block * BLOCK;
        chip.feed_watchdog();
        if chip.is_bad(offset)? {
            continue;
        }
        if let Err(e) = chip.erase(offset) {
            log::warn!("{}: erasing {offset:#x}: {e}", UBI.name);
            chip.mark_bad(offset)?;
        }
    }
    let (rootfs_len, obifs_len) = (rootfs.len(), obifs.len());
    let share = (rootfs_len * 100 / (rootfs_len + obifs_len).max(1)) as u32;
    let mut rootfs = Rootfs(rootfs, 0);
    let next = |_| Ok((blocks(rootfs_len), move |leb: &mut [u8]| rootfs.next(leb)));
    format(chip, &ROOTFS, rootfs_lebs, next, &mut |p| {
        progress(p * share / 100)
    })?;
    let next = |lebs| {
        let mut obifs = obifs;
        let mut image = scratch(obifs_len, move |buf: &mut [u8]| obifs.read(buf), lebs)?;
        // The file system's nodes besides the data take a few blocks.
        let count = blocks(obifs_len) + blocks(obifs_len) / 32 + 7;
        Ok((count, move |leb: &mut [u8]| image.next(leb).map_err(full)))
    };
    format(chip, &SCRATCH, ubifs::LEBS_MIN, next, &mut |p| {
        progress(share + p * (100 - share) / 100)
    })?;
    progress(100);
    Ok(())
}

fn blocks(len: usize) -> u32 {
    len.div_ceil(LEB) as u32
}

/// Writes `device`.  `lebs`, from the size of the volume, gives about how
/// many of the volume's LEBs have content, and what fills a buffer with the
/// next of them and returns the number of the LEB.
fn format<N: FnMut(&mut [u8]) -> Result<Option<u32>>>(
    chip: &mut dyn Chip,
    device: &Device,
    needed: u32,
    lebs: impl FnOnce(u32) -> Result<(u32, N)>,
    progress: &mut dyn FnMut(u32),
) -> Result<()> {
    let image = |good: u32| {
        let volume = NewVolume {
            name: device.name.as_bytes(),
            blocks: device.lebs(good),
            kind: Kind::Dynamic,
        };
        let (count, next) = lebs(volume.blocks)?;
        Ok(Image {
            device: device.number,
            table: ubi::table(&[volume]),
            blocks: 2 + count,
            next,
            sequence: 0,
        })
    };
    let blocks = device.blocks.clone();
    let result = ubi::format(
        &mut Blocks(chip),
        blocks,
        needed + RESERVED,
        image,
        progress,
    );
    result.map_err(|e| match e {
        ubi::WriteError::Source(e) => e,
        ubi::WriteError::NoRoom { needed, good } => Error::Layout(format!(
            "{}: {good} good blocks, and {needed} are needed",
            device.name
        )),
        e => Error::Verify(format!("{}: {e:?}", device.name)),
    })
}

/// A root file system's image, and the number of the next LEB.
struct Rootfs<'a>(Payload<'a>, u32);

impl Rootfs<'_> {
    fn next(&mut self, leb: &mut [u8]) -> Result<Option<u32>> {
        let len = self.0.left().min(LEB);
        if len == 0 {
            return Ok(None);
        }
        leb.fill(0xff);
        self.0.read(&mut leb[..len])?;
        self.1 += 1;
        Ok(Some(self.1 - 1))
    }
}

struct Image<N> {
    device: u32,
    table: Vec<u8>,
    blocks: u32,
    next: N,
    sequence: u64,
}

impl<N: FnMut(&mut [u8]) -> Result<Option<u32>>> ubi::Image for Image<N> {
    type Error = Error;

    fn blocks(&self) -> u32 {
        self.blocks
    }

    fn next(&mut self, block: &mut [u8]) -> Result<bool> {
        block.fill(0xff);
        let (head, data) = block.split_at_mut(DATA);
        let (volume, leb) = match self.sequence {
            leb @ 0..2 => {
                data[..self.table.len()].copy_from_slice(&self.table);
                (LAYOUT_VOLUME, leb as u32)
            }
            _ => match (self.next)(data)? {
                Some(leb) => (0, leb),
                None => return Ok(false),
            },
        };
        self.sequence += 1;
        ubi::headers(head, volume, leb, self.sequence, self.device);
        Ok(true)
    }
}

/// The chip, for UBI.  UBI gives up when too many blocks fail.
struct Blocks<'a>(&'a mut dyn Chip);

impl Flash for Blocks<'_> {
    fn is_bad(&mut self, block: u32) -> Result<bool, NoAnswer> {
        self.0.feed_watchdog();
        self.0.is_bad(block * BLOCK).map_err(|_| NoAnswer)
    }

    fn read(&mut self, page: u32, column: usize, buf: &mut [u8]) -> Result<(), NoAnswer> {
        let mut data = [0; PAGE as usize];
        match self.0.read(page * PAGE, &mut data) {
            Ok(()) => buf.copy_from_slice(&data[column..column + buf.len()]),
            // Neither an erased page nor a header.
            Err(_) => buf.fill(0),
        }
        Ok(())
    }
}

impl Program for Blocks<'_> {
    fn erase(&mut self, block: u32) -> Result<bool, NoAnswer> {
        self.0.feed_watchdog();
        Ok(self.0.erase(block * BLOCK).is_ok())
    }

    fn program(&mut self, page: u32, data: &[u8]) -> Result<bool, NoAnswer> {
        Ok(self.0.program(page * PAGE, data).is_ok())
    }

    fn mark_bad(&mut self, block: u32) -> Result<(), NoAnswer> {
        self.0.mark_bad(block * BLOCK).map_err(|_| NoAnswer)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use odp_boot_ubi::Volume;
    use odp_edge_b_boot::Env;
    use odp_edge_b_boot::mtd0::sample::preloader;

    use super::*;
    use crate::file::{File, Kind as Part, Reader, sample};

    /// A chip whose pages all hold old data at first.
    #[derive(Default)]
    struct Memory {
        erased: BTreeSet<u32>,
        pages: BTreeMap<u32, Vec<u8>>,
        bad: BTreeSet<u32>,
        /// The block whose erase fails.
        worn: Option<u32>,
    }

    impl Chip for Memory {
        fn is_bad(&mut self, offset: u32) -> Result<bool> {
            Ok(self.bad.contains(&(offset / BLOCK)))
        }

        fn mark_bad(&mut self, offset: u32) -> Result<()> {
            self.bad.insert(offset / BLOCK);
            Ok(())
        }

        fn read(&mut self, offset: u32, buf: &mut [u8]) -> Result<()> {
            for (at, buf) in (offset..)
                .step_by(PAGE as usize)
                .zip(buf.chunks_mut(PAGE as usize))
            {
                match self.pages.get(&at) {
                    Some(page) => buf.copy_from_slice(page),
                    None if self.erased.contains(&(at / BLOCK)) => buf.fill(0xff),
                    None => buf.fill(0x5a),
                }
            }
            Ok(())
        }

        fn read_raw(&mut self, _: u32, _: &mut [u8]) -> Result<()> {
            unreachable!()
        }

        fn program(&mut self, offset: u32, data: &[u8]) -> Result<()> {
            assert!(self.erased.contains(&(offset / BLOCK)));
            let mut page = data.to_vec();
            page.resize(PAGE as usize, 0xff);
            assert!(self.pages.insert(offset, page).is_none());
            Ok(())
        }

        fn erase(&mut self, offset: u32) -> Result<()> {
            let block = offset / BLOCK;
            assert!((FIRST..END).contains(&block) && !self.bad.contains(&block));
            if self.worn == Some(block) {
                return Err(Error::Chip("worn".into()));
            }
            self.pages.retain(|at, _| at / BLOCK != block);
            self.erased.insert(block);
            Ok(())
        }

        fn env(&mut self) -> Result<Env> {
            unreachable!()
        }

        fn save(&mut self, _: &Env) -> Result<()> {
            unreachable!()
        }

        fn feed_watchdog(&mut self) {}
    }

    fn checked(file: &[u8]) -> Checked {
        let mut reader = Reader::new(preloader(), "B10", false);
        reader.feed(file).unwrap();
        reader.finish().unwrap()
    }

    #[test]
    fn stock_finds_both_volumes_past_bad_and_worn_blocks() {
        let rootfs = sample::ubifs(3);
        let obifs: Vec<u8> = [&b"hsqs"[..], &[7; 300_000]].concat();
        let file = sample::file(&sample::boot(), &rootfs, &obifs);
        let checked = checked(&file);
        let mut chip = Memory {
            bad: [FIRST + 1, SCRATCH.blocks.start].into(),
            worn: Some(ROOTFS.blocks.end + 9),
            ..Memory::default()
        };
        check(&mut chip, &checked).unwrap();
        let parts = File::new(&file, &checked.header);
        let mut percents = Vec::new();
        write(
            &mut chip,
            parts.payload(Part::Rootfs),
            checked.rootfs.lebs(),
            parts.payload(Part::Obifs),
            &mut |p| percents.push(p),
        )
        .unwrap();
        assert!(percents.is_sorted() && percents.last() == Some(&100));
        assert!(chip.bad.contains(&(ROOTFS.blocks.end + 9)));
        assert!((FIRST..END).all(|b| chip.erased.contains(&b) || chip.bad.contains(&b)));

        let mut read = |device: &Device| {
            let flash = &mut Blocks(&mut chip);
            let info = ubi::volumes(flash, device.blocks.clone()).unwrap();
            assert_eq!(info.len(), 1);
            assert_eq!((info[0].id, info[0].blocks), (0, device.volume));
            let volume =
                Volume::attach(flash, device.blocks.clone(), device.name.as_bytes()).unwrap();
            let lebs = (0..device.volume).map(|leb| {
                let mut data = vec![0; LEB];
                volume.read(flash, leb, 0, &mut data).ok().map(|()| data)
            });
            lebs.collect::<Vec<_>>()
        };
        assert!(read(&ROOTFS).into_iter().flatten().flatten().eq(rootfs));
        let scratch = read(&SCRATCH);
        let report = ::ubifs::check::check(&scratch);
        assert!(report.is_ok(), "{:?}", report.problems);
        let tree = ::ubifs::Ubifs::new(scratch).unwrap().extract().unwrap();
        let ::ubifs::tree::Kind::Dir(children) = &tree.kind else {
            panic!("no directory")
        };
        assert_eq!(children[0].0, OBIFS);
        assert!(matches!(&children[0].1.kind, ::ubifs::tree::Kind::File(f) if *f == obifs));
    }

    #[test]
    fn refuses_images_that_the_good_blocks_do_not_hold() {
        let file = |lebs| sample::file(&sample::boot(), &sample::ubifs(lebs), &sample::obifs());
        let mut chip = Memory::default();
        check(&mut chip, &checked(&file(182))).unwrap();
        for lebs in [183, 200] {
            let refused = check(&mut chip, &checked(&file(lebs)));
            assert!(matches!(refused, Err(Error::Layout(_))), "{lebs}");
        }
        // The image is longer than its superblock says.
        let mut rootfs = sample::ubifs(183);
        rootfs[..PAGE as usize].copy_from_slice(&sample::ubifs(3)[..PAGE as usize]);
        let file_183 = sample::file(&sample::boot(), &rootfs, &sample::obifs());
        let refused = check(&mut chip, &checked(&file_183));
        assert!(matches!(refused, Err(Error::Layout(_))));
        chip.bad = (SCRATCH.blocks.start..).take(260).collect();
        let refused = check(&mut chip, &checked(&file(3)));
        assert!(matches!(refused, Err(Error::Layout(_))));
    }
}
