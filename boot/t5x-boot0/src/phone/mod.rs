//! The loader on the phone.

mod display;
mod flash;
mod mcu;
mod net;
mod program;
mod recovery;
mod soc;
mod start;
mod switch;

use alloc::boxed::Box;
use core::fmt::{self, Write};
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};

use embedded_alloc::LlffHeap;
use odp_boot0::uimage::HEADER_LEN;
use odp_boot0::{Hal, held};
use odp_t5x_boot::Bank;
use odp_t5x_boot::block::{self, ENV_LEN};
use odp_t5x_boot::mark::{self, Mark};

use crate::bank::{Crashes, ENTRY, NoBank, STARTED, feeds_watchdog, load_any};
use crate::linux;
use crate::model::{Family, Version};
use flash::Nand;
use soc::Led;
use start::DMA;

const LOADER: &str = concat!("odp-", env!("ODP_VERSION"));

struct OneThread;
critical_section::set_impl!(OneThread);

// SAFETY: the loader has one thread and never enables interrupts.
unsafe impl critical_section::Impl for OneThread {
    unsafe fn acquire() {}
    unsafe fn release((): ()) {}
}

#[global_allocator]
static HEAP: LlffHeap = LlffHeap::empty();
const HEAP_START: usize = 0x0070_0000;

/// Up to the frame buffer of stock's kernels.
const KERNEL_END: usize = 0x02e0_0000;
/// Where U-Boot puts the tags, in the RAM that Linux does not use.
const TAGS: usize = 0x0008_8000;

const ENV: usize = 0x28_0000;
const USERENV: usize = 0x30_0000;

const HOLD_MS: u32 = 3000;
const WATCHDOG_S: u8 = 100;
const FEED_S: u32 = 20;

struct Phone;

impl Hal for Phone {
    fn ticks() -> u32 {
        start::ticks()
    }

    fn ticks_per_ms() -> u32 {
        24_000
    }

    /// Feeds the microcontroller rarely, since a feed takes some
    /// milliseconds.
    fn feed_watchdog() {
        if RECOVERY.load(Relaxed) {
            soc::feed_watchdog();
        }
        static LAST: AtomicU32 = AtomicU32::new(0);
        if WATCHDOG.load(Relaxed)
            && Self::since(LAST.load(Relaxed)) > FEED_S * 1000 * Self::ticks_per_ms()
        {
            LAST.store(Self::ticks(), Relaxed);
            mcu::set_watchdog(WATCHDOG_S);
        }
    }

    fn putc(c: u8) {
        soc::putc(c);
    }

    fn try_getc() -> Option<u8> {
        None
    }
}

/// The microcontroller's watchdog runs.
static WATCHDOG: AtomicBool = AtomicBool::new(false);
/// Recovery waits for a server, longer than the SoC's watchdog.  Until then,
/// the loader never feeds that one, so that no loop is endless.
static RECOVERY: AtomicBool = AtomicBool::new(false);

struct Console;

impl Write for Console {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        Phone::puts(s);
        Ok(())
    }
}

macro_rules! say {
    ($($arg:tt)*) => {{
        let _ = core::fmt::Write::write_fmt(&mut $crate::phone::Console, format_args!($($arg)*));
    }};
}
use say;

/// Where a `uImage` goes, so that the kernel in it is at [`ENTRY`].
///
/// # Safety
///
/// No other reference to the memory may be used afterward.
unsafe fn kernel_memory() -> &'static mut [u8] {
    let start = ENTRY as usize - HEADER_LEN;
    // SAFETY: RAM that the loader uses for this alone.
    unsafe { core::slice::from_raw_parts_mut(start as *mut u8, KERNEL_END - start) }
}

