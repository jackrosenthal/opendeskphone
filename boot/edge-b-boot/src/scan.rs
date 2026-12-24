//! How the boot ROM and the stock preloader read mtd0, to check a flash
//! before and after each write: the boot ROM's rule for reading a page
//! ([`Page::read`]), its NAND read service, the copy loop that tries a
//! preloader in blocks 0 to 7 ([`bootrom`]), and the preloader's search for
//! a loader ([`scan`]).
//!
//! The read service moves a read that starts in a block marked bad to the
//! next good block, skips bad blocks inside a read, and keeps the last
//! partial page it read for a later read of the same page.  A read with an
//! ECC failure leaves its last partial page in that buffer but keeps the
//! number of the page cached before, so a later read of that number gets
//! the newer page's bytes.

use alloc::collections::BTreeSet;
use alloc::rc::Rc;
use alloc::vec;
use alloc::vec::Vec;

use core::fmt;

use crc::{CRC_32_JAMCRC, Crc};

use crate::bch::Bch;
use crate::layout::{BLOCK, MTD0_BLOCKS, PAGE, Placement, SCAN_END, SCAN_STEP};
use crate::mtd0::{self, Block0, HEADER_LEN, Header, LOAD_ADDR, scan_takes};

/// Out-of-band bytes per page.
pub const OOB: usize = 64;
/// A page as stored: its data, then its out-of-band bytes.
pub const RAW: usize = PAGE as usize + OOB;
pub const PAGES_PER_BLOCK: u32 = BLOCK / PAGE;

const DATA: usize = PAGE as usize;
const SECTOR: usize = 512;
const SECTORS: usize = DATA / SECTOR;
/// Each sector's out-of-band bytes: 4 that BCH covers with the sector
/// (the bad block mark is byte 0 of the first sector's, the dirty marker
/// byte 2), the 7 ECC bytes, then free bytes.
const SPARE: usize = OOB / SECTORS;
const COVERED: usize = 4;
const ECC_LEN: usize = 7;
const ECC_BITS: usize = 52;
const DIRTY: usize = 2;
/// The controller stores each sector's BCH remainder XOR this, as every
/// programmed sector of a stock mtd0 shows.
const ECC_XOR: [u8; ECC_LEN] = [0xca, 0x23, 0x36, 0x0d, 0xfc, 0x58, 0x03];
/// The boot ROM's header buffer, and the largest `size` it takes.
const HEADER_MAX: usize = 0x400;
/// The device's preloader, the one whose scan [`boot`] models: its length
/// and CRC-32/JAMCRC.
pub(crate) const PRELOADER_LEN: usize = 0x1e80;
pub(crate) const PRELOADER_CRC: u32 = 0xf4e0_e86a;
/// The longest load the model holds at [`LOAD_ADDR`]: the 16 MiB the
/// preloader's XMODEM receives there.
const LOAD_MAX: u32 = 16 << 20;

static BCH: Bch = Bch::new();
const CRC: Crc<u32> = Crc::<u32>::new(&CRC_32_JAMCRC);

fn word(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/// One page as stored.
#[derive(Clone, PartialEq, Eq)]
pub struct Page(pub [u8; RAW]);

/// How the boot ROM read a page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// The dirty marker reads `0xff`: the page comes back as stored.
    Raw,
    /// BCH found the page whole.
    Clean,
    /// BCH corrected this many bits.
    Corrected(usize),
    /// A sector holds more errors than BCH corrects: a read error.
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Read {
    pub data: [u8; DATA],
    pub status: Status,
}

impl Page {
    pub const ERASED: Page = Page([0xff; RAW]);

    pub fn data(&self) -> &[u8] {
        &self.0[..DATA]
    }

    pub fn oob(&self) -> &[u8] {
        &self.0[DATA..]
    }

    pub fn is_erased(&self) -> bool {
        self.0.iter().all(|&b| b == 0xff)
    }

    /// An erased page after a program of `data`, which is at most a page
    /// and padded with `0xff`.
    pub fn programmed(data: &[u8]) -> Page {
        let mut raw = [0xff; RAW];
        raw[..data.len()].copy_from_slice(data);
        let (data, oob) = raw.split_at_mut(DATA);
        program_oob(data, oob);
        Page(raw)
    }

    /// Whether the page holds `want`, at most a page and padded with
    /// `0xff`, as a write leaves an erased page: a page of `0xff` only
    /// stays erased, and any other page is programmed bit for bit, with the
    /// dirty marker at 0 and an ECC that finds the page whole.
    pub fn holds(&self, want: &[u8]) -> bool {
        if want.iter().all(|&b| b == 0xff) {
            return self.is_erased();
        }
        let data = self.data();
        data[..want.len()] == *want
            && data[want.len()..].iter().all(|&b| b == 0xff)
            && self.0[DATA + DIRTY] == 0
            && self.read().status == Status::Clean
    }

    /// Whether each 0 bit of the page, as stored, is a 0 bit of `image`:
    /// the page holds a program of `image` over an erased page, whole,
    /// short, or not begun.
    pub fn within(&self, image: &Page) -> bool {
        self.0.iter().zip(image.0).all(|(&a, b)| a | b == a)
    }

    /// The first page of a block marked bad holds a mark other than `0xff`.
    pub fn bad_mark(&self) -> bool {
        self.0[DATA] != 0xff
    }

    /// Reads the page as the boot ROM does.  With the dirty marker at
    /// `0xff`, the data comes back as stored.  Otherwise each sector goes
    /// through BCH, which corrects up to 4 bits.  The stock kernel differs:
    /// it takes any dirty marker but `0x00` for a blank page.
    pub fn read(&self) -> Read {
        let mut data = [0; DATA];
        data.copy_from_slice(&self.0[..DATA]);
        if self.0[DATA + DIRTY] == 0xff {
            return Read {
                data,
                status: Status::Raw,
            };
        }
        let mut corrected = 0;
        let mut failed = false;
        for v in 0..SECTORS {
            let (msg, ecc) = self.codeword(v);
            if BCH.encode(&msg) == ecc {
                continue;
            }
            match BCH.decode(&msg, &ecc) {
                Some(codes) => {
                    let len = msg.len() * 8 + ECC_BITS;
                    for degree in &codes {
                        let bit = len - 1 - *degree as usize;
                        if bit < SECTOR * 8 {
                            data[v * SECTOR + bit / 8] ^= 1 << (bit % 8);
                        }
                    }
                    corrected += codes.len();
                }
                None => failed = true,
            }
        }
        let status = match (failed, corrected) {
            (true, _) => Status::Failed,
            (false, 0) => Status::Clean,
            (false, n) => Status::Corrected(n),
        };
        Read { data, status }
    }

    /// Sector `v`'s data and covered spare bytes, and its ECC as BCH
    /// computes it.
    fn codeword(&self, v: usize) -> (Vec<u8>, [u8; ECC_LEN]) {
        let spare = DATA + v * SPARE;
        let mut msg = self.0[v * SECTOR..(v + 1) * SECTOR].to_vec();
        msg.extend_from_slice(&self.0[spare..spare + COVERED]);
        let mut ecc = [0; ECC_LEN];
        for (i, e) in ecc.iter_mut().enumerate() {
            *e = self.0[spare + COVERED + i] ^ ECC_XOR[i];
        }
        (msg, ecc)
    }
}

impl fmt::Debug for Page {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_erased() {
            return f.write_str("Page(erased)");
        }
        write!(
            f,
            "Page({:#010x}.., dirty {:#04x})",
            word(&self.0, 0),
            self.0[DATA + DIRTY]
        )
    }
}

