//! The handoff to Linux: the command line and the ATAG list, for ODP's
//! kernels and for stock's.

use core::fmt::Write;
use core::ops::Range;

pub use odp_boot_slots::cmdline::{Boot, Cause, Cmdline};
use odp_vvx_boot::ram::{LINUX_RAM, LOG, LOG_LEN};

use crate::VERSION;

const ATAG_NONE: u32 = 0;
const ATAG_CORE: u32 = 0x5441_0001;
const ATAG_MEM: u32 = 0x5441_0002;
const ATAG_CMDLINE: u32 = 0x5441_0009;
const ATAG_REVISION: u32 = 0x5441_0007;

/// The core, the memory, the longest command line with its NUL, the
/// revision, and the end.
const ATAG_WORDS: usize = 5 + 4 + 2 + 1024 / 4 + 3 + 2;

/// Stock's RAM, as Broadcom's U-Boot gives the RAM: from the end of the low
/// 2 MiB to the end of DDR.
const STOCK_RAM: Range<u32> = 0x0020_0000..0x1000_0000;
/// Broadcom U-Boot's board revision.
const STOCK_REVISION: u32 = 0x11107;

/// The words at [`odp_vvx_boot::ram::START_TYPE`] that mark the start
/// type in the record's last word.
pub const START_MAGIC: [u32; 6] = [
    0xaaaa_aaaa,
    0x5555_5555,
    0xadde_dfee,
    0xdead_beef,
    0xdefa_ceca,
    0xbadd_ecaf,
];
/// The start type of a power-on start.
const POWER_ON: u32 = 2;

/// The start type in the record at [`odp_vvx_boot::ram::START_TYPE`], or a
/// power-on start without the magic words.
pub fn start_type(record: &[u32; 8]) -> u32 {
    match record[..6] == START_MAGIC {
        true => record[7],
        false => POWER_ON,
    }
}

const STOCK_PREFIX: &[u8] = b"console=0 bootmemheap startType=0x";

/// Stock's command line: the start type, as 8 hex digits, and the keys
/// stock's kernel needs.
pub struct StockLine([u8; STOCK_PREFIX.len() + 8]);

