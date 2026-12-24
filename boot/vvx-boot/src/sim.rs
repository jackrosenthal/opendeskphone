//! Models of a start from a flash [`Snapshot`], to check the flash each
//! write and each power cut leaves ([`boot`], [`ram_boot`], [`cuts`]):
//!
//! - **`BootL1`** reads the element in [`bootblock::block`]'s block and
//!   needs word 0 = 0, a header checksum of either kind, the payload sum,
//!   and a Broadcom boot image (magic and sum) at the payload's start.
//!   Whether `BootL1` checks each of these is unknown, so the model checks
//!   all of them.
//! - **Stock U-Boot** boots the slot with the higher [`stock::scores`],
//!   when the score is [`stock::VALID`] or more and the slot's uImage
//!   passes its CRCs.  When the slots tie, both must pass.
//! - **`vvx-boot0`** boots the slot [`stock::find`] gives, in stock mode.
//!   Otherwise the loader runs [`policy::decide`] over `bootenv`, with the
//!   kernel checks and the saves of the real loader, and boots recovery
//!   when no slot boots.  The model ignores the recovery keys and
//!   `odp_standalone`.
//! - **`vvx-boot0` started by the RAM-boot module** skips stock mode,
//!   whatever `BootBlock` holds.

use std::collections::BTreeMap;
use std::vec::Vec;

use odp_boot_slots::image::{self, Kind, uimage};
use odp_boot_slots::nand::{self, Nand, PartFlash};
use odp_boot_slots::partition::Partition;
use odp_boot_slots::policy::{self, Mode, Slot, Target};
use odp_boot_slots::store;

use crate::bbm;
use crate::bootblock::{self, Payload};
use crate::layout::{BLOCK, Layout, PAGE, PAGES_PER_BLOCK};
use crate::ram::RAM;
use crate::stock::{self, Element};

const PAGE_LEN: usize = PAGE as usize;

/// A phone's flash layouts: Open Desk Phone's, which `vvx-boot0` boots
/// from, and stock's, which stock U-Boot boots from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layouts {
    pub odp: &'static Layout,
    pub stock: &'static stock::Layout,
}

/// What a start from a flash boots.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Stock U-Boot boots a stock kernel: the slot, or `None` when the
    /// slots tie and both boot.
    Stock(Option<stock::Slot>),
    OdpSlot(Slot),
    OdpRecovery,
    Dead(Dead),
}

/// Why a start ends without a kernel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dead {
    /// Blocks 4–15 are all bad.
    NoLoaderBlock,
    /// A page of the loader's element does not read.
    Unreadable,
    Element(bootblock::Error),
    /// Word 0 of the loader's element is not 0.
    Uncommitted,
    HeaderChecksum,
    PayloadSum,
    /// The payload is not a boot image by `BootL1`'s checks.
    BootImage(bootblock::Error),
    /// The boot image is neither ODP's loader nor stock U-Boot.
    UnknownPayload,
    /// No stock slot scores [`stock::VALID`].
    NoStockSlot,
    /// The slot stock U-Boot may boot has a bad uImage.
    StockImage(stock::Slot),
    /// `vvx-boot0` starts recovery, and both copies fail the check.
    Recovery,
}

/// A page whose program or erase a power cut interrupted, which reads
/// with an ECC failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Torn;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Page {
    Data(Box<[u8; PAGE_LEN]>),
    Torn,
}

/// The whole flash, as reads through the ECC see the flash, with OOB
/// byte 0 of each page.  Pages absent from the map are erased.  An erase
/// keeps the bad block marks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    pages: BTreeMap<u32, Page>,
    markers: BTreeMap<u32, u8>,
}

/// A NAND operation, as a [`Recorder`] logs the operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    Erase(u32),
    Program(u32, Box<[u8; PAGE_LEN]>),
}

impl Snapshot {
    pub fn new() -> Snapshot {
        Snapshot::default()
    }

    /// Marks `block` bad in OOB byte 0 of its page 0.
    pub fn mark_bad(&mut self, block: u32) {
        self.set_marker(block * PAGES_PER_BLOCK, 0);
    }

    /// Sets OOB byte 0 of `page`.
    pub fn set_marker(&mut self, page: u32, value: u8) {
        self.markers.insert(page, value);
    }

    pub fn is_marked_bad(&self, block: u32) -> bool {
        let marker = |p: u32| {
            let page = block * PAGES_PER_BLOCK + p;
            self.markers.get(&page).copied().unwrap_or(0xff)
        };
        bbm::is_bad(bbm::BBM_PAGES.map(marker))
    }