/// Fills `oob`, erased, as a program of the page `data` does: the dirty
/// marker at 0 and each sector's ECC.
pub fn program_oob(data: &[u8], oob: &mut [u8]) {
    oob[DIRTY] = 0;
    for v in 0..SECTORS {
        let mut msg = data[v * SECTOR..(v + 1) * SECTOR].to_vec();
        msg.extend_from_slice(&oob[v * SPARE..v * SPARE + COVERED]);
        let ecc = BCH.encode(&msg);
        for (i, e) in ecc.iter().enumerate() {
            oob[v * SPARE + COVERED + i] = e ^ ECC_XOR[i];
        }
    }
}

/// A NAND operation on mtd0.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    Erase {
        block: u32,
    },
    /// A program of page `page` with `data`, at most a page.
    Program {
        page: u32,
        data: Vec<u8>,
    },
    /// An erase of `block` that a fault completes with page `kept` as it
    /// was.
    StuckErase {
        block: u32,
        kept: u32,
    },
    /// A program of page `page` with `data` that a fault completes with
    /// the bits of `mask` in the page's byte `at` left at 1.
    WeakProgram {
        page: u32,
        data: Vec<u8>,
        at: usize,
        mask: u8,
    },
    /// An erase of `block` that a fault completes with byte `at` of page
    /// `page` at `value`.
    ShortErase {
        block: u32,
        page: u32,
        at: usize,
        value: u8,
    },
}

impl Op {
    /// The pages the operation may change.
    pub fn pages(&self) -> core::ops::Range<u32> {
        match *self {
            Op::Erase { block } | Op::StuckErase { block, .. } | Op::ShortErase { block, .. } => {
                block * PAGES_PER_BLOCK..(block + 1) * PAGES_PER_BLOCK
            }
            Op::Program { page, .. } | Op::WeakProgram { page, .. } => page..page + 1,
        }
    }
}

/// Raw pages of the whole flash, from page 0.
pub trait Pages {
    /// Page `n`; `None` past the pages known.
    fn page(&self, n: u32) -> Option<&Page>;
}

/// The raw pages of mtd0, or of its first blocks, with the operations of a
/// NAND chip, for checking a flash and the flash a write leaves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    /// The pages of each block, which clones share until a change.
    blocks: Vec<Rc<[Page]>>,
}

fn erased_block() -> Rc<[Page]> {
    core::iter::repeat_n(Page::ERASED, PAGES_PER_BLOCK as usize).collect()
}

impl Snapshot {
    /// All of mtd0, erased.
    pub fn erased() -> Snapshot {
        Snapshot {
            blocks: vec![erased_block(); MTD0_BLOCKS as usize],
        }
    }

    /// From raw pages, each [`RAW`] bytes.
    pub fn from_raw(raw: &[u8]) -> Snapshot {
        let mut flash = Snapshot { blocks: Vec::new() };
        for block in raw.chunks(RAW * PAGES_PER_BLOCK as usize) {
            flash.push(block);
        }
        flash
    }

