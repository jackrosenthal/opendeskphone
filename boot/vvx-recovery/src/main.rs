//! The recovery program of the Polycom VVX series' loader: fetches firmware
//! from a TFTP server, checks the firmware, and installs it.  The loader
//! starts the program as it starts a kernel.

#![no_std]
#![no_main]

extern crate alloc;

mod console;
mod display;
mod flash;
mod install;
mod memory;
mod model;
mod net;
mod start;
mod tags;

use alloc::vec::Vec;
use core::mem::MaybeUninit;
use core::panic::PanicInfo;

use odp_boot_recovery::{self as shared, Error, Net, Phone as _, Step, View};
use odp_boot_slot_install as slot_install;
use odp_boot_slots::cmdline::Cause;
use odp_boot_slots::download::{self, Download};
use odp_boot_slots::staged::Staged;
use odp_boot_tftp::Source;
use odp_boot0::Hal;
use odp_smol_bcmring::switch::Switch;
use odp_smol_bcmring::watchdog::{self, Period};
use odp_smol_bcmring::{chipc, gpio, mmu, uart};
use odp_vvx_boot::hwdesc::{self, Board, HwDesc};
use odp_vvx_boot::stock::HEADER_MAX;
use odp_vvx_stock as stock;

use console::{Vvx, say};
use display::Display;
use flash::Chip;
use install::Origin;
use model::{self as models, MODEL, Panel};
use net::Jack;

const VERSION: &str = env!("ODP_VERSION");
const WATCHDOG_PERIOD: Period = Period::from_secs(100);
/// For a phone without a readable hardware descriptor.
const MAC: [u8; 6] = [0x02, 0, 0, 0, 0, 1];
const DONE_MS: u32 = 2000;
const ERROR_MS: u32 = 10_000;
const NOTE: *mut u32 = memory::NOTE as *mut u32;
/// At [`NOTE`] while the display's setup runs.  A setup that hangs ends in a
/// reset by the watchdog, after which the display stays dark.
const DISPLAY_STARTS: u32 = u32::from_le_bytes(*b"DISP");

struct Recovery {
    display: Display,
    chip: Option<Chip>,
    desc: Option<HwDesc>,
    /// What the first source has, in a migration.
    download: Option<Download>,
}

#[unsafe(no_mangle)]
extern "C" fn vvx_recovery(tags: *const u32) -> ! {
    // SAFETY: the loader's list, in DDR that this program leaves alone.
    let cmdline = unsafe { tags::cmdline(tags) };
    // SAFETY: the first and only call.
    let memory = unsafe { memory::init() };

    let hung = display_hung();
    watchdog::start(WATCHDOG_PERIOD);
    say!("\nodp vvx-recovery {VERSION} for the {}\n", MODEL.name);

    let mut chip = Chip::new(memory.scratch)
        .inspect_err(|e| say!("NAND: {e:?}\n"))
        .ok();
    let desc = chip.as_mut().and_then(Chip::hwdesc);
    if desc.is_none() {
        say!("no hardware descriptor\n");
    }
    let display = if hung {
        say!("display: off, since the last setup hung\n");
        Display::none()
    } else {
        start_display(panel(board(desc.as_ref()).as_ref()), memory.frame)
    };

    let mac = desc.as_ref().map_or(MAC, |d| d.mac);
    let cause = Cause::parse(cmdline);
    let download = match &mut chip {
        Some(chip) if cause != Cause::Key => {
            chip.env().get(download::VARIABLE).and_then(Download::parse)
        }
        _ => None,
    };
    let mut sources = Vec::new();
    sources.extend(download.as_ref().map(source));
    sources.push(Source::default());
    let mut recovery = Recovery {
        display,
        chip,
        desc,
        download,
    };
    recovery.return_staged(memory.file, cause);
    let waiting = Step::Waiting {
        server: sources[0].server,
        files: &MODEL.files,
    };
    recovery.show(waiting, None);

    // SAFETY: the memory is not cached and only for the switch.
    let switch = unsafe { Switch::start(memory.dma, MODEL.gigabit) }
        .inspect_err(|e| say!("switch: {e:?}\n"))
        .ok();
    let jack = Jack::new(switch);
    let mut net = Net::<Vvx, _, _>::new(jack.clone(), jack.clone(), mac);
    shared::run(&mut recovery, &mut net, &sources, &MODEL.files, memory.file);
    jack.stop();
    gpio::output(MODEL.led, false);
    Vvx::delay_ms(DONE_MS);
    drop(recovery);
    reset()
}

