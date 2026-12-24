//! The order of the steps, and the tries.

use alloc::ffi::CString;
use alloc::string::ToString;

use odp_boot_tftp::{Error as TftpError, Source, fetch};
use odp_boot0::Hal;
use smoltcp::phy::Device;
use ttftp::ErrorCode;

use crate::error::Error;
use crate::net::{Link, Net};
use crate::view::{Step, names};

const BLINK_MS: u32 = 500;
const RETRY_MS: u32 = 2000;
/// Long enough to read the message.
const BAD_FILE_MS: u32 = 10_000;

/// What a loader does for the recovery.
pub trait Phone {
    /// Shows the step, and the error of the last try.
    fn show(&mut self, step: Step<'_>, error: Option<&Error>);

    /// Switches a light, which blinks slowly without a server, flickers
    /// during a transfer, and stays on after a file that does not work.
    fn light(&mut self, on: bool);

    /// Checks the first packet of a file, and returns the length of the file
    /// if the packet tells the length.  `source` is the server's index.
    fn check_start(&self, source: usize, start: &[u8]) -> Result<Option<usize>, Error>;

    /// Checks the file, the first `len` bytes of `memory`, and installs the
    /// firmware.  Shows the steps from [`Step::Verifying`] on.
    fn install(&mut self, source: usize, memory: &mut [u8], len: usize) -> Result<(), Error>;
}

/// Fetches the first of `files` that a server has into `memory` and installs
/// the firmware, again and again until that works.  The `sources` take
/// turns.  Does not return after an error that another try would not fix.
pub fn run<H: Hal, D: Device, L: Link>(
    phone: &mut impl Phone,
    net: &mut Net<H, D, L>,
    sources: &[Source],
    files: &[&str],
    memory: &mut [u8],
) {
    let mut last = None;
    let mut index = 0;
    while let Some(source) = sources.get(index) {
        let next = match cfg!(feature = "several") {
            true => (index + 1) % sources.len(),
            false => index,
        };
        let server = source.server;
        let result = load(phone, net, (index, source), files, memory, last.as_ref());
        let error = match result {
            Ok(len) => match phone.install(index, memory, len) {
                Ok(()) => return,
                Err(e) => e,
            },
            Err(Failure::NoAnswer) => {
                // A server that is silent is only late, but a bad file stays
                // on the display.
                last = last.filter(|e: &Error| !e.is_servers());
                if next != index {
                    last = last.or(Some(Error::NoAnswer(server)));
                }
                index = next;
                continue;
            }
            Err(Failure::LinkChanged) => {
                last = last.filter(|e: &Error| !e.is_servers());
                continue;
            }
            Err(Failure::Other(e)) => e,
        };
        index = next;
        H::puts(&error.to_string());
        H::puts("\n");
        if error.is_final() {
            phone.show(Step::Stopped, Some(&error));
            loop {
                blink::<H>(phone, true);
            }
        }
        phone.show(Step::Waiting { server, files }, Some(&error));
        let ms = if error.is_servers() {
            RETRY_MS
        } else {
            BAD_FILE_MS
        };
        for _ in 0..ms / BLINK_MS {
            blink::<H>(phone, !error.is_servers());
        }
        last = Some(error);
    }
}

fn blink<H: Hal>(phone: &mut impl Phone, stays_on: bool) {
    phone.light(true);
    H::delay_ms(BLINK_MS / 2);
    phone.light(stays_on);
    H::delay_ms(BLINK_MS / 2);
}

enum Failure {
    NoAnswer,
    LinkChanged,
    Other(Error),
}

/// Returns the length of the file.
fn load<H: Hal, D: Device, L: Link>(
    phone: &mut impl Phone,
    net: &mut Net<H, D, L>,
    (index, source): (usize, &Source),
    files: &[&str],
    memory: &mut [u8],
    last: Option<&Error>,
) -> Result<usize, Failure> {
    let limit = memory.len();
    let count = if cfg!(feature = "several") {
        files.len()
    } else {
        1
    };
    for file in files.iter().take(count) {
        let waiting = match net.next_transfer(source) {
            true => Step::Waiting {
                server: source.server,
                files,
            },
            false => Step::NoLink,
        };
        phone.show(waiting, last);
        blink::<H>(phone, false);
        let name = CString::new(*file).unwrap_or_default();
        let (mut len, mut total, mut shown) = (0, None, None);
        let result = fetch(net, source.port, &name, |data| {
            if len == 0 {
                total = phone.check_start(index, data)?;
            }
            let got = total.unwrap_or(0).max(len + data.len());
            if got > limit {
                return Err(Error::TooLarge { limit, got });
            }
            memory[len..len + data.len()].copy_from_slice(data);
            len += data.len();
            phone.light(len >> 16 & 1 != 0);
            let step = Step::loading(file, len, total);
            if shown != Some(step) {
                shown = Some(step);
                phone.show(step, last);
            }
            Ok(())
        });
        return Err(match result {
            Ok(()) => return Ok(len),
            Err(TftpError::Server(ErrorCode::FileNotFound)) => continue,
            Err(TftpError::NoAnswer) if len == 0 => Failure::NoAnswer,
            Err(TftpError::Net(_)) if len == 0 => Failure::LinkChanged,
            Err(TftpError::NoAnswer | TftpError::Net(_)) => Failure::Other(Error::TftpTimeout),
            Err(TftpError::Sink(e)) => Failure::Other(e),
            Err(TftpError::Server(code)) => Failure::Other(Error::TftpError(code as u16)),
            Err(TftpError::BadPacket | TftpError::FileName) => Failure::Other(Error::BadPacket),
        });
    }
    Err(Failure::Other(Error::FileNotFound(names(files))))
}
