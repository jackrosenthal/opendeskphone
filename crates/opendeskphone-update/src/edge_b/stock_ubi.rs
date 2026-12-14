//! Stock's UBI devices in `ubi`, which a return to stock writes as stock's
//! firmware does:
//!
//! | Range | In `ubi` | Content |
//! | --- | --- | --- |
//! | `rootfs` | 24 MiB from 0 | One dynamic volume `rootfs` of every logical erase block, holding the root file system image |
//! | `scratch` | 36 MiB from 0x3000000 | One dynamic volume `scratch` of every logical erase block, holding UBIFS of format version 4 without compression, with the phone application's image as the file `obifs.squashfs.0` |
//!
//! The rest of `ubi` is erased.  Each range is a partition of its own while
//! it is written, and its UBI device keeps each block's VID header at 2048,
//! as under stock.

use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;

use odp_edge_b_boot::layout::UBI;
use opendeskphone_hal::Mtd;
use opendeskphone_state::UpdatePhase;
use sha2::{Digest, Sha256};

use crate::error::{Result, UpdateError};
use crate::flash::{self, OnBlockFailure};

/// A range of `ubi`, named as its partition and its volume are.
struct Range {
    name: &'static str,
    offset: u64,
    size: u64,
}

const MIB: u64 = 1 << 20;

const ROOTFS: Range = Range {
    name: "rootfs",
    offset: 0,
    size: 24 * MIB,
};

const SCRATCH: Range = Range {
    name: "scratch",
    offset: 0x300_0000,
    size: 36 * MIB,
};

const VID_HDR_OFFSET: u32 = 2048;
const OBIFS: &str = "obifs.squashfs.0";
const UBIFS_OPTIONS: &str = "compr=none";
const UBIFS_VERSION: u32 = 4;
/// Bytes per read and write.
const CHUNK: usize = 64 * 1024;

/// The root file system image, which is a UBIFS image.
pub(crate) struct Rootfs<'a> {
    pub image: &'a mut dyn Read,
    pub len: u64,
    /// The logical erase block size and count of the image's UBIFS.
    pub leb_size: u32,
    pub leb_cnt: u32,
}

/// Erases `ubi`, and writes and reads back stock's UBI devices with the
/// root file system and the phone application's image, `obifs_len` bytes
/// of `obifs`, mounting `scratch` at `dir`.  Reports both images' writes
/// and read-backs as the root file system's write.  Refuses before writing
/// `rootfs` when its UBI device's logical erase blocks differ in size from
/// the image's, or are fewer.  After a failure, the ranges' partitions are
/// deleted, as far as their unmount, detach, and deletion succeed.
pub(crate) fn write(
    mtd: &mut dyn Mtd,
    dir: &Path,
    rootfs: Rootfs<'_>,
    obifs: &mut dyn Read,
    obifs_len: u64,
    phase: &mut dyn FnMut(UpdatePhase),
) -> Result<()> {
    mtd.ubi_detach(UBI.name)?;
    let mut part = mtd.open(UBI.name)?;
    phase(UpdatePhase::Erasing { percent: 0 });
    flash::erase_all(part.as_mut(), OnBlockFailure::MarkBad, |d, t| {
        phase(UpdatePhase::Erasing {
            percent: flash::percent(d, t),
        })
    })?;
    drop(part);
    phase(UpdatePhase::WritingRootfs { percent: 0 });
    let mut progress = Progress {
        phase,
        total: 2 * (rootfs.len + obifs_len),
        before: 0,
        len: rootfs.len,
    };
    in_range(mtd, &ROOTFS, |mtd| write_rootfs(mtd, rootfs, &mut progress))?;
    progress.next(obifs_len);
    in_range(mtd, &SCRATCH, |mtd| {
        write_scratch(mtd, dir, obifs, obifs_len, &mut progress)
    })?;
    log::info!("{}: stock's UBI devices are written", UBI.name);
    Ok(())
}

/// Reports the share of both images' writes and read-backs done.
struct Progress<'a> {
    phase: &'a mut dyn FnMut(UpdatePhase),
    total: u64,
    /// The bytes written and read back of the images before the one in
    /// hand.
    before: u64,
    /// The bytes of the image in hand.
    len: u64,
}

