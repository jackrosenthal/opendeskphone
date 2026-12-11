//! The developer console: commands over a byte stream such as a UART.

use alloc::format;
use alloc::string::{String, ToString};
use core::cell::RefCell;
use core::fmt::Write as _;

use dpma_proto::config::Config;
use embassy_sync::blocking_mutex::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embedded_io_async::{Read, Write};
use opendeskphone_commands::{self as commands, Settings};
use opendeskphone_state::{self as st, ProvisionPhase};

use crate::base::Role;
use crate::web::Backend;

const PROMPT: &[u8] = b"> ";
const LINE_MAX: usize = 256;

const HELP: &str = "\
help
status               the device, network, DPMA, and lines
reboot
factory-reset        erase the settings and reboot
";

/// What the terminal shows of the input line.
struct Echo {
    prompt: bool,
    line: heapless::Vec<u8, LINE_MAX>,
}

static ECHO: Mutex<CriticalSectionRawMutex, RefCell<Echo>> = Mutex::new(RefCell::new(Echo {
    prompt: false,
    line: heapless::Vec::new(),
}));

/// Runs `log` with the console's input line taken off the terminal, then
/// puts the line back, so log output does not tear what the user types.
/// A board's `log` backend wraps each record in this; `write` is the
/// backend's own synchronous output to the console's terminal.
pub fn with_input_hidden(mut write: impl FnMut(&[u8]), log: impl FnOnce()) {
    let shown = ECHO.lock(|e| e.borrow().prompt);
    if shown {
        write(b"\r\x1b[K");
    }
    log();
    let line = ECHO.lock(|e| {
        let e = e.borrow();
        e.prompt.then(|| e.line.clone())
    });
    if let Some(line) = line {
        write(PROMPT);
        write(&line);
    }
}

/// A key press, decoded.
#[derive(Debug, PartialEq, Eq)]
enum Key {
    Char(u8),
    Backspace,
    Enter,
    Cancel,
}

/// Turns terminal input into [`Key`]s: CR, LF, and CR LF each end a line,
/// and escape sequences such as the arrow keys are dropped.
#[derive(Default)]
struct Keys {
    after_cr: bool,
    escape: Escape,
}

#[derive(Default, PartialEq, Eq)]
enum Escape {
    #[default]
    None,
    Start,
    Sequence,
}

impl Keys {
    fn feed(&mut self, b: u8) -> Option<Key> {
        let after_cr = core::mem::take(&mut self.after_cr);
        match self.escape {
            Escape::Start => {
                self.escape = if b == b'[' || b == b'O' {
                    Escape::Sequence
                } else {
                    Escape::None
                };
                return None;
            }
            Escape::Sequence => {
                if (0x40..=0x7e).contains(&b) {
                    self.escape = Escape::None;
                }
                return None;
            }
            Escape::None => {}
        }
        match b {
            0x1b => {
                self.escape = Escape::Start;
                None
            }
            b'\r' => {
                self.after_cr = true;
                Some(Key::Enter)
            }
            b'\n' if after_cr => None,
            b'\n' => Some(Key::Enter),
            0x08 | 0x7f => Some(Key::Backspace),
            0x03 => Some(Key::Cancel),
            0x20..=0x7e => Some(Key::Char(b)),
            _ => None,
        }
    }
}

/// What the console needs of the device beyond [`Settings`].
pub(crate) trait Target: Settings {
    fn status(&self) -> String;
    async fn factory_reset(&self);
    async fn reboot(&self);
}

impl<R: Role> Settings for Backend<R> {
    fn effective<T>(&self, f: impl FnOnce(&Config) -> T) -> T {
        f(&self.store().config().config)
    }
    async fn change(&self, path: &str, value: Option<&str>) -> Result<(), String> {
        Backend::change(self, |c| match value {
            Some(v) => c.set_many(&[(path, v)]).map(drop),
            None => c.unset(path).map(drop),
        })
        .await
        .map_err(|e| e.to_string())
    }
    async fn provision(&self) -> Result<(), String> {
        self.0.provision().await
    }
}

impl<R: Role> Target for Backend<R> {
    fn status(&self) -> String {
        status(self.0)
    }
    async fn factory_reset(&self) {
        Backend::factory_reset(self, "factory reset from the console").await
    }
    async fn reboot(&self) {
        Backend::reboot(self, "console").await
    }
}

enum Reply {
    Text(String),
    Reboot,
    FactoryReset,
}

/// Runs one command line.  Output lines end in `\n`.
async fn execute(target: &impl Target, line: &str) -> Reply {
    let text = match line.trim() {
        "" => String::new(),
        "help" => format!("{HELP}{}", commands::HELP),
        "status" => target.status(),
        "factory-reset" => return Reply::FactoryReset,
        "reboot" => return Reply::Reboot,
        line => match commands::parse_line(line) {
            Ok(cmd) => {
                let mut out = String::new();
                commands::run(target, &cmd, &mut out).await;
                out
            }
            Err(e) => format!("{e}\n"),
        },
    };
    Reply::Text(text)
}

