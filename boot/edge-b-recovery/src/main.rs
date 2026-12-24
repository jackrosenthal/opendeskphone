//! The recovery program of the Poly Edge B series' loader: fetches firmware
//! from a TFTP server, checks the firmware, and installs it.  The loader
//! starts the program as it starts a kernel.

#![no_std]
#![no_main]

extern crate alloc;

mod console;
mod display;
mod flash;
mod memory;
mod net;
mod start;
mod stock;
mod tags;

use alloc::format;
use alloc::string::ToString;
use alloc::vec::Vec;
use core::panic::PanicInfo;

use odp_boot_recovery::{self as shared, Error, Phone as _, Step, View};
use odp_boot_slot_install::{self as slot_install, Package};
use odp_boot_slots::cmdline::Cause;
use odp_boot_slots::download::{self, Download};
use odp_boot_tftp::Source;
use odp_boot0::Hal;
use odp_edge_b_boot::nand::Bootenv;
use odp_edge_b_boot::{image, store};
use odp_edge_b_stock::file;
use odp_smol_dvf99::gpio::{self, Pin};
use odp_smol_dvf99::watchdog::{self, Period};
use odp_smol_dvf99::{early, mmu, reset, uart};
use semver::Version;
use sha2::{Digest, Sha256};

use console::{EdgeB, say};
use display::Display;
use flash::Chip;
use net::Switch;

const VERSION: &str = env!("ODP_VERSION");
/// Lit when high.
const LED: Pin = Pin::new('B', 3);
/// For a phone without readable manufacturing data.
const MAC: [u8; 6] = [0x02, 0, 0, 0, 0, 1];
const DONE_MS: u32 = 2000;
/// Long enough to read the message.
const ERROR_MS: u32 = 10_000;
const NOTE: *mut u32 = memory::NOTE as *mut u32;
/// At [`NOTE`] while the display's setup runs.  A setup that hangs ends in a
/// reset by the watchdog, after which the display stays dark.
const DISPLAY_STARTS: u32 = u32::from_le_bytes(*b"DISP");

struct Recovery {
    model: &'static str,
    /// The loader's.
    version: Version,
    /// The package for a migration, from the first source.
    download: Option<Download>,
    display: Display,
    chip: Option<Chip>,
    /// Why no frame gets through.
    network: Option<Error>,
}

#[unsafe(no_mangle)]
extern "C" fn edge_b_recovery(tags: *const u32) -> ! {
    // SAFETY: the loader's list, which nobody has written over yet.
    let options = unsafe { tags::Options::read(tags) };
    // SAFETY: the first and only call.
    let memory = unsafe { memory::init() };
    // SAFETY: no message came before.
    unsafe { console::start_log() };
    early::init(|| say!("\nodp edge-b-recovery {VERSION}\n"));
    watchdog::start(Period::S100);

    let display = if display_hung() {
        say!("display: off, since the last setup hung\n");
        Display::none()
    } else {
        start_display()
    };
    let mut chip = Chip::open();
    let identity = chip.as_mut().and_then(Chip::identity);
    let code = identity.as_ref().map_or("", |i| i.code());
    let model = model(code);
    let download = match options.cause {
        // The variable is from a migration, maybe a cut one.
        Cause::Key => None,
        _ => chip.as_mut().and_then(find_download),
    };
    let mut recovery = Recovery {
        model: model.map_or("", |(name, _)| name),
        version: options.version,
        download,
        display,
        chip,
        network: None,
    };
    let Some((name, switch)) = model else {
        let error = match recovery.chip {
            Some(_) => Error::UnknownModel(code.to_string()),
            None => Error::FlashTimeout,
        };
        recovery.stop(error)
    };

    let mut sources: Vec<_> = recovery.download.iter().map(source).collect();
    sources.push(Source::default());
    recovery.finish_return(memory, options.cause);
    let (file, stock) = (format!("{name}.zip"), stock::file_name(name));
    let files = [file.as_str(), stock.as_str()];
    let waiting = Step::Waiting {
        server: sources[0].server,
        files: &files,
    };
    recovery.show(waiting, None);
    let (mut net, error) = net::set_up(switch, identity.map_or(MAC, |i| i.mac));
    if let Some(e) = &error {
        say!("{e}\n");
    }
    recovery.network = error;
    shared::run(&mut recovery, &mut net, &sources, &files, memory);
    net::stop();
    restart()
}

/// The model with the factory's `code`, and its switch.
fn model(code: &str) -> Option<(&'static str, Switch)> {
    match code {
        "MJ1" => Some(("B10", Switch::Rtl8304)),
        "MJ1P" => Some(("B20", Switch::Rtl8304)),
        "MJ1G" | "MJ2G" => Some(("B30", Switch::Rtl8363)),
        _ => None,
    }
}

fn find_download(chip: &mut Chip) -> Option<Download> {
    let env = store::load(&mut Bootenv(chip)).env?;
    Download::parse(env.get(download::VARIABLE)?)
}

fn source(download: &Download) -> Source {
    Source {
        phone: download.phone,
        prefix_len: download.prefix_len,
        gateway: download.gateway,
        server: *download.server.ip(),
        port: download.server.port(),
    }
}

