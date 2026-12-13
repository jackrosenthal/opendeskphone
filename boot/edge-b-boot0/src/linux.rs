//! The handoff to Linux: the command line and the ATAG list.

use core::fmt::{self, Write};

use odp_edge_b_boot::policy::{Mode, Slot};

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

/// What the kernel boots as.
pub enum Boot<'a> {
    Slot {
        slot: Slot,
        mode: Mode,
        bootcount: u32,
        rollback: Option<Slot>,
        /// `odp_args`.
        args: Option<&'a [u8]>,
    },
    Recovery,
    Xmodem,
}

/// A kernel command line, which fits the kernel's 1024 bytes with its NUL.
pub struct Cmdline {
    buf: [u8; 1023],
    len: usize,
}

impl Write for Cmdline {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.push(s.as_bytes()).then_some(()).ok_or(fmt::Error)
    }
}

impl Cmdline {
    /// The command line for `boot`; `odp_args` goes last, and only if the
    /// arguments fit.
    pub fn new(boot: &Boot, bootenv_ro: bool) -> Cmdline {
        let mut c = Cmdline {
            buf: [0; 1023],
            len: 0,
        };
        // Everything but `odp_args` fits in a few hundred bytes.
        let _ = c.write_fixed(boot, bootenv_ro);
        if let Boot::Slot {
            args: Some(args), ..
        } = boot
        {
            let len = c.len;
            if !(c.push(b" ") && c.push(args)) {
                c.len = len;
            }
        }
        c
    }

    fn write_fixed(&mut self, boot: &Boot, bootenv_ro: bool) -> fmt::Result {
        match boot {
            Boot::Slot {
                slot,
                mode,
                bootcount,
                ..
            } => {
                let name = slot.name();
                let volume = *slot as u8;
                write!(
                    self,
                    "ubi.mtd=ubi ubi.block=0,rootfs_{name} root=/dev/ubiblock0_{volume} \
                     rootfstype=squashfs ro rootwait panic=10 odp.slot={name} odp.boot={}",
                    mode.as_str()
                )?;
                if *mode == Mode::Trial {
                    write!(self, " odp.bootcount={bootcount}")?;
                }
            }
            Boot::Recovery => self.write_str("panic=10 odp.boot=recovery")?,
            Boot::Xmodem => self.write_str("panic=10 odp.boot=xmodem")?,
        }
        write!(
            self,
            " odp.loader={VERSION} odp.log={:#x},{:#x}",
            log::BASE,
            log::LEN
        )?;
        if let Boot::Slot {
            rollback: Some(slot),
            ..
        } = boot
        {
            write!(self, " odp.rollback={}", slot.name())?;
        }
        if bootenv_ro {
            self.write_str(" odp.bootenv=ro")?;
        }
        Ok(())
    }

    /// Appends all of `s`, or nothing when `s` does not fit.
    fn push(&mut self, s: &[u8]) -> bool {
        let Some(dst) = self.buf.get_mut(self.len..self.len + s.len()) else {
            return false;
        };
        dst.copy_from_slice(s);
        self.len += s.len();
        true
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }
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