    pub fn read(&self, page: u32) -> Result<[u8; PAGE_LEN], Torn> {
        match self.pages.get(&page) {
            None => Ok([0xff; PAGE_LEN]),
            Some(Page::Data(d)) => Ok(**d),
            Some(Page::Torn) => Err(Torn),
        }
    }

    pub fn erase(&mut self, block: u32) {
        let pages = block * PAGES_PER_BLOCK..(block + 1) * PAGES_PER_BLOCK;
        self.pages.retain(|p, _| !pages.contains(p));
    }

    /// Programs `page` with `data`: bits only go from 1 to 0, and a torn
    /// page stays torn.
    pub fn program(&mut self, page: u32, data: &[u8; PAGE_LEN]) {
        let old = match self.pages.get(&page) {
            Some(Page::Torn) => return,
            Some(Page::Data(d)) => **d,
            None => [0xff; PAGE_LEN],
        };
        let mut new = [0; PAGE_LEN];
        for (n, (a, b)) in new.iter_mut().zip(old.iter().zip(data)) {
            *n = a & b;
        }
        if new == [0xff; PAGE_LEN] {
            self.pages.remove(&page);
        } else {
            self.pages.insert(page, Page::Data(Box::new(new)));
        }
    }

    pub fn apply(&mut self, op: &Op) {
        match op {
            Op::Erase(block) => self.erase(*block),
            Op::Program(page, data) => self.program(*page, data),
        }
    }

    /// Leaves the pages `op` changes torn, as a power cut during `op`
    /// does.
    pub fn tear(&mut self, op: &Op) {
        let pages = match *op {
            Op::Erase(block) => block * PAGES_PER_BLOCK..(block + 1) * PAGES_PER_BLOCK,
            Op::Program(page, _) => page..page + 1,
        };
        for p in pages {
            self.pages.insert(p, Page::Torn);
        }
    }

    /// Stores `data` from the start of `part` over erased pages, skipping
    /// bad blocks, as a write after an erase does.
    pub fn put(&mut self, part: &Partition, data: &[u8]) {
        let mut block = part.offset / BLOCK;
        for chunk in data.chunks(BLOCK as usize) {
            while self.is_marked_bad(block) {
                block += 1;
            }
            for (i, page) in chunk.chunks(PAGE_LEN).enumerate() {
                let mut p = [0xff; PAGE_LEN];
                p[..page.len()].copy_from_slice(page);
                self.program(block * PAGES_PER_BLOCK + i as u32, &p);
            }
            block += 1;
        }
    }
}

impl Nand for Snapshot {
    type Error = Torn;

    fn is_bad(&mut self, block: u32) -> Result<bool, Torn> {
        Ok(self.is_marked_bad(block))
    }

    fn read_page(&mut self, page: u32, buf: &mut [u8; PAGE_LEN]) -> Result<(), Torn> {
        *buf = self.read(page)?;
        Ok(())
    }

    fn program_page(&mut self, page: u32, data: &[u8; PAGE_LEN]) -> Result<(), Torn> {
        self.program(page, data);
        Ok(())
    }

    fn erase_block(&mut self, block: u32) -> Result<(), Torn> {
        self.erase(block);
        Ok(())
    }
}

/// A [`Nand`] that applies each operation to a snapshot and logs the
/// operation, for [`cuts`].
pub struct Recorder<'a> {
    pub snapshot: &'a mut Snapshot,
    pub ops: Vec<Op>,
}

impl<'a> Recorder<'a> {
    pub fn new(snapshot: &'a mut Snapshot) -> Self {
        Recorder {
            snapshot,
            ops: Vec::new(),
        }
    }
}

impl Nand for Recorder<'_> {
    type Error = Torn;

    fn is_bad(&mut self, block: u32) -> Result<bool, Torn> {
        Ok(self.snapshot.is_marked_bad(block))
    }

    fn read_page(&mut self, page: u32, buf: &mut [u8; PAGE_LEN]) -> Result<(), Torn> {
        self.snapshot.read_page(page, buf)
    }

    fn program_page(&mut self, page: u32, data: &[u8; PAGE_LEN]) -> Result<(), Torn> {
        let op = Op::Program(page, Box::new(*data));
        self.snapshot.apply(&op);
        self.ops.push(op);
        Ok(())
    }

    fn erase_block(&mut self, block: u32) -> Result<(), Torn> {
        let op = Op::Erase(block);
        self.snapshot.apply(&op);
        self.ops.push(op);
        Ok(())
    }
}