impl Progress<'_> {
    fn writing(&mut self, done: u64) {
        self.report(done);
    }

    fn verifying(&mut self, done: u64) {
        self.report(self.len + done);
    }

    fn report(&mut self, done: u64) {
        (self.phase)(UpdatePhase::WritingRootfs {
            percent: flash::percent(self.before + done, self.total),
        });
    }

    /// Moves on to the next image, of `len` bytes.
    fn next(&mut self, len: u64) {
        self.before += 2 * self.len;
        self.len = len;
    }
}

/// Adds the range's partition and attaches UBI on it for `f`, then
/// detaches UBI and deletes the partition, after a failure too.
fn in_range(
    mtd: &mut dyn Mtd,
    range: &Range,
    f: impl FnOnce(&mut dyn Mtd) -> Result<()>,
) -> Result<()> {
    mtd.add_partition(UBI.name, range.name, range.offset, range.size)?;
    let r = match mtd.ubi_attach_with(range.name, VID_HDR_OFFSET) {
        Ok(()) => f(mtd),
        Err(e) => Err(e.into()),
    };
    let cleanup = mtd
        .ubi_detach(range.name)
        .and_then(|()| mtd.delete_partition(UBI.name, range.name));
    cleaned_up(r, cleanup)
}

/// Mounts `scratch`'s UBIFS at `dir` for `f`, then unmounts it, after a
/// failure too.
fn mounted<T>(mtd: &mut dyn Mtd, dir: &Path, f: impl FnOnce() -> Result<T>) -> Result<T> {
    mtd.ubifs_mount(SCRATCH.name, dir, UBIFS_OPTIONS, Some(UBIFS_VERSION))?;
    let r = f();
    cleaned_up(r, mtd.ubifs_unmount(dir))
}

/// `r`, or the failure of `cleanup`, which followed `r`, when `r` is a
/// success.
fn cleaned_up<T>(r: Result<T>, cleanup: opendeskphone_hal::Result<()>) -> Result<T> {
    match (r, cleanup) {
        (r, Ok(())) => r,
        (Ok(_), Err(e)) => Err(e.into()),
        (Err(e), Err(c)) => {
            log::warn!("{}: cleaning up after {e}: {c}", UBI.name);
            Err(e)
        }
    }
}

fn write_rootfs(mtd: &mut dyn Mtd, rootfs: Rootfs<'_>, progress: &mut Progress<'_>) -> Result<()> {
    let name = ROOTFS.name;
    let device = mtd.ubi_device(name)?;
    if device.leb_size != rootfs.leb_size {
        return Err(UpdateError::Layout(format!(
            "{name}: UBI's logical erase blocks hold {} bytes, the root file system's {}",
            device.leb_size, rootfs.leb_size
        )));
    }
    if device.free_lebs < rootfs.leb_cnt {
        return Err(UpdateError::Layout(format!(
            "{name}: UBI has {} logical erase blocks, the root file system {}",
            device.free_lebs, rootfs.leb_cnt
        )));
    }
    mtd.ubi_create_volume(name, 0, name, None, false)?;
    let mut vol = mtd.ubi_volume(name)?;
    vol.start_update(rootfs.len)?;
    let image = rootfs.image;
    let written = stream(
        rootfs.len,
        |_, buf| fill(image, buf, name),
        |data| Ok(vol.write(data)?),
        |d| progress.writing(d),
    )?;
    let read = stream(
        rootfs.len,
        |at, buf| Ok(vol.read(at, buf)?),
        |_| Ok(()),
        |d| progress.verifying(d),
    )?;
    if read != written {
        return Err(UpdateError::Verify(format!(
            "{name} does not read back as written"
        )));
    }
    Ok(())
}

fn write_scratch(
    mtd: &mut dyn Mtd,
    dir: &Path,
    obifs: &mut dyn Read,
    len: u64,
    progress: &mut Progress<'_>,
) -> Result<()> {
    let name = SCRATCH.name;
    mtd.ubi_create_volume(name, 0, name, None, false)?;
    let path = dir.join(OBIFS);
    std::fs::create_dir_all(dir).map_err(at(dir))?;
    let written = mounted(mtd, dir, || {
        let mut file = File::create(&path).map_err(at(&path))?;
        let sha = stream(
            len,
            |_, buf| fill(obifs, buf, OBIFS),
            |data| file.write_all(data).map_err(at(&path)),
            |d| progress.writing(d),
        )?;
        file.sync_all().map_err(at(&path))?;
        Ok(sha)
    })?;
    let read = mounted(mtd, dir, || {
        let mut file = File::open(&path).map_err(at(&path))?;
        let size = file.metadata().map_err(at(&path))?.len();
        if size != len {
            return Err(UpdateError::Verify(format!(
                "{OBIFS} reads back with {size} bytes, not {len}"
            )));
        }
        stream(
            len,
            |_, buf| file.read_exact(buf).map_err(at(&path)),
            |_| Ok(()),
            |d| progress.verifying(d),
        )
    })?;
    if read != written {
        return Err(UpdateError::Verify(format!(
            "{OBIFS} does not read back as written"
        )));
    }
    Ok(())
}

