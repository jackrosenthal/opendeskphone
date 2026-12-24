//! NAND flash through MTD, for the updater.

use std::path::Path;

use crate::{HalError, Result};

/// Geometry of one partition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MtdInfo {
    /// Partition name (`k0`, `root1`, `ctrl`, `nvdata`, ...), from
    /// `/proc/mtd`; offsets come from boot2's `mtdparts=`, never from us.
    pub name: String,
    /// `mtdN`.
    pub index: u32,
    pub size: u64,
    /// Erase block size (128 KiB on these phones).
    pub erase_size: u32,
    /// Minimum write unit (the NAND page).
    pub write_size: u32,
    pub oob_size: u32,
}

/// One open partition.  Offsets are relative to the partition start.
pub trait MtdPartition: Send {
    fn info(&self) -> &MtdInfo;
    /// Whether the erase block containing `offset` is marked bad.
    fn is_bad(&mut self, offset: u64) -> Result<bool>;
    /// Erases the erase block at `offset` (must be block-aligned).
    fn erase(&mut self, offset: u64) -> Result<()>;
    /// Reads raw data (ECC-corrected by the kernel).
    fn read(&mut self, offset: u64, buf: &mut [u8]) -> Result<()>;
    /// Writes to erased flash.  `offset` must be page-aligned; a final
    /// partial page is padded with 0xFF.
    fn write(&mut self, offset: u64, data: &[u8]) -> Result<()>;
    /// Marks the block containing `offset` bad.
    fn mark_bad(&mut self, offset: u64) -> Result<()>;
    /// Reads whole pages from the page-aligned `offset` as stored, without
    /// ECC: for each page, its `write_size` data bytes, then its `oob_size`
    /// out-of-band bytes.  `buf.len()` is a multiple of the two together.
    fn read_raw(&mut self, offset: u64, buf: &mut [u8]) -> Result<()> {
        let _ = (offset, buf);
        Err(HalError::Unsupported("raw page reads"))
    }
}

/// One UBI volume.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UbiVolumeInfo {
    pub id: u32,
    pub name: String,
    /// Bytes reserved for the volume: its logical erase blocks times their
    /// usable size.
    pub size: u64,
    /// A static volume, whose data has a fixed length and a CRC per block.
    pub is_static: bool,
}

/// An attached UBI device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UbiDeviceInfo {
    /// Bytes of a logical erase block.
    pub leb_size: u32,
    /// Logical erase blocks that no volume holds.
    pub free_lebs: u32,
}

/// One open UBI volume.
pub trait UbiVolume: Send {
    fn info(&self) -> &UbiVolumeInfo;
    /// Starts replacing the volume's data with `len` bytes, which
    /// [`UbiVolume::write`] supplies in order.  UBI refuses reads of the
    /// volume, across reboots too, until the last byte arrives.
    fn start_update(&mut self, len: u64) -> Result<()>;
    fn write(&mut self, data: &[u8]) -> Result<()>;
    fn read(&mut self, offset: u64, buf: &mut [u8]) -> Result<()>;
    /// The bytes of data that reads return: a static volume's last update,
    /// or a dynamic volume's size.
    fn data_len(&mut self) -> Result<u64>;
}

