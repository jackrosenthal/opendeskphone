//! The stock firmware's Linux 2.6.27.

use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::thread;
use std::time::Duration;

use opendeskphone_hal::Mtd;
use opendeskphone_hal::phone::PhoneMtd;

use crate::system::{Entry, System};

/// ChipC's SoftReset1, whose bit 6 holds the watchdog in reset.
const SOFT_RESET1: u32 = 0x8000_0080;
const WATCHDOG_IN_RESET: u32 = 1 << 6;
/// The SP805, its control register, its interrupt clear, which feeds, and
/// its lock, aliased to +0x400 in the block's 2 KiB.
const WATCHDOG: u32 = 0x8001_7800;
const WDOG_CONTROL: usize = 0x08;
const WDOG_INT_CLR: usize = 0x0c;
const WDOG_LOCK: usize = 0x400;
const WDOG_INT_EN: u32 = 1 << 0;
const WDOG_UNLOCK: u32 = 0x1acc_e551;
const FEED_EVERY: Duration = Duration::from_secs(1);

pub struct Linux {
    mtd: PhoneMtd,
    stopped: Vec<libc::pid_t>,
}

impl Linux {
    pub fn new() -> io::Result<Linux> {
        let mtd = PhoneMtd::open().map_err(io::Error::other)?;
        Ok(Linux {
            mtd,
            stopped: Vec::new(),
        })
    }
}

/// A shared mapping of `len` bytes of physical memory from the
/// page-aligned `addr`, uncached.
struct Phys {
    at: *mut u8,
    len: usize,
}

// SAFETY: the mapping is of device registers, accessed with volatile
// operations only.
unsafe impl Send for Phys {}

impl Phys {
    fn map(addr: u32, len: usize, write: bool) -> io::Result<Phys> {
        let mem = OpenOptions::new()
            .read(true)
            .write(write)
            .custom_flags(libc::O_SYNC)
            .open("/dev/mem")?;
        let prot = match write {
            true => libc::PROT_READ | libc::PROT_WRITE,
            false => libc::PROT_READ,
        };
        // SAFETY: a new shared mapping, which `Phys` owns.
        let at = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                prot,
                libc::MAP_SHARED,
                mem.as_raw_fd(),
                addr as libc::off_t,
            )
        };
        if at == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Phys { at: at.cast(), len })
    }

    fn read(&self, off: usize) -> u32 {
        assert!(off + 4 <= self.len);
        // SAFETY: inside the mapping, aligned by the callers.
        unsafe { self.at.add(off).cast::<u32>().read_volatile() }
    }

    fn write(&self, off: usize, value: u32) {
        assert!(off + 4 <= self.len);
        // SAFETY: inside the mapping, aligned by the callers.
        unsafe { self.at.add(off).cast::<u32>().write_volatile(value) }
    }
}

impl Drop for Phys {
    fn drop(&mut self) {
        // SAFETY: the mapping `map` made.
        unsafe { libc::munmap(self.at.cast(), self.len) };
    }
}

const PAGE: u32 = 4096;

fn walk(root: &Path, dir: &Path, out: &mut Vec<Entry>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let meta = entry.metadata()?;
        let path = entry.path();
        if meta.is_dir() {
            walk(root, &path, out)?;
        } else if meta.is_file()
            && let Ok(rel) = path.strip_prefix(root)
        {
            out.push(Entry {
                path: rel.to_string_lossy().into_owned(),
                len: meta.len(),
                mode: meta.mode() & 0o7777,
                mtime: meta.mtime().max(0) as u64,
            });
        }
    }
    Ok(())
}

/// The name in `/proc/<pid>/stat`, between the parentheses.
fn comm(stat: &str) -> Option<&str> {
    Some(&stat[stat.find('(')? + 1..stat.rfind(')')?])
}

impl System for Linux {
    fn address(&mut self, server: Ipv4Addr) -> io::Result<Ipv4Addr> {
        // Sends no packet.
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
        socket.connect((server, 9))?;
        match socket.local_addr()?.ip() {
            IpAddr::V4(address) => Ok(address),
            IpAddr::V6(_) => Err(io::ErrorKind::Unsupported.into()),
        }
    }

    fn mtd(&mut self) -> &mut dyn Mtd {
        &mut self.mtd
    }

    fn oob(&mut self, index: u32, offset: u64) -> io::Result<[u8; 64]> {
        let mut buf = [0; 64];
        self.mtd
            .read_oob(index, offset, &mut buf)
            .map_err(io::Error::other)?;
        Ok(buf)
    }

    fn read(&mut self, path: &str) -> io::Result<Vec<u8>> {
        fs::read(path)
    }

    fn files(&mut self, dir: &str) -> io::Result<Vec<Entry>> {
        let mut out = Vec::new();
        walk(dir.as_ref(), dir.as_ref(), &mut out)?;
        out.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(out)
    }

    fn open(&mut self, path: &str) -> io::Result<Box<dyn Read>> {
        Ok(Box::new(File::open(path)?))
    }