impl StockLine {
    pub fn new(start_type: u32) -> StockLine {
        let mut b = [0; STOCK_PREFIX.len() + 8];
        b[..STOCK_PREFIX.len()].copy_from_slice(STOCK_PREFIX);
        for (i, d) in b[STOCK_PREFIX.len()..].iter_mut().enumerate() {
            *d = b"0123456789abcdef"[(start_type >> (28 - 4 * i)) as usize & 0xf];
        }
        StockLine(b)
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

/// The VVX's command line for `boot`, with the layout's `mtdparts=`.
/// Recovery and XMODEM kernels write their messages to UART A from the
/// start.
pub fn cmdline(boot: &Boot, bootenv_ro: bool, mtdparts: &str) -> Cmdline {
    let mut c = Cmdline::new(
        boot,
        bootenv_ro,
        VERSION,
        (LOG as usize, LOG_LEN as usize),
        mtdparts,
    );
    if !matches!(boot, Boot::Slot { .. }) {
        // The line stays far below the limit without `odp_args`.
        let _ = c.write_str(" amba_pl011.console_output=1");
    }
    c
}

pub struct Atags {
    words: [u32; ATAG_WORDS],
    len: usize,
}

impl Atags {
    fn put(&mut self, words: &[u32]) {
        self.words[self.len..self.len + words.len()].copy_from_slice(words);
        self.len += words.len();
    }

    /// The core, Linux's RAM up to the RAM log, and `cmdline`.
    pub fn new(cmdline: &Cmdline) -> Atags {
        Atags::build(LINUX_RAM, cmdline.as_bytes(), None)
    }

    /// The core, the RAM, `line`, and the revision, as Broadcom's U-Boot
    /// passes them.
    pub fn stock(line: &StockLine) -> Atags {
        Atags::build(STOCK_RAM, line.as_bytes(), Some(STOCK_REVISION))
    }

    fn build(ram: Range<u32>, text: &[u8], revision: Option<u32>) -> Atags {
        let mut t = Atags {
            words: [0; ATAG_WORDS],
            len: 0,
        };
        t.put(&[5, ATAG_CORE, 0, 0, 0]);
        t.put(&[4, ATAG_MEM, ram.end - ram.start, ram.start]);
        // Room for the NUL.
        let words = text.len() / 4 + 1;
        t.put(&[2 + words as u32, ATAG_CMDLINE]);
        for i in 0..words {
            let mut b = [0; 4];
            for (j, d) in b.iter_mut().enumerate() {
                *d = text.get(4 * i + j).copied().unwrap_or(0);
            }
            t.put(&[u32::from_le_bytes(b)]);
        }
        if let Some(r) = revision {
            t.put(&[3, ATAG_REVISION, r]);
        }
        t.put(&[0, ATAG_NONE]);
        t
    }

    pub fn words(&self) -> &[u32] {
        &self.words[..self.len]
    }

    /// Writes the list at [`odp_vvx_boot::ram::ATAGS`].
    #[cfg(not(test))]
    pub fn write(&self) {
        let (at, words) = (odp_vvx_boot::ram::ATAGS as *mut u32, self.words());
        // SAFETY: the list lies in Linux's RAM below the kernel's
        // decompression address, which the loader uses for nothing else.
        unsafe { core::ptr::copy_nonoverlapping(words.as_ptr(), at, words.len()) };
    }
}

#[cfg(test)]
mod tests {
    use odp_boot_slots::{Mode, Slot};
    use odp_vvx_boot::layout::NAND_256M;

    use super::*;

    const MTDPARTS: &str = NAND_256M.mtdparts;

    fn line(boot: &Boot, bootenv_ro: bool) -> String {
        String::from_utf8(cmdline(boot, bootenv_ro, MTDPARTS).as_bytes().to_vec()).unwrap()
    }

    fn slot(slot: Slot, mode: Mode, bootcount: u32, rollback: Option<Slot>) -> Boot<'static> {
        Boot::Slot {
            slot,
            mode,
            bootcount,
            rollback,
            args: Some(b"quiet"),
        }
    }

    #[test]
    fn command_lines() {
        let loader = format!("odp.loader={VERSION} odp.log=0xfff0000,0x10000");
        let fixed = "rootfstype=squashfs ro rootwait panic=10";
        let cases = [
            (
                slot(Slot::A, Mode::Trial, 1, None),
                false,
                format!(
                    "ubi.mtd=ubi ubi.block=0,rootfs_a root=/dev/ubiblock0_0 {fixed} odp.slot=a \
                     odp.boot=trial odp.bootcount=1 {loader} {MTDPARTS} quiet"
                ),
            ),
            (
                slot(Slot::B, Mode::Good, 0, Some(Slot::A)),
                true,
                format!(
                    "ubi.mtd=ubi ubi.block=0,rootfs_b root=/dev/ubiblock0_1 {fixed} odp.slot=b \
                     odp.boot=good {loader} odp.rollback=a odp.bootenv=ro {MTDPARTS} quiet"
                ),
            ),
            (
                Boot::Recovery(Cause::NoSlot),
                true,
                format!(
                    "panic=10 odp.boot=recovery {loader} odp.bootenv=ro {MTDPARTS} \
                     amba_pl011.console_output=1"
                ),
            ),
            (
                Boot::Xmodem,
                false,
                format!("panic=10 odp.boot=xmodem {loader} {MTDPARTS} amba_pl011.console_output=1"),
            ),
        ];
        for (boot, ro, want) in cases {
            assert_eq!(line(&boot, ro), want);
        }
    }

    /// The tags as (tag, payload) pairs, checking each size and the end.
    fn parse(words: &[u32]) -> Vec<(u32, &[u32])> {
        let mut tags = Vec::new();
        let mut at = 0;
        loop {
            let (size, tag) = (words[at] as usize, words[at + 1]);
            if tag == ATAG_NONE {
                assert_eq!(size, 0);
                assert_eq!(at + 2, words.len());
                return tags;
            }
            tags.push((tag, &words[at + 2..at + size]));
            at += size;
        }
    }

    fn text(payload: &[u32]) -> Vec<u8> {
        payload.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    /// The list for a short line, a line of whole words, and the longest
    /// line.
    #[test]
    fn atag_lists() {
        let good = |args: &'static [u8]| Boot::Slot {
            slot: Slot::A,
            mode: Mode::Good,
            bootcount: 0,
            rollback: None,
            args: Some(args),
        };
        let base = cmdline(&good(b""), false, MTDPARTS).as_bytes().len();
        let args: &'static [u8] = &[b'x'; 1023];
        let lines = [
            cmdline(&Boot::Xmodem, false, MTDPARTS),
            cmdline(&good(&args[..1020 - base]), false, MTDPARTS),
            cmdline(&good(&args[..1023 - base]), false, MTDPARTS),
        ];
        assert_eq!(lines[1].as_bytes().len(), 1020);
        assert_eq!(lines[2].as_bytes().len(), 1023);
        for c in &lines {
            let list = Atags::new(c);
            let tags = parse(list.words());
            assert_eq!(tags.len(), 3);
            assert_eq!(tags[0], (ATAG_CORE, &[0, 0, 0][..]));
            assert_eq!(tags[1], (ATAG_MEM, &[0x0fdf_0000, 0x0020_0000][..]));
            assert_eq!(tags[2].0, ATAG_CMDLINE);
            let mut want = c.as_bytes().to_vec();
            want.resize(want.len() / 4 * 4 + 4, 0);
            assert_eq!(text(tags[2].1), want);
        }
    }

    #[test]
    fn stock_handoff() {
        let mut record = [0; 8];
        record[..6].copy_from_slice(&START_MAGIC);
        record[7] = 0x2000;
        assert_eq!(start_type(&record), 0x2000);
        record[5] = 0;
        assert_eq!(start_type(&record), 2);

        let line = StockLine::new(0x2000);
        assert_eq!(
            line.as_bytes(),
            b"console=0 bootmemheap startType=0x00002000"
        );
        let list = Atags::stock(&line);
        let tags = parse(list.words());
        assert_eq!(tags[1], (ATAG_MEM, &[0x0fe0_0000, 0x0020_0000][..]));
        let mut want = line.as_bytes().to_vec();
        want.resize(want.len() / 4 * 4 + 4, 0);
        assert_eq!(text(tags[2].1), want);
        assert_eq!(tags[3], (ATAG_REVISION, &[0x11107][..]));
    }
}