/// The flash partitions.
pub trait Mtd: Send {
    fn partitions(&self) -> Result<Vec<MtdInfo>>;
    /// Opens a partition by name.
    fn open(&mut self, name: &str) -> Result<Box<dyn MtdPartition>>;
    /// Opens a partition by name for reads.  The kernel refuses [`Mtd::open`]
    /// for a partition that it protects from writes.
    fn open_read_only(&mut self, name: &str) -> Result<Box<dyn MtdPartition>> {
        self.open(name)
    }
    /// Adds the partition `name`, `size` bytes from `offset` in the
    /// partition `parent`.
    fn add_partition(&mut self, parent: &str, name: &str, offset: u64, size: u64) -> Result<()> {
        let _ = (parent, name, offset, size);
        Err(HalError::Unsupported("adding partitions"))
    }
    /// Deletes the partition `name` that [`Mtd::add_partition`] added to
    /// `parent`.
    fn delete_partition(&mut self, parent: &str, name: &str) -> Result<()> {
        let _ = (parent, name);
        Err(HalError::Unsupported("deleting partitions"))
    }
    /// Opens a UBI volume by name.
    fn ubi_volume(&mut self, name: &str) -> Result<Box<dyn UbiVolume>> {
        Err(HalError::Unavailable(format!("no UBI volume named {name}")))
    }
    /// Opens the volume `name` of the UBI device attached on the partition,
    /// for volumes that several devices name alike.
    fn ubi_volume_on(&mut self, partition: &str, name: &str) -> Result<Box<dyn UbiVolume>> {
        let _ = name;
        Err(HalError::Unavailable(format!("UBI on {partition}")))
    }
    /// Attaches the partition named `partition` as a UBI device, which UBI
    /// formats when every block is erased.  Succeeds when a UBI device on
    /// the partition is attached already.
    fn ubi_attach(&mut self, partition: &str) -> Result<()> {
        Err(HalError::Unavailable(format!("UBI on {partition}")))
    }
    /// [`Mtd::ubi_attach`], with the VID header of each block at
    /// `vid_hdr_offset`, or at the driver's default for 0.
    fn ubi_attach_with(&mut self, partition: &str, vid_hdr_offset: u32) -> Result<()> {
        let _ = vid_hdr_offset;
        Err(HalError::Unavailable(format!("UBI on {partition}")))
    }
    /// The UBI device attached on the partition.
    fn ubi_device(&mut self, partition: &str) -> Result<UbiDeviceInfo> {
        Err(HalError::Unavailable(format!("UBI on {partition}")))
    }
    /// Detaches the UBI device on the partition, if one is attached.
    fn ubi_detach(&mut self, partition: &str) -> Result<()> {
        Err(HalError::Unavailable(format!("UBI on {partition}")))
    }
    /// The volumes of the UBI device attached on the partition.
    fn ubi_volumes(&mut self, partition: &str) -> Result<Vec<UbiVolumeInfo>> {
        Err(HalError::Unavailable(format!("UBI on {partition}")))
    }
    /// Creates a volume of at least `size` bytes, or of every free logical
    /// erase block for `None`, on the UBI device attached on the
    /// partition, with the id `id`.
    fn ubi_create_volume(
        &mut self,
        partition: &str,
        id: u32,
        name: &str,
        size: Option<u64>,
        is_static: bool,
    ) -> Result<()> {
        let _ = (id, name, size, is_static);
        Err(HalError::Unavailable(format!("UBI on {partition}")))
    }
    /// Mounts UBIFS from the UBI volume named `volume` at the directory
    /// `dir`, with the mount options `options` (such as `compr=none`).
    /// UBIFS formats an empty volume at its mount, in format version
    /// `version`, or the kernel's default for `None`.
    fn ubifs_mount(
        &mut self,
        volume: &str,
        dir: &Path,
        options: &str,
        version: Option<u32>,
    ) -> Result<()> {
        let _ = (volume, dir, options, version);
        Err(HalError::Unsupported("UBIFS"))
    }
    /// [`Mtd::ubifs_mount`], from the UBI device attached on the partition.
    /// With `read_only`, an empty volume is an error.
    fn ubifs_mount_on(
        &mut self,
        partition: &str,
        volume: &str,
        dir: &Path,
        options: &str,
        read_only: bool,
        version: Option<u32>,
    ) -> Result<()> {
        let _ = (partition, volume, dir, options, read_only, version);
        Err(HalError::Unsupported("UBIFS"))
    }
    /// Unmounts the UBIFS that [`Mtd::ubifs_mount`] or
    /// [`Mtd::ubifs_mount_on`] mounted at `dir`.
    fn ubifs_unmount(&mut self, dir: &Path) -> Result<()> {
        let _ = dir;
        Err(HalError::Unsupported("UBIFS"))
    }
}