    /// From `count` blocks, whose raw pages `read` fills in.
    pub fn from_blocks<E>(
        count: u32,
        mut read: impl FnMut(u32, &mut [u8]) -> Result<(), E>,
    ) -> Result<Snapshot, E> {
        let mut flash = Snapshot { blocks: Vec::new() };
        let mut raw = vec![0; RAW * PAGES_PER_BLOCK as usize];
        for block in 0..count {
            read(block, &mut raw)?;
            flash.push(&raw);
        }
        Ok(flash)
    }

    fn push(&mut self, raw: &[u8]) {
        let pages = raw.as_chunks::<RAW>().0.iter().map(|c| Page(*c));
        self.blocks.push(pages.collect());
    }

    pub fn pages(&self) -> impl Iterator<Item = &Page> {
        self.blocks.iter().flat_map(|block| block.iter())
    }

    /// Page `n`, which must be known.
    pub fn at(&self, n: u32) -> &Page {
        self.page(n).expect("a page of the snapshot")
    }

    fn at_mut(&mut self, n: u32) -> &mut Page {
        let block = &mut self.blocks[(n / PAGES_PER_BLOCK) as usize];
        &mut Rc::make_mut(block)[(n % PAGES_PER_BLOCK) as usize]
    }

    pub fn set(&mut self, n: u32, page: Page) {
        *self.at_mut(n) = page;
    }

    pub fn erase(&mut self, block: u32) {
        self.blocks[block as usize] = erased_block();
    }

    /// Programs page `n` with `data`, at most a page: the cells only go
    /// from 1 to 0, so a page programmed twice holds the AND of both.
    pub fn program(&mut self, n: u32, data: &[u8]) {
        let new = Page::programmed(data);
        for (old, new) in self.at_mut(n).0.iter_mut().zip(new.0) {
            *old &= new;
        }
    }

    /// Programs `image` from the page-aligned `offset` in ascending pages,
    /// skipping pages that are all `0xff`, as stock U-Boot's writes do.
    pub fn write(&mut self, offset: u32, image: &[u8]) {
        for (i, chunk) in image.chunks(DATA).enumerate() {
            if chunk.iter().any(|&b| b != 0xff) {
                self.program(offset / PAGE + i as u32, chunk);
            }
        }
    }

    /// Programs `image` from the block-aligned `offset` as stock U-Boot's
    /// `nand write` does: a block marked bad is skipped, and the image goes
    /// on in the next good block.
    pub fn write_skipping(&mut self, offset: u32, image: &[u8]) {
        let mut block = offset / BLOCK;
        for chunk in image.chunks(BLOCK as usize) {
            while self
                .page(block * PAGES_PER_BLOCK)
                .is_some_and(Page::bad_mark)
            {
                block += 1;
            }
            self.write(block * BLOCK, chunk);
            block += 1;
        }
    }

    pub fn apply(&mut self, op: &Op) {
        match op {
            Op::Erase { block } => self.erase(*block),
            Op::Program { page, data } => self.program(*page, data),
            Op::StuckErase { block, kept } => {
                let page = self.at(*kept).clone();
                self.erase(*block);
                self.set(*kept, page);
            }
            Op::WeakProgram {
                page,
                data,
                at,
                mask,
            } => {
                let mut new = Page::programmed(data);
                new.0[*at] |= mask;
                for (old, new) in self.at_mut(*page).0.iter_mut().zip(new.0) {
                    *old &= new;
                }
            }
            Op::ShortErase {
                block,
                page,
                at,
                value,
            } => {
                self.erase(*block);
                self.at_mut(*page).0[*at] = *value;
            }
        }
    }

    pub fn mark_bad(&mut self, block: u32) {
        self.at_mut(block * PAGES_PER_BLOCK).0[DATA] = 0;
    }

    /// The blocks placed by the snapshot's bad block marks.
    pub fn placement(&self) -> Option<Placement> {
        Placement::new(|b| self.page(b * PAGES_PER_BLOCK).is_some_and(|p| p.bad_mark()))
    }

    /// The pages of `block`.
    pub fn block(&self, block: u32) -> &[Page] {
        &self.blocks[block as usize]
    }

    /// Whether every page of `block` reads erased, data and out-of-band
    /// bytes.
    pub fn is_erased(&self, block: u32) -> bool {
        self.block(block).iter().all(Page::is_erased)
    }

    /// What block 0 holds, read as the boot ROM reads it.
    pub fn block0(&self) -> Block0 {
        if self.is_erased(0) {
            return Block0::Erased;
        }
        match self.read(0, BLOCK as usize).map(|d| mtd0::device(&d)) {
            Some(Ok(h)) if h.load_size == 0 => Block0::H0,
            Some(Ok(_)) => Block0::Stock,
            _ => Block0::Other,
        }
    }

    /// The data the boot ROM reads from `len` bytes of `block`, from its
    /// start; `None` when a page fails.
    pub fn read(&self, block: u32, len: usize) -> Option<Vec<u8>> {
        let mut out = Vec::with_capacity(len);
        for page in self.block(block).iter().take(len.div_ceil(DATA)) {
            let r = page.read();
            if r.status == Status::Failed {
                return None;
            }
            out.extend_from_slice(&r.data);
        }
        out.truncate(len);
        Some(out)
    }
}

