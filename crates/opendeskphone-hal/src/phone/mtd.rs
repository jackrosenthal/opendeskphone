//! NAND partitions through the MTD character devices.

use super::sys::*;
use crate::*;
use std::fs::File;
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

#[repr(C)]
#[derive(Default)]
pub(crate) struct MtdInfoUser {
    type_: u8,
    flags: u32,
    size: u32,
    erasesize: u32,
    writesize: u32,
    oobsize: u32,
    padding: u64,
}

#[repr(C)]
#[derive(Default)]
pub(crate) struct EraseInfoUser {
    start: u32,
    length: u32,
}

#[repr(C)]
struct MtdOobBuf64 {
    start: u64,
    pad: u32,
    length: u32,
    usr_ptr: u64,
}

#[repr(C)]
struct MtdOobBuf {
    start: u32,
    length: u32,
    ptr: *mut u8,
}

/// `struct blkpg_ioctl_arg` of `include/uapi/linux/blkpg.h`.
#[repr(C)]
struct BlkpgIoctlArg {
    op: libc::c_int,
    flags: libc::c_int,
    datalen: libc::c_int,
    data: *mut libc::c_void,
}

/// `struct blkpg_partition`.
#[repr(C)]
struct BlkpgPartition {
    start: libc::c_longlong,
    length: libc::c_longlong,
    pno: libc::c_int,
    devname: [u8; BLKPG_DEVNAMELTH],
    volname: [u8; BLKPG_VOLNAMELTH],
}

const BLKPG: u32 = io(0x12, 105);
const BLKPG_ADD_PARTITION: libc::c_int = 1;
const BLKPG_DEL_PARTITION: libc::c_int = 2;
const BLKPG_DEVNAMELTH: usize = 64;
const BLKPG_VOLNAMELTH: usize = 64;

pub(crate) const MEMGETINFO: u32 = ior::<MtdInfoUser>(b'M', 1);
pub(crate) const MEMERASE: u32 = iow::<EraseInfoUser>(b'M', 2);
pub(crate) const MEMGETBADBLOCK: u32 = iow::<i64>(b'M', 11);
pub(crate) const MEMSETBADBLOCK: u32 = iow::<i64>(b'M', 12);
const MEMREADOOB: u32 = iowr::<MtdOobBuf>(b'M', 4);
const MTDFILEMODE: u32 = io(b'M', 19);
const MEMREADOOB64: u32 = iowr::<MtdOobBuf64>(b'M', 22);
const MTD_FILE_MODE_RAW: usize = 3;

/// Reads the out-of-band bytes of the page at `offset` with
/// `MEMREADOOB64`, or with `MEMREADOOB` on kernels before 2.6.30, which
/// lack `MEMREADOOB64`.
fn read_oob(fd: RawFd, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
    let mut req = MtdOobBuf64 {
        start: offset,
        pad: 0,
        length: buf.len() as u32,
        usr_ptr: buf.as_mut_ptr() as u64,
    };
    match ioctl(fd, MEMREADOOB64, &mut req) {
        Err(e) if e.raw_os_error() == Some(libc::ENOTTY) => {
            let start = u32::try_from(offset).map_err(std::io::Error::other)?;
            let mut req = MtdOobBuf {
                start,
                length: buf.len() as u32,
                ptr: buf.as_mut_ptr(),
            };
            ioctl(fd, MEMREADOOB, &mut req).map(drop)
        }
        other => other.map(drop),
    }
}

/// Parses `/proc/mtd`: `mtd4: 00200000 00020000 "k0"`.
pub(crate) fn parse_proc_mtd(text: &str) -> Vec<MtdInfo> {
    text.lines()
        .filter_map(|line| {
            let (dev, rest) = line.split_once(':')?;
            let index = dev.trim().strip_prefix("mtd")?.parse().ok()?;
            let mut it = rest.split_ascii_whitespace();
            let size = u64::from_str_radix(it.next()?, 16).ok()?;
            let erase_size = u32::from_str_radix(it.next()?, 16).ok()?;
            let q1 = rest.find('"')?;
            let q2 = rest.rfind('"')?;
            let name = rest.get(q1 + 1..q2)?.to_string();
            Some(MtdInfo {
                name,
                index,
                size,
                erase_size,
                write_size: 0,
                oob_size: 0,
            })
        })
        .collect()
}