fn check_block_aligned(info: &MtdInfo, offset: u64) -> Result<()> {
    if !offset.is_multiple_of(info.erase_size as u64) {
        return Err(HalError::Invalid(format!(
            "offset {offset:#x} is not erase-block aligned"
        )));
    }
    Ok(())
}

/// Erases every good block of the partition; returns the number of bad
/// blocks skipped.
pub fn erase_all(part: &mut dyn MtdPartition, mut progress: impl FnMut(u64, u64)) -> Result<u32> {
    let info = part.info().clone();
    let bs = info.erase_size as u64;
    let mut bad = 0;
    let mut off = 0;
    while off < info.size {
        if part.is_bad(off)? {
            bad += 1;
        } else {
            part.erase(off)?;
        }
        off += bs;
        progress(off, info.size);
    }
    Ok(bad)
}

/// Writes `data` starting at block-aligned `start`, skipping bad blocks
/// the way boot2's reader does (data continues in the next good block).
/// The target blocks must already be erased.  Returns the offset just past
/// the last block used.
pub fn write_skip_bad(
    part: &mut dyn MtdPartition,
    start: u64,
    data: &[u8],
    mut progress: impl FnMut(usize, usize),
) -> Result<u64> {
    let info = part.info().clone();
    check_block_aligned(&info, start)?;
    let bs = info.erase_size as usize;
    let mut off = start;
    let mut done = 0;
    while done < data.len() {
        if off >= info.size {
            return Err(HalError::Invalid(format!(
                "data does not fit in {}: {} bytes left at end of partition",
                info.name,
                data.len() - done
            )));
        }
        if part.is_bad(off)? {
            off += bs as u64;
            continue;
        }
        let n = bs.min(data.len() - done);
        part.write(off, &data[done..done + n])?;
        done += n;
        off += bs as u64;
        progress(done, data.len());
    }
    Ok(off)
}

/// Reads `buf.len()` bytes starting at block-aligned `start`, skipping bad
/// blocks.  Returns the offset just past the last block used.
pub fn read_skip_bad(part: &mut dyn MtdPartition, start: u64, buf: &mut [u8]) -> Result<u64> {
    let info = part.info().clone();
    check_block_aligned(&info, start)?;
    let bs = info.erase_size as usize;
    let mut off = start;
    let mut done = 0;
    while done < buf.len() {
        if off >= info.size {
            return Err(HalError::Invalid(format!(
                "read past the end of {}",
                info.name
            )));
        }
        if part.is_bad(off)? {
            off += bs as u64;
            continue;
        }
        let n = bs.min(buf.len() - done);
        part.read(off, &mut buf[done..done + n])?;
        done += n;
        off += bs as u64;
    }
    Ok(off)
}

/// A partition as `opendeskphone-ctrl` and `odp-edge-b-boot` see flash.
pub struct MtdFlash<'a>(pub &'a mut dyn MtdPartition);

impl opendeskphone_ctrl::Flash for MtdFlash<'_> {
    type Error = HalError;

    fn geometry(&self) -> opendeskphone_ctrl::Geometry {
        let info = self.0.info();
        opendeskphone_ctrl::Geometry {
            size: info.size,
            erase_size: info.erase_size,
            write_size: info.write_size,
        }
    }

    fn is_bad(&mut self, offset: u64) -> Result<bool> {
        self.0.is_bad(offset)
    }

    fn read(&mut self, offset: u64, buf: &mut [u8]) -> Result<()> {
        self.0.read(offset, buf)
    }

    fn erase(&mut self, offset: u64) -> Result<()> {
        self.0.erase(offset)
    }

    fn write(&mut self, offset: u64, data: &[u8]) -> Result<()> {
        self.0.write(offset, data)
    }
}