impl Pages for Snapshot {
    fn page(&self, n: u32) -> Option<&Page> {
        let block = self.blocks.get((n / PAGES_PER_BLOCK) as usize)?;
        block.get((n % PAGES_PER_BLOCK) as usize)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fail {
    Ecc,
    /// The read reached past the pages known.
    Unread,
}

/// The boot ROM's NAND read service, which the preloader calls too.
struct Service<'a, P: ?Sized> {
    flash: &'a P,
    /// The page whose data `buf` holds for later partial reads.
    cached: Option<u32>,
    buf: [u8; DATA],
    /// Each page a read asked for, from `buf` or from the flash.
    log: Vec<u32>,
}

impl<'a, P: Pages + ?Sized> Service<'a, P> {
    fn new(flash: &'a P) -> Self {
        Service {
            flash,
            cached: None,
            buf: [0; DATA],
            log: Vec::new(),
        }
    }

    fn page(&self, n: u64) -> Result<&'a Page, Fail> {
        u32::try_from(n)
            .ok()
            .and_then(|n| self.flash.page(n))
            .ok_or(Fail::Unread)
    }

    fn is_bad(&self, offset: u64) -> Result<bool, Fail> {
        let first = offset / u64::from(BLOCK) * u64::from(PAGES_PER_BLOCK);
        Ok(self.page(first)?.bad_mark())
    }

    fn read(&mut self, offset: u32, len: u32) -> Result<Vec<u8>, Fail> {
        let mut out = Vec::new();
        self.read_into(offset, len, &mut out).map(|()| out)
    }

    /// Appends `len` bytes at `offset` to `out`: the start moves past bad
    /// blocks, then the rest skips them a block at a time.  A failing part
    /// ends the read, with its bytes in `out`.
    fn read_into(&mut self, offset: u32, len: u32, out: &mut Vec<u8>) -> Result<(), Fail> {
        let (block, page) = (u64::from(BLOCK), u64::from(PAGE));
        let mut off = u64::from(offset);
        let mut left = u64::from(len);
        while self.is_bad(off)? {
            off += block;
        }
        let partial = off % page;
        if partial != 0 {
            let k = (page - partial).min(left);
            self.nand_read(off, k, out)?;
            off += k;
            left -= k;
        }
        while left > 0 {
            if self.is_bad(off)? {
                off += block - off % block;
                continue;
            }
            let k = (block - off % block).min(left);
            self.nand_read(off, k, out)?;
            off += k;
            left -= k;
        }
        Ok(())
    }

    /// One read of the NAND driver, without the bad block skip.
    fn nand_read(&mut self, offset: u64, len: u64, out: &mut Vec<u8>) -> Result<(), Fail> {
        let size = u64::from(PAGE);
        let mut page = offset / size;
        let mut col = (offset % size) as usize;
        let mut left = len as usize;
        let mut failed = false;
        while left > 0 {
            let bytes = (DATA - col).min(left);
            let number = u32::try_from(page).map_err(|_| Fail::Unread)?;
            self.log.push(number);
            if self.cached == Some(number) {
                out.extend_from_slice(&self.buf[col..col + bytes]);
            } else {
                let read = self.page(page)?.read();
                failed |= read.status == Status::Failed;
                if bytes == DATA {
                    out.extend_from_slice(&read.data);
                } else {
                    self.buf = read.data;
                    if !failed {
                        self.cached = Some(number);
                    }
                    out.extend_from_slice(&self.buf[col..col + bytes]);
                }
            }
            left -= bytes;
            col = 0;
            page += 1;
        }
        match failed {
            true => Err(Fail::Ecc),
            false => Ok(()),
        }
    }
}

/// One try of the boot ROM's copy loop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Try {
    /// The preloader runs.
    Pass,
    /// The boot ROM's error: 8, a read failed; 9, `size` or the header's
    /// CRC; 10, the preloader's CRC.  The loop goes on to the next try.
    Fail(u8),
    /// The header's first word, `size`, is 1 to 0x400 and not a multiple
    /// of 4: the boot ROM loads the header's CRC unaligned and stops in
    /// its abort handler, without the later tries or its XMODEM recovery.
    Hang,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BootromEnd {
    /// The preloader read from `block` runs.
    Pass {
        block: u32,
        preloader: Vec<u8>,
    },
    /// Every try failed: the boot ROM's XMODEM recovery on the console UART.
    Xmodem,
    Hang,
    /// A read reached past the pages known.
    Unread,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bootrom {
    /// Each try's outcome, with the block it read: the first good block
    /// from the try's own.
    pub tries: Vec<(u32, Try)>,
    pub end: BootromEnd,
}

impl Bootrom {
    /// The block whose preloader runs.
    pub fn passed(&self) -> Option<u32> {
        match self.end {
            BootromEnd::Pass { block, .. } => Some(block),
            _ => None,
        }
    }
}

/// The preloader's search for a loader, once the boot ROM runs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scan {
    /// The steps read, in order.
    pub steps: Vec<u32>,
    /// The pages the steps read, and those of the loader the scan loads.
    pub pages: BTreeSet<u32>,
    pub end: ScanEnd,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScanEnd {
    /// The header at `step` loaded its loader from `from`, with a good
    /// CRC or with `flags` bit 0 clear, and the preloader jumps to it.
    Loaded {
        step: u32,
        from: u32,
        header: Header,
        loader: Vec<u8>,
    },
    /// A step's read failed: the preloader's XMODEM.
    StepFailed(u32),
    /// The header at `step` was taken, and its loader failed to read or
    /// failed its CRC: the preloader's XMODEM, without a later header.
    LoaderFailed(u32),
    /// No header up to [`SCAN_END`]: the preloader's XMODEM.
    NoHeader,
    Unread,
    /// The boot code does what the model doesn't hold: the preloader that
    /// runs isn't the device's, or the header the scan takes loads to an
    /// address other than [`LOAD_ADDR`] or more than 16 MiB.
    Unmodeled,
}

/// The boot ROM, then the preloader.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Boot {
    pub bootrom: Bootrom,
    /// `None` unless the boot ROM ran a preloader.
    pub scan: Option<Scan>,
}