/// Where the device nodes for MTD and UBI are.
#[derive(Clone)]
pub(crate) enum Dev {
    /// `/dev`, which the system fills.
    System,
    /// This directory, which [`Dev::node`] fills.
    Private(PathBuf),
}

impl Dev {
    /// The path of the character device `name`, e.g., `mtd4` or `ubi1_0`.
    pub(crate) fn node(&self, name: &str) -> Result<PathBuf> {
        let dir = match self {
            Dev::System => return Ok(Path::new("/dev").join(name)),
            Dev::Private(dir) => dir,
        };
        let class = match name {
            "ubi_ctrl" => "misc",
            n if n.starts_with("ubi") => "ubi",
            _ => "mtd",
        };
        let sysfs = format!("/sys/class/{class}/{name}/dev");
        let text = read_trimmed(Path::new(&sysfs)).map_err(|e| HalError::io(&sysfs, e))?;
        let number = text
            .split_once(':')
            .and_then(|(major, minor)| Some((major.parse().ok()?, minor.parse().ok()?)))
            .ok_or_else(|| HalError::Invalid(format!("{sysfs}: {text:?}")))?;
        let path = dir.join(name);
        let context = |e: std::io::Error| HalError::io(path.display().to_string(), e);
        // UBI gives the numbers of a detached device to the next one.
        match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(context(e)),
            _ => {}
        }
        rustix::fs::mknodat(
            rustix::fs::CWD,
            &path,
            rustix::fs::FileType::CharacterDevice,
            rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
            rustix::fs::makedev(number.0, number.1),
        )
        .map_err(|e| context(e.into()))?;
        Ok(path)
    }
}

/// The flash partitions of the phone.
pub struct PhoneMtd {
    dev: Dev,
}

impl PhoneMtd {
    pub fn open() -> Result<PhoneMtd> {
        if !std::path::Path::new("/proc/mtd").exists() {
            return Err(HalError::Unavailable("/proc/mtd".into()));
        }
        Ok(PhoneMtd { dev: Dev::System })
    }

    /// The flash through device nodes for MTD and UBI that this makes in
    /// `dir`, from what sysfs says, for a system whose `/dev` lacks nodes or
    /// points them elsewhere.
    pub fn with_nodes(dir: &Path) -> Result<PhoneMtd> {
        std::fs::create_dir_all(dir).map_err(|e| HalError::io(dir.display().to_string(), e))?;
        Ok(PhoneMtd {
            dev: Dev::Private(dir.into()),
        })
    }

    fn mtd_node(&self, index: u32) -> Result<PathBuf> {
        self.dev.node(&format!("mtd{index}"))
    }

    /// The out-of-band bytes of every page of partition `mtdN`, raw, in
    /// page order.  Fails when the kernel refuses raw access or the first
    /// page's read.
    pub fn raw_oob(&self, index: u32) -> Result<RawOob> {
        let path = self.mtd_node(index)?;
        let file = open_ro(&path, 0).map_err(|e| HalError::io(path.display().to_string(), e))?;
        let mut u = MtdInfoUser::default();
        ioctl(file.as_raw_fd(), MEMGETINFO, &mut u).map_err(|e| HalError::io("MEMGETINFO", e))?;
        ioctl_value(file.as_raw_fd(), MTDFILEMODE, MTD_FILE_MODE_RAW)
            .map_err(|e| HalError::io("MTDFILEMODE", e))?;
        let mut oob = RawOob {
            file,
            page: u.writesize.max(1).into(),
            pages: u64::from(u.size) / u64::from(u.writesize.max(1)),
            next: 0,
            buf: vec![0; u.oobsize as usize],
            pos: u.oobsize as usize,
        };
        if oob.pages > 0 {
            oob.fill().map_err(|e| HalError::io("MEMREADOOB", e))?;
        }
        Ok(oob)
    }