fn board(desc: Option<&HwDesc>) -> Option<Board> {
    desc.and_then(|d| hwdesc::board(&d.part, &d.revision))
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
    unsafe { NOTE.replace(0) == DISPLAY_STARTS }
}

fn start_display(panel: Panel, frame: &'static mut [MaybeUninit<u16>]) -> Display {
    // SAFETY: as above.
    unsafe { NOTE.write_volatile(DISPLAY_STARTS) };
    let display = Display::new(panel, frame);
    // SAFETY: as above.
    unsafe { NOTE.write_volatile(0) };
    display
}

/// Some VVX 500 phones have another panel.
fn panel(board: Option<&Board>) -> Panel {
    match board {
        Some(board) if board.variant == hwdesc::FX03056 => Panel::Fx03056(models::Board::Vvx500),
        _ => MODEL.panel,
    }
}

impl shared::Phone for Recovery {
    fn show(&mut self, step: Step<'_>, error: Option<&Error>) {
        self.display.show(&view(step, error));
    }

    fn light(&mut self, on: bool) {
        gpio::output(MODEL.led, on);
        self.display.refresh();
    }

    fn check_start(&self, source: usize, start: &[u8]) -> Result<Option<usize>, Error> {
        let len = match stock::is_stock_file(start) {
            true => stock::len(start),
            false => {
                slot_install::check_start(start)?;
                None
            }
        };
        Ok(self.wanted(source).map(|d| d.size as usize).or(len))
    }

    fn install(&mut self, source: usize, memory: &mut [u8], len: usize) -> Result<(), Error> {
        self.show(Step::Verifying, None);
        let file = &memory[..len];
        if let Some(wanted) = self.wanted(source) {
            install::check_hash(file, wanted.size, &wanted.sha256)?;
        }
        self.write(file, Origin::Tftp)?;
        self.show(Step::Restarting, None);
        Ok(())
    }
}

impl Recovery {
    fn write(&mut self, file: &[u8], origin: Origin) -> Result<(), Error> {
        let Recovery {
            display,
            chip,
            desc,
            ..
        } = self;
        let chip = chip.as_mut().ok_or(Error::FlashTimeout)?;
        let mut shown = None;
        let progress = |percent| {
            if shown.replace(percent) != Some(percent) {
                display.show(&view(Step::Installing { percent }, None));
            }
        };
        match stock::is_stock_file(&file[..file.len().min(HEADER_MAX)]) {
            true => install::stock(chip, desc.as_ref(), file, origin, progress),
            false => install::package(chip, board(desc.as_ref()).as_ref(), file, progress),
        }
    }

    /// Returns the phone to stock if a slot holds a stock firmware file for
    /// that, and restarts.  Otherwise, or after an error, the servers are
    /// next.
    fn return_staged(&mut self, memory: &mut [u8], cause: Cause) {
        let Some(chip) = &mut self.chip else {
            return;
        };
        let bootenv = MODEL.layout.bootenv;
        let Some(staged) = slot_install::take_staged(chip, bootenv, cause) else {
            return;
        };
        self.show(Step::Verifying, None);
        let result = staged.and_then(|staged| self.staged(&staged, memory));
        match result {
            Ok(()) => {
                self.show(Step::Restarting, None);
                Vvx::delay_ms(DONE_MS);
                reset()
            }
            Err(e) => {
                say!("{e}\n");
                self.show(Step::Verifying, Some(&e));
                Vvx::delay_ms(ERROR_MS);
            }
        }
    }

    fn staged(&mut self, staged: &Staged, memory: &mut [u8]) -> Result<(), Error> {
        let chip = self.chip.as_mut().ok_or(Error::FlashTimeout)?;
        let file = install::read_staged(chip, staged, memory)?;
        let other_model = staged.other_model;
        self.write(file, Origin::Staged { other_model })
    }

    fn wanted(&self, source: usize) -> Option<&Download> {
        self.download.as_ref().filter(|_| source == 0)
    }
}

fn view<'a>(step: Step<'a>, error: Option<&'a Error>) -> View<'a> {
    View {
        model: MODEL.name,
        step,
        error,
    }
}

fn reset() -> ! {
    mmu::disable();
    uart::UART_A.flush();
    chipc::soft_reset()
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    say!("\n{info}\n");
    reset()
}
