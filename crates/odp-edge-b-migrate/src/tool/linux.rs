//! The stock firmware's Linux.

use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::Command;

use atomic_write_file::AtomicWriteFile;
use opendeskphone_hal::Mtd;
use opendeskphone_hal::phone::PhoneMtd;

use crate::system::System;

/// The SoC's boot ROM, by physical address.
const BOOTROM: usize = 0;
const BOOTROM_LEN: usize = 0x1_2000;

pub struct Linux {
    mtd: PhoneMtd,
}

impl Linux {
    pub fn new() -> io::Result<Linux> {
        let mtd = PhoneMtd::open().map_err(io::Error::other)?;
        Ok(Linux { mtd })
    }
}

fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let path = entry.path();
        if kind.is_dir() {
            walk(root, &path, out)?;
        } else if kind.is_file()
            && let Ok(rel) = path.strip_prefix(root)
        {
            out.push(rel.to_string_lossy().into_owned());
        }
    }
    Ok(())
}

impl System for Linux {
    fn mtd(&mut self) -> &mut dyn Mtd {
        &mut self.mtd
    }

    fn read(&mut self, path: &str) -> io::Result<Vec<u8>> {
        fs::read(path)
    }

    fn write(&mut self, path: &str, data: &[u8]) -> io::Result<()> {
        let mut file = File::create(path)?;
        file.write_all(data)?;
        match file.sync_all() {
            // A file system that keeps no data, such as /proc.
            Err(e) if e.raw_os_error() == Some(libc::EINVAL) => Ok(()),
            other => other,
        }
    }

    fn replace(&mut self, path: &str, data: &[u8]) -> io::Result<()> {
        let mut file = AtomicWriteFile::open(path)?;
        file.write_all(data)?;
        file.commit()
    }

    fn files(&mut self, dir: &str) -> io::Result<Vec<String>> {
        let mut out = Vec::new();
        walk(dir.as_ref(), dir.as_ref(), &mut out)?;
        out.sort();
        Ok(out)
    }

    fn free(&mut self, dir: &str) -> io::Result<u64> {
        let path = CString::new(dir).map_err(io::Error::other)?;
        // SAFETY: `statvfs` fills `st`, and `path` is NUL-terminated.
        let st = unsafe {
            let mut st = std::mem::zeroed::<libc::statvfs>();
            if libc::statvfs(path.as_ptr(), &mut st) != 0 {
                return Err(io::Error::last_os_error());
            }
            st
        };
        Ok(st.f_bavail as u64 * st.f_frsize as u64)
    }

    fn bootrom(&mut self) -> io::Result<Vec<u8>> {
        let mem = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_SYNC)
            .open("/dev/mem")?;
        // SAFETY: a read-only shared mapping of the boot ROM, read with
        // byte loads only, and unmapped before return.
        unsafe {
            let at = libc::mmap(
                std::ptr::null_mut(),
                BOOTROM_LEN,
                libc::PROT_READ,
                libc::MAP_SHARED,
                mem.as_raw_fd(),
                BOOTROM as libc::off_t,
            );
            if at == libc::MAP_FAILED {
                return Err(io::Error::last_os_error());
            }
            let rom = at as *const u8;
            let data = (0..BOOTROM_LEN)
                .map(|i| rom.add(i).read_volatile())
                .collect();
            libc::munmap(at, BOOTROM_LEN);
            Ok(data)
        }
    }

    fn oob(&mut self, index: u32) -> io::Result<(u64, Box<dyn Read + '_>)> {
        let oob = self.mtd.raw_oob(index).map_err(io::Error::other)?;
        Ok((oob.size(), Box::new(oob)))
    }

    fn run(&mut self, program: &str, args: &[&str]) -> io::Result<String> {
        let out = Command::new(program).args(args).output()?;
        if !out.status.success() {
            return Err(io::Error::other(format!(
                "{program} failed ({}): {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    fn address(&mut self, server: Ipv4Addr) -> io::Result<Ipv4Addr> {
        // Sends no packet.
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
        socket.connect((server, 9))?;
        match socket.local_addr()?.ip() {
            IpAddr::V4(address) => Ok(address),
            IpAddr::V6(_) => Err(io::ErrorKind::Unsupported.into()),
        }
    }

    fn reboot(&mut self) -> io::Result<()> {
        if self.run("reboot", &[]).is_ok() {
            return Ok(());
        }
        // SAFETY: plain system calls.
        unsafe {
            libc::sync();
            if libc::reboot(libc::RB_AUTOBOOT) != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }
}
