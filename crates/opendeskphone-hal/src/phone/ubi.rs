//! UBI volumes through the volume character devices.

use super::sys::*;
use crate::*;
use std::fs::File;
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

pub(crate) const UBI_IOCVOLUP: u32 = iow::<i64>(b'O', 0);

const SYSFS: &str = "/sys/class/ubi";

/// Finds the volume named `name` among the attached UBI devices: its
/// `ubiX_Y` sysfs name and its info.
fn find(name: &str) -> Result<(String, UbiVolumeInfo)> {
    let dir = std::fs::read_dir(SYSFS).map_err(|e| HalError::io(SYSFS, e))?;
    for entry in dir.flatten() {
        let node = entry.file_name().to_string_lossy().into_owned();
        // Devices are `ubiX`, volumes `ubiX_Y`.
        if !node.contains('_') {
            continue;
        }
        let path = entry.path();
        if read(&path, "name").ok().as_deref() != Some(name) {
            continue;
        }
        let number = |attr| -> Result<u64> {
            read(&path, attr)?.parse().map_err(|_| {
                HalError::Invalid(format!("{}/{attr} is not a number", path.display()))
            })
        };
        let info = UbiVolumeInfo {
            name: name.to_string(),
            size: number("reserved_ebs")? * number("usable_eb_size")?,
            is_static: read(&path, "type")? == "static",
        };
        return Ok((node, info));
    }
    Err(HalError::Unavailable(format!("no UBI volume named {name}")))
}

fn read(dir: &Path, attr: &str) -> Result<String> {
    let path = dir.join(attr);
    std::fs::read_to_string(&path)
        .map(|s| s.trim().to_string())
        .map_err(|e| HalError::io(path.display().to_string(), e))
}

pub(crate) fn open(name: &str) -> Result<Box<dyn UbiVolume>> {
    let (node, info) = find(name)?;
    let path = PathBuf::from(format!("/dev/{node}"));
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
}
