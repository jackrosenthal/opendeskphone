//! The Poly Edge B series' loader.  The stock preloader starts the loader
//! from NAND block 0; the loader boots a kernel slot by the A/B state in
//! `bootenv`, the recovery kernel, or an image received by XMODEM.

#![no_std]
#![no_main]

mod linux;
mod log;
mod start;

use core::arch::asm;
use core::fmt::{self, Write};
use core::ops::Range;
use core::panic::PanicInfo;
use core::sync::atomic::{AtomicBool, Ordering::Relaxed};

use odp_boot0::uimage::{self, HEADER_LEN, Header};
use odp_boot0::{Hal, window, xmodem};
use odp_edge_b_boot::image::{self, Kind};
use odp_edge_b_boot::layout::{BLOCK, FLASH_SIZE, PAGE, Partition, RECOVERY};
use odp_edge_b_boot::nand::{self as edge_b_nand, Bootenv, PAGE_LEN};
use odp_edge_b_boot::policy::{self, Mode, SlotPartition, Target};
use odp_edge_b_boot::store;
use odp_smol_dvf99::cmu::{self, PRELOADER_HCLK};
use odp_smol_dvf99::gpio::{self, Pin};
use odp_smol_dvf99::keypad::{self, Key};
use odp_smol_dvf99::nand::{self, Geometry, Nand};
use odp_smol_dvf99::watchdog::{self, Period};
use odp_smol_dvf99::{cp15, cpu, early, reset, timer, uart};

use linux::{Boot, Cmdline};

const VERSION: &str = env!("ODP_VERSION");

/// XMODEM receives here, and NAND reads land here.
const BUFFER: Range<usize> = image::BUFFER.start as usize..image::BUFFER.end as usize;
const GEOMETRY: Geometry = Geometry {
    pages_per_block: BLOCK / PAGE,
    blocks: FLASH_SIZE / BLOCK,
};
const CTRL_C_MS: u32 = 250;
/// Two in a row, so that noise on an unattached RX pin rarely starts a
/// session.
const CTRL_C_COUNT: u32 = 2;
const XMODEM_START_MS: u32 = 60_000;
/// Select and Page.
const RECOVERY_KEYS: [Key; 2] = [Key { row: 1, col: 0 }, Key { row: 7, col: 5 }];
const RECOVERY_HOLD_MS: u32 = 3000;
const BLINK_MS: u32 = 250;
/// The B3 LED, lit when high.
const LED: Pin = Pin::new('B', 3);
const PANIC_MAX: usize = 256;

/// Whether [`EdgeB::feed_watchdog`] feeds: once the loader starts the
/// watchdog after the Ctrl-C window, or an XMODEM session finds the
/// watchdog running.
static WATCHDOG: AtomicBool = AtomicBool::new(false);
static PANICKED: AtomicBool = AtomicBool::new(false);

struct EdgeB;

impl Hal for EdgeB {
    fn ticks() -> u32 {
        timer::ticks()
    }

    fn ticks_per_ms() -> u32 {
        timer::ticks_per_ms()
    }

    fn feed_watchdog() {
        if WATCHDOG.load(Relaxed) {
            watchdog::feed();
        }
    }

    fn putc(c: u8) {
        uart::UART1.putc(c);
        log::push(c);
    }

    /// A byte with a parity or framing error reads as 0xFF, which breaks a
    /// run of Ctrl-C.
    fn try_getc() -> Option<u8> {
        uart::UART1.try_getc().map(|r| r.unwrap_or(0xFF))
    }
}

/// The console, with `\n` as `\r\n`, for at most `.0` more bytes.
struct Console(usize);

impl Write for Console {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for b in s.bytes() {
            if self.0 == 0 {
                return Err(fmt::Error);
            }
            self.0 -= 1;
            if b == b'\n' {
                EdgeB::putc(b'\r');
            }
            EdgeB::putc(b);
        }
        Ok(())
    }
}

macro_rules! say {
    ($($arg:tt)*) => {{
        let _ = Console(usize::MAX).write_fmt(format_args!($($arg)*));
    }};
}

struct Chip(Nand);

impl edge_b_nand::Nand for Chip {
    type Error = nand::Error;

    fn is_bad(&mut self, block: u32) -> Result<bool, nand::Error> {
        self.0.is_bad(block)
    }