/// Hands `len` bytes, which `fill` reads by offset, to `sink` in order,
/// with the bytes done so far to `progress`; returns their SHA-256.
fn stream(
    len: u64,
    mut fill: impl FnMut(u64, &mut [u8]) -> Result<()>,
    mut sink: impl FnMut(&[u8]) -> Result<()>,
    mut progress: impl FnMut(u64),
) -> Result<[u8; 32]> {
    let mut sha = Sha256::new();
    let mut buf = vec![0; CHUNK];
    let mut done = 0;
    while done < len {
        let n = (len - done).min(CHUNK as u64) as usize;
        fill(done, &mut buf[..n])?;
        sha.update(&buf[..n]);
        sink(&buf[..n])?;
        done += n as u64;
        progress(done);
    }
    Ok(sha.finalize().into())
}

/// An I/O error at `path`.
fn at(path: &Path) -> impl Fn(io::Error) -> UpdateError + '_ {
    move |e| UpdateError::Io(io::Error::new(e.kind(), format!("{}: {e}", path.display())))
}

/// Fills `buf` from the image `what`.
fn fill(image: &mut dyn Read, buf: &mut [u8], what: &str) -> Result<()> {
    image.read_exact(buf).map_err(|e| match e.kind() {
        io::ErrorKind::UnexpectedEof => UpdateError::Image(format!("{what} ends early")),
        _ => e.into(),
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use odp_edge_b_boot::layout::{BLOCK, UBI_LEB};
    use opendeskphone_hal::memnand::{Call, MemNand, UbiDevice};
    use opendeskphone_hal::{MtdInfo, UbiVolumeInfo};

    use super::*;
    use crate::memnand;

    /// The free logical erase blocks of a range without bad blocks, as
    /// MemNand's UBI formats it.
    const fn lebs(range: &Range) -> u32 {
        (range.size / BLOCK as u64) as u32 - 4
    }

    struct Images {
        rootfs: Vec<u8>,
        obifs: Vec<u8>,
    }

    fn images() -> Images {
        let bytes = |len: usize, seed: usize| (0..len).map(|i| (i * 31 + seed) as u8).collect();
        Images {
            rootfs: bytes(300_000, 1),
            obifs: bytes(200_000, 2),
        }
    }

    /// Runs [`write`], and returns the root file system's percents as
    /// reported.
    fn run(nand: &mut MemNand, i: &Images, leb_size: u32, leb_cnt: u32) -> Result<Vec<u8>> {
        let dir = tempfile::tempdir().unwrap();
        let rootfs = Rootfs {
            image: &mut &i.rootfs[..],
            len: i.rootfs.len() as u64,
            leb_size,
            leb_cnt,
        };
        let len = i.obifs.len() as u64;
        let mut percents = Vec::new();
        write(
            nand,
            dir.path(),
            rootfs,
            &mut &i.obifs[..],
            len,
            &mut |p| match p {
                UpdatePhase::Erasing { .. } => {}
                UpdatePhase::WritingRootfs { percent } => percents.push(percent),
                p => panic!("{p:?}"),
            },
        )?;
        Ok(percents)
    }

    fn device(range: &Range, volumes: &[(&str, u32)]) -> UbiDevice {
        UbiDevice {
            partition: UBI.name.into(),
            offset: range.offset,
            size: range.size,
            vid_hdr_offset: VID_HDR_OFFSET,
            attached: false,
            volumes: volumes
                .iter()
                .map(|(name, lebs)| UbiVolumeInfo {
                    id: 0,
                    name: name.to_string(),
                    size: u64::from(*lebs) * u64::from(UBI_LEB),
                    is_static: false,
                })
                .collect(),
        }
    }

    fn partitions(nand: &MemNand) -> Vec<MtdInfo> {
        nand.partitions().unwrap()
    }

    #[test]
    fn writes_stock_ubi_devices() {
        let i = images();
        let mut nand = memnand::edge_b_full_ubi();
        let parts = partitions(&nand);
        nand.load(UBI.name, &vec![0x5a; 8 * BLOCK as usize]);
        nand.set_bad(UBI.name, 5);
        let rootfs_lebs = lebs(&ROOTFS) - 1;
        let percents = run(&mut nand, &i, UBI_LEB, rootfs_lebs).unwrap();
        assert!(percents.is_sorted(), "{percents:?}");
        assert_eq!(percents.last(), Some(&100));
        let empty = vec![0xff; BLOCK as usize];
        for (n, block) in nand.contents(UBI.name).chunks(BLOCK as usize).enumerate() {
            assert_eq!(n == 5, block != empty, "block {n}");
        }
        assert_eq!(partitions(&nand), parts);
        assert!(!nand.ubi_attached());
        assert_eq!(
            nand.ubi_devices(),
            [
                device(&ROOTFS, &[("rootfs", rootfs_lebs)]),
                device(&SCRATCH, &[("scratch", lebs(&SCRATCH))]),
            ]
        );
        // Where stock's U-Boot and Linux look for the devices.
        let chip: Vec<u64> = nand
            .ubi_devices()
            .iter()
            .map(|d| u64::from(UBI.offset) + d.offset)
            .collect();
        assert_eq!(chip, [0x40_0000, 0x340_0000]);
        assert_eq!(nand.volume("rootfs"), Some(i.rootfs));
        let fs = nand.ubifs("scratch").unwrap();
        assert_eq!((fs.version, fs.options.as_str()), (4, "compr=none"));
        assert_eq!(fs.files, BTreeMap::from([(OBIFS.to_string(), i.obifs)]));
    }

    #[test]
    fn refuses_a_root_file_system_that_ubi_does_not_hold() {
        let i = images();
        for (what, leb_size, leb_cnt) in [
            ("another LEB size", UBI_LEB + 2048, 100),
            ("more LEBs", UBI_LEB, lebs(&ROOTFS) + 1),
        ] {
            let mut nand = memnand::edge_b_full_ubi();
            let parts = partitions(&nand);
            let e = run(&mut nand, &i, leb_size, leb_cnt).unwrap_err();
            assert!(matches!(e, UpdateError::Layout(_)), "{what}: {e}");
            assert_eq!(nand.ubi_devices(), [device(&ROOTFS, &[])], "{what}");
            assert_eq!(partitions(&nand), parts, "{what}");
        }
    }

    #[test]
    fn refuses_what_does_not_read_back() {
        let i = images();
        for (name, corrupt) in [
            ("rootfs", MemNand::corrupt_updates as fn(&MemNand, &str)),
            (OBIFS, MemNand::corrupt_files),
        ] {
            let mut nand = memnand::edge_b_full_ubi();
            let parts = partitions(&nand);
            corrupt(&nand, name);
            let e = run(&mut nand, &i, UBI_LEB, 100).unwrap_err();
            assert!(matches!(e, UpdateError::Verify(_)), "{name}: {e}");
            assert_eq!(partitions(&nand), parts, "{name}");
            assert!(!nand.ubi_attached(), "{name}");
        }
    }

    #[test]
    fn deletes_its_partitions_after_a_failure_and_reruns() {
        let i = images();
        for (call, after) in [
            (Call::AddPartition, 1),
            (Call::UbiAttach, 0),
            (Call::CreateVolume, 0),
            (Call::UbiAttach, 1),
            (Call::CreateVolume, 1),
            (Call::UbifsMount, 0),
            (Call::UbifsMount, 1),
        ] {
            let mut nand = memnand::edge_b_full_ubi();
            let parts = partitions(&nand);
            nand.fail(call, after);
            run(&mut nand, &i, UBI_LEB, 100).unwrap_err();
            assert_eq!(partitions(&nand), parts, "{call:?} {after}");
            assert!(!nand.ubi_attached(), "{call:?} {after}");
            run(&mut nand, &i, UBI_LEB, 100).unwrap();
            assert_eq!(nand.volume("rootfs"), Some(i.rootfs.clone()));
            let fs = nand.ubifs("scratch").unwrap();
            assert_eq!(fs.files[OBIFS], i.obifs, "{call:?} {after}");
        }
    }
}