    /// The out-of-band bytes of the page at `offset` in partition `mtdN`,
    /// as stored.
    pub fn read_oob(&self, index: u32, offset: u64, buf: &mut [u8]) -> Result<()> {
        let path = self.mtd_node(index)?;
        let file = open_ro(&path, 0).map_err(|e| HalError::io(path.display().to_string(), e))?;
        read_oob(file.as_raw_fd(), offset, buf)
            .map_err(|e| HalError::io(format!("MEMREADOOB mtd{index} at {offset:#x}"), e))
    }

    fn open_with(
        &self,
        name: &str,
        open: fn(&Path, i32) -> std::io::Result<File>,
    ) -> Result<Box<dyn MtdPartition>> {
        let mut info = self.find(name)?;
        let path = self.mtd_node(info.index)?;
        let file =
            open(&path, 0).map_err(|e| HalError::io(format!("{name} ({})", path.display()), e))?;
        let mut u = MtdInfoUser::default();
        ioctl(file.as_raw_fd(), MEMGETINFO, &mut u).map_err(|e| HalError::io("MEMGETINFO", e))?;
        info.size = u.size as u64;
        info.erase_size = u.erasesize;
        info.write_size = u.writesize.max(1);
        info.oob_size = u.oobsize;
        Ok(Box::new(PhonePartition { file, info, path }))
    }

    fn find(&self, name: &str) -> Result<MtdInfo> {
        self.partitions()?
            .into_iter()
            .find(|p| p.name == name)
            .ok_or_else(|| HalError::Unavailable(format!("no MTD partition named {name}")))
    }

    /// Issues `op` on `parent`'s character device, which the kernel
    /// requires for partitions of `parent`.
    fn blkpg(
        &self,
        parent: &str,
        op: libc::c_int,
        mut part: BlkpgPartition,
        what: String,
    ) -> Result<()> {
        let path = self.mtd_node(self.find(parent)?.index)?;
        let file = open_ro(&path, 0).map_err(|e| HalError::io(path.display().to_string(), e))?;
        let mut arg = BlkpgIoctlArg {
            op,
            flags: 0,
            datalen: size_of::<BlkpgPartition>() as libc::c_int,
            data: (&raw mut part).cast(),
        };
        ioctl(file.as_raw_fd(), BLKPG, &mut arg).map_err(|e| HalError::io(what, e))?;
        Ok(())
    }
}

/// [`PhoneMtd::raw_oob`].
pub struct RawOob {
    file: File,
    page: u64,
    pages: u64,
    /// The page the next fill reads.
    next: u64,
    buf: Vec<u8>,
    /// Where the unread bytes of `buf` start.
    pos: usize,
}

impl RawOob {
    /// The bytes the reader gives in all.
    pub fn size(&self) -> u64 {
        self.pages * self.buf.len() as u64
    }

    fn fill(&mut self) -> std::io::Result<()> {
        read_oob(self.file.as_raw_fd(), self.next * self.page, &mut self.buf)?;
        self.next += 1;
        self.pos = 0;
        Ok(())
    }
}

impl std::io::Read for RawOob {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if self.pos == self.buf.len() {
            if self.next == self.pages || self.buf.is_empty() {
                return Ok(0);
            }
            self.fill()?;
        }
        let n = out.len().min(self.buf.len() - self.pos);
        out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

impl Mtd for PhoneMtd {
    fn partitions(&self) -> Result<Vec<MtdInfo>> {
        let text =
            std::fs::read_to_string("/proc/mtd").map_err(|e| HalError::io("/proc/mtd", e))?;
        Ok(parse_proc_mtd(&text))
    }

    fn open(&mut self, name: &str) -> Result<Box<dyn MtdPartition>> {
        self.open_with(name, open_rw)
    }

    fn open_read_only(&mut self, name: &str) -> Result<Box<dyn MtdPartition>> {
        self.open_with(name, open_ro)
    }

    fn add_partition(&mut self, parent: &str, name: &str, offset: u64, size: u64) -> Result<()> {
        let invalid = |what: &str| HalError::Invalid(format!("partition {name}: {what}"));
        let mut part = BlkpgPartition {
            start: offset.try_into().map_err(|_| invalid("offset too large"))?,
            length: size.try_into().map_err(|_| invalid("size too large"))?,
            pno: 0,
            devname: [0; BLKPG_DEVNAMELTH],
            volname: [0; BLKPG_VOLNAMELTH],
        };
        if name.len() >= BLKPG_DEVNAMELTH {
            return Err(invalid("name too long"));
        }
        part.devname[..name.len()].copy_from_slice(name.as_bytes());
        let what = format!("add partition {name} to {parent}");
        self.blkpg(parent, BLKPG_ADD_PARTITION, part, what)
    }