    fn read_page(&mut self, page: u32, buf: &mut [u8; PAGE_LEN]) -> Result<(), nand::Error> {
        self.0.read_page(page, buf, None).map(|_| ())
    }

    fn program_page(&mut self, page: u32, data: &[u8; PAGE_LEN]) -> Result<(), nand::Error> {
        self.0.program_page(page, data, None)
    }

    fn erase_block(&mut self, block: u32) -> Result<(), nand::Error> {
        self.0.erase_block(block)
    }
}

/// # Safety
///
/// No other reference to the buffer may be used afterward.
unsafe fn buffer() -> &'static mut [u8] {
    // SAFETY: SDRAM bank 1, which only the loader uses.
    unsafe { core::slice::from_raw_parts_mut(BUFFER.start as *mut u8, BUFFER.len()) }
}

#[unsafe(no_mangle)]
extern "C" fn edge_b_main() -> ! {
    log::init();
    early::init(|| say!("\nodp edge-b-boot0 {VERSION}\n"));
    // SAFETY: the one buffer outside a panic.
    let buf = unsafe { buffer() };
    if !timer::check() {
        say!("timer stopped\n");
        fail(buf);
    }
    if window::<EdgeB>(CTRL_C_MS, CTRL_C_COUNT) {
        xmodem(buf);
    }

    WATCHDOG.store(watchdog::start(Period::S100), Relaxed);
    if !WATCHDOG.load(Relaxed) {
        say!("watchdog did not start\n");
    }
    say!("hclk {PRELOADER_HCLK} Hz, decoded {} Hz\n", cmu::hclk());
    cmu::program_pll2();
    let keys = recovery_keys();

    let mut chip = match Nand::init() {
        Ok(nand) if nand.geometry() == GEOMETRY => Chip(nand),
        Ok(nand) => {
            say!("NAND: unexpected geometry {:?}\n", nand.geometry());
            fail(buf)
        }
        Err(e) => {
            say!("NAND: {e:?}\n");
            fail(buf)
        }
    };
    if keys {
        recovery(&mut chip, buf, false);
    }

    let mut loaded = store::load(&mut Bootenv(&mut chip));
    let mut env = loaded.env.clone();
    if env.is_none() {
        say!("bootenv: no valid copy\n");
    }
    // Cleared by a failed save, after which the loader saves no more.
    let mut writable = true;
    if let Some((part, cleared)) = env.as_ref().and_then(policy::standalone) {
        match store::save(&mut Bootenv(&mut chip), &mut loaded, &cleared) {
            Ok(()) => {
                env = Some(cleared);
                if let Some(h) = load(&mut chip, &part, buf, Kind::Standalone) {
                    run(&h, buf);
                }
            }
            Err(e) => {
                say!("bootenv: {e}\n");
                writable = false;
            }
        }
    }

    let mut kernel = None;
    let mut d = policy::decide(env.as_ref(), |slot| {
        kernel = load(&mut chip, &slot.partition(), buf, Kind::Kernel);
        kernel.is_some()
    });
    if d.save
        && writable
        && let Err(e) = store::save(&mut Bootenv(&mut chip), &mut loaded, &d.env)
    {
        say!("bootenv: {e}\n");
        writable = false;
    }
    if d.mode == Mode::Trial && !writable {
        say!("trial not saved\n");
        d = policy::unsaved_trial(loaded.env.as_ref(), |slot| {
            kernel = load(&mut chip, &slot.partition(), buf, Kind::Kernel);
            kernel.is_some()
        });
    }
    match (d.target, kernel) {
        (Target::Slot(slot), Some(h)) => {
            say!("slot {}, {}\n", slot.name(), d.mode.as_str());
            let boot = Boot::Slot {
                slot,
                mode: d.mode,
                bootcount: d.bootcount,
                rollback: d.rollback,
                args: d.env.get("odp_args"),
            };
            start_kernel(&h, buf, &linux::cmdline(&boot, !writable))
        }
        _ => recovery(&mut chip, buf, !writable),
    }
}

/// Whether the recovery keys stay held for [`RECOVERY_HOLD_MS`], with the
/// LED blinking meanwhile.
fn recovery_keys() -> bool {
    keypad::init();
    let held = || RECOVERY_KEYS.iter().all(|&k| keypad::pressed(k));
    if !held() {
        return false;
    }
    say!("recovery keys held\n");
    let ms = EdgeB::ticks_per_ms();
    let start = EdgeB::ticks();
    gpio::output(LED, true);
    while EdgeB::since(start) < RECOVERY_HOLD_MS * ms {
        EdgeB::poll_watchdog();
        gpio::set(LED, EdgeB::since(start) / (BLINK_MS * ms) % 2 == 0);
        if !held() {
            gpio::set(LED, false);
            say!("recovery keys released\n");
            return false;
        }
    }
    gpio::set(LED, false);
    true
}

