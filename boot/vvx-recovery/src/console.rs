//! The serial console, which the loader set up.

use core::fmt::{self, Write};

use odp_boot0::Hal;
use odp_smol_bcmring::{timer, uart, watchdog};

pub struct Vvx;

impl Hal for Vvx {
    fn ticks() -> u32 {
        timer::ticks()
    }

    fn ticks_per_ms() -> u32 {
        timer::TICKS_PER_MS
    }

    fn feed_watchdog() {
        watchdog::feed();
    }

    fn putc(c: u8) {
        uart::UART_A.putc(c);
    }

    fn try_getc() -> Option<u8> {
        uart::UART_A.try_getc().map(|r| r.unwrap_or(0xff))
    }
}

impl Write for Vvx {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        Vvx::puts(s);
        Ok(())
    }
}

macro_rules! say {
    ($($arg:tt)*) => {{
        use core::fmt::Write;
        let _ = $crate::console::Vvx.write_fmt(format_args!($($arg)*));
    }};
}
pub(crate) use say;
