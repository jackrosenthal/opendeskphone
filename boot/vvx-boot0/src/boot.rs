//! The boot flow, from `vvx_main` to the kernel.

use core::arch::asm;
use core::fmt::{self, Write};
use core::ops::Range;
use core::panic::PanicInfo;
use core::sync::atomic::{AtomicBool, Ordering::Relaxed};

use odp_boot_slots::image::{self, HEADER_LEN, Header, Kind, uimage};
use odp_boot_slots::nand::{self as slots_nand, PAGE_LEN, PartFlash};
use odp_boot_slots::policy::{self, Mode, Target};
use odp_boot_slots::{Partition, store};
use odp_boot0::{Hal, held, window, xmodem};
use odp_smol_bcmring::gpio::{self, Pin};
use odp_smol_bcmring::keypad::{self, Key};
use odp_smol_bcmring::nand::{self, Geometry, Nand};
use odp_smol_bcmring::watchdog::{self, Period};
use odp_smol_bcmring::{chipc, cp15, cpu, early, timer, uart};
use odp_vvx_boot::bootblock::{self, Payload};
use odp_vvx_boot::layout::{BLOCK, Layout, PAGES_PER_BLOCK};
use odp_vvx_boot::ram::{self, RAM};
use odp_vvx_boot::stock;

use crate::linux::{self, Atags, Boot, Cause, Cmdline, StockLine};
use crate::{VERSION, log};

const BUFFER: Range<usize> = ram::BUFFER.start as usize..ram::BUFFER.end as usize;
const GEOMETRY: Geometry = Geometry {
    pages_per_block: PAGES_PER_BLOCK,
    blocks: LAYOUT.blocks,
};
const CTRL_C_MS: u32 = 250;
/// Two in a row, so that noise on an unattached RX pin rarely starts a
/// session.
const CTRL_C_COUNT: u32 = 2;
const XMODEM_START_MS: u32 = 60_000;
const WATCHDOG_PERIOD: Period = Period::from_secs(100);
const KEY_COLUMNS: core::ops::RangeInclusive<u8> = 2..=7;
const RECOVERY_HOLD_MS: u32 = 3000;
const PANIC_MAX: usize = 256;

/// Whether [`Vvx::feed_watchdog`] feeds: once the loader starts the
/// watchdog after the Ctrl-C window, or an XMODEM session finds the
/// watchdog running.
static WATCHDOG: AtomicBool = AtomicBool::new(false);
static PANICKED: AtomicBool = AtomicBool::new(false);

#[cfg(any(
    feature = "vvx300",
    feature = "vvx301",
    feature = "vvx310",
    feature = "vvx311",
    feature = "vvx400",
    feature = "vvx401",
    feature = "vvx410",
    feature = "vvx411",
    feature = "vvx250",
    feature = "vvx350",
    feature = "vvx450"
))]
mod model {
    use super::*;

    pub const LAYOUT: &Layout = &odp_vvx_boot::layout::NAND_256M;
    pub const STOCK: &stock::Layout = &stock::VVX400;
    /// The matrix of the VVX 300 and 400 families, which the VVX 250, 350,
    /// and 450 share.
    pub const KEY_ROWS: core::ops::RangeInclusive<u8> = 0..=6;
    /// The key for recovery.  Some boards of the VVX 250, 350, and 450 swap
    /// Speaker and Headset, so both keys count there.
    pub const SPEAKER: &[Key] = if cfg!(any(
        feature = "vvx250",
        feature = "vvx350",
        feature = "vvx450"
    )) {
        &[Key { row: 1, col: 6 }, Key { row: 1, col: 5 }]
    } else {
        &[Key { row: 1, col: 6 }]
    };
    /// The message waiting LED, lit when high.
    pub const LED: Pin = Pin::new(0);
}

#[cfg(any(feature = "vvx101", feature = "vvx150", feature = "vvx201"))]
mod model {
    use super::*;

    pub const LAYOUT: &Layout = &odp_vvx_boot::layout::NAND_128M;
    pub const STOCK: &stock::Layout = if cfg!(feature = "vvx101") {
        &stock::VVX101
    } else {
        &stock::VVX201
    };
    /// The VVX 101 and 201's rows, which the VVX 150's sixth row follows.
    pub const KEY_ROWS: core::ops::RangeInclusive<u8> = 0..=4;
    pub const SPEAKER: &[Key] = &[Key { row: 3, col: 3 }];
    pub const LED: Pin = Pin::new(0);
}

