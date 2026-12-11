//! The developer console on UART0 (J2), shared with the log output.

use core::convert::Infallible;

use embedded_io_async::{ErrorType, Read, Write};

use crate::chip;

pub struct Console;

impl ErrorType for Console {
    type Error = Infallible;
}

impl Read for Console {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, Infallible> {
        Ok(chip::uart::read(buf).await)
    }
}

impl Write for Console {
    async fn write(&mut self, buf: &[u8]) -> Result<usize, Infallible> {
        chip::uart::write(buf);
        Ok(buf.len())
    }

    async fn flush(&mut self) -> Result<(), Infallible> {
        Ok(())
    }
}
