//! The kernel in a bank, and the choice of the bank.

use alloc::string::ToString;
use core::fmt;
use core::ops::Range;

use odp_boot0::uimage::{self, HEADER_LEN, Header};
use odp_t5x_boot::Bank;

use crate::ubifs::{self, Ubifs};
use odp_boot_ubi::{self as ubi, Flash, Volume};

/// Where every kernel is loaded and started.
pub const ENTRY: u32 = 0x0200_8000;

/// The kernel's file in the root directory.
pub const KERNEL: &[u8] = b"uImage";

const BLOCK: u32 = 0x2_0000;
const BANK_BLOCKS: u32 = 0x378_0000 / BLOCK;

pub const fn blocks(bank: Bank) -> Range<u32> {
    let first = match bank {
        Bank::One => 0x38_0000 / BLOCK,
        Bank::Two => 0x47c_0000 / BLOCK,
    };
    first..first + BANK_BLOCKS
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    File(ubifs::Error),
    Image(uimage::Error),
    /// The image does not run at [`ENTRY`], or is compressed.
    Unsupported,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::File(e) => e.fmt(f),
            Error::Image(e) => e.fmt(f),
            Error::Unsupported => f.write_str("unsupported uImage"),
        }
    }
}

/// Checks the `uImage` at the start of `image`.
pub fn check(image: &[u8]) -> Result<Header, Error> {
    let (header, _) = uimage::parse(image).map_err(Error::Image)?;
    let expected = (ENTRY, ENTRY, uimage::ARCH_ARM, uimage::COMP_NONE);
    if (header.load, header.entry, header.arch, header.comp) != expected {
        return Err(Error::Unsupported);
    }
    Ok(header)
}

/// Whether the kernel is Open Desk Phone's, which feeds the SoC's watchdog.
/// Stock's never does.
pub fn feeds_watchdog(kernel: &Header) -> bool {
    kernel.name.starts_with(b"Open Desk Phone ")
}

/// Loads the `uImage` of `bank` to the start of `out`.
pub fn load(flash: &mut impl Flash, bank: Bank, out: &mut [u8]) -> Result<Header, Error> {
    let file = |e| Error::File(e);
    let volume =
        Volume::attach(flash, blocks(bank), b"rootfs").map_err(|e| file(ubifs::Error::Ubi(e)))?;
    let len = Ubifs::mount(flash, volume)
        .and_then(|mut fs| fs.read_file(KERNEL, out))
        .map_err(file)?;
    check(&out[..len.max(HEADER_LEN).min(out.len())])
}

/// The banks whose load crashed the loader, in a register that survives a
/// restart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Crashes(u32);

const MARKER: u32 = 0x4f44_5000;
/// The register's value from the jump to a kernel on: no crash.
pub const STARTED: u32 = MARKER | 1 << 4;

impl Crashes {
    pub fn from_register(value: u32) -> Crashes {
        Crashes(if value & !3 == MARKER { value & 3 } else { 0 })
    }

    pub fn to_register(self) -> u32 {
        MARKER | self.0
    }

    /// What the register holds while `bank` loads.
    pub fn with(self, bank: Bank) -> Crashes {
        Crashes(self.0 | 1 << bank as u32)
    }

    pub fn has(self, bank: Bank) -> bool {
        self.with(bank) == self
    }
}

/// No bank loads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NoBank {
    /// The flash did not answer, so the fault may be the loader's.
    pub silent: bool,
}

/// Loads the bank `selected`, or else the other one.  `mark` stores the
/// register's value, and `log` takes a line of text.
pub fn load_any<F: Flash>(
    flash: &mut F,
    selected: Bank,
    crashes: Crashes,
    out: &mut [u8],
    mut mark: impl FnMut(Crashes),
    mut log: impl FnMut(&str),
) -> Result<(Bank, Header), NoBank> {
    let mut silent = false;
    for bank in [selected, selected.other()] {
        log(bank.partition());
        if crashes.has(bank) {
            log("skipped after a crash");
            continue;
        }
        mark(crashes.with(bank));
        let result = load(flash, bank, out);
        mark(crashes);
        match result {
            Ok(header) => return Ok((bank, header)),
            Err(e) => {
                silent |= e == Error::File(ubifs::Error::Ubi(ubi::Error::Flash));
                log(&e.to_string());
            }
        }
    }
    Err(NoBank { silent })
}
