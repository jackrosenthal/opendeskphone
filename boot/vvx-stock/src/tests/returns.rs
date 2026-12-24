use std::collections::BTreeMap;
use std::format;
use std::vec;
use std::vec::Vec;

use odp_boot_recovery::Error;
use odp_boot_slot_install::{Chip, NandMut};
use odp_boot_slots::nand::{Nand, PAGE_LEN};
use odp_boot_slots::{Env, Slot};
use odp_boot_ubi::Volume;
use odp_vvx_boot::bbm::BBM_PAGES;
use odp_vvx_boot::bootblock::{self, LoaderId};
use odp_vvx_boot::layout::{BLOCK, Layout, PAGES_PER_BLOCK};
use odp_vvx_boot::sim::sample::{self as boot, Model};
use odp_vvx_boot::sim::{self, Outcome, Recorder, Snapshot, Torn};
use odp_vvx_boot::stock::{self, Slot as Stock};

use crate::{Markers, Phone, Plan, check, check_application, plan, restore, sample};

const MODELS: [(Model, &str); 3] = [
    (boot::VVX400, sample::VVX400),
    (boot::VVX201, sample::VVX201),
    (boot::VVX101, sample::VVX101),
];
const LOADER: LoaderId = LoaderId {
    major: 3,
    minor: 4,
    patch: 4,
};

struct Flash<'a> {
    recorder: Recorder<'a>,
    /// The changes after which the chip stops answering.
    changes: usize,
}

impl<'a> Flash<'a> {
    fn new(snapshot: &'a mut Snapshot) -> Self {
        Flash {
            recorder: Recorder::new(snapshot),
            changes: usize::MAX,
        }
    }

    fn answer(&self) -> Result<(), Failure> {
        match self.recorder.ops.len() < self.changes {
            true => Ok(()),
            false => Err(Failure::Silent),
        }
    }
}

#[derive(Debug, PartialEq)]
enum Failure {
    Torn,
    Silent,
}

impl From<Torn> for Failure {
    fn from(_: Torn) -> Failure {
        Failure::Torn
    }
}

impl Nand for Flash<'_> {
    type Error = Failure;

    fn is_bad(&mut self, block: u32) -> Result<bool, Failure> {
        self.answer()?;
        Ok(self.recorder.is_bad(block)?)
    }

    fn read_page(&mut self, page: u32, buf: &mut [u8; PAGE_LEN]) -> Result<(), Failure> {
        self.answer()?;
        Ok(self.recorder.read_page(page, buf)?)
    }

    fn program_page(&mut self, page: u32, data: &[u8; PAGE_LEN]) -> Result<(), Failure> {
        self.answer()?;
        Ok(self.recorder.program_page(page, data)?)
    }

    fn erase_block(&mut self, block: u32) -> Result<(), Failure> {
        self.answer()?;
        Ok(self.recorder.erase_block(block)?)
    }
}

impl NandMut for Flash<'_> {
    fn mark_bad(&mut self, block: u32) -> Result<(), Failure> {
        self.recorder.snapshot.mark_bad(block);
        Ok(())
    }

    fn answered(e: &Failure) -> bool {
        *e == Failure::Torn
    }
}

impl Markers for Flash<'_> {
    fn markers(&mut self, block: u32) -> Result<[u8; 3], Failure> {
        let is_bad = self.recorder.snapshot.is_marked_bad(block);
        Ok(BBM_PAGES.map(|_| if is_bad { 0 } else { 0xff }))
    }
}

fn phone(model: Model) -> Phone {
    Phone {
        compat: super::phone(model.part, model.revision),
        flash: model.board().layout,
        stock: model.stock,
    }
}

/// The good block of `layout`'s `hwVar`.
fn hwvar(layout: &Layout, bad: &[u32]) -> u32 {
    let mut good = (4..).filter(|b| !bad.contains(b));
    good.nth(layout.hwvar_sector as usize - 4).unwrap()
}

/// A phone with ODP's loader, a confirmed slot A, and recovery.
fn odp(model: Model, bad: &[u32]) -> Snapshot {
    let layout = model.board().layout;
    let mut s = Snapshot::new();
    for &b in bad {
        s.mark_bad(b);
    }
    let block = bootblock::block(|b| bad.contains(&b)).unwrap();
    let loader = bootblock::element(&boot::loader(LOADER)).unwrap();
    s.put(&boot::at(block), &loader);
    let mut page = [0xff; PAGE_LEN];
    page[0x44..0x48].copy_from_slice(&0xf00d_0001u32.to_le_bytes());
    s.put(&boot::at(hwvar(layout, bad)), &page);
    let [first, second] = layout.recovery_copies();
    for part in [layout.kernel_a, first, second] {
        s.put(&part, &boot::odp_kernel(part.name));
    }
    let mut env = Env::new();
    for (k, v) in [("odp_slot", "a"), ("odp_a", "3.4.4")] {
        env.set(k, v.as_bytes()).unwrap();
    }
    boot::write_bootenv(&mut s, layout, &env);
    s
}