/// Where a power cut falls among a run's operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cut {
    /// The operations done.
    pub done: usize,
    /// Whether the cut interrupts operation `done`, tearing its pages.
    pub torn: bool,
}

/// The flash after each power cut during `ops` from `start`: before each
/// operation, during each, and after the last.
pub fn cuts(start: &Snapshot, ops: &[Op]) -> Vec<(Cut, Snapshot)> {
    let mut out = Vec::with_capacity(2 * ops.len() + 1);
    let mut s = start.clone();
    for (done, op) in ops.iter().enumerate() {
        let mut torn = s.clone();
        torn.tear(op);
        out.push((Cut { done, torn: false }, s.clone()));
        out.push((Cut { done, torn: true }, torn));
        s.apply(op);
    }
    out.push((
        Cut {
            done: ops.len(),
            torn: false,
        },
        s,
    ));
    out
}

/// What a start from `flash`, laid out as `layouts`, boots.
pub fn boot(layouts: &Layouts, flash: &Snapshot) -> Outcome {
    match bootl1(flash) {
        Ok(Payload::Odp(_)) => vvx_boot0(layouts, flash, true),
        Ok(Payload::UBoot) => u_boot(layouts.stock, flash),
        Ok(Payload::Unknown) => Outcome::Dead(Dead::UnknownPayload),
        Err(d) => Outcome::Dead(d),
    }
}

fn bootl1(flash: &Snapshot) -> Result<Payload, Dead> {
    let block = bootblock::block(|b| flash.is_marked_bad(b)).ok_or(Dead::NoLoaderBlock)?;
    let first = block * PAGES_PER_BLOCK;
    let read = |pages: core::ops::Range<usize>, bytes: &mut Vec<u8>| {
        for page in pages {
            bytes.extend_from_slice(
                &flash
                    .read(first + page as u32)
                    .map_err(|_| Dead::Unreadable)?,
            );
        }
        Ok(())
    };
    let head_pages = stock::HEADER_MAX / PAGE_LEN;
    let mut bytes = Vec::new();
    read(0..head_pages, &mut bytes)?;
    let len = Element::parse(&bytes).map_or(0, |e| e.len().min(u64::from(BLOCK)) as usize);
    read(
        head_pages..len.div_ceil(PAGE_LEN).max(head_pages),
        &mut bytes,
    )?;
    let e = bootblock::parse_element(&bytes).map_err(Dead::Element)?;
    if e.commit() != 0 {
        return Err(Dead::Uncommitted);
    }
    if e.checksum().is_none() {
        return Err(Dead::HeaderChecksum);
    }
    if e.payload_sum_ok() != Some(true) {
        return Err(Dead::PayloadSum);
    }
    let payload = e.payload().unwrap_or_default();
    let image = bootblock::broadcom_image(payload).map_err(Dead::BootImage)?;
    Ok(bootblock::classify(image))
}

/// The element at the start of `part`, read skipping bad blocks: the
/// header, and the payload when the whole element reads.
fn read_element(flash: &Snapshot, part: &Partition) -> Option<Vec<u8>> {
    let mut f = flash.clone();
    let mut head = vec![0; stock::HEADER_MAX];
    nand::read(&mut f, part, &mut head).ok()?;
    let len = Element::parse(&head).ok()?.len();
    if len > u64::from(part.size) {
        return Some(head);
    }
    let mut all = vec![0; len as usize];
    match nand::read(&mut f, part, &mut all) {
        Ok(()) => Some(all),
        Err(_) => Some(head),
    }
}

fn u_boot(layout: &stock::Layout, flash: &Snapshot) -> Outcome {
    let slots = [stock::Slot::One, stock::Slot::Two];
    let bytes = slots.map(|s| read_element(flash, &layout.kernel(s)));
    let elements = [0, 1].map(|i| bytes[i].as_deref().and_then(|b| Element::parse(b).ok()));
    let [one, two] = stock::scores(elements);
    let candidates: &[usize] = match one.cmp(&two) {
        _ if one.max(two) < stock::VALID => return Outcome::Dead(Dead::NoStockSlot),
        core::cmp::Ordering::Greater => &[0],
        core::cmp::Ordering::Less => &[1],
        core::cmp::Ordering::Equal => &[0, 1],
    };
    for &i in candidates {
        let image = elements[i].and_then(|e| e.payload());
        if image.is_none_or(|p| uimage::parse(p).is_err()) {
            return Outcome::Dead(Dead::StockImage(slots[i]));
        }
    }
    match candidates {
        [i] => Outcome::Stock(Some(slots[*i])),
        _ => Outcome::Stock(None),
    }
}