impl Boot {
    /// The step of the header the preloader loaded, and the loader.
    pub fn loaded(&self) -> Option<(u32, &[u8])> {
        match &self.scan.as_ref()?.end {
            ScanEnd::Loaded { step, loader, .. } => Some((*step, loader)),
            _ => None,
        }
    }

    pub fn hangs(&self) -> bool {
        self.bootrom.end == BootromEnd::Hang
    }

    /// The pages whose damage the boot does not survive: each block start
    /// the boot ROM reads, each step page the scan reads, and the loader's
    /// pages.  The boot ROM moves on from a preloader page that fails.
    pub fn exposed(&self) -> BTreeSet<u32> {
        let starts = self.bootrom.tries.iter().map(|(b, _)| b * PAGES_PER_BLOCK);
        let mut pages: BTreeSet<u32> = starts.collect();
        if let Some(scan) = &self.scan {
            pages.extend(&scan.pages);
        }
        pages
    }
}

/// The boot ROM's copy loop: for blocks 0 to 7, the header's `size`, the
/// header, and the preloader, each checked.
pub fn bootrom<P: Pages + ?Sized>(flash: &P) -> Bootrom {
    copy_loop(&mut Service::new(flash))
}

/// The preloader's scan and load, as a fresh read service runs it.
pub fn scan<P: Pages + ?Sized>(flash: &P) -> Scan {
    search(&mut Service::new(flash))
}

/// [`bootrom`], then [`scan`] when the boot ROM runs the device's
/// preloader, with the read service's buffer carried from one to the
/// other.  Another preloader gives a scan [`ScanEnd::Unmodeled`], without
/// steps.
pub fn boot<P: Pages + ?Sized>(flash: &P) -> Boot {
    let mut service = Service::new(flash);
    let bootrom = copy_loop(&mut service);
    let scan = match &bootrom.end {
        BootromEnd::Pass { preloader, .. }
            if preloader.len() == PRELOADER_LEN && CRC.checksum(preloader) == PRELOADER_CRC =>
        {
            Some(search(&mut service))
        }
        BootromEnd::Pass { .. } => Some(Scan {
            steps: Vec::new(),
            pages: BTreeSet::new(),
            end: ScanEnd::Unmodeled,
        }),
        _ => None,
    };
    Boot { bootrom, scan }
}

fn copy_loop<P: Pages + ?Sized>(service: &mut Service<'_, P>) -> Bootrom {
    // Bytes past a short header stay from the try before.
    let mut head = [0; HEADER_MAX];
    let mut tries = Vec::new();
    for i in 0..8 {
        let offset = i * BLOCK;
        let mut block = i;
        while service.is_bad(u64::from(block * BLOCK)) == Ok(true) {
            block += 1;
        }
        let outcome = try_block(service, offset, &mut head);
        let t = match outcome {
            Ok(t) => t,
            Err(Fail::Unread) => {
                return Bootrom {
                    tries,
                    end: BootromEnd::Unread,
                };
            }
            Err(Fail::Ecc) => Try::Fail(8),
        };
        tries.push((block, t));
        match t {
            Try::Hang => {
                return Bootrom {
                    tries,
                    end: BootromEnd::Hang,
                };
            }
            Try::Pass => {
                let h = Header::parse(&head);
                let preloader = service
                    .read(offset.wrapping_add(h.pre_offset), h.pre_size)
                    .unwrap_or_default();
                return Bootrom {
                    tries,
                    end: BootromEnd::Pass { block, preloader },
                };
            }
            Try::Fail(_) => {}
        }
    }
    Bootrom {
        tries,
        end: BootromEnd::Xmodem,
    }
}

fn try_block<P: Pages + ?Sized>(
    service: &mut Service<'_, P>,
    offset: u32,
    head: &mut [u8; HEADER_MAX],
) -> Result<Try, Fail> {
    let size = word(&service.read(offset, 4)?, 0) as usize;
    if !(1..=HEADER_MAX).contains(&size) {
        return Ok(Try::Fail(9));
    }
    // The read goes straight to the header buffer, so a failing read
    // leaves the bytes it read there.
    let mut bytes = Vec::new();
    let read = service.read_into(offset, size as u32, &mut bytes);
    head[..bytes.len()].copy_from_slice(&bytes);
    read?;
    if !size.is_multiple_of(4) {
        return Ok(Try::Hang);
    }
    if CRC.checksum(&head[..size - 4]) != word(&head[..], size - 4) {
        return Ok(Try::Fail(9));
    }
    let h = Header::parse(&head[..]);
    let preloader = service.read(offset.wrapping_add(h.pre_offset), h.pre_size)?;
    if h.flags & 1 != 0 && CRC.checksum(&preloader) != h.pre_crc {
        return Ok(Try::Fail(10));
    }
    Ok(Try::Pass)
}

