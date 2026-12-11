//! The developer console on a pseudo-terminal, as a UART would carry it.

use std::convert::Infallible;
use std::fs::File;
use std::io::{Read as _, Write as _};
use std::os::fd::OwnedFd;
use std::path::Path;

use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::pipe::Pipe;
use rustix::event::{PollFd, PollFlags, poll};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::termios::{OptionalActions, tcgetattr, tcsetattr};

static RX: Pipe<CriticalSectionRawMutex, 256> = Pipe::new();

pub struct PtyConsole {
    master: File,
    /// Held open so reading the master side does not fail while no
    /// terminal program has the device open.
    _slave: OwnedFd,
}

impl PtyConsole {
    /// Makes a raw pseudo-terminal and links `link` to the terminal
    /// programs' side of it.
    pub fn open(link: &Path) -> std::io::Result<Self> {
        let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY)?;
        grantpt(&master)?;
        unlockpt(&master)?;
        let name = ptsname(&master, Vec::new())?;
        let path = Path::new(std::ffi::OsStr::new(
            name.to_str().map_err(std::io::Error::other)?,
        ))
        .to_owned();
        let slave: OwnedFd = File::options().read(true).write(true).open(&path)?.into();
        let mut t = tcgetattr(&slave)?;
        t.make_raw();
        tcsetattr(&slave, OptionalActions::Now, &t)?;
        let _ = std::fs::remove_file(link);
        std::os::unix::fs::symlink(&path, link)?;
        // Output is dropped while no terminal program reads, as on a UART
        // with nothing attached, rather than stopping the firmware.
        rustix::io::ioctl_fionbio(&master, true)?;
        let master = File::from(master);
        let mut reader = master.try_clone()?;
        std::thread::spawn(move || {
            let mut buf = [0u8; 256];
            loop {
                let mut fds = [PollFd::new(&reader, PollFlags::IN)];
                if poll(&mut fds, None).is_err() {
                    return;
                }
                match reader.read(&mut buf) {
                    Ok(0) => return,
                    Ok(n) => embassy_futures::block_on(RX.write_all(&buf[..n])),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(_) => return,
                }
            }
        });
        Ok(Self {
            master,
            _slave: slave,
        })
    }

    /// A `log` output to the terminal that keeps the input line whole.
    pub fn log_target(&self) -> std::io::Result<LogTarget> {
        Ok(LogTarget(self.master.try_clone()?))
    }
}

pub struct LogTarget(File);

impl std::io::Write for LogTarget {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let text = String::from_utf8_lossy(buf).replace('\n', "\r\n");
        let out = &mut self.0;
        odp_smol_app::console::with_input_hidden(
            |b| {
                let _ = (&*out).write_all(b);
            },
            || {
                let _ = (&*out).write_all(text.as_bytes());
            },
        );
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl embedded_io_async::ErrorType for PtyConsole {
    type Error = Infallible;
}

impl embedded_io_async::Read for PtyConsole {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, Infallible> {
        Ok(RX.read(buf).await)
    }
}

impl embedded_io_async::Write for PtyConsole {
    async fn write(&mut self, buf: &[u8]) -> Result<usize, Infallible> {
        let _ = self.master.write_all(buf);
        Ok(buf.len())
    }

    async fn flush(&mut self) -> Result<(), Infallible> {
        Ok(())
    }
}