/// Whether the last start of the program ended in the display's setup.
fn display_hung() -> bool {
    // SAFETY: the word is only for this.
    unsafe {
        let note = NOTE.read_volatile();
        NOTE.write_volatile(0);
        note == DISPLAY_STARTS
    }
}

fn start_display() -> Display {
    // SAFETY: as above.
    unsafe { NOTE.write_volatile(DISPLAY_STARTS) };
    let display = Display::new();
    // SAFETY: as above.
    unsafe { NOTE.write_volatile(0) };
    display
}

impl Recovery {
    /// Shows an error that no server can fix.
    fn stop(&mut self, error: Error) -> ! {
        say!("{error}\n");
        self.show(Step::Stopped, Some(&error));
        gpio::output(LED, true);
        loop {
            EdgeB::poll_watchdog();
        }
    }

    fn take_chip(&mut self) -> Result<Chip, Error> {
        let chip = self.chip.take().or_else(Chip::open);
        chip.ok_or(Error::FlashTimeout)
    }

    /// Goes on with a return to stock that lost power at the last step, or
    /// that the firmware left for the recovery.
    fn finish_return(&mut self, memory: &mut [u8], cause: Cause) {
        let Some(chip) = &mut self.chip else {
            return;
        };
        if stock::resume(chip) {
            self.show(Step::Restarting, None);
            restart()
        }
        let Some(staged) = slot_install::take_staged(chip, flash::LAYOUT.bootenv, cause) else {
            return;
        };
        self.show(Step::Verifying, None);
        let result = staged.and_then(|staged| {
            let mut chip = self.take_chip()?;
            let len = stock::read(&mut chip, &staged, memory);
            self.chip = Some(chip);
            self.return_to_stock(&memory[..len?], staged.other_model)
        });
        let Err(error) = result else { restart() };
        if error.is_final() {
            self.stop(error)
        }
        say!("{error}\n");
        if self.chip.as_mut().is_some_and(stock::has_slot) {
            self.show(Step::Restarting, Some(&error));
            EdgeB::delay_ms(ERROR_MS);
            restart()
        }
    }

    fn return_to_stock(&mut self, file: &[u8], other_model: bool) -> Result<(), Error> {
        let model = self.model;
        let mut chip = self.take_chip()?;
        let mut shown = None;
        let name = stock::file_name(model);
        let file = (name.as_str(), file);
        let result = stock::restore(&mut chip, model, file, other_model, &mut |percent| {
            if shown.replace(percent) != Some(percent) {
                self.show(Step::Installing { percent }, None);
            }
        });
        self.chip = Some(chip);
        result?;
        self.show(Step::Restarting, None);
        Ok(())
    }

    /// The package for a migration, if `source` is its server.
    fn expected(&self, source: usize) -> Option<&Download> {
        self.download.as_ref().filter(|_| source == 0)
    }
}

impl shared::Phone for Recovery {
    fn show(&mut self, step: Step<'_>, error: Option<&Error>) {
        EdgeB::poll_watchdog();
        self.display.show(&View {
            model: self.model,
            step,
            error: self.network.as_ref().or(error),
        });
    }

    fn light(&mut self, on: bool) {
        gpio::output(LED, on);
    }

    fn check_start(&self, source: usize, start: &[u8]) -> Result<Option<usize>, Error> {
        if !file::is_stock(start) {
            slot_install::check_start(start)?;
        }
        Ok(self.expected(source).map(|d| d.size as usize))
    }

    fn install(&mut self, source: usize, memory: &mut [u8], len: usize) -> Result<(), Error> {
        self.show(Step::Verifying, None);
        let file = &memory[..len];
        if let Some(download) = self.expected(source)
            && (len != download.size as usize || hash(file) != download.sha256)
        {
            return Err(Error::Checksum(format!("{}.zip", self.model)));
        }
        if file::is_stock(file) {
            return self.return_to_stock(file, false);
        }
        let phone = slot_install::Phone {
            model: self.model,
            variant: "",
            loader: self.version.clone(),
            ram: &image::RAM,
        };
        let package = Package::check(file, &phone, &mut EdgeB::poll_watchdog)?;

        let mut chip = self.take_chip()?;
        say!("installing {}\n", package.version);
        let mut shown = None;
        let result = slot_install::install(&mut chip, &package, &flash::LAYOUT, |percent| {
            if shown.replace(percent) != Some(percent) {
                self.show(Step::Installing { percent }, None);
            }
        });
        self.chip = Some(chip);
        let slot = result?;
        say!("installed in slot {}\n", slot.name());
        self.show(Step::Restarting, None);
        Ok(())
    }
}

fn hash(data: &[u8]) -> [u8; 32] {
    let mut hash = Sha256::new();
    for chunk in data.chunks(1 << 20) {
        hash.update(chunk);
        EdgeB::poll_watchdog();
    }
    hash.finalize().into()
}

fn restart() -> ! {
    gpio::output(LED, false);
    EdgeB::delay_ms(DONE_MS);
    reset()
}

fn reset() -> ! {
    uart::UART1.flush();
    // SAFETY: the program and the stack are mapped at their own addresses.
    unsafe { mmu::disable() };
    reset::reset()
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    say!("\n{info}\n");
    reset()
}
