//! UBI devices through the control device and sysfs, and volumes through
//! the volume character devices.

use super::mtd::Dev;
use super::sys::*;
use crate::*;
use rustix::mount::{MountFlags, UnmountFlags};
use std::ffi::CString;
use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

#[repr(C)]
#[derive(Default)]
pub(crate) struct UbiAttachReq {
    ubi_num: i32,
    mtd_num: i32,
    vid_hdr_offset: i32,
    max_beb_per1024: i16,
    disable_fm: i8,
    need_resv_pool: i8,
    wl_threshold: i32,
    padding: [i8; 4],
}

#[repr(C, packed)]
pub(crate) struct UbiMkvolReq {
    vol_id: i32,
    alignment: i32,
    bytes: i64,
    vol_type: i8,
    flags: u8,
    name_len: i16,
    padding2: [i8; 4],
    name: [u8; UBI_MAX_VOLUME_NAME + 1],
}

pub(crate) const UBI_IOCMKVOL: u32 = iow::<UbiMkvolReq>(b'o', 0);
pub(crate) const UBI_IOCATT: u32 = iow::<UbiAttachReq>(b'o', 64);
pub(crate) const UBI_IOCDET: u32 = iow::<i32>(b'o', 65);
pub(crate) const UBI_IOCVOLUP: u32 = iow::<i64>(b'O', 0);

const UBI_DEV_NUM_AUTO: i32 = -1;
const UBI_DYNAMIC_VOLUME: i8 = 3;
const UBI_STATIC_VOLUME: i8 = 4;
const UBI_MAX_VOLUME_NAME: usize = 127;

const SYSFS: &str = "/sys/class/ubi";
const CTRL: &str = "ubi_ctrl";
/// The format version UBIFS formats an empty volume in (`fs/ubifs/super.c`).
const DEFAULT_VERSION: &str = "/sys/module/ubifs/parameters/default_version";

/// A sysfs node of an attached device: `ubiX` for device X, `ubiX_Y` for
/// its volume Y.
struct Node {
    path: PathBuf,
    device: u32,
    volume: Option<u32>,
}

fn nodes() -> Result<Vec<Node>> {
    let dir = match std::fs::read_dir(SYSFS) {
        Ok(dir) => dir,
        // A kernel without UBI, so no device.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(HalError::io(SYSFS, e)),
    };
    Ok(dir
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let rest = name.to_str()?.strip_prefix("ubi")?;
            let (device, volume) = match rest.split_once('_') {
                Some((d, v)) => (d.parse().ok()?, Some(v.parse().ok()?)),
                None => (rest.parse().ok()?, None),
            };
            Some(Node {
                path: entry.path(),
                device,
                volume,
            })
        })
        .collect())
}

fn read(dir: &Path, attr: &str) -> Result<String> {
    let path = dir.join(attr);
    std::fs::read_to_string(&path)
        .map(|s| s.trim().to_string())
        .map_err(|e| HalError::io(path.display().to_string(), e))
}

fn number(dir: &Path, attr: &str) -> Result<u64> {
    read(dir, attr)?
        .parse()
        .map_err(|_| HalError::Invalid(format!("{}/{attr} is not a number", dir.display())))
}

fn info(id: u32, path: &Path) -> Result<UbiVolumeInfo> {
    Ok(UbiVolumeInfo {
        id,
        name: read(path, "name")?,
        size: number(path, "reserved_ebs")? * number(path, "usable_eb_size")?,
        is_static: read(path, "type")? == "static",
    })
}

/// The number of the UBI device attached on MTD device `mtd`.
fn device(mtd: u32) -> Result<Option<u32>> {
    for node in nodes()? {
        if node.volume.is_none() && number(&node.path, "mtd_num")? == u64::from(mtd) {
            return Ok(Some(node.device));
        }
    }
    Ok(None)
}

fn attached(mtd: u32) -> Result<u32> {
    device(mtd)?.ok_or_else(|| HalError::Unavailable(format!("no UBI device on mtd{mtd}")))
}