#[cfg(any(feature = "vvx500", feature = "vvx600"))]
mod model {
    use super::*;

    pub const LAYOUT: &Layout = &odp_vvx_boot::layout::NAND_256M;
    pub const STOCK: &stock::Layout = &stock::VVX400;
    pub const KEY_ROWS: core::ops::RangeInclusive<u8> = 0..=5;
    pub const SPEAKER: &[Key] = &[Key { row: 1, col: 5 }];
    pub const LED: Pin = Pin::new(16);
}

#[cfg(not(any(
    feature = "vvx300",
    feature = "vvx301",
    feature = "vvx310",
    feature = "vvx311",
    feature = "vvx400",
    feature = "vvx401",
    feature = "vvx410",
    feature = "vvx411",
    feature = "vvx101",
    feature = "vvx150",
    feature = "vvx201",
    feature = "vvx250",
    feature = "vvx350",
    feature = "vvx450",
    feature = "vvx500",
    feature = "vvx600"
)))]
compile_error!("build vvx-boot0 with the feature of one VVX model, such as vvx400");

use model::{KEY_ROWS, LAYOUT, LED, SPEAKER, STOCK};

/// The model's Linux machine number, which stock's kernel needs.
const MACHINE: u32 = if cfg!(feature = "vvx300") {
    2363
} else if cfg!(feature = "vvx400") {
    2364
} else if cfg!(feature = "vvx310") {
    2365
} else if cfg!(feature = "vvx410") {
    2366
} else if cfg!(feature = "vvx101") {
    2367
} else if cfg!(feature = "vvx201") {
    2368
} else if cfg!(feature = "vvx301") {
    2369
} else if cfg!(feature = "vvx401") {
    2370
} else if cfg!(feature = "vvx311") {
    2371
} else if cfg!(feature = "vvx411") {
    2372
} else if cfg!(feature = "vvx150") {
    2373
} else if cfg!(feature = "vvx250") {
    2374
} else if cfg!(feature = "vvx350") {
    2375
} else if cfg!(feature = "vvx450") {
    2376
} else if cfg!(feature = "vvx500") {
    2339
} else {
    2361
};
/// The machine number of ODP's kernels, which take a device tree.
const NO_MACHINE: u32 = !0;

struct Vvx;

impl Hal for Vvx {
    fn ticks() -> u32 {
        timer::ticks()
    }

    fn ticks_per_ms() -> u32 {
        timer::TICKS_PER_MS
    }

    fn feed_watchdog() {
        if WATCHDOG.load(Relaxed) {
            watchdog::feed();
        }
    }

    fn putc(c: u8) {
        uart::UART_A.putc(c);
        log::push(c);
    }

    /// A byte with a framing, parity, or break error reads as 0xFF, which
    /// breaks a run of Ctrl-C.
    fn try_getc() -> Option<u8> {
        uart::UART_A.try_getc().map(|r| r.unwrap_or(0xFF))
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
                Vvx::putc(b'\r');
            }
            Vvx::putc(b);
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

impl slots_nand::Nand for Chip {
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

fn bootenv(chip: &mut Chip) -> PartFlash<'_, Chip> {
    PartFlash {
        nand: chip,
        part: LAYOUT.bootenv,
    }
}

/// # Safety
///
/// No other reference to the buffer may be used afterward.
unsafe fn buffer() -> &'static mut [u8] {
    // SAFETY: DDR that only the loader uses.
    unsafe { core::slice::from_raw_parts_mut(BUFFER.start as *mut u8, BUFFER.len()) }
}

