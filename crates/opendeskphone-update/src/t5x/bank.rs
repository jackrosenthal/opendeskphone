//! A bank that holds Open Desk Phone: a UBI device with the UBIFS volume
//! `rootfs`, where U-Boot loads `/uImage`, and the volume `odp`, which holds
//! the SquashFS root.

use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use odp_t5x_boot::rootfs;
use opendeskphone_hal::{Mtd, UbiVolume};
use opendeskphone_ota::proto::Manifest;
use opendeskphone_yealink_image::ubifs::{MAGIC_NODES, MAGIC_PLAIN, MAGIC_SUPERBLOCK};
use sha2::{Digest, Sha256};

use super::stock;
use crate::error::{Result, UpdateError};
use crate::flash;
use crate::slots::{SlotImage, Written};

const BOOT: &str = "rootfs";
pub(super) const ROOT: &str = "odp";
pub(super) const UIMAGE: &str = "uImage";
const MANIFEST: &str = "manifest.binpb";

const VID_HDR_OFFSET: u32 = 2048;
/// The blocks that UBI keeps for itself, without those for bad blocks.
const UBI_BLOCKS: u64 = 4;
/// Bytes at the start of a block that hold UBI's headers.
const UBI_HEADERS: u64 = 4096;
const UBIFS_OPTIONS: &str = "compr=none";
const CHUNK: usize = 64 * 1024;

/// An empty directory that goes away with this value.
pub(super) struct TempDir(PathBuf);

impl TempDir {
    pub fn new() -> Result<TempDir> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("odp-bank-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        Ok(TempDir(dir))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir(&self.0);
    }
}

/// `r`, or the failure of `cleanup`, which followed `r`, when `r` is a
/// success.
fn cleaned_up<T>(r: Result<T>, cleanup: opendeskphone_hal::Result<()>) -> Result<T> {
    match (r, cleanup) {
        (r, Ok(())) => r,
        (Ok(_), Err(e)) => Err(e.into()),
        (Err(e), Err(c)) => {
            log::warn!("cleaning up after {e}: {c}");
            Err(e)
        }
    }
}

/// Runs `f` with UBI attached on `part`, and leaves UBI as it was.
fn attached<T>(
    mtd: &mut dyn Mtd,
    part: &str,
    f: impl FnOnce(&mut dyn Mtd) -> Result<T>,
) -> Result<T> {
    if mtd.ubi_device(part).is_ok() {
        return f(mtd);
    }
    mtd.ubi_attach_with(part, VID_HDR_OFFSET)?;
    let r = f(mtd);
    cleaned_up(r, mtd.ubi_detach(part))
}

/// Runs `f` on the files of the volume `rootfs` of `part`.
fn mounted<T>(
    mtd: &mut dyn Mtd,
    part: &str,
    read_only: bool,
    f: impl FnOnce(&Path) -> Result<T>,
) -> Result<T> {
    let dir = TempDir::new()?;
    mtd.ubifs_mount_on(part, BOOT, dir.path(), UBIFS_OPTIONS, read_only, None)?;
    let r = f(dir.path());
    cleaned_up(r, mtd.ubifs_unmount(dir.path()))
}

fn at(path: &Path) -> impl Fn(io::Error) -> UpdateError + '_ {
    move |e| UpdateError::Io(io::Error::new(e.kind(), format!("{}: {e}", path.display())))
}

/// Hashes what passes to the writer.
struct Hashed<W> {
    out: W,
    len: u64,
    sha: Sha256,
}

impl<W: Write> Write for Hashed<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.out.write(buf)?;
        self.sha.update(&buf[..n]);
        self.len += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

/// Refuses a root file system of `len` bytes that the good blocks of `part`
/// cannot hold.
pub(super) fn check_room(mtd: &mut dyn Mtd, part: &str, len: u64) -> Result<()> {
    let mut p = mtd.open(part)?;
    let block = p.info().erase_size as u64;
    if block != rootfs::LEB as u64 + UBI_HEADERS {
        return Err(UpdateError::Layout(format!(
            "{part}: erase blocks of {block} bytes"
        )));
    }
    let (good, bad) = flash::capacity(p.as_mut())?;
    let lebs = (good / block).saturating_sub(UBI_BLOCKS + rootfs::LEBS as u64);
    room(part, len, lebs, block - UBI_HEADERS)
        .map_err(|e| UpdateError::Layout(format!("{e}, with {bad} bad blocks")))
}