/// What the loader boots from `flash` when the RAM-boot module starts
/// the loader.
pub fn ram_boot(layouts: &Layouts, flash: &Snapshot) -> Outcome {
    vvx_boot0(layouts, flash, false)
}

fn vvx_boot0(layouts: &Layouts, flash: &Snapshot, stock_mode: bool) -> Outcome {
    let layout = layouts.odp;
    let mut f = flash.clone();
    let mut buf = vec![0; layout.recovery.size as usize];
    let mut stock_buf = vec![0; layouts.stock.kernels[0].size as usize];
    if stock_mode
        && let Some((slot, _)) = stock::find(&mut f, layouts.stock, &mut stock_buf, |_, _| ())
    {
        return Outcome::Stock(Some(slot));
    }
    let mut check = |f: &mut Snapshot, slot: Slot| {
        matches!(
            image::read(&RAM, f, &layout.kernel(slot), &mut buf),
            Ok((_, Kind::Kernel))
        )
    };
    let mut loaded = store::load(&mut PartFlash {
        nand: &mut f,
        part: layout.bootenv,
    });
    let mut d = policy::decide(loaded.env.as_ref(), |s| check(&mut f, s));
    let mut writable = true;
    if d.save {
        let mut part = PartFlash {
            nand: &mut f,
            part: layout.bootenv,
        };
        writable = store::save(&mut part, &mut loaded, &d.env).is_ok();
    }
    if d.mode == Mode::Trial && !writable {
        d = policy::unsaved_trial(loaded.env.as_ref(), |s| check(&mut f, s));
    }
    match d.target {
        Target::Slot(slot) => Outcome::OdpSlot(slot),
        Target::Recovery => {
            let mut copies = layout.recovery_copies().into_iter();
            match copies.any(|part| {
                matches!(
                    image::read(&RAM, &mut f, &part, &mut buf),
                    Ok((_, Kind::Kernel))
                )
            }) {
                true => Outcome::OdpRecovery,
                false => Outcome::Dead(Dead::Recovery),
            }
        }
    }
}

/// Flashes and images for tests of the migration's states: a stock phone,
/// stock's and ODP's images, and writes in the order the writers use.
pub mod sample {
    use std::vec::Vec;

    use odp_boot_slots::env::Env;
    use odp_boot_slots::image::uimage::{self, Header};
    use odp_boot_slots::nand::{Nand, PartFlash};
    use odp_boot_slots::partition::Partition;
    use odp_boot_slots::store;

    use super::{Layouts, PAGE_LEN, Snapshot};
    use crate::bootblock::{self, LoaderId};
    use crate::hwdesc::{self, Board};
    use crate::layout::{BLOCK, Layout, PAGES_PER_BLOCK};
    use crate::ram;
    use crate::stock::{self, Checksum, Slot};