pub(crate) fn attach(dev: &Dev, mtd: u32, vid_hdr_offset: u32) -> Result<()> {
    if device(mtd)?.is_some() {
        return Ok(());
    }
    let ctrl = open_ro(&dev.node(CTRL)?, 0).map_err(|e| HalError::io(CTRL, e))?;
    let mut req = UbiAttachReq {
        ubi_num: UBI_DEV_NUM_AUTO,
        mtd_num: mtd as i32,
        vid_hdr_offset: i32::try_from(vid_hdr_offset).map_err(|_| {
            HalError::Invalid(format!("VID header offset {vid_hdr_offset} is too large"))
        })?,
        ..Default::default()
    };
    ioctl(ctrl.as_raw_fd(), UBI_IOCATT, &mut req)
        .map_err(|e| HalError::io(format!("attach mtd{mtd}"), e))?;
    Ok(())
}

pub(crate) fn detach(dev: &Dev, mtd: u32) -> Result<()> {
    let Some(device) = device(mtd)? else {
        return Ok(());
    };
    let ctrl = open_ro(&dev.node(CTRL)?, 0).map_err(|e| HalError::io(CTRL, e))?;
    let mut num = device as i32;
    ioctl(ctrl.as_raw_fd(), UBI_IOCDET, &mut num)
        .map_err(|e| HalError::io(format!("detach ubi{device}"), e))?;
    Ok(())
}

pub(crate) fn device_info(mtd: u32) -> Result<UbiDeviceInfo> {
    let dir = Path::new(SYSFS).join(format!("ubi{}", attached(mtd)?));
    let n = |attr| {
        u32::try_from(number(&dir, attr)?)
            .map_err(|_| HalError::Invalid(format!("{}/{attr} is too large", dir.display())))
    };
    Ok(UbiDeviceInfo {
        leb_size: n("eraseblock_size")?,
        free_lebs: n("avail_eraseblocks")?,
    })
}

pub(crate) fn volumes(mtd: u32) -> Result<Vec<UbiVolumeInfo>> {
    let device = attached(mtd)?;
    let mut vols = nodes()?
        .into_iter()
        .filter(|n| n.device == device)
        .filter_map(|n| Some(info(n.volume?, &n.path)))
        .collect::<Result<Vec<_>>>()?;
    vols.sort_by_key(|v| v.id);
    Ok(vols)
}

pub(crate) fn create_volume(
    dev: &Dev,
    mtd: u32,
    id: u32,
    name: &str,
    size: Option<u64>,
    is_static: bool,
) -> Result<()> {
    let device = attached(mtd)?;
    let bytes = match size {
        Some(b) => b,
        None => {
            let dir = Path::new(SYSFS).join(format!("ubi{device}"));
            number(&dir, "avail_eraseblocks")? * number(&dir, "eraseblock_size")?
        }
    };
    if name.len() > UBI_MAX_VOLUME_NAME {
        return Err(HalError::Invalid(format!(
            "UBI volume name {name} is longer than {UBI_MAX_VOLUME_NAME} bytes"
        )));
    }
    let mut req = UbiMkvolReq {
        vol_id: i32::try_from(id)
            .map_err(|_| HalError::Invalid(format!("UBI volume id {id} is too large")))?,
        alignment: 1,
        bytes: i64::try_from(bytes)
            .map_err(|_| HalError::Invalid(format!("{bytes} bytes is too large")))?,
        vol_type: if is_static {
            UBI_STATIC_VOLUME
        } else {
            UBI_DYNAMIC_VOLUME
        },
        flags: 0,
        name_len: name.len() as i16,
        padding2: [0; 4],
        name: [0; UBI_MAX_VOLUME_NAME + 1],
    };
    req.name[..name.len()].copy_from_slice(name.as_bytes());
    let path = dev.node(&format!("ubi{device}"))?;
    let dev = open_ro(&path, 0).map_err(|e| HalError::io(path.display().to_string(), e))?;
    ioctl(dev.as_raw_fd(), UBI_IOCMKVOL, &mut req)
        .map_err(|e| HalError::io(format!("create UBI volume {name}"), e))?;
    Ok(())
}

