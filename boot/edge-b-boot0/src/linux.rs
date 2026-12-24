//! The handoff to Linux: the command line and the ATAG list.

pub use odp_boot_slots::cmdline::{Boot, Cause, Cmdline};

use crate::{VERSION, log};

/// Where the ATAG list goes: 256 bytes into SDRAM, below the address the
/// kernel decompresses to.
pub const ATAGS: usize = 0xC800_0100;

const BANK0: u32 = 0xC800_0000;
const BANK1: u32 = 0xCC00_0000;
const BANK_SIZE: u32 = 32 << 20;

const ATAG_NONE: u32 = 0;
const ATAG_CORE: u32 = 0x5441_0001;
const ATAG_MEM: u32 = 0x5441_0002;
const ATAG_CMDLINE: u32 = 0x5441_0009;

/// The Edge B's command line for `boot`.
pub fn cmdline(boot: &Boot, bootenv_ro: bool) -> Cmdline {
    Cmdline::new(boot, bootenv_ro, VERSION, (log::BASE, log::LEN), "")
}

struct Tags(*mut u32);

impl Tags {
    /// # Safety
    ///
    /// The list's SDRAM must be the loader's.
    unsafe fn put(&mut self, word: u32) {
        unsafe {
            self.0.write(word);
            self.0 = self.0.add(1);
        }
    }
}

/// Writes the ATAG list at [`ATAGS`]: the core, both SDRAM banks with bank
/// 0 ending at the RAM log, and `cmdline`.
pub fn write_atags(cmdline: &Cmdline) {
    let text = cmdline.as_bytes();
    // Room for the NUL.
    let words = text.len() / 4 + 1;
    let mut t = Tags(ATAGS as *mut u32);
    // SAFETY: SDRAM from ATAGS to the kernel's decompression address is
    // free once the kernel image is in place, and the list takes at most
    // 1.1 KiB.
    unsafe {
        for w in [5, ATAG_CORE, 0, 0, 0] {
            t.put(w);
        }
        for w in [4, ATAG_MEM, log::BASE as u32 - BANK0, BANK0] {
            t.put(w);
        }
        for w in [4, ATAG_MEM, BANK_SIZE, BANK1] {
            t.put(w);
        }
        t.put(2 + words as u32);
        t.put(ATAG_CMDLINE);
        for i in 0..words {
            let mut b = [0; 4];
            for (j, d) in b.iter_mut().enumerate() {
                *d = text.get(4 * i + j).copied().unwrap_or(0);
            }
            t.put(u32::from_le_bytes(b));
        }
        t.put(0);
        t.put(ATAG_NONE);
    }
}