    /// A board as its hardware descriptor names the board, with its stock
    /// kernel's layout.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Model {
        pub part: &'static str,
        pub revision: &'static str,
        pub stock: &'static stock::Layout,
    }

    impl Model {
        pub fn board(&self) -> Board {
            hwdesc::board(self.part, self.revision).expect("a board of the table")
        }

        pub fn layouts(&self) -> Layouts {
            Layouts {
                odp: self.board().layout,
                stock: self.stock,
            }
        }
    }

    pub const VVX400: Model = Model {
        part: "3111-46157-002",
        revision: "3",
        stock: &stock::VVX400,
    };

    pub const VVX201: Model = Model {
        part: "3111-40450-001",
        revision: "1",
        stock: &stock::VVX201,
    };

    pub const VVX101: Model = Model {
        part: "3111-40250-001",
        revision: "1",
        stock: &stock::VVX101,
    };

    /// An element as stock's updater writes one, word 0 = 0, with
    /// `payload` and a header checksum of `kind`.
    pub fn element(name: &str, payload: &[u8], kind: Checksum) -> Vec<u8> {
        let mut h = build("Iter=A;NandEcc=8;", name, "5.9.8", 0x10, payload, kind);
        h.extend_from_slice(payload);
        h
    }

    /// A header for an empty payload, as stock's files have one: word 0 =
    /// `0xffffffff`, `meta` and then `Checksum=`, and `options`.
    pub fn header(name: &str, version: &str, meta: &str, options: u32) -> Vec<u8> {
        let mut h = build(meta, name, version, options, &[], Checksum::WithPayloadSum);
        h[..4].fill(0xff);
        h
    }

    fn build(
        meta: &str,
        name: &str,
        version: &str,
        options: u32,
        payload: &[u8],
        kind: Checksum,
    ) -> Vec<u8> {
        let mut h = vec![0u8; stock::HEADER_MIN];
        let meta = format!("{meta}Checksum=0x00000000;");
        for s in [name, "2015-01-01", version, &meta, "(c) 2015"] {
            h.extend_from_slice(s.as_bytes());
            h.push(0);
        }
        h.resize(h.len().next_multiple_of(4), 0);
        let fields = [
            (0x04, payload.len() as u32),
            (0x08, h.len() as u32),
            (0x18, stock::byte_sum(payload)),
            (0x20, options),
        ];
        for (at, v) in fields {
            h[at..at + 4].copy_from_slice(&v.to_le_bytes());
        }
        let sum = stock::checksum(&h, kind);
        h[0x14..0x18].copy_from_slice(&sum.to_le_bytes());
        let (at, sum) = stock::metadata_checksum(&h).unwrap();
        h[at].copy_from_slice(format!("{sum:#010x}").as_bytes());
        h
    }

    /// A stand-in for stock U-Boot: a boot image with U-Boot's banner.
    pub fn u_boot_image() -> Vec<u8> {
        let mut code = vec![0xea; 0x400];
        code.extend_from_slice(b"\0U-Boot 2010.06 (Jan 01 2015)\0");
        code.resize(0x3000, 0x5a);
        bootblock::wrap(&code)
    }

    /// A boot image with `id`, as `bootblock::boot_image` makes one.
    pub fn loader(id: LoaderId) -> Vec<u8> {
        let mut code = vec![0x03, 0x00, 0x00, 0xea];
        code.extend_from_slice(&bootblock::LOADER_ID_MAGIC);
        for v in [id.major, id.minor, id.patch] {
            code.extend_from_slice(&v.to_le_bytes());
        }
        code.extend((0..0x2400u32).map(|i| (i * 7) as u8));
        bootblock::wrap(&code)
    }

    fn uimage(load: u32, len: usize, name: &str) -> Vec<u8> {
        let data: Vec<u8> = (0..len as u32).map(|i| (i * 13 + 1) as u8).collect();
        let mut n = [0; uimage::NAME_LEN];
        n[..name.len()].copy_from_slice(name.as_bytes());
        let h = Header {
            time: 0,
            size: data.len() as u32,
            load,
            entry: load,
            data_crc: uimage::data_crc(&data),
            os: uimage::OS_LINUX,
            arch: uimage::ARCH_ARM,
            kind: uimage::TYPE_KERNEL,
            comp: uimage::COMP_NONE,
            name: n,
        };
        [&h.to_bytes()[..], &data].concat()
    }

    /// A stock kernel of `layout`.
    pub fn stock_kernel(layout: &stock::Layout) -> Vec<u8> {
        uimage(layout.load, 3 * BLOCK as usize + 100, "Linux-2.6.27.18")
    }

    /// An ODP kernel uImage, which loads at [`ram::KERNEL_LOAD`].
    pub fn odp_kernel(name: &str) -> Vec<u8> {
        uimage(ram::KERNEL_LOAD, 2 * BLOCK as usize + 300, name)
    }

    /// A stock `model` with `bad` blocks marked bad, whose kernel is in
    /// `slot` and whose other slot's first good block is erased, as after
    /// a stock update.
    pub fn stock(model: Model, bad: &[u32], slot: Slot) -> Snapshot {
        let layout = model.board().layout;
        let mut s = Snapshot::new();
        for &b in bad {
            s.mark_bad(b);
        }
        let is_bad = |b| bad.contains(&b);
        let block = bootblock::block(is_bad).unwrap();
        let boot = element("BootBlock", &u_boot_image(), Checksum::WithPayloadSum);
        s.put(&at(block), &boot);
        let mut page = [0xff; PAGE_LEN];
        page[..6].copy_from_slice(&[0x00, 0x04, 0xf2, 0x01, 0x02, 0x03]);
        let text = format!(
            "Part number={};Revision={};Region=14;\0",
            model.part, model.revision
        );
        page[6..6 + text.len()].copy_from_slice(text.as_bytes());
        s.put(&at(hwdesc::block(layout, is_bad).unwrap()), &page);
        let kernel = element(
            "BootRom",
            &stock_kernel(model.stock),
            Checksum::WithPayloadSum,
        );
        s.put(&model.stock.kernel(slot), &kernel);
        if let Some(fs) = model.stock.fs(slot) {
            s.put(&fs, &stock_fs());
        }
        s
    }

    /// [`stock`] with ODP's loader of `id` in place of U-Boot, as a return
    /// to stock that keeps `vvx-boot0` leaves the phone: in stock mode.
    pub fn stock_mode(model: Model, bad: &[u32], slot: Slot, id: LoaderId) -> Snapshot {
        let mut s = stock(model, bad, slot);
        let block = bootblock::block(|b| bad.contains(&b)).unwrap();
        s.erase(block);
        s.put(&at(block), &bootblock::element(&loader(id)).unwrap());
        s
    }

    /// A stand-in for the SquashFS in a split slot's second half.
    pub fn stock_fs() -> Vec<u8> {
        let mut fs = b"hsqs".to_vec();
        fs.extend((0..2 * BLOCK + 3000).map(|i| (i * 11 + 5) as u8));
        fs
    }

    /// Block `block` as a partition of its own.
    pub fn at(block: u32) -> Partition {
        Partition {
            name: "block",
            offset: block * BLOCK,
            size: BLOCK,
        }
    }

    /// Writes `data` from the start of `part`, as stock's updater writes
    /// an element: erases the good blocks it needs, programs every page
    /// past the first, then the first.
    pub fn write_element<N: Nand>(
        nand: &mut N,
        part: &Partition,
        data: &[u8],
    ) -> Result<(), N::Error> {
        let blocks = good_blocks(nand, part, data.len())?;
        for &b in &blocks {
            nand.erase_block(b)?;
        }
        let page_of = |i: usize| {
            blocks[i / PAGES_PER_BLOCK as usize] * PAGES_PER_BLOCK
                + (i % PAGES_PER_BLOCK as usize) as u32
        };
        let chunks: Vec<&[u8]> = data.chunks(PAGE_LEN).collect();
        for i in (1..chunks.len()).chain(0..1) {
            let mut p = [0xff; PAGE_LEN];
            p[..chunks[i].len()].copy_from_slice(chunks[i]);
            nand.program_page(page_of(i), &p)?;
        }
        Ok(())
    }

    /// The good blocks of `part` that `len` bytes take.
    fn good_blocks<N: Nand>(
        nand: &mut N,
        part: &Partition,
        len: usize,
    ) -> Result<Vec<u32>, N::Error> {
        let first = part.offset / BLOCK;
        let need = len.div_ceil(BLOCK as usize);
        let mut blocks = Vec::new();
        for b in first..first + part.size / BLOCK {
            if blocks.len() == need {
                break;
            }
            if !nand.is_bad(b)? {
                blocks.push(b);
            }
        }
        assert_eq!(blocks.len(), need, "{} lacks good blocks", part.name);
        Ok(blocks)
    }

    /// Writes both copies of `layout`'s `bootenv` with `env`.
    pub fn write_bootenv<N: Nand>(nand: &mut N, layout: &Layout, env: &Env)
    where
        N::Error: core::fmt::Debug,
    {
        let mut f = PartFlash {
            nand,
            part: layout.bootenv,
        };
        let mut loaded = store::load(&mut f);
        store::save(&mut f, &mut loaded, env).unwrap();
        store::save(&mut f, &mut loaded, env).unwrap();
    }

    /// The boot state the migration writes: `odp_slot=a`,
    /// `upgrade_available=0`, `odp_recovery=1`.
    pub fn migration_env() -> Env {
        let mut e = Env::new();
        for (k, v) in [
            ("odp_slot", "a"),
            ("upgrade_available", "0"),
            ("odp_recovery", "1"),
        ] {
            e.set(k, v.as_bytes()).unwrap();
        }
        e
    }
}