    fn delete_partition(&mut self, parent: &str, name: &str) -> Result<()> {
        let part = BlkpgPartition {
            start: 0,
            length: 0,
            pno: self.find(name)?.index as libc::c_int,
            devname: [0; BLKPG_DEVNAMELTH],
            volname: [0; BLKPG_VOLNAMELTH],
        };
        let what = format!("delete partition {name} of {parent}");
        self.blkpg(parent, BLKPG_DEL_PARTITION, part, what)
    }

    fn ubi_volume(&mut self, name: &str) -> Result<Box<dyn UbiVolume>> {
        super::ubi::open(&self.dev, None, name)
    }

    fn ubi_volume_on(&mut self, partition: &str, name: &str) -> Result<Box<dyn UbiVolume>> {
        super::ubi::open(&self.dev, Some(self.find(partition)?.index), name)
    }

    fn ubi_attach(&mut self, partition: &str) -> Result<()> {
        super::ubi::attach(&self.dev, self.find(partition)?.index, 0)
    }

    fn ubi_attach_with(&mut self, partition: &str, vid_hdr_offset: u32) -> Result<()> {
        super::ubi::attach(&self.dev, self.find(partition)?.index, vid_hdr_offset)
    }

    fn ubi_device(&mut self, partition: &str) -> Result<UbiDeviceInfo> {
        super::ubi::device_info(self.find(partition)?.index)
    }

    fn ubi_detach(&mut self, partition: &str) -> Result<()> {
        super::ubi::detach(&self.dev, self.find(partition)?.index)
    }

    fn ubi_volumes(&mut self, partition: &str) -> Result<Vec<UbiVolumeInfo>> {
        super::ubi::volumes(self.find(partition)?.index)
    }

    fn ubi_create_volume(
        &mut self,
        partition: &str,
        id: u32,
        name: &str,
        size: Option<u64>,
        is_static: bool,
    ) -> Result<()> {
        super::ubi::create_volume(
            &self.dev,
            self.find(partition)?.index,
            id,
            name,
            size,
            is_static,
        )
    }

    fn ubifs_mount(
        &mut self,
        volume: &str,
        dir: &Path,
        options: &str,
        version: Option<u32>,
    ) -> Result<()> {
        super::ubi::mount(None, volume, dir, options, false, version)
    }

    fn ubifs_mount_on(
        &mut self,
        partition: &str,
        volume: &str,
        dir: &Path,
        options: &str,
        read_only: bool,
        version: Option<u32>,
    ) -> Result<()> {
        let mtd = Some(self.find(partition)?.index);
        super::ubi::mount(mtd, volume, dir, options, read_only, version)
    }

    fn ubifs_unmount(&mut self, dir: &Path) -> Result<()> {
        super::ubi::unmount(dir)
    }
}

struct PhonePartition {
    file: File,
    info: MtdInfo,
    path: PathBuf,
}

impl PhonePartition {
    fn check(&self, offset: u64, len: usize) -> Result<()> {
        if offset
            .checked_add(len as u64)
            .is_none_or(|end| end > self.info.size)
        {
            return Err(HalError::Invalid(format!(
                "{offset:#x}+{len:#x} is outside {} ({:#x} bytes)",
                self.info.name, self.info.size
            )));
        }
        Ok(())
    }
}

impl MtdPartition for PhonePartition {
    fn info(&self) -> &MtdInfo {
        &self.info
    }

    fn is_bad(&mut self, offset: u64) -> Result<bool> {
        self.check(offset, 0)?;
        let mut off = (offset - offset % self.info.erase_size as u64) as i64;
        let r = ioctl(self.file.as_raw_fd(), MEMGETBADBLOCK, &mut off)
            .map_err(|e| HalError::io("MEMGETBADBLOCK", e))?;
        Ok(r > 0)
    }