/// `r4` and `r5` are the registers at the loader's entry.
#[unsafe(no_mangle)]
extern "C" fn vvx_main(r4: u32, r5: u32) -> ! {
    log::init();
    early::init(|| say!("\nodp vvx-boot0 {VERSION}\n"));
    // SAFETY: the one buffer outside a panic.
    let buf = unsafe { buffer() };
    if !timer::check() {
        say!("timer stopped\n");
        fail(buf);
    }
    if window::<Vvx>(CTRL_C_MS, CTRL_C_COUNT) {
        xmodem(buf);
    }

    watchdog::start(WATCHDOG_PERIOD);
    WATCHDOG.store(true, Relaxed);
    let sticky = chipc::sticky();
    say!("sticky {:#010x}\n", sticky.0);
    if sticky.watchdog() {
        say!("reset by the watchdog\n");
    }
    if chipc::enable_pll2().is_err() {
        say!("PLL2 did not lock\n");
    }
    let asked = recovery_key();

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
    if [r4, r5] == ram::RAM_BOOT_MARK {
        say!("started by the RAM-boot module\n");
    } else if !asked && let Some((slot, kernel)) = stock_mode(&mut chip, buf) {
        start_stock(slot, &kernel, buf);
    }
    // Stock's watchdog driver reports the bit, so only ODP's boots clear
    // the bit.
    if sticky.watchdog() {
        chipc::clear_watchdog_reset();
    }
    if asked {
        recovery(&mut chip, buf, Cause::Key, false);
    }

    let mut loaded = store::load(&mut bootenv(&mut chip));
    let mut env = loaded.env.clone();
    if env.is_none() {
        say!("bootenv: no valid copy\n");
    }
    // Cleared by a failed save, after which the loader saves no more.
    let mut writable = true;
    if let Some((slot, cleared)) = env.as_ref().and_then(policy::standalone) {
        match store::save(&mut bootenv(&mut chip), &mut loaded, &cleared) {
            Ok(()) => {
                env = Some(cleared);
                let part = LAYOUT.kernel(slot);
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
        kernel = load(&mut chip, &LAYOUT.kernel(slot), buf, Kind::Kernel);
        kernel.is_some()
    });
    if d.save
        && writable
        && let Err(e) = store::save(&mut bootenv(&mut chip), &mut loaded, &d.env)
    {
        say!("bootenv: {e}\n");
        writable = false;
    }
    if d.mode == Mode::Trial && !writable {
        say!("trial not saved\n");
        d = policy::unsaved_trial(loaded.env.as_ref(), |slot| {
            kernel = load(&mut chip, &LAYOUT.kernel(slot), buf, Kind::Kernel);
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
            start_kernel(&h, buf, &linux::cmdline(&boot, !writable, LAYOUT.mtdparts))
        }
        _ => {
            let cause = match env.as_ref().is_some_and(policy::recovery_requested) {
                true => Cause::Request,
                false => Cause::NoSlot,
            };
            recovery(&mut chip, buf, cause, !writable)
        }
    }
}

/// The stock slot to boot, when a stock slot passes the stock check and
/// the loader's block holds an ODP loader, which shows that `BootL1`
/// started the loader.  The migration needs recovery while stock's kernel
/// is in slot 2: a RAM boot by the RAM-boot module skips stock mode, and
/// one by other means, such as JTAG, does when the block holds stock
/// U-Boot.
fn stock_mode(chip: &mut Chip, buf: &mut [u8]) -> Option<(stock::Slot, stock::Kernel)> {
    let block = bootblock::block(|b| chip.0.is_bad(b).unwrap_or(true))?;
    let part = Partition {
        name: "loader",
        offset: block * BLOCK,
        size: BLOCK,
    };
    let bytes = &mut buf[..BLOCK as usize];
    slots_nand::read(chip, &part, bytes).ok()?;
    let payload = bootblock::parse_element(bytes).ok()?.payload()?;
    if !matches!(bootblock::classify(payload), Payload::Odp(_)) {
        say!("started from RAM\n");
        return None;
    }
    stock::find(chip, STOCK, buf, |slot, e| {
        say!("stock slot {}: {e}\n", slot.number());
    })
}

/// Starts stock's kernel as Broadcom's U-Boot does, with the watchdog
/// stopped.
fn start_stock(slot: stock::Slot, k: &stock::Kernel, buf: &[u8]) -> ! {
    let image = &k.image;
    say!(
        "stock slot {}: {}\nstarting {:#x}\n",
        slot.number(),
        image.name().escape_ascii(),
        image.entry
    );
    let data = k.data(buf);
    // SAFETY: the stock check put the data at the layout's load address,
    // in DDR above the buffer, which the loader uses for nothing else.
    unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), image.load as *mut u8, data.len()) };
    let record = ram::START_TYPE as *mut u32;
    // SAFETY: ARAM, which only stock reads and writes.
    let words: [u32; 8] =
        core::array::from_fn(|i| unsafe { core::ptr::read_volatile(record.add(i)) });
    let start = linux::start_type(&words);
    for i in 0..linux::START_MAGIC.len() {
        // SAFETY: as above.
        unsafe { core::ptr::write_volatile(record.add(i), 0) };
    }
    Atags::stock(&StockLine::new(start)).write();
    handoff();
    watchdog::stop();
    // SAFETY: the MMU stays off, and the kernel and its tags are in DDR.
    unsafe { cpu::boot_linux(image.entry as usize, MACHINE, ram::ATAGS as usize) }
}

