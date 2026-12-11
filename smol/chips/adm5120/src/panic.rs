use core::fmt::Write;
use core::panic::PanicInfo;

use crate::{reset, uart};

/// Prints the panic on UART0 with polled output, then resets.  Call from
/// the binary's `#[panic_handler]`.
pub fn report(info: &PanicInfo) -> ! {
    let mut w = uart::PanicWriter::new();
    let _ = write!(w, "\n*** panic: {info}\n");
    w.flush();
    reset::reset()
}