#[cfg(test)]
mod tests {
    use super::sample::*;
    use super::*;
    use crate::bootblock::LoaderId;
    use crate::stock::{Checksum, Slot as Stock};

    const ID: LoaderId = LoaderId {
        major: 3,
        minor: 5,
        patch: 0,
    };
    const MODELS: [Model; 3] = [VVX400, VVX201, VVX101];

    fn record(start: &Snapshot, f: impl FnOnce(&mut Recorder)) -> (Vec<Op>, Snapshot) {
        let mut end = start.clone();
        let mut r = Recorder::new(&mut end);
        f(&mut r);
        let ops = r.ops;
        (ops, end)
    }

    /// Slot 1's kernel copied to slot 2, then slot 1's first good block
    /// erased, as stock's updater copies an element.
    fn normalize(l: &Layouts, r: &mut Recorder) {
        let [one, two] = l.stock.kernels;
        let bytes = read_element(r.snapshot, &one).unwrap();
        write_element(r, &two, &bytes).unwrap();
        let first = (one.offset / BLOCK..)
            .find(|&b| !r.snapshot.is_marked_bad(b))
            .unwrap();
        r.erase_block(first).unwrap();
    }

    fn migrate(l: &Layouts, r: &mut Recorder) {
        for copy in l.odp.recovery_copies() {
            write_element(r, &copy, &odp_kernel("recovery")).unwrap();
        }
        write_bootenv(r, l.odp, &migration_env());
    }