extern "C" fn main() -> ! {
    soc::set_up_console();
    soc::set_up_uart();
    say!("\nodp t5x-boot0 {LOADER}\n");
    start::enable_mmu();
    // SAFETY: called once, with RAM for the heap alone.
    unsafe { HEAP.init(HEAP_START, DMA - HEAP_START) };

    // `None` without the guard, or without a U-Boot to go back to.
    let guarded = match Mark::from_register(soc::read(mark::REGISTER)) {
        Mark::Loader(n) => Some(n),
        _ => None,
    };
    let crashes = Crashes::from_register(soc::read(soc::CRASHES));
    // Until a bank loads, a crash is no bank's fault.
    let mark = |crashes: Crashes| soc::write(soc::CRASHES, crashes.to_register());
    mark(Crashes::from_register(0));

    mcu::set_up();
    let version = version();
    let model = version.unwrap_or_default().model();
    say!("{} {}\n", model.name, version.unwrap_or_default());
    if version.is_some() {
        mcu::set_watchdog(WATCHDOG_S);
        WATCHDOG.store(true, Relaxed);
        mcu::set_leds();
    }
    soc::reset_ethernet();
    soc::set_up(model.family);
    switch::release();

    let mut nand = Nand::open().map_err(|e| say!("flash: {e:?}\n")).ok();
    let mut factory = Box::new([0; ENV_LEN]);
    let mut environment = |offset, out: &mut [u8; ENV_LEN]| {
        nand.as_mut()
            .and_then(|nand| nand.environment(offset, out).ok())
            .unwrap_or(false)
    };
    let has_factory = environment(ENV, &mut factory);
    let mut user = Box::new([0; ENV_LEN]);
    let has_user = environment(USERENV, &mut user);
    say!("env {has_factory}, userenv {has_user}\n");
    let selected = match has_user {
        true => block::selected(&user),
        false => Bank::One,
    };
    let phone = linux::Phone {
        version: version.unwrap_or_default(),
        model,
        ram: linux::ram(soc::read(soc::RAM_SIZE)),
        factory: has_factory.then_some(&factory),
        loader: LOADER,
    };

    let key = model.family.speaker_key();
    let recovery = held::<Phone, _>(
        HOLD_MS,
        || key.filter(|&k| soc::is_pressed(k)).map(|_| ()),
        |on| Led::Speaker.set(model.family, on),
    );
    let bank = match (&mut nand, recovery) {
        (Some(nand), None) => load_any(
            nand,
            selected,
            crashes,
            // SAFETY: the recovery, the other user, runs only later.
            unsafe { kernel_memory() },
            mark,
            |line| say!("{line}\n"),
        ),
        (None, None) => Err(NoBank { silent: true }),
        (_, Some(())) => Err(NoBank { silent: false }),
    };
    if guarded.is_some() {
        match &bank {
            Ok((_, kernel)) if feeds_watchdog(kernel) => {}
            Ok((bank, _)) if *bank == selected => leave_to(Mark::UBoot),
            // U-Boot 2.6.0.9 tries the selected bank only, and stops.
            Ok(_) => leave_to(Mark::Alone),
            Err(NoBank { silent: true }) => leave_to(Mark::UBoot),
            Err(NoBank { silent: false }) => {}
        }
    }
    let Ok((bank, _)) = bank else {
        RECOVERY.store(true, Relaxed);
        recovery::run(phone.version, phone.mac(), nand, selected)
    };
    if model.family == Family::T54 {
        mcu::set_backlight();
    }

    let tags = linux::atags(&phone.cmdline(bank));
    for (i, word) in tags.iter().enumerate() {
        soc::write(TAGS + 4 * i, *word);
    }
    say!("starting the kernel\n");
    if version.is_some() {
        // Neither stock's kernel nor Open Desk Phone's stub feeds this one.
        mcu::set_watchdog(0);
    }
    // The next start tries both banks again.
    soc::write(soc::CRASHES, STARTED);
    if let Some(n) = guarded {
        soc::write(mark::REGISTER, Mark::Kernel(n).to_register());
    }
    // SAFETY: the memory holds a checked kernel, and no DMA runs.
    unsafe { start::kernel(ENTRY, TAGS as u32) }
}

fn version() -> Option<Version> {
    (0..5).find_map(|_| Version::parse(mcu::version()))
}

/// Restarts, and the guard then does as `mark` says, without the watchdog.
fn leave_to(mark: Mark) -> ! {
    say!("restarting for {mark:?}\n");
    soc::write(mark::REGISTER, mark.to_register());
    reset()
}

/// Exceptions, on a new stack.
extern "C" fn fault() -> ! {
    say!("exception\n");
    reset()
}

fn reset() -> ! {
    // Long enough for the console.
    Phone::delay_ms(100);
    start::system_reset();
    // Without BL31's help, the watchdog of the microcontroller is left.
    loop {
        core::hint::spin_loop();
    }
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    say!("{}\n", info.message());
    reset()
}