/// Reads the image in `part` into `buf` and checks the image; returns the
/// header of an image of `kind`.
fn load(chip: &mut Chip, part: &Partition, buf: &mut [u8], kind: Kind) -> Option<Header> {
    match image::read(chip, part, buf) {
        Ok((h, k)) if k == kind => {
            say!("{}: {}\n", part.name, h.name().escape_ascii());
            Some(h)
        }
        Ok(_) => {
            say!("{}: unexpected image type\n", part.name);
            None
        }
        Err(e) => {
            say!("{}: {e}\n", part.name);
            None
        }
    }
}

fn recovery(chip: &mut Chip, buf: &mut [u8], bootenv_ro: bool) -> ! {
    if let Some(h) = load(chip, &RECOVERY, buf, Kind::Kernel) {
        start_kernel(&h, buf, &linux::cmdline(&Boot::Recovery, bootenv_ro));
    }
    fail(buf)
}

/// One XMODEM session: starts a kernel or standalone image received, or
/// returns.
fn xmodem(buf: &mut [u8]) {
    say!("send a kernel or standalone uImage by XMODEM\n");
    // A watchdog that an earlier stage left running would reset the phone
    // during a transfer.  The read follows the prompt so that the path from
    // the Ctrl-C bytes to the prompt touches only the console and the timer.
    WATCHDOG.store(watchdog::running(), Relaxed);
    let len = match xmodem::receive::<EdgeB>(buf, Some(XMODEM_START_MS)) {
        Ok(len) => len,
        Err(e) => {
            say!("XMODEM: {e:?}\n");
            return;
        }
    };
    let h = match uimage::parse(&buf[..len]) {
        Ok((h, _)) => h,
        Err(e) => {
            say!("{e}\n");
            return;
        }
    };
    match image::kind(&h) {
        Some(Kind::Kernel) => start_kernel(&h, buf, &linux::cmdline(&Boot::Xmodem, false)),
        Some(Kind::Standalone) => run(&h, buf),
        None => say!("unsupported image\n"),
    }
}

/// One last XMODEM session, then a reset.
fn fail(buf: &mut [u8]) -> ! {
    xmodem(buf);
    say!("resetting\n");
    uart::UART1.flush();
    reset::reset()
}

/// Leaves the next stage the whole watchdog period and the console idle.
fn handoff() {
    EdgeB::feed_watchdog();
    uart::UART1.flush();
}

/// Starts the checked kernel image in `buf`.
fn start_kernel(h: &Header, buf: &[u8], cmdline: &Cmdline) -> ! {
    say!("starting {:#x}\n", h.entry);
    let data = &buf[HEADER_LEN..HEADER_LEN + h.size as usize];
    // SAFETY: image::kind put the data in kernel RAM, below the buffer, and
    // the loader uses no kernel RAM.
    unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), h.load as *mut u8, data.len()) };
    linux::write_atags(cmdline);
    handoff();
    // SAFETY: the MMU stays off, and the kernel and its tags are in SDRAM.
    unsafe { cpu::boot_linux(h.entry as usize, linux::ATAGS) }
}

/// Runs the checked standalone image in `buf`, whose data image::kind put
/// in the buffer.
fn run(h: &Header, buf: &mut [u8]) -> ! {
    say!("running {:#x}\n", h.entry);
    let len = h.size as usize;
    buf.copy_within(HEADER_LEN..HEADER_LEN + len, h.load as usize - BUFFER.start);
    handoff();
    cp15::invalidate_caches();
    // SAFETY: the program's code is in place, and the loader ends here.
    unsafe { asm!("bx {}", in(reg) h.entry, options(noreturn, nostack)) }
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    if PANICKED.load(Relaxed) {
        reset::reset();
    }
    PANICKED.store(true, Relaxed);
    let _ = write!(Console(PANIC_MAX), "\n{info}");
    say!("\n");
    // SAFETY: the code that panicked never runs again.
    fail(unsafe { buffer() })
}