fn room(part: &str, len: u64, lebs: u64, leb: u64) -> std::result::Result<(), String> {
    match len.div_ceil(leb) > lebs {
        true => Err(format!(
            "{part}: the root file system has {len} bytes, and {} fit",
            lebs * leb
        )),
        false => Ok(()),
    }
}

/// An erased and formatted bank, with UBI attached until [`Writer::finish`].
pub(super) struct Writer<'a> {
    mtd: &'a mut dyn Mtd,
    part: &'static str,
    written: Vec<Written>,
}

impl<'a> Writer<'a> {
    /// Erases `part`, and makes a bank with room for a root file system of
    /// `len` bytes.
    pub fn format(
        mtd: &'a mut dyn Mtd,
        part: &'static str,
        len: u64,
        mut progress: impl FnMut(u8),
    ) -> Result<Self> {
        mtd.ubi_detach(part)?;
        let mut p = mtd.open(part)?;
        stock::erase(p.as_mut(), |d, t| progress(flash::percent(d, t)))?;
        drop(p);
        mtd.ubi_attach_with(part, VID_HDR_OFFSET)?;
        let writer = Writer {
            mtd,
            part,
            written: Vec::new(),
        };
        let device = writer.mtd.ubi_device(part)?;
        let leb = device.leb_size as u64;
        let free = device.free_lebs.saturating_sub(rootfs::LEBS) as u64;
        room(part, len, free, leb).map_err(UpdateError::Layout)?;
        let size = Some(rootfs::LEBS as u64 * leb);
        writer.mtd.ubi_create_volume(part, 0, BOOT, size, false)?;
        // The kernel reads a static volume to the end in the first open after
        // an attach, which takes seconds of each boot, and only warns about
        // an error.
        writer.mtd.ubi_create_volume(part, 1, ROOT, None, false)?;
        let mut boot = writer.mtd.ubi_volume_on(part, BOOT)?;
        let empty = rootfs::Volume::new(&[]).expect("no files fit");
        let last = empty.len() - 1;
        let len = last as usize * rootfs::LEB + empty.block(last).len();
        boot.start_update(len as u64)?;
        for i in 0..=last {
            let mut block = empty.block(i);
            if i < last {
                block.resize(rootfs::LEB, 0xff);
            }
            boot.write(&block)?;
        }
        Ok(writer)
    }

    /// Writes a file of the volume `rootfs`.
    pub fn file(
        &mut self,
        name: &str,
        write: impl FnOnce(&mut dyn Write) -> Result<()>,
    ) -> Result<()> {
        let (len, sha) = mounted(self.mtd, self.part, false, |dir| {
            let path = dir.join(name);
            let mut out = Hashed {
                out: File::create(&path).map_err(at(&path))?,
                len: 0,
                sha: Sha256::new(),
            };
            write(&mut out)?;
            out.out.sync_all().map_err(at(&path))?;
            Ok((out.len, out.sha.finalize()))
        })?;
        self.written.push(Written {
            name: name.into(),
            volume: false,
            size: len,
            sha256: sha.to_vec(),
        });
        Ok(())
    }

    pub fn manifest(&mut self, manifest: &[u8]) -> Result<()> {
        self.file(MANIFEST, |out| Ok(out.write_all(manifest)?))
    }

    /// Writes the root file system, `len` bytes of `data`.
    pub fn root(
        &mut self,
        data: &mut dyn Read,
        len: u64,
        mut progress: impl FnMut(u8),
    ) -> Result<()> {
        let mut vol = self.mtd.ubi_volume_on(self.part, ROOT)?;
        vol.start_update(len)?;
        let mut sha = Sha256::new();
        let mut buf = vec![0; CHUNK];
        let mut done = 0;
        while done < len {
            let n = (len - done).min(CHUNK as u64) as usize;
            data.read_exact(&mut buf[..n])?;
            sha.update(&buf[..n]);
            vol.write(&buf[..n])?;
            done += n as u64;
            progress(flash::percent(done, len));
        }
        self.written.push(Written {
            name: ROOT.into(),
            volume: true,
            size: len,
            sha256: sha.finalize().to_vec(),
        });
        Ok(())
    }

    /// Reads everything back, as the next boot will, and detaches UBI.
    pub fn finish(mut self) -> Result<Vec<Written>> {
        let written = std::mem::take(&mut self.written);
        self.mtd.ubi_detach(self.part)?;
        verify(self.mtd, self.part, &written)?;
        Ok(written)
    }
}

