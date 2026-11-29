//! The serial console's shell on UART A of the D40 thru D70, behind a
//! relay that listens for the Wi-Fi adapter.
//!
//! The init role runs `dphone console-relay` in place of the shell while
//! the console has the UART.  The relay runs the shell on a pseudo-terminal
//! and copies bytes between the terminal and the UART.  A Wi-Fi adapter
//! plugged in announces itself with a hello that starts with
//! [`opendeskphone_hal::wifi::HELLO_MAGIC`], bytes no text typed on the
//! console contains.  The relay then writes
//! [`Paths::wifi_adapter_hello`] for the main role, which takes the UART for
//! the adapter, and keeps the adapter's bytes away from the shell.
//!
//! The relay ends with its shell.  When the console loses the UART, the
//! init role kills the relay, and the shell's terminal hangs up.

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use log::{error, info, warn};
use opendeskphone_hal::wifi::HELLO_MAGIC;

use crate::paths::Paths;

/// How long the UART's input stays away from the shell after the last
/// hello: a few of the adapter's announcements.
const QUIET: Duration = Duration::from_secs(1);

#[derive(Debug, clap::Args)]
pub struct Args {
    /// The console's UART
    #[arg(long, value_name = "PATH")]
    tty: PathBuf,
    /// The shell to run
    #[arg(long, value_name = "PATH")]
    shell: String,
}

pub fn run(args: &Args) -> i32 {
    crate::logging::init_kmsg("dphone-console", log::LevelFilter::Info);
    match relay(args) {
        Ok(()) => 0,
        Err(e) => {
            error!("serial console: {e}");
            1
        }
    }
}

fn relay(args: &Args) -> io::Result<()> {
    let uart = File::options()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOCTTY)
        .open(&args.tty)?;
    raw_input(&uart)?;
    let pty = crate::ssh::pty::open(80, 24)?;
    let paths = Paths::default();
    let mut cmd = Command::new(&args.shell);
    cmd.env_clear();
    cmd.envs(super::shell_environment(&paths, &args.shell));
    cmd.env("TERM", "vt100");
    cmd.current_dir("/");
    cmd.stdin(Stdio::from(pty.slave.try_clone()?));
    cmd.stdout(Stdio::from(pty.slave.try_clone()?));
    cmd.stderr(Stdio::from(pty.slave));
    // SAFETY: only async-signal-safe calls between fork and exec.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            libc::ioctl(0, libc::TIOCSCTTY as _, 0);
            Ok(())
        });
    }
    let mut shell = cmd.spawn()?;
    drop(cmd);
    std::thread::spawn(move || {
        let _ = shell.wait();
        std::process::exit(0);
    });
    let mut master = File::from(pty.master);
    let (from_uart, to_shell) = (uart.try_clone()?, master.try_clone()?);
    let (tty, hello) = (args.tty.clone(), paths.wifi_adapter_hello());
    std::thread::spawn(move || {
        if let Err(e) = to_the_shell(from_uart, to_shell, &tty, &hello) {
            error!("serial console: {}: {e}", tty.display());
        }
        std::process::exit(1);
    });
    let mut uart = uart;
    match io::copy(&mut master, &mut uart) {
        // Every holder of the terminal has closed it.
        Err(e) if e.raw_os_error() == Some(libc::EIO) => Ok(()),
        other => other.map(drop),
    }
}

/// Pass the UART's input through untouched: the pseudo-terminal's line
/// discipline echoes, edits lines, and turns Ctrl-C into a signal, as the
/// UART's did when the shell ran on the UART.  Output processing stays on,
/// for the main role's log copies, which reach the UART through
/// `/dev/console`.
fn raw_input(uart: &File) -> io::Result<()> {
    let fd = uart.as_raw_fd();
    // SAFETY: termios calls on an open descriptor with a valid struct.
    unsafe {
        let mut t: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(fd, &mut t) < 0 {
            return Err(io::Error::last_os_error());
        }
        let output = t.c_oflag;
        libc::cfmakeraw(&mut t);
        t.c_oflag = output;
        super::console_line(&mut t);
        if libc::tcsetattr(fd, libc::TCSANOW, &t) < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

fn to_the_shell(mut uart: File, mut shell: File, tty: &Path, hello: &Path) -> io::Result<()> {
    let mut watch = Watch::default();
    let mut buf = [0u8; 256];
    loop {
        let n = match uart.read(&mut buf) {
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        match watch.feed(&buf[..n], Instant::now()) {
            Input::Console => shell.write_all(&buf[..n])?,
            Input::Hello if !hello.exists() => {
                info!(
                    "serial console: a Wi-Fi adapter announces itself on {}",
                    tty.display()
                );
                if let Err(e) = std::fs::write(hello, b"") {
                    warn!("{}: {e}", hello.display());
                }
            }
            Input::Hello | Input::Adapter => {}
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Input {
    /// Typed on the console.
    Console,
    /// Holds a Wi-Fi adapter's hello.
    Hello,
    /// From an adapter that announced itself within [`QUIET`].
    Adapter,
}

#[derive(Default)]
struct Watch {
    /// The end of the last input, which may start a hello.
    tail: Vec<u8>,
    hello: Option<Instant>,
}

impl Watch {
    fn feed(&mut self, bytes: &[u8], now: Instant) -> Input {
        self.tail.extend_from_slice(bytes);
        let found = self
            .tail
            .windows(HELLO_MAGIC.len())
            .any(|w| w == HELLO_MAGIC);
        let keep = self.tail.len().min(HELLO_MAGIC.len() - 1);
        self.tail.drain(..self.tail.len() - keep);
        if found {
            self.hello = Some(now);
            Input::Hello
        } else if self.hello.is_some_and(|t| now.duration_since(t) < QUIET) {
            Input::Adapter
        } else {
            Input::Console
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hello_across_reads_keeps_the_adapter_from_the_shell() {
        let start = Instant::now();
        let mut watch = Watch::default();
        let (a, b) = HELLO_MAGIC.split_at(2);
        assert_eq!(
            watch.feed(&[b"ls\r".as_slice(), a].concat(), start),
            Input::Console
        );
        assert_eq!(watch.feed(b, start), Input::Hello);
        assert_eq!(watch.feed(b"\x03\x04", start + QUIET / 2), Input::Adapter);
        assert_eq!(watch.feed(b"ls\r", start + QUIET), Input::Console);
    }
}