    /// The loader, then the stock slots' erase, as an installation over
    /// stock writes them.
    fn write_loader(l: &Layouts, r: &mut Recorder) {
        let block = bootblock::block(|b| r.snapshot.is_marked_bad(b)).unwrap();
        let e = bootblock::element(&loader(ID)).unwrap();
        write_element(r, &at(block), &e).unwrap();
        let mut buf = vec![0; l.stock.kernels[0].size as usize];
        stock::leave(r, l.stock, &mut buf).unwrap();
    }

    #[test]
    fn stock_phones_boot_stock() {
        for m in MODELS {
            let b = &m.layouts();
            assert_eq!(
                boot(b, &stock(m, &[], Stock::Two)),
                Outcome::Stock(Some(Stock::Two))
            );
            assert_eq!(
                boot(b, &stock(m, &[4, 70], Stock::One)),
                Outcome::Stock(Some(Stock::One))
            );
            let mut s = stock(m, &[], Stock::Two);
            s.mark_bad(4);
            assert_eq!(
                boot(b, &s),
                Outcome::Dead(Dead::Element(bootblock::Error::HeaderLength))
            );
        }
    }

    #[test]
    fn bootl1_checks_the_element() {
        let b = &VVX400.layouts();
        let mut s = stock(VVX400, &[], Stock::Two);
        let mut e = element("BootBlock", &u_boot_image(), Checksum::Words);
        s.erase(4);
        s.put(&at(4), &e);
        assert_eq!(boot(b, &s), Outcome::Stock(Some(Stock::Two)));

        e[0] = 0xff;
        s.erase(4);
        s.put(&at(4), &e);
        assert_eq!(boot(b, &s), Outcome::Dead(Dead::Uncommitted));

        e[0] = 0;
        let last = e.len() - 1;
        e[last] ^= 1;
        s.erase(4);
        s.put(&at(4), &e);
        assert_eq!(boot(b, &s), Outcome::Dead(Dead::PayloadSum));

        let mut image = u_boot_image();
        image[0x100] ^= 1;
        s.erase(4);
        s.put(&at(4), &element("BootBlock", &image, Checksum::Words));
        assert_eq!(
            boot(b, &s),
            Outcome::Dead(Dead::BootImage(bootblock::Error::Sum))
        );
    }

    #[test]
    fn u_boot_needs_a_whole_slot() {
        for m in MODELS {
            let b = &m.layouts();
            let two = b.stock.kernel(Stock::Two);
            let mut s = stock(m, &[], Stock::Two);
            s.erase(two.offset / BLOCK);
            assert_eq!(boot(b, &s), Outcome::Dead(Dead::NoStockSlot));

            let mut s = stock(m, &[], Stock::Two);
            let page = two.offset / PAGE + 70;
            s.tear(&Op::Program(page, Box::new([0; PAGE_LEN])));
            assert_eq!(boot(b, &s), Outcome::Dead(Dead::StockImage(Stock::Two)));
        }
    }

    #[test]
    fn normalizing_keeps_stock() {
        for m in MODELS {
            let b = &m.layouts();
            let two = b.stock.kernel(Stock::Two);
            for bad in [&[][..], &[70, 330]] {
                let start = stock(m, bad, Stock::One);
                let (ops, _) = record(&start, |r| normalize(b, r));
                let first = ops
                    .iter()
                    .position(|op| matches!(op, Op::Program(p, _) if *p == two.offset / PAGE))
                    .unwrap();
                for (cut, s) in cuts(&start, &ops) {
                    let erase = ops.len() - 1;
                    let want = match cut.done {
                        d if d <= first => Outcome::Stock(Some(Stock::One)),
                        d if d < erase || (d == erase && !cut.torn) => Outcome::Stock(None),
                        _ => Outcome::Stock(Some(Stock::Two)),
                    };
                    assert_eq!(boot(b, &s), want, "{m:?} {bad:?} {cut:?}");
                }
            }
        }
    }