impl Drop for Writer<'_> {
    fn drop(&mut self) {
        if let Err(e) = self.mtd.ubi_detach(self.part) {
            log::warn!("{}: {e}", self.part);
        }
    }
}

/// Compares the bank in `part` with what was `written`.
pub(super) fn verify(mtd: &mut dyn Mtd, part: &str, written: &[Written]) -> Result<()> {
    let check = |w: &Written, len: u64, sha: [u8; 32]| match len == w.size && sha[..] == w.sha256 {
        true => Ok(()),
        false => Err(UpdateError::Verify(format!(
            "{part}: {} does not read back as written",
            w.name
        ))),
    };
    attached(mtd, part, |mtd| {
        check_plain(mtd, part)?;
        mounted(mtd, part, true, |dir| {
            for w in written.iter().filter(|w| !w.volume) {
                let path = dir.join(&w.name);
                let mut file = File::open(&path).map_err(at(&path))?;
                let len = file.metadata().map_err(at(&path))?.len();
                let sha = hash(len, |_, buf| file.read_exact(buf).map_err(at(&path)))?;
                check(w, len, sha)?;
            }
            Ok(())
        })?;
        for w in written.iter().filter(|w| w.volume) {
            let mut vol = mtd.ubi_volume_on(part, &w.name)?;
            let len = vol.data_len()?.min(w.size);
            check(w, len, hash_volume(vol.as_mut(), len)?)?;
        }
        Ok(())
    })
}

/// Compares the root file system in the bank `part` with what the bank's
/// manifest names.
pub(super) fn check_root(mtd: &mut dyn Mtd, part: &str, image: &SlotImage) -> Result<()> {
    let root = Written {
        name: ROOT.into(),
        volume: true,
        size: image.rootfs_size,
        sha256: image.rootfs_sha256.to_vec(),
    };
    verify(mtd, part, &[root])
}

/// Refuses a volume `rootfs` with ciphered nodes, which stock's kernel
/// deciphers in a mount, and U-Boot cannot read.
fn check_plain(mtd: &mut dyn Mtd, part: &str) -> Result<()> {
    let leb = mtd.ubi_device(part)?.leb_size as u64;
    let mut vol = mtd.ubi_volume_on(part, BOOT)?;
    for at in (0..vol.info().size).step_by(leb as usize) {
        let mut magic = [0; 4];
        vol.read(at, &mut magic)?;
        if at == 0 && magic != MAGIC_PLAIN || [MAGIC_SUPERBLOCK, MAGIC_NODES].contains(&magic) {
            return Err(UpdateError::Verify(format!(
                "{part}: the volume {BOOT} is not plain UBIFS"
            )));
        }
    }
    Ok(())
}

fn hash_volume(vol: &mut dyn UbiVolume, len: u64) -> Result<[u8; 32]> {
    hash(len, |at, buf| Ok(vol.read(at, buf)?))
}

fn hash(len: u64, mut read: impl FnMut(u64, &mut [u8]) -> Result<()>) -> Result<[u8; 32]> {
    let mut sha = Sha256::new();
    let mut buf = vec![0; CHUNK];
    let mut done = 0;
    while done < len {
        let n = (len - done).min(CHUNK as u64) as usize;
        read(done, &mut buf[..n])?;
        sha.update(&buf[..n]);
        done += n as u64;
    }
    Ok(sha.finalize().into())
}

/// The manifest of the firmware in the bank `part`.
pub(super) fn manifest(mtd: &mut dyn Mtd, part: &str) -> Result<Manifest> {
    let data = attached(mtd, part, |mtd| {
        mounted(mtd, part, true, |dir| {
            let path = dir.join(MANIFEST);
            std::fs::read(&path).map_err(at(&path))
        })
    })?;
    super::package::decode(&data)
}

/// What U-Boot checks of `/uImage` in the bank `part`: the CRCs of the
/// header and of the data.
pub(super) fn check_kernel(mtd: &mut dyn Mtd, part: &str) -> Result<()> {
    let bad = |what: String| UpdateError::Image(format!("{UIMAGE}: {what}"));
    attached(mtd, part, |mtd| {
        mounted(mtd, part, true, |dir| {
            let path = dir.join(UIMAGE);
            let data = std::fs::read(&path).map_err(at(&path))?;
            odp_boot_slots::image::Header::parse(&data)
                .map_err(|e| bad(e.to_string()))?
                .check(&data[odp_boot_slots::image::HEADER_LEN..])
                .map_err(|e| bad(e.to_string()))
        })
    })
}