/// The device, the network, DPMA, and the lines, from the state store.
fn status<R: Role>(role: &R) -> String {
    let core = role.core();
    let state = &core.state;
    let mut out = String::new();
    let banner = state.read::<st::ConfigInfo, _>(|c| c.error.clone());
    if !banner.is_empty() {
        let _ = writeln!(out, "{banner}");
    }
    let up = core.started.elapsed().as_secs();
    let _ = writeln!(
        out,
        "firmware {}, up {}:{:02}:{:02}",
        core.version,
        up / 3600,
        up / 60 % 60,
        up % 60
    );
    let n = state.get::<st::Network>();
    let _ = writeln!(
        out,
        "MAC {}, link {}",
        state.read::<st::System, _>(st::System::mac_string),
        if n.lan.up { "up" } else { "down" }
    );
    match n.ipv4.address {
        None => out.push_str("no address\n"),
        Some(a) => {
            let _ = write!(out, "address {a}/{}", n.ipv4.prefix_len);
            if let Some(g) = n.ipv4.gateway {
                let _ = write!(out, ", gateway {g}");
            }
            for d in &n.dns {
                let _ = write!(out, ", DNS {d}");
            }
            out.push('\n');
        }
    }
    let accounts = state.get::<st::Accounts>();
    let p = state.get::<st::Provisioning>();
    let server = p.server.as_ref().map_or("", |s| s.address.as_str());
    let _ = match &p.phase {
        ProvisionPhase::Standalone => writeln!(out, "DPMA off"),
        ProvisionPhase::Handshaking | ProvisionPhase::FetchingConfig | ProvisionPhase::Applying => {
            writeln!(out, "DPMA: connecting to {server}")
        }
        ProvisionPhase::AwaitingUser => writeln!(out, "DPMA: {server} needs a user and PIN"),
        ProvisionPhase::Provisioned => {
            // Matched by MAC, the device has the section of its first line.
            let user = match p.assigned_user.as_str() {
                "" => accounts.accounts.first().map_or("", |a| a.user.as_str()),
                user => user,
            };
            writeln!(out, "DPMA: provisioned by {server} as {user}")
        }
        ProvisionPhase::Failed { reason, .. } => writeln!(out, "DPMA: {reason}"),
        _ => writeln!(out, "DPMA: looking for a server"),
    };
    for l in role.fxs_lines() {
        let _ = write!(out, "line {}: ", l.index + 1);
        let account = accounts
            .accounts
            .iter()
            .find(|a| u32::from(a.id.0) == l.index);
        let _ = match account {
            None => write!(out, "no account"),
            Some(a) => {
                let name = format!("{}@{}", a.user, a.server);
                match &a.registration {
                    st::Registration::Disabled | st::Registration::Unregistered => {
                        write!(out, "{name} unregistered")
                    }
                    st::Registration::Registering => write!(out, "{name} registering"),
                    st::Registration::Registered { .. } => write!(out, "{name} registered"),
                    st::Registration::Failed { code: 0, .. } => {
                        write!(out, "{name} not registered: no answer")
                    }
                    st::Registration::Failed { code, .. } => {
                        write!(out, "{name} not registered: {code}")
                    }
                }
            }
        };
        out.push_str(if l.off_hook {
            ", off hook"
        } else {
            ", on hook"
        });
        if !l.remote.is_empty() {
            let _ = write!(out, ", call with {}", l.remote);
        }
        out.push('\n');
    }
    out
}

/// Writes `text` with `\n` as `\r\n`.
async fn write_lines(io: &mut impl Write, text: &str) {
    for (i, line) in text.split('\n').enumerate() {
        if i > 0 {
            let _ = io.write_all(b"\r\n").await;
        }
        let _ = io.write_all(line.as_bytes()).await;
    }
}

async fn prompt(io: &mut impl Write) {
    ECHO.lock(|e| {
        let mut e = e.borrow_mut();
        e.prompt = true;
        e.line.clear();
    });
    let _ = io.write_all(PROMPT).await;
}

pub(crate) async fn run(target: impl Target, mut io: impl Read + Write) {
    let mut keys = Keys::default();
    let mut buf = [0u8; 32];
    prompt(&mut io).await;
    loop {
        let n = match io.read(&mut buf).await {
            Ok(n) => n,
            Err(_) => {
                embassy_time::Timer::after_millis(100).await;
                continue;
            }
        };
        for &b in &buf[..n] {
            match keys.feed(b) {
                None => {}
                Some(Key::Char(c)) => {
                    if ECHO.lock(|e| e.borrow_mut().line.push(c).is_ok()) {
                        let _ = io.write_all(&[c]).await;
                    }
                }
                Some(Key::Backspace) => {
                    if ECHO.lock(|e| e.borrow_mut().line.pop().is_some()) {
                        let _ = io.write_all(b"\x08 \x08").await;
                    }
                }
                Some(Key::Cancel) => {
                    let _ = io.write_all(b"^C\r\n").await;
                    prompt(&mut io).await;
                }
                Some(Key::Enter) => {
                    let line = ECHO.lock(|e| {
                        let mut e = e.borrow_mut();
                        e.prompt = false;
                        core::mem::take(&mut e.line)
                    });
                    let _ = io.write_all(b"\r\n").await;
                    let line = core::str::from_utf8(&line).unwrap_or("");
                    match execute(&target, line).await {
                        Reply::Text(t) => write_lines(&mut io, &t).await,
                        Reply::Reboot => {
                            write_lines(&mut io, "rebooting\n").await;
                            target.reboot().await;
                        }
                        Reply::FactoryReset => {
                            write_lines(&mut io, "erasing the settings and rebooting\n").await;
                            target.factory_reset().await;
                        }
                    }
                    prompt(&mut io).await;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys() {
        let mut k = Keys::default();
        let keys: alloc::vec::Vec<Key> = b"a\x1b[A\x1bOPb\x7f\r\n\nc"
            .iter()
            .filter_map(|&b| k.feed(b))
            .collect();
        assert_eq!(
            keys,
            [
                Key::Char(b'a'),
                Key::Char(b'b'),
                Key::Backspace,
                Key::Enter,
                Key::Enter,
                Key::Char(b'c'),
            ]
        );
    }
}