fn returns(p: &Phone, s: &mut Snapshot, file: &[u8]) -> (Vec<sim::Op>, Plan) {
    let mut flash = Flash::new(s);
    let plan = plan(file, &p.compat, p.stock, false).unwrap();
    check(&mut flash, p, file, &plan).unwrap();
    check_application(&mut flash, p, file, &plan, &mut || ()).unwrap();
    assert!(flash.recorder.ops.is_empty(), "a check wrote");
    let mut last = 0;
    restore(&mut flash, p, file, &plan, |percent| {
        assert!(percent >= last, "{percent}% after {last}%");
        last = percent;
    })
    .unwrap();
    assert_eq!(last, 100);
    (flash.recorder.ops, plan)
}

fn u32_at(b: &[u8], at: usize) -> usize {
    stock::word(b, at) as usize
}

/// The files' content by inode, from the UBIFS's data nodes.
fn contents(s: &mut Snapshot, p: &Phone) -> BTreeMap<usize, Vec<u8>> {
    let ubi = p.stock.ubi();
    let blocks = ubi.offset / BLOCK..(ubi.offset + ubi.size) / BLOCK;
    let mut flash = Flash::new(s);
    let mut chip = Chip(&mut flash);
    let volume = Volume::attach(&mut chip, blocks, b"UserFiles").unwrap();
    let mut files = BTreeMap::new();
    let mut leb = vec![0; odp_boot_ubi::LEB];
    for n in 0.. {
        // A LEB without a block is free, and the last ones have the files.
        if volume.read(&mut chip, n, 0, &mut leb).is_err() {
            if n as usize >= ubi.size as usize / BLOCK as usize {
                break;
            }
            continue;
        }
        let mut at = 0;
        while at + 24 <= leb.len() && u32_at(&leb, at) == 0x0610_1831 {
            let node = &leb[at..at + u32_at(&leb, at + 16)];
            let crc = crc::Crc::<u32>::new(&crc::CRC_32_JAMCRC).checksum(&node[8..]);
            assert_eq!(crc as usize, u32_at(node, 4), "LEB {n}, offset {at}");
            if node[20] == 1 {
                let mut data = vec![0; u32_at(node, 40)];
                match node[44] {
                    0 => data.copy_from_slice(&node[48..]),
                    1 => {
                        let len = lzokay::decompress::decompress(&node[48..], &mut data);
                        assert_eq!(len, Ok(data.len()));
                    }
                    c => panic!("compressor {c}"),
                }
                files
                    .entry(u32_at(node, 24))
                    .or_insert_with(Vec::new)
                    .extend(data);
            }
            at += node.len().next_multiple_of(8);
        }
    }
    files
}

#[test]
fn returns_each_flash_layout_to_stock() {
    for (model, keys) in MODELS {
        // In a kernel slot, in `recovery`, and in stock's `/ffs0`.
        let ffs0 = model.stock.ubi().offset / BLOCK;
        for bad in [
            vec![],
            vec![model.stock.kernels[1].offset / BLOCK, ffs0 + 3],
        ] {
            let p = phone(model);
            let mut s = odp(model, &bad);
            assert_eq!(sim::boot(&model.layouts(), &s), Outcome::OdpSlot(Slot::A));
            let file = sample::file(keys, model.stock);
            let (_, plan) = returns(&p, &mut s, &file);
            let stock = Outcome::Stock(Some(Stock::Two));
            assert_eq!(sim::boot(&model.layouts(), &s), stock, "{model:?} {bad:?}");

            if let Some(fs) = model.stock.fs(Stock::Two) {
                let want = boot::stock_fs();
                let mut got = vec![0; want.len()];
                odp_boot_slots::nand::read(&mut s, &fs, &mut got).unwrap();
                assert!(got == want, "the SquashFS half");
            }
            let files: Vec<Vec<u8>> = contents(&mut s, &p).into_values().collect();
            let app = &file[plan.application.unwrap()];
            let header = &app[..app.len().min(0x920)];
            for want in sample::APP_FILES
                .map(|(_, data)| data)
                .iter()
                .chain([&header])
            {
                assert!(files.iter().any(|f| f == want), "{model:?} {bad:?}");
            }
        }
    }
}

