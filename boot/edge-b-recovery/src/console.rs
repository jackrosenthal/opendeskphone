//! The serial console, which the loader set up.

use core::fmt::{self, Write};

use odp_boot0::Hal;
use odp_smol_dvf99::{timer, uart, watchdog};

pub struct EdgeB;

impl Hal for EdgeB {
    fn ticks() -> u32 {
        timer::ticks()
    }

    fn ticks_per_ms() -> u32 {
        timer::ticks_per_ms()
    }

    fn feed_watchdog() {
        watchdog::feed();
    }

    fn putc(c: u8) {
        uart::UART1.putc(c);
    }

    fn try_getc() -> Option<u8> {
        uart::UART1.try_getc().map(|r| r.unwrap_or(0xff))
    }
}

impl Write for EdgeB {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        EdgeB::puts(s);
        Ok(())
    }
}

macro_rules! say {
    ($($arg:tt)*) => {{
        use core::fmt::Write;
        let _ = $crate::console::EdgeB.write_fmt(format_args!($($arg)*));
    }};
}
pub(crate) use say;

/// The messages of the crates that the updater shares.
struct Logger;

impl log::Log for Logger {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
    }

    fn log(&self, record: &log::Record<'_>) {
        say!("{}\n", record.args());
    }

    fn flush(&self) {}
}

/// # Safety
///
/// Call this before any message, from the only thread.
pub unsafe fn start_log() {
    // SAFETY: by the caller's promise.
    if unsafe { log::set_logger_racy(&Logger) }.is_ok() {
        // SAFETY: as above.
        unsafe { log::set_max_level_racy(log::LevelFilter::Info) };
    }
}