/// Finds the volume named `name` on the UBI device of MTD device `mtd`, or
/// among all attached UBI devices for `None`: its `ubiX_Y` node and its
/// info.
fn find(mtd: Option<u32>, name: &str) -> Result<(String, UbiVolumeInfo)> {
    let on = mtd.map(attached).transpose()?;
    for node in nodes()? {
        let Some(id) = node.volume else { continue };
        if on.is_some_and(|device| device != node.device) {
            continue;
        }
        if read(&node.path, "name").ok().as_deref() == Some(name) {
            return Ok((format!("ubi{}_{id}", node.device), info(id, &node.path)?));
        }
    }
    Err(HalError::Unavailable(format!("no UBI volume named {name}")))
}

pub(crate) fn mount(
    mtd: Option<u32>,
    volume: &str,
    dir: &Path,
    options: &str,
    read_only: bool,
    version: Option<u32>,
) -> Result<()> {
    let (node, _) = find(mtd, volume)?;
    let data = CString::new(options)
        .map_err(|_| HalError::Invalid(format!("mount options {options:?} hold a NUL")))?;
    let old = match read_trimmed(Path::new(DEFAULT_VERSION)) {
        // Kernels without the parameter format only version 4.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && version == Some(4) => None,
        old => Some(old),
    };
    let restore = match version.zip(old) {
        Some((v, old)) => {
            let old = old.map_err(|e| HalError::io(DEFAULT_VERSION, e))?;
            std::fs::write(DEFAULT_VERSION, v.to_string())
                .map_err(|e| HalError::io(DEFAULT_VERSION, e))?;
            Some(old)
        }
        None => None,
    };
    let flags = match read_only {
        true => MountFlags::RDONLY,
        false => MountFlags::empty(),
    };
    let mounted = rustix::mount::mount(node.as_str(), dir, "ubifs", flags, data.as_c_str())
        .map_err(|e| HalError::io(format!("mount {volume} at {}", dir.display()), e.into()));
    if let Some(old) = restore
        && let Err(e) = std::fs::write(DEFAULT_VERSION, &old)
    {
        log::warn!("{DEFAULT_VERSION}: restoring {old}: {e}");
    }
    mounted
}

pub(crate) fn unmount(dir: &Path) -> Result<()> {
    rustix::mount::unmount(dir, UnmountFlags::empty())
        .map_err(|e| HalError::io(format!("unmount {}", dir.display()), e.into()))
}

pub(crate) fn open(dev: &Dev, mtd: Option<u32>, name: &str) -> Result<Box<dyn UbiVolume>> {
    let (node, info) = find(mtd, name)?;
    let path = dev.node(&node)?;
    let file = open_rw(&path, 0).map_err(|e| HalError::io(path.display().to_string(), e))?;
    Ok(Box::new(PhoneUbiVolume { file, info }))
}

struct PhoneUbiVolume {
    file: File,
    info: UbiVolumeInfo,
}

impl UbiVolume for PhoneUbiVolume {
    fn info(&self) -> &UbiVolumeInfo {
        &self.info
    }

    fn start_update(&mut self, len: u64) -> Result<()> {
        let mut bytes = i64::try_from(len)
            .map_err(|_| HalError::Invalid(format!("{len} bytes is too long")))?;
        ioctl(self.file.as_raw_fd(), UBI_IOCVOLUP, &mut bytes)
            .map_err(|e| HalError::io(format!("update of {}", self.info.name), e))?;
        Ok(())
    }

    fn write(&mut self, data: &[u8]) -> Result<()> {
        self.file
            .write_all(data)
            .map_err(|e| HalError::io(format!("write {}", self.info.name), e))
    }

    fn read(&mut self, offset: u64, buf: &mut [u8]) -> Result<()> {
        self.file
            .read_exact_at(buf, offset)
            .map_err(|e| HalError::io(format!("read {} at {offset:#x}", self.info.name), e))
    }

    fn data_len(&mut self) -> Result<u64> {
        // UBI puts a volume's end at its data's end.
        self.file
            .seek(SeekFrom::End(0))
            .map_err(|e| HalError::io(format!("seek {}", self.info.name), e))
    }
}