    #[test]
    fn migration_keeps_stock_until_the_loader_write() {
        for m in MODELS {
            let b = &m.layouts();
            for bad in [&[][..], &[4, 130, 257]] {
                let (_, start) = record(&stock(m, bad, Stock::One), |r| normalize(b, r));
                let (ops, mid) = record(&start, |r| migrate(b, r));
                for (cut, s) in cuts(&start, &ops) {
                    assert_eq!(
                        boot(b, &s),
                        Outcome::Stock(Some(Stock::Two)),
                        "{m:?} {bad:?} {cut:?}"
                    );
                }

                // Until the erase of slot 2's first block, stock mode
                // keeps stock.
                let (ops, end) = record(&mid, |r| write_loader(b, r));
                let erase = ops.len() - 1;
                for (cut, s) in cuts(&mid, &ops) {
                    let got = boot(b, &s);
                    let ok = match cut.done {
                        d if d < erase || (d == erase && !cut.torn) => {
                            matches!(got, Outcome::Stock(Some(Stock::Two)) | Outcome::Dead(_))
                        }
                        _ => got == Outcome::OdpRecovery,
                    };
                    assert!(ok, "{m:?} {bad:?} {cut:?} {got:?}");
                }
                let all = cuts(&mid, &ops);
                assert_eq!(boot(b, &all[0].1), Outcome::Stock(Some(Stock::Two)));
                assert_eq!(boot(b, &end), Outcome::OdpRecovery, "{m:?} {bad:?}");

                // After recovery consumed `odp_recovery`, recovery boots
                // until a slot is installed.
                let mut env = migration_env();
                env.remove("odp_recovery");
                let mut s = end.clone();
                write_bootenv(&mut s, b.odp, &env);
                assert_eq!(boot(b, &s), Outcome::OdpRecovery);

                write_element(&mut s, &b.odp.kernel_a, &odp_kernel("ODP 3.5.0")).unwrap();
                policy::install(&mut env, Slot::A, b"3.5.0").unwrap();
                write_bootenv(&mut s, b.odp, &env);
                assert_eq!(boot(b, &s), Outcome::OdpSlot(Slot::A));

                // A stock kernel in slot 2 wins over `bootenv`.
                let kernel = element("BootRom", &stock_kernel(b.stock), Checksum::WithPayloadSum);
                s.put(&b.stock.kernel(Stock::Two), &kernel);
                assert_eq!(boot(b, &s), Outcome::Stock(Some(Stock::Two)));
            }
        }
    }

    /// A phone in stock mode boots stock from flash through the
    /// migration's writes, and recovery once the RAM-boot module starts
    /// the loader.
    #[test]
    fn migration_from_stock_mode() {
        let old = LoaderId { minor: 4, ..ID };
        for m in MODELS {
            let b = &m.layouts();
            for bad in [&[][..], &[4, 130, 257]] {
                let start = stock_mode(m, bad, Stock::Two, old);
                assert_eq!(boot(b, &start), Outcome::Stock(Some(Stock::Two)));
                let (ops, end) = record(&start, |r| migrate(b, r));
                for (cut, s) in cuts(&start, &ops) {
                    assert_eq!(
                        boot(b, &s),
                        Outcome::Stock(Some(Stock::Two)),
                        "{m:?} {bad:?} {cut:?}"
                    );
                }
                assert_eq!(ram_boot(b, &end), Outcome::OdpRecovery, "{m:?} {bad:?}");
            }
        }
    }

    #[test]
    fn odp_boots_recovery_without_a_good_slot() {
        for m in MODELS {
            let b = &m.layouts();
            let (_, s) = record(&stock(m, &[], Stock::Two), |r| {
                migrate(b, r);
                write_loader(b, r);
            });
            let mut env = migration_env();
            env.remove("odp_recovery");
            policy::install(&mut env, Slot::B, b"3.5.0").unwrap();
            let mut s = s;
            write_bootenv(&mut s, b.odp, &env);
            let mut bad = odp_kernel("ODP 3.5.0");
            bad[100] ^= 1;
            write_element(&mut s, &b.odp.kernel_b, &bad).unwrap();
            assert_eq!(boot(b, &s), Outcome::OdpRecovery);

            let [first, second] = b.odp.recovery_copies().map(|c| c.offset / BLOCK);
            s.erase(first);
            assert_eq!(boot(b, &s), Outcome::OdpRecovery);
            s.erase(second);
            assert_eq!(boot(b, &s), Outcome::Dead(Dead::Recovery));
        }
    }
}
