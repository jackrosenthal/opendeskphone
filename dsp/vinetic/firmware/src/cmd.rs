//! The host command that the ROM dispatcher hands to a handler.
//!
//! Derived from the mailbox code at ROM 0xA9B6 and the EOP dispatcher at
//! ROM 0xAB7E: a handler is called with `r0` at the command buffer, with
//! `ecfg` and `pacfg` 0, and returns no value.  The mailbox reloads its
//! registers after the call; for a read, the mailbox sends the two command
//! words and the data words back unless the handler set the error flag.

use crate::data::CMD_ERR_FLAGS;

#[repr(transparent)]
#[derive(Clone, Copy)]
pub struct Cmd(pub *mut u16);

impl Cmd {
    /// CMD1: bit 15 is the read flag; the low bits name the channel.
    pub unsafe fn cmd1(self) -> u16 {
        unsafe { *self.0 }
    }

    pub unsafe fn is_read(self) -> bool {
        unsafe { self.cmd1() & 0x8000 != 0 }
    }

    /// The channel field as the coder handlers take it.
    pub unsafe fn channel(self) -> usize {
        unsafe { (self.cmd1() & 3) as usize }
    }

    /// The number of data words, from the low byte of CMD2.
    pub unsafe fn len(self) -> u16 {
        unsafe { *self.0.add(1) & 0xff }
    }

    pub unsafe fn get(self, i: usize) -> u16 {
        unsafe { *self.0.add(2 + i) }
    }

    pub unsafe fn set(self, i: usize, w: u16) {
        unsafe { *self.0.add(2 + i) = w }
    }

    /// Whether a read asks for `words` words at most; a longer read is a
    /// command error, since the mailbox would send words of earlier
    /// commands for the rest.
    pub unsafe fn read_fits(self, words: u16) -> bool {
        unsafe {
            let fits = self.len() <= words;
            if !fits {
                command_error();
            }
            fits
        }
    }
}

pub unsafe fn command_error() {
    unsafe { *CMD_ERR_FLAGS |= 0x100 }
}

#[cfg(test)]
pub mod testing {
    use crate::mem::{at, host};

    /// Where the mailbox keeps the command.
    pub const BUF: u16 = 0xa000;

    /// Put a command into the buffer and run the handler.
    pub fn run(handler: unsafe extern "C" fn(*mut u16), cmd1: u16, len: u16, data: &[u16]) {
        host::poke(BUF, &[cmd1, 0x6000 | len]);
        host::poke(BUF + 2, data);
        unsafe { handler(at(BUF)) };
    }

    pub fn data(n: u16) -> Vec<u16> {
        host::peeks(BUF + 2, n)
    }

    pub fn failed() -> bool {
        host::peek(0x6af) & 0x100 != 0
    }

    pub const READ: u16 = 0x8600;
    pub const WRITE: u16 = 0x0600;
}