fn search<P: Pages + ?Sized>(service: &mut Service<'_, P>) -> Scan {
    let mut steps = Vec::new();
    let from = service.log.len();
    let end = (|| {
        for step in (0..SCAN_END).step_by(SCAN_STEP as usize) {
            steps.push(step);
            let head = match service.read(step, HEADER_LEN as u32) {
                Ok(h) => h,
                Err(Fail::Ecc) => return ScanEnd::StepFailed(step),
                Err(Fail::Unread) => return ScanEnd::Unread,
            };
            if !scan_takes(&head) {
                continue;
            }
            let header = Header::parse(&head);
            if header.load_addr != LOAD_ADDR || header.load_size > LOAD_MAX {
                return ScanEnd::Unmodeled;
            }
            let from = step.wrapping_add(header.load_offset);
            let loader = match service.read(from, header.load_size) {
                Ok(l) => l,
                Err(Fail::Ecc) => return ScanEnd::LoaderFailed(step),
                Err(Fail::Unread) => return ScanEnd::Unread,
            };
            if header.flags & 1 != 0 && CRC.checksum(&loader) != header.load_crc {
                return ScanEnd::LoaderFailed(step);
            }
            return ScanEnd::Loaded {
                step,
                from,
                header,
                loader,
            };
        }
        ScanEnd::NoHeader
    })();
    let pages = service.log[from..].iter().copied().collect();
    Scan { steps, pages, end }
}

/// Which loader a flash boots.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Stock U-Boot: the header at 0 loads it, or, after a return to
    /// stock, the header at the scan's second step loads it from the stock
    /// copy's block.
    Stock,
    /// The front copy: the header in the front header's block loads the
    /// front loader.
    Front,
    /// The back copy.
    Back,
    /// Anything else, a boot that fails included.
    Unknown,
}

/// The copy `boot` loads, with the blocks of `p`.
pub fn state(boot: &Boot, p: &Placement) -> State {
    let Some(ScanEnd::Loaded { step, from, .. }) = boot.scan.as_ref().map(|s| &s.end) else {
        return State::Unknown;
    };
    if *step == 0 || (*step == SCAN_STEP && *from == p.stock * BLOCK) {
        State::Stock
    } else if *step == p.meet(p.front_header) && *from == p.front_loader * BLOCK {
        State::Front
    } else if *step == p.meet(p.back_header) && *from == p.back_loader * BLOCK {
        State::Back
    } else {
        State::Unknown
    }
}

/// Replays a writer's `ops` from `start`, and boots what a power cut
/// before each operation leaves, and what the last leaves.  Every boot
/// must load one of `loaders` without a hang, except a boot that ends at a
/// page an [`Op::ShortErase`] left, while the page stays as the erase left
/// it: a failed erase's state, which a writer's compares find.  Returns
/// the operations that change a page [`Boot::exposed`] holds for the boot
/// before them.
#[cfg(any(feature = "testing", test))]
pub fn check_cuts(start: &Snapshot, ops: &[Op], loaders: &[&[u8]]) -> Result<Vec<usize>, String> {
    let mut flash = start.clone();
    let mut exposed = Vec::new();
    let mut short: Option<(u32, Page)> = None;
    for i in 0..=ops.len() {
        let b = boot(&flash);
        let torn = short
            .as_ref()
            .is_some_and(|(n, page)| *flash.at(*n) == *page && ends_at(&b, page, *n));
        match b.loaded() {
            Some((_, l)) if loaders.contains(&l) && !b.hangs() => {}
            _ if torn => {}
            _ => {
                let op = match ops.get(i) {
                    Some(
                        Op::Erase { block }
                        | Op::StuckErase { block, .. }
                        | Op::ShortErase { block, .. },
                    ) => alloc::format!("erase of block {block}"),
                    Some(Op::Program { page, .. } | Op::WeakProgram { page, .. }) => {
                        alloc::format!("program of page {page}")
                    }
                    None => "the end".into(),
                };
                let scan = match b.scan.map(|s| s.end) {
                    Some(ScanEnd::Loaded { step, from, .. }) => {
                        alloc::format!("loads at step {step:#x} from {from:#x}")
                    }
                    end => alloc::format!("{end:?}"),
                };
                return Err(alloc::format!(
                    "a cut before operation {i}, the {op}: the boot ROM's tries {:?}, end {:?}; the scan {scan}",
                    b.bootrom.tries,
                    b.bootrom.end
                ));
            }
        }
        let Some(op) = ops.get(i) else { break };
        let reads = b.exposed();
        if op.pages().any(|p| reads.contains(&p)) {
            exposed.push(i);
        }
        flash.apply(op);
        if let Op::ShortErase { page, .. } = *op {
            short = Some((page, flash.at(page).clone()));
        }
    }
    Ok(exposed)
}