#[test]
fn a_second_return_writes_the_other_slot() {
    let (model, keys) = MODELS[0];
    let mut s = odp(model, &[]);
    let file = sample::file(keys, model.stock);
    returns(&phone(model), &mut s, &file);
    returns(&phone(model), &mut s, &file);
    let stock = Outcome::Stock(Some(Stock::One));
    assert_eq!(sim::boot(&model.layouts(), &s), stock);
}

#[test]
fn a_power_cut_leaves_recovery_or_stock() {
    for (model, keys) in MODELS {
        let start = odp(model, &[]);
        let mut end = start.clone();
        let file = sample::file(keys, model.stock);
        let (ops, _) = returns(&phone(model), &mut end, &file);
        let mut s = start;
        let sampled = |i: usize| i < 6 || i + 6 > ops.len() || i.is_multiple_of(ops.len() / 12);
        for (i, op) in ops.iter().enumerate() {
            if sampled(i) {
                let mut torn = s.clone();
                torn.tear(op);
                for (s, torn) in [(&s, false), (&torn, true)] {
                    let outcome = sim::boot(&model.layouts(), s);
                    let what = format!("{model:?}: {i} of {}, {torn}: {outcome:?}", ops.len());
                    assert!(!matches!(outcome, Outcome::Dead(_)), "{what}");
                    let is_slot = matches!(outcome, Outcome::OdpSlot(_));
                    assert!(!is_slot || i < 6, "{what}");
                }
            }
            s.apply(op);
        }
    }
}

#[test]
fn a_flash_that_stops_answering_ends_the_return() {
    let (model, keys) = MODELS[0];
    let p = phone(model);
    let file = sample::file(keys, model.stock);
    let plan = plan(&file, &p.compat, p.stock, false).unwrap();
    let mut end = odp(model, &[]);
    let count = returns(&p, &mut end, &file).0.len();
    for changes in [1, 2, 3, count / 2, count - 1] {
        let mut s = odp(model, &[]);
        let mut flash = Flash::new(&mut s);
        flash.changes = changes;
        let result = restore(&mut flash, &p, &file, &plan, |_| ());
        assert_eq!(result, Err(Error::WriteTimeout), "{changes} of {count}");
    }
}

#[test]
fn a_boot_block_needs_a_stock_kernel() {
    let (model, keys) = MODELS[1];
    let p = phone(model);
    let mut s = odp(model, &[]);
    let file = sample::element("BootBlock", keys, 0x20, &boot::u_boot_image());
    let plan = plan(&file, &p.compat, p.stock, false).unwrap();
    let checked = check(&mut Flash::new(&mut s), &p, &file, &plan);
    assert!(matches!(checked, Err(crate::Error::Refusal(_))));

    returns(&p, &mut s, &sample::file(keys, model.stock));
    returns_file(&p, &mut s, &file).unwrap();
    let stock = Outcome::Stock(Some(Stock::Two));
    assert_eq!(sim::boot(&model.layouts(), &s), stock);
    let mut page = [0; PAGE_LEN];
    s.read_page(4 * PAGES_PER_BLOCK, &mut page).unwrap();
    assert_eq!(page[4..stock::HEADER_MIN], file[4..stock::HEADER_MIN]);
}

fn returns_file(p: &Phone, s: &mut Snapshot, file: &[u8]) -> Result<(), Error> {
    let mut flash = Flash::new(s);
    let plan = plan(file, &p.compat, p.stock, false).unwrap();
    assert!(check(&mut flash, p, file, &plan).is_ok());
    restore(&mut flash, p, file, &plan, |_| ())
}

#[test]
fn boot_l1_writes_its_blocks_alone_and_block_0_last() {
    let (model, keys) = MODELS[1];
    let mut s = odp(model, &[]);
    let payload: Vec<u8> = (0..0x3000u32).map(|i| (i * 3) as u8).collect();
    let file = sample::element("BootL1", keys, 0x200, &payload);
    let (ops, _) = returns(&phone(model), &mut s, &file);
    let blocks = ops.iter().map(|op| match op {
        sim::Op::Erase(block) => *block,
        sim::Op::Program(page, _) => page / PAGES_PER_BLOCK,
    });
    assert!(blocks.into_iter().all(|b| b < 4));
    assert!(matches!(ops.last(), Some(sim::Op::Program(1, _))));
    for block in 0..4 {
        let mut got = Vec::new();
        for page in 1..=payload.len().div_ceil(PAGE_LEN) as u32 {
            got.extend(s.read(block * PAGES_PER_BLOCK + page).unwrap());
        }
        assert_eq!(got[..payload.len()], payload, "block {block}");
    }
}