/// Whether the key for recovery stays held for [`RECOVERY_HOLD_MS`], with
/// the LED blinking meanwhile.
fn recovery_key() -> bool {
    gpio::init();
    keypad::init(KEY_COLUMNS, KEY_ROWS);
    let pressed = || SPEAKER.iter().any(|&k| keypad::pressed(k)).then_some(());
    held::<Vvx, _>(RECOVERY_HOLD_MS, pressed, |on| gpio::output(LED, on)).is_some()
}

/// Reads the image in `part` into `buf` and checks the image; returns the
/// header of an image of `kind`.
fn load(chip: &mut Chip, part: &Partition, buf: &mut [u8], kind: Kind) -> Option<Header> {
    match image::read(&RAM, chip, part, buf) {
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

/// Starts the first copy of the recovery program that checks.
fn recovery(chip: &mut Chip, buf: &mut [u8], cause: Cause, bootenv_ro: bool) -> ! {
    for part in LAYOUT.recovery_copies() {
        if let Some(h) = load(chip, &part, buf, Kind::Kernel) {
            let cmdline = linux::cmdline(&Boot::Recovery(cause), bootenv_ro, LAYOUT.mtdparts);
            start_kernel(&h, buf, &cmdline);
        }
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
    let len = match xmodem::receive::<Vvx>(buf, Some(XMODEM_START_MS)) {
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
    match image::kind(&RAM, &h) {
        Some(Kind::Kernel) => start_kernel(
            &h,
            buf,
            &linux::cmdline(&Boot::Xmodem, false, LAYOUT.mtdparts),
        ),
        Some(Kind::Standalone) => run(&h, buf),
        None => say!("unsupported image\n"),
    }
}

/// One last XMODEM session, then a reset.
fn fail(buf: &mut [u8]) -> ! {
    xmodem(buf);
    say!("resetting\n");
    uart::UART_A.flush();
    chipc::soft_reset()
}

/// Leaves the next stage the whole watchdog period and the console idle.
fn handoff() {
    Vvx::feed_watchdog();
    uart::UART_A.flush();
}

/// Starts the checked kernel image in `buf`.
fn start_kernel(h: &Header, buf: &[u8], cmdline: &Cmdline) -> ! {
    say!("starting {:#x}\n", h.entry);
    let data = &buf[HEADER_LEN..HEADER_LEN + h.size as usize];
    // SAFETY: image::kind put the data in kernel RAM, below the buffer, and
    // the loader uses no kernel RAM.
    unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), h.load as *mut u8, data.len()) };
    Atags::new(cmdline).write();
    handoff();
    // SAFETY: the MMU stays off, and the kernel and its tags are in DDR.
    unsafe { cpu::boot_linux(h.entry as usize, NO_MACHINE, ram::ATAGS as usize) }
}

/// Runs the checked standalone image in `buf`, whose data image::kind put
/// in the buffer.
fn run(h: &Header, buf: &mut [u8]) -> ! {
    say!("running {:#x}\n", h.entry);
    let len = h.size as usize;
    buf.copy_within(HEADER_LEN..HEADER_LEN + len, h.load as usize - BUFFER.start);
    handoff();
    cp15::clean_invalidate_all();
    // SAFETY: the program's code is in place, and the loader ends here.
    unsafe { asm!("bx {}", in(reg) h.entry, options(noreturn, nostack)) }
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    if PANICKED.load(Relaxed) {
        chipc::soft_reset();
    }
    PANICKED.store(true, Relaxed);
    let _ = write!(Console(PANIC_MAX), "\n{info}");
    say!("\n");
    // SAFETY: the code that panicked never runs again.
    fail(unsafe { buffer() })
}