/// Whether boot `b` ends at page `n`, which holds `page`: the scan fails
/// at the step that reads the page, or the boot ROM hangs on the page's
/// block, whose `size` the page holds.
#[cfg(any(feature = "testing", test))]
fn ends_at(b: &Boot, page: &Page, n: u32) -> bool {
    let scan_fails = b.scan.as_ref().is_some_and(|s| {
        matches!(s.end, ScanEnd::StepFailed(_))
            && s.pages.contains(&n)
            && page.read().status == Status::Failed
    });
    let hangs = n.is_multiple_of(PAGES_PER_BLOCK)
        && b.bootrom.tries.last() == Some(&(n / PAGES_PER_BLOCK, Try::Hang));
    scan_fails || hangs
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mtd0::{boot_header, copy_header, sample};

    const LOADER_A: u8 = 1;
    const LOADER_B: u8 = 2;

    fn device() -> Vec<u8> {
        sample::block0(&sample::preloader())
    }

    fn header(at: u32, loader_at: u32, loader: &[u8]) -> Vec<u8> {
        let mut out = vec![0; BLOCK as usize];
        let n = copy_header(&device(), at, loader_at, loader, &mut out).unwrap();
        out.truncate(n);
        out
    }

    /// H0 in block 0, then each `(header block, loader block, seed)` copy.
    fn flash(copies: &[(u32, u32, u8)]) -> Snapshot {
        let mut s = Snapshot::erased();
        let mut h0 = vec![0; BLOCK as usize];
        let n = boot_header(&device(), &mut h0).unwrap();
        s.write(0, &h0[..n]);
        for &(h, l, seed) in copies {
            let loader = sample::loader(5000, seed);
            s.write(l * BLOCK, &loader);
            s.write(h * BLOCK, &header(h * BLOCK, l * BLOCK, &loader));
        }
        s
    }

    fn loaded(s: &Snapshot) -> (u32, Vec<u8>) {
        match scan(s).end {
            ScanEnd::Loaded { step, loader, .. } => (step, loader),
            end => panic!("{end:?}"),
        }
    }

    /// Flips `n` bits of page `page`'s first sector.
    fn flip_bits(s: &mut Snapshot, page: u32, n: usize) {
        let mut p = s.page(page).unwrap().clone();
        for i in 0..n {
            p.0[i * 50] ^= 1;
        }
        s.set(page, p);
    }

    #[test]
    fn skips_a_header_without_a_loader() {
        let s = flash(&[(4, 7, LOADER_A)]);
        let scan = scan(&s);
        assert_eq!(scan.steps.first(), Some(&0));
        assert_eq!(loaded(&s), (0x8_0000, sample::loader(5000, LOADER_A)));
    }

    #[test]
    fn takes_the_first_header() {
        let s = flash(&[(4, 7, LOADER_A), (6, 5, LOADER_B)]);
        assert_eq!(loaded(&s), (0x8_0000, sample::loader(5000, LOADER_A)));
    }

    #[test]
    fn skips_a_header_whose_crc_fails() {
        let mut s = flash(&[(6, 5, LOADER_B)]);
        let mut bad = header(0x8_0000, 0xe_0000, &[1; 100]);
        bad[0x40] ^= 1;
        s.write(0x8_0000, &bad);
        assert_eq!(loaded(&s), (0xc_0000, sample::loader(5000, LOADER_B)));
    }

    #[test]
    fn a_step_that_fails_ends_the_scan() {
        let mut s = flash(&[(4, 7, LOADER_A)]);
        let step = 0x3_0000;
        s.write(step, &[0; PAGE as usize]);
        flip_bits(&mut s, step / PAGE, 5);
        let scan = scan(&s);
        assert_eq!(scan.end, ScanEnd::StepFailed(step));
        assert_eq!(scan.steps.last(), Some(&step));
    }

    #[test]
    fn a_loader_that_fails_ends_the_boot() {
        let mut s = flash(&[(4, 7, LOADER_A), (6, 5, LOADER_B)]);
        s.erase(7);
        s.write(0xe_0000, &sample::loader(5000, LOADER_B));
        assert_eq!(scan(&s).end, ScanEnd::LoaderFailed(0x8_0000));
    }

    #[test]
    fn a_load_the_model_does_not_hold_is_unmodeled() {
        let loader = sample::loader(5000, LOADER_A);
        for (size, addr) in [(5000, 0x20_0000), (LOAD_MAX + 4, LOAD_ADDR)] {
            let mut h = header(0x8_0000, 0xe_0000, &loader);
            // `load_size` and `load_addr`.
            h[0x18..0x1c].copy_from_slice(&size.to_le_bytes());
            h[0x1c..0x20].copy_from_slice(&addr.to_le_bytes());
            let crc = CRC.checksum(&h[..HEADER_LEN - 4]);
            h[HEADER_LEN - 4..HEADER_LEN].copy_from_slice(&crc.to_le_bytes());
            let mut s = flash(&[(4, 7, LOADER_A)]);
            s.erase(4);
            s.write(0x8_0000, &h);
            assert_eq!(scan(&s).end, ScanEnd::Unmodeled, "{size:#x} at {addr:#x}");
        }
    }

    #[test]
    fn a_preloader_other_than_the_devices_is_unmodeled() {
        let mut s = flash(&[(4, 7, LOADER_A)]);
        let mut h0 = vec![0; BLOCK as usize];
        let n = boot_header(&sample::block0(&[1; 64]), &mut h0).unwrap();
        s.erase(0);
        s.write(0, &h0[..n]);
        let b = boot(&s);
        assert_eq!(b.bootrom.passed(), Some(0));
        assert_eq!(b.scan.map(|s| s.end), Some(ScanEnd::Unmodeled));
    }

    #[test]
    fn a_size_that_is_not_whole_words_hangs_the_boot_rom() {
        let mut s = flash(&[(4, 7, LOADER_A)]);
        s.erase(0);
        s.write(0x2_0000, &0x26cu32.to_le_bytes());
        let r = bootrom(&s);
        assert_eq!(
            r.tries,
            [
                (0, Try::Fail(9)),
                (1, Try::Fail(9)),
                (2, Try::Fail(9)),
                (3, Try::Fail(9)),
                (4, Try::Pass)
            ]
        );
        assert_eq!(r.passed(), Some(4));

        s.erase(1);
        s.write(0x2_0000, &0x26eu32.to_le_bytes());
        let r = bootrom(&s);
        assert_eq!(r.tries, [(0, Try::Fail(9)), (1, Try::Hang)]);
        assert_eq!(r.end, BootromEnd::Hang);
    }

    #[test]
    fn reads_by_the_dirty_marker() {
        let data: Vec<u8> = (0..PAGE).map(|i| (i * 3) as u8).collect();
        let good = Page::programmed(&data);
        assert_eq!(good.read().status, Status::Clean);

        let mut raw = good.clone();
        raw.0[0] ^= 0xff;
        raw.0[DATA + DIRTY] = 0xff;
        let r = raw.read();
        assert_eq!((r.status, r.data[0]), (Status::Raw, data[0] ^ 0xff));

        let mut s = Snapshot::erased();
        s.set(0, good.clone());
        s.set(1, good);
        flip_bits(&mut s, 0, 4);
        let r = s.page(0).unwrap().read();
        assert_eq!((r.status, &r.data[..]), (Status::Corrected(4), &data[..]));
        flip_bits(&mut s, 1, 5);
        assert_eq!(s.page(1).unwrap().read().status, Status::Failed);
    }

    #[test]
    fn a_read_from_a_bad_block_reads_the_next_good_block() {
        let mut s = Snapshot::erased();
        s.mark_bad(4);
        let loader = sample::loader(5000, LOADER_A);
        s.write(7 * BLOCK, &loader);
        s.write(5 * BLOCK, &header(0x8_0000, 7 * BLOCK, &loader));
        assert_eq!(loaded(&s), (0x8_0000, loader));
        assert_eq!(bootrom(&s).tries[4], (5, Try::Pass));
    }

    #[test]
    fn only_block_0s_erase_and_page_0s_program_expose_h0s_write() {
        let front = sample::loader(5000, LOADER_A);
        let (start, _) = sample::spare(&[], &front);
        let mut h0 = vec![0; BLOCK as usize];
        let n = boot_header(&device(), &mut h0).unwrap();
        let mut ops = vec![Op::Erase { block: 0 }];
        for (page, data) in h0[..n].chunks(DATA).enumerate() {
            let data = data.to_vec();
            ops.push(Op::Program {
                page: page as u32,
                data,
            });
        }
        let stock = sample::stock_loader();
        assert_eq!(check_cuts(&start, &ops, &[&stock, &front]), Ok(vec![0, 1]));
    }

    #[test]
    fn a_short_erase_excuses_only_a_boot_that_ends_at_its_page() {
        let front = sample::loader(5000, LOADER_A);
        let s = flash(&[(4, 7, LOADER_A)]);
        let short = Op::ShortErase {
            block: 0,
            page: SCAN_STEP / PAGE,
            at: DATA + 2,
            value: 0xfe,
        };
        assert_eq!(
            check_cuts(&s, std::slice::from_ref(&short), &[&front]),
            Ok(vec![0])
        );
        // A `size` the boot ROM hangs on, in block 0.
        let mut hang = vec![0xff; DATA];
        hang[..4].copy_from_slice(&0x26eu32.to_le_bytes());
        let ops = [
            short,
            Op::Program {
                page: 0,
                data: hang,
            },
        ];
        assert!(check_cuts(&s, &ops, &[&front]).is_err());
    }

    #[test]
    fn a_return_to_stock_boots_stock() {
        let (mut s, p) = sample::returned(&[], &sample::loader(5000, LOADER_A));
        let b = boot(&s);
        assert_eq!(b.loaded().map(|(step, _)| step), Some(SCAN_STEP));
        assert_eq!(state(&b, &p), State::Stock);
        let h0s = s.page(SCAN_STEP / PAGE).unwrap().clone();
        s.erase(0);
        s.set(SCAN_STEP / PAGE, h0s);
        assert_eq!(state(&boot(&s), &p), State::Stock);
    }

    #[test]
    fn tells_what_block_0_holds() {
        let (mut s, _) = sample::flipped(&[], &sample::loader(5000, LOADER_A));
        assert_eq!(s.block0(), Block0::H0);
        assert_eq!(sample::stock_flash(&[]).block0(), Block0::Stock);
        flip_bits(&mut s, 0, 5);
        assert_eq!(s.block0(), Block0::Other);
        s.erase(0);
        assert_eq!(s.block0(), Block0::Erased);
    }

    #[test]
    fn a_failed_read_leaves_its_last_page_under_the_cached_number() {
        let mut s = Snapshot::erased();
        s.write(0, &[0xaa; PAGE as usize]);
        s.write(PAGE, &[0xbb; PAGE as usize]);
        s.write(2 * PAGE, &[0xcc; PAGE as usize]);
        flip_bits(&mut s, 1, 5);
        let mut service = Service::new(&s);
        assert_eq!(service.read(0, 4), Ok(vec![0xaa; 4]));
        assert_eq!(service.read(PAGE, PAGE + 4), Err(Fail::Ecc));
        assert_eq!(service.read(0, 4), Ok(vec![0xcc; 4]));

        // The boot ROM's next try reads the same header block after a bad
        // block, and takes the stale word for `size`.
        let mut s = flash(&[(4, 7, LOADER_A)]);
        s.erase(0);
        s.mark_bad(3);
        flip_bits(&mut s, 4 * PAGES_PER_BLOCK + 1, 5);
        let r = bootrom(&s);
        assert_eq!(r.tries[3..5], [(4, Try::Fail(8)), (4, Try::Fail(9))]);
    }
}