    fn peek(&mut self, addr: u32, words: usize) -> io::Result<Vec<u32>> {
        let base = addr & !(PAGE - 1);
        let skip = (addr - base) as usize;
        let len = (skip + 4 * words).next_multiple_of(PAGE as usize);
        let map = Phys::map(base, len, false)?;
        Ok((0..words).map(|i| map.read(skip + 4 * i)).collect())
    }

    fn phys(&mut self, addr: u32, len: usize) -> io::Result<Vec<u8>> {
        // A read the bus refuses kills the reader with SIGBUS, so a child
        // reads, and sends the bytes through a pipe.
        let map = Phys::map(addr, len, false)?;
        let mut fds = [0; 2];
        // SAFETY: `pipe` fills `fds`.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the child only copies the mapping into the pipe with
        // `write` and leaves with `_exit`.
        let pid = unsafe { libc::fork() };
        if pid == 0 {
            // SAFETY: as above.
            unsafe {
                libc::close(fds[0]);
                let mut chunk = [0u8; 512];
                for start in (0..len).step_by(chunk.len()) {
                    let n = chunk.len().min(len - start);
                    for (i, b) in chunk[..n].iter_mut().enumerate() {
                        *b = map.at.add(start + i).read_volatile();
                    }
                    let mut sent = 0;
                    while sent < n {
                        let w = libc::write(fds[1], chunk[sent..n].as_ptr().cast(), n - sent);
                        if w <= 0 {
                            libc::_exit(1);
                        }
                        sent += w as usize;
                    }
                }
                libc::_exit(0);
            }
        }
        // SAFETY: the parent's ends, which `File` then owns.
        let mut reader = unsafe {
            libc::close(fds[1]);
            File::from_raw_fd(fds[0])
        };
        if pid < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut data = Vec::with_capacity(len);
        let read = reader.read_to_end(&mut data);
        let mut status = 0;
        // SAFETY: waits for the child forked above.
        unsafe { libc::waitpid(pid, &mut status, 0) };
        read?;
        if libc::WIFSIGNALED(status) {
            return Err(io::Error::other(format!(
                "the read ended with signal {}",
                libc::WTERMSIG(status)
            )));
        }
        if data.len() != len {
            return Err(io::Error::other(format!("{} bytes of {len}", data.len())));
        }
        Ok(data)
    }

    fn stop(&mut self, name: &str) -> io::Result<usize> {
        let mut n = 0;
        for entry in fs::read_dir("/proc")? {
            let Some(pid) = entry?
                .file_name()
                .to_str()
                .and_then(|s| s.parse::<libc::pid_t>().ok())
            else {
                continue;
            };
            let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
                continue;
            };
            let matches = comm(&stat).is_some_and(|c| {
                c == name || c.strip_prefix(name).is_some_and(|r| r.starts_with('-'))
            });
            // SAFETY: a signal to another process.
            if matches && unsafe { libc::kill(pid, libc::SIGSTOP) } == 0 {
                self.stopped.push(pid);
                n += 1;
            }
        }
        Ok(n)
    }

    fn resume(&mut self) {
        for pid in self.stopped.drain(..) {
            // SAFETY: a signal to another process.
            unsafe { libc::kill(pid, libc::SIGCONT) };
        }
    }

    fn feed_watchdog(&mut self) -> io::Result<bool> {
        let in_reset = self.peek(SOFT_RESET1, 1)?[0] & WATCHDOG_IN_RESET != 0;
        if in_reset {
            return Ok(false);
        }
        let base = WATCHDOG & !(PAGE - 1);
        let at = (WATCHDOG - base) as usize;
        let map = Phys::map(base, 2 * PAGE as usize, true)?;
        if map.read(at + WDOG_CONTROL) & WDOG_INT_EN == 0 {
            return Ok(false);
        }
        thread::spawn(move || {
            loop {
                map.write(at + WDOG_LOCK, WDOG_UNLOCK);
                map.write(at + WDOG_INT_CLR, 1);
                map.write(at + WDOG_LOCK, 0);
                thread::sleep(FEED_EVERY);
            }
        });
        Ok(true)
    }

    fn sync(&mut self) {
        // SAFETY: no arguments.
        unsafe { libc::sync() };
    }

    fn init_module(&mut self, module: &[u8]) -> io::Result<()> {
        let params = CString::default();
        // SAFETY: `module` and `params` outlive the call.
        let r = unsafe {
            libc::syscall(
                libc::SYS_init_module,
                module.as_ptr(),
                module.len() as libc::c_ulong,
                params.as_ptr(),
            )
        };
        match r {
            0 => Err(io::Error::other(
                "the module loaded without starting the loader",
            )),
            _ => Err(io::Error::last_os_error()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::comm;

    #[test]
    fn names_from_stat() {
        assert_eq!(comm("812 (polyapp-maroo) S 1 812"), Some("polyapp-maroo"));
        assert_eq!(comm("9 (a) b) R 1"), Some("a) b"));
        assert_eq!(comm("garbage"), None);
    }
}