    fn erase(&mut self, offset: u64) -> Result<()> {
        let bs = self.info.erase_size as u64;
        if !offset.is_multiple_of(bs) {
            return Err(HalError::Invalid(format!(
                "erase offset {offset:#x} not block aligned"
            )));
        }
        self.check(offset, bs as usize)?;
        let mut e = EraseInfoUser {
            start: offset as u32,
            length: bs as u32,
        };
        ioctl(self.file.as_raw_fd(), MEMERASE, &mut e)
            .map_err(|e| HalError::io(format!("erase {} at {offset:#x}", self.info.name), e))?;
        Ok(())
    }

    fn read(&mut self, offset: u64, buf: &mut [u8]) -> Result<()> {
        self.check(offset, buf.len())?;
        self.file
            .read_exact_at(buf, offset)
            .map_err(|e| HalError::io(format!("read {} at {offset:#x}", self.info.name), e))
    }

    fn write(&mut self, offset: u64, data: &[u8]) -> Result<()> {
        let page = self.info.write_size as usize;
        if !offset.is_multiple_of(page as u64) {
            return Err(HalError::Invalid(format!(
                "write offset {offset:#x} not page aligned"
            )));
        }
        self.check(offset, data.len())?;
        let whole = data.len() - data.len() % page;
        let ctx = |e| HalError::io(format!("write {} at {offset:#x}", self.info.name), e);
        self.file
            .write_all_at(&data[..whole], offset)
            .map_err(ctx)?;
        if whole < data.len() {
            let mut last = vec![0xffu8; page];
            last[..data.len() - whole].copy_from_slice(&data[whole..]);
            self.file
                .write_all_at(&last, offset + whole as u64)
                .map_err(ctx)?;
        }
        Ok(())
    }

    fn mark_bad(&mut self, offset: u64) -> Result<()> {
        self.check(offset, 0)?;
        let mut off = (offset - offset % self.info.erase_size as u64) as i64;
        ioctl(self.file.as_raw_fd(), MEMSETBADBLOCK, &mut off)
            .map_err(|e| HalError::io("MEMSETBADBLOCK", e))?;
        Ok(())
    }

    fn read_raw(&mut self, offset: u64, buf: &mut [u8]) -> Result<()> {
        let page = self.info.write_size as usize;
        let oob = self.info.oob_size as usize;
        if oob == 0 || !offset.is_multiple_of(page as u64) || !buf.len().is_multiple_of(page + oob)
        {
            return Err(HalError::Invalid(format!(
                "a raw read of {:#x} bytes at {offset:#x} is not whole pages",
                buf.len()
            )));
        }
        self.check(offset, buf.len() / (page + oob) * page)?;
        // Raw mode belongs to the open file, so a file of its own keeps the
        // partition's other reads corrected.
        let file =
            open_ro(&self.path, 0).map_err(|e| HalError::io(self.path.display().to_string(), e))?;
        ioctl_value(file.as_raw_fd(), MTDFILEMODE, MTD_FILE_MODE_RAW)
            .map_err(|e| HalError::io("MTDFILEMODE", e))?;
        for (i, chunk) in buf.chunks_mut(page + oob).enumerate() {
            let at = offset + (i * page) as u64;
            let (data, spare) = chunk.split_at_mut(page);
            file.read_exact_at(data, at)
                .map_err(|e| HalError::io(format!("raw read {} at {at:#x}", self.info.name), e))?;
            read_oob(file.as_raw_fd(), at, spare).map_err(|e| HalError::io("MEMREADOOB", e))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proc_mtd() {
        let text = "dev:    size   erasesize  name\n\
                    mtd0: 00020000 00020000 \"boot1\"\n\
                    mtd4: 00200000 00020000 \"k0\"\n\
                    mtd7: 02d00000 00020000 \"root1\"\n";
        let p = parse_proc_mtd(text);
        assert_eq!(p.len(), 3);
        assert_eq!(
            (p[1].name.as_str(), p[1].index, p[1].size, p[1].erase_size),
            ("k0", 4, 0x20_0000, 0x2_0000)
        );
        assert_eq!(p[2].name, "root1");
    }
}
