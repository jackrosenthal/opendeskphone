//! The migration against a stand-in for the stock firmware, its flash in
//! stock's layout, and for the installer.

use std::collections::{BTreeMap, HashMap};
use std::io::{self, Cursor, Read};
use std::net::Ipv4Addr;

use object::write;
use object::{Architecture, BinaryFormat, Endianness, SectionKind};
use odp_boot_slots::download::route::ROUTES;
use odp_boot_slots::store;
use odp_vvx_boot::bootblock::{self, BOOT_IMAGE_MAX, LoaderId};

use odp_vvx_boot::layout::{BLOCK, PAGE, PAGES_PER_BLOCK, Partition};
use odp_vvx_boot::sim::sample::{Model, VVX101, VVX201, VVX400};
use odp_vvx_boot::sim::{self, Layouts, Outcome, Snapshot, sample};
use odp_vvx_boot::stock::{self, Slot};
use odp_vvx_migrate::protocol::{LOADER, RECOVERY as RECOVERY_IMAGE, Status, Step};
use odp_vvx_migrate::ramboot;
use opendeskphone_hal::memnand::{MemNand, Op};
use opendeskphone_hal::{self as hal, Mtd};
use sha2::{Digest, Sha256};

use crate::steps::{Args, Failure, migrate, migration_env};
use crate::system::{Entry, Installer, System};

const ID: LoaderId = LoaderId {
    major: 3,
    minor: 5,
    patch: 0,
};
const PAGE_LEN: usize = PAGE as usize;

fn sha256(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

/// What a program leaves in a page's out-of-band bytes: ECC bytes, never
/// the bad block mark.
fn program_oob(data: &[u8], oob: &mut [u8]) {
    oob[3] = data.iter().fold(0, |a, b| a ^ b);
}

/// A RAM-boot module with nothing but its `.odp_image`.
fn module() -> Vec<u8> {
    let mut o = write::Object::new(BinaryFormat::Elf, Architecture::Arm, Endianness::Little);
    let id = o.add_section(
        Vec::new(),
        b".odp_image".to_vec(),
        SectionKind::ReadOnlyData,
    );
    let mut data = b"ODPI".to_vec();
    data.resize(8 + BOOT_IMAGE_MAX, 0);
    o.append_section_data(id, &data, 4);
    o.write().unwrap()
}

/// A copy of `BootL1`'s block: page 0 erased, then a boot image with the
/// version mark.
fn bootl1(code: &[u8]) -> Vec<u8> {
    let mut block = vec![0xff; PAGE_LEN];
    block.extend(bootblock::wrap(code));
    block
}

fn bootl1_code() -> Vec<u8> {
    let mut code = b"\0\0\0\0@#()BOOT1: 1.2.3\0".to_vec();
    code.resize(0x4000, 0x11);
    code
}

/// The flash a stock `model` starts from: `sample::stock` with `BootL1`.
fn stock_flash(model: Model, bad: &[u32], slot: Slot) -> Snapshot {
    with_bootl1(sample::stock(model, bad, slot), bad)
}

fn with_bootl1(mut s: Snapshot, bad: &[u32]) -> Snapshot {
    for b in (0..4).filter(|b| !bad.contains(b)) {
        s.put(&sample::at(b), &bootl1(&bootl1_code()));
    }
    s
}

/// Stock's partitions in `stock`, but `ubi-nand`, which the migration
/// leaves alone, with their first blocks and their blocks.
fn parts(stock: &stock::Layout) -> impl Iterator<Item = (&'static str, u32, u32)> {
    stock
        .partitions
        .iter()
        .filter(|p| p.name != "ubi-nand")
        .map(|p| (p.name, p.offset / BLOCK, p.size / BLOCK))
}

/// The partition of `stock` that holds `page` of the whole flash.
fn part_of(stock: &stock::Layout, page: u32) -> Partition {
    *stock
        .partitions
        .iter()
        .find(|p| (p.offset / PAGE..(p.offset + p.size) / PAGE).contains(&page))
        .unwrap()
}

fn load(stock: &stock::Layout, s: &Snapshot) -> MemNand {
    let sizes: Vec<(&str, u32)> = stock
        .partitions
        .iter()
        .map(|p| (p.name, p.size / BLOCK))
        .collect();
    let nand = MemNand::with_layout(PAGE, BLOCK, &sizes, Vec::new()).with_oob(64, program_oob);
    for (name, first, n) in parts(stock) {
        let pages = first * PAGES_PER_BLOCK..(first + n) * PAGES_PER_BLOCK;
        let data: Vec<u8> = pages.flat_map(|p| s.read(p).unwrap()).collect();
        nand.load(name, &data);
        for b in 0..n {
            if s.is_marked_bad(first + b) {
                nand.set_bad(name, b as usize);
            }
        }
    }
    nand
}

/// The flash as `sim` sees `nand`.
fn snapshot(stock: &stock::Layout, nand: &MemNand) -> Snapshot {
    let mut s = Snapshot::new();
    for (name, first, n) in parts(stock) {
        for b in 0..n {
            if nand.is_bad(name, b as usize) {
                s.mark_bad(first + b);
            }
        }
        for p in 0..n * PAGES_PER_BLOCK {
            let raw = nand.raw_page(name, p as usize);
            let page: &[u8; PAGE_LEN] = raw[..PAGE_LEN].try_into().unwrap();
            if page.iter().any(|&b| b != 0xff) {
                s.program(first * PAGES_PER_BLOCK + p, page);
            }
        }
    }
    s
}

/// `ops` as `sim`'s operations, by page and block in the whole flash.
fn sim_ops(stock: &stock::Layout, ops: &[Op]) -> Vec<sim::Op> {
    let first = |part: &str| parts(stock).find(|(n, ..)| *n == part).unwrap().1;
    let mut out = Vec::new();
    for op in ops {
        match op {
            Op::Erase { part, offset } => {
                out.push(sim::Op::Erase(
                    first(part) + (*offset / u64::from(BLOCK)) as u32,
                ));
            }
            Op::Write { part, offset, data } => {
                let page = first(part) * PAGES_PER_BLOCK + (*offset / u64::from(PAGE)) as u32;
                for (i, chunk) in data.chunks(PAGE_LEN).enumerate() {
                    let mut p = [0xff; PAGE_LEN];
                    p[..chunk.len()].copy_from_slice(chunk);
                    out.push(sim::Op::Program(page + i as u32, Box::new(p)));
                }
            }
            other => panic!("unexpected {other:?}"),
        }
    }
    out
}

struct Phone {
    stock: &'static stock::Layout,
    nand: MemNand,
    files: HashMap<&'static str, String>,
    ffs0: Vec<(&'static str, Vec<u8>)>,
    bootrom: Option<Vec<u8>>,
    processes: Vec<&'static str>,
    stopped: Vec<&'static str>,
    resumed: bool,
    fed: bool,
    synced: bool,
    module: Option<Vec<u8>>,
    init_error: Option<i32>,
}

impl Phone {
    fn new(stock: &'static stock::Layout, flash: &Snapshot) -> Phone {
        let files = [
            ("/proc/sys/kernel/osrelease", "2.6.27.18\n"),
            ("/proc/sys/kernel/version", "#1 PREEMPT Fri Jan 9 2015\n"),
            (
                "/proc/kallsyms",
                "c0008000 T stext\nc0034a10 T printk\nc0039f00 t __arm_ioremap_pfn\n\
                 c0039f80 T __arm_ioremap\n",
            ),
            ("/proc/cmdline", "console=ttyAMA0,115200 startType=2"),
            (
                "/proc/mtd",
                "dev:    size   erasesize  name\nmtd0: 00800000 00020000 \"uboot-config-nand\"\n",
            ),
            (
                "/proc/cpuinfo",
                "Processor : ARMv6-compatible processor rev 7 (v6l)\n",
            ),
            (
                "/proc/mounts",
                "rootfs / rootfs rw 0 0\nubi1:ffs0 /ffs0 ubifs rw 0 0\n",
            ),
            (
                "/proc/meminfo",
                "MemTotal: 236000 kB\nMemFree: 30000 kB\nCached: 20000 kB\n",
            ),
        ];
        Phone {
            stock,
            nand: load(stock, flash),
            files: files.into_iter().map(|(k, v)| (k, v.into())).collect(),
            ffs0: vec![
                ("phone.id", b"0004f2010203".to_vec()),
                ("cfg/OCSP.cfg", vec![7; 1000]),
                ("phone.app", (0..5000u32).map(|i| i as u8).collect()),
            ],
            bootrom: Some((0..0x1_0000u32).map(|i| (i % 251) as u8).collect()),
            processes: vec!["polylauncher", "polyupdater", "polyapp"],
            stopped: Vec::new(),
            resumed: false,
            fed: false,
            synced: false,
            module: None,
            init_error: None,
        }
    }

    /// Sets OOB byte 0 of `page` of the whole flash, as a mark the
    /// kernel does not see.
    fn mark(&self, page: u32) {
        let part = part_of(self.stock, page);
        let n = (page - part.offset / PAGE) as usize;
        let mut raw = self.nand.raw_page(part.name, n);
        raw[PAGE_LEN] = 0;
        self.nand.set_raw_page(part.name, n, &raw);
    }
}

impl System for Phone {
    fn mtd(&mut self) -> &mut dyn Mtd {
        &mut self.nand
    }

    fn oob(&mut self, index: u32, offset: u64) -> io::Result<[u8; 64]> {
        let raw = self.nand.raw_page(
            self.stock.partitions[index as usize].name,
            (offset / u64::from(PAGE)) as usize,
        );
        Ok(raw[PAGE_LEN..].try_into().unwrap())
    }

    fn read(&mut self, path: &str) -> io::Result<Vec<u8>> {
        self.files
            .get(path)
            .map(|s| s.clone().into_bytes())
            .ok_or_else(|| io::ErrorKind::NotFound.into())
    }

    fn files(&mut self, dir: &str) -> io::Result<Vec<Entry>> {
        assert_eq!(dir, "/ffs0");
        Ok(self
            .ffs0
            .iter()
            .map(|(path, data)| Entry {
                path: (*path).into(),
                len: data.len() as u64,
                mode: 0o644,
                mtime: 1_420_070_400,
            })
            .collect())
    }

    fn open(&mut self, path: &str) -> io::Result<Box<dyn Read>> {
        let name = path.strip_prefix("/ffs0/").unwrap();
        let (_, data) = self.ffs0.iter().find(|(n, _)| *n == name).unwrap();
        Ok(Box::new(Cursor::new(data.clone())))
    }

    fn peek(&mut self, addr: u32, words: usize) -> io::Result<Vec<u32>> {
        Ok((0..words as u32).map(|i| addr ^ i).collect())
    }

    fn phys(&mut self, _addr: u32, len: usize) -> io::Result<Vec<u8>> {
        match &self.bootrom {
            Some(rom) => Ok(rom[..len].to_vec()),
            None => Err(io::Error::other("the read ended with signal 7")),
        }
    }

    fn stop(&mut self, name: &str) -> io::Result<usize> {
        let found: Vec<_> = self
            .processes
            .iter()
            .filter(|p| **p == name)
            .copied()
            .collect();
        self.stopped.extend(&found);
        Ok(found.len())
    }

    fn resume(&mut self) {
        self.resumed = true;
    }

    fn feed_watchdog(&mut self) -> io::Result<bool> {
        self.fed = true;
        Ok(true)
    }

    fn address(&mut self, _server: Ipv4Addr) -> io::Result<Ipv4Addr> {
        Ok(Ipv4Addr::new(10, 0, 4, 17))
    }

    fn sync(&mut self) {
        self.synced = true;
    }

    fn init_module(&mut self, module: &[u8]) -> io::Result<()> {
        self.module = Some(module.to_vec());
        match self.init_error {
            Some(errno) => Err(io::Error::from_raw_os_error(errno)),
            None => Ok(()),
        }
    }
}

#[derive(Default)]
struct Visit {
    files: HashMap<&'static str, Vec<u8>>,
    backups: BTreeMap<String, Vec<u8>>,
    statuses: Vec<Status>,
    /// The step whose start the installer refuses, and whether it
    /// refuses `ramboot done`.
    stop_at: Option<Step>,
    stop_ready: bool,
    /// The installer answers a wrong SHA-256 for this backup.
    garble: Option<&'static str>,
    /// Each step's flash operations, when recorded.
    nand: Option<MemNand>,
    ops: Vec<(Step, Vec<Op>)>,
}

impl Visit {
    fn file_ops(&mut self) {
        let Some(nand) = &self.nand else { return };
        let step = self.statuses.iter().rev().find_map(|s| match s {
            Status::Running {
                step, done: None, ..
            } => Some(*step),
            _ => None,
        });
        if let Some(step) = step {
            self.ops.push((step, nand.take_ops()));
        }
    }

    fn ops(&self, step: Step) -> Vec<Op> {
        self.ops
            .iter()
            .filter(|(s, _)| *s == step)
            .flat_map(|(_, ops)| ops.clone())
            .collect()
    }
}

impl Installer for Visit {
    fn fetch(&mut self, name: &str) -> Result<Vec<u8>, String> {
        self.files
            .get(name)
            .cloned()
            .ok_or_else(|| format!("{name}: 404"))
    }

    fn backup(&mut self, name: &str, len: u64, data: &mut dyn Read) -> Result<[u8; 32], String> {
        let mut stored = Vec::new();
        data.read_to_end(&mut stored).map_err(|e| e.to_string())?;
        assert_eq!(stored.len() as u64, len, "{name}");
        let mut sha = sha256(&stored);
        if self.garble == Some(name) {
            sha[0] ^= 1;
        }
        self.backups.insert(name.into(), stored);
        Ok(sha)
    }

    fn report(&mut self, status: &Status) -> Result<bool, String> {
        if matches!(status, Status::Running { done: None, .. } | Status::Ready) {
            self.file_ops();
        }
        self.statuses.push(status.clone());
        Ok(match status {
            Status::Running {
                step, done: None, ..
            } => Some(*step) != self.stop_at,
            Status::Ready => !self.stop_ready,
            _ => true,
        })
    }
}

struct Bench {
    layouts: Layouts,
    start: Snapshot,
    phone: Phone,
    visit: Visit,
    args: Args,
}

impl Bench {
    /// A VVX 400.
    fn new(bad: &[u32], slot: Slot) -> Bench {
        Bench::of(VVX400, bad, slot)
    }

    fn of(model: Model, bad: &[u32], slot: Slot) -> Bench {
        Bench::from(model, stock_flash(model, bad, slot))
    }

    fn from(model: Model, start: Snapshot) -> Bench {
        let loader = sample::loader(ID);
        let recovery = sample::odp_kernel("recovery");
        let args = Args {
            model: model.board().name,
            loader_sha256: sha256(&loader),
            recovery_sha256: sha256(&recovery),
            force: false,
            package: None,
            module: module(),
        };
        let visit = Visit {
            files: [(LOADER, loader), (RECOVERY_IMAGE, recovery)].into(),
            ..Visit::default()
        };
        Bench {
            layouts: model.layouts(),
            phone: Phone::new(model.stock, &start),
            start,
            visit,
            args,
        }
    }

    /// The flash as `sim` sees the phone's.
    fn flash(&self) -> Snapshot {
        snapshot(self.layouts.stock, &self.phone.nand)
    }

    /// What the phone starts from its flash.
    fn boots(&self) -> Outcome {
        sim::boot(&self.layouts, &self.flash())
    }

    /// Restarts the phone from `self.start`.
    fn reload(&mut self) {
        self.phone = Phone::new(self.layouts.stock, &self.start);
    }

    fn run(&mut self) -> Result<(), Failure> {
        migrate(&mut self.phone, &mut self.visit, &self.args)
    }

    /// Runs with every flash operation recorded by step.
    fn run_recorded(&mut self) -> Result<(), Failure> {
        self.phone.nand.record_ops();
        self.visit.nand = Some(self.phone.nand.clone());
        let outcome = self.run();
        self.visit.file_ops();
        outcome
    }

    fn steps_started(&self) -> Vec<Step> {
        self.visit
            .statuses
            .iter()
            .filter_map(|s| match s {
                Status::Running {
                    step, done: None, ..
                } => Some(*step),
                _ => None,
            })
            .collect()
    }

    /// Runs the migration, which must fail in `step` with the flash as it
    /// was; answers why.
    fn refused(&mut self, step: Step) -> String {
        let before = self.phone.nand.snapshot();
        let failure = self.run().unwrap_err();
        assert_eq!(failure.step, step, "{}", failure.why);
        assert!(
            failure.why.ends_with("; flash unchanged"),
            "{}",
            failure.why
        );
        assert!(self.phone.nand.snapshot() == before);
        assert!(self.phone.stopped.is_empty());
        assert_eq!(self.phone.module, None);
        assert_eq!(
            self.visit.statuses.last(),
            Some(&Status::Failed {
                step,
                why: failure.why.clone()
            })
        );
        failure.why
    }

    /// Runs the migration, which must fail in `step`, with stock's
    /// processes going on and stock still starting.
    fn failed(&mut self, step: Step) -> String {
        let failure = self.run().unwrap_err();
        assert_eq!(failure.step, step, "{}", failure.why);
        assert!(
            failure
                .why
                .ends_with("stock starts as before, and the migration can run again"),
            "{}",
            failure.why
        );
        assert!(self.phone.resumed);
        assert!(matches!(self.boots(), Outcome::Stock(Some(_))));
        failure.why
    }

    fn manifest(&self) -> String {
        String::from_utf8(self.visit.backups["manifest"].clone()).unwrap()
    }
}

/// `len` bytes from the start of `name`, skipping bad blocks.
fn read_part(nand: &mut MemNand, name: &str, len: usize) -> Vec<u8> {
    let mut p = nand.open(name).unwrap();
    let mut buf = vec![0; len];
    hal::read_skip_bad(p.as_mut(), 0, &mut buf).unwrap();
    buf
}

#[test]
fn migrates_a_phone() {
    let mut b = Bench::new(&[5, 65, 129, 256, 321], Slot::One);
    let kernel = sim::sample::element(
        "BootRom",
        &sample::stock_kernel(&stock::VVX400),
        stock::Checksum::WithPayloadSum,
    );
    b.run().unwrap();

    assert_eq!(b.steps_started(), Step::ALL);
    assert_eq!(b.visit.statuses.last(), Some(&Status::Ready));
    assert_eq!(b.phone.stopped, ["polylauncher", "polyupdater", "polyapp"]);
    assert!(b.phone.fed && b.phone.synced && !b.phone.resumed);
    let loader = &b.visit.files[LOADER];
    assert_eq!(
        b.phone.module.as_deref(),
        Some(&ramboot::patch_module(&module(), loader).unwrap()[..])
    );

    let flash = b.flash();
    let [one, two] = b.layouts.stock.kernels;
    assert_eq!(b.boots(), Outcome::Stock(Some(Slot::Two)));
    // Slot 2 holds the element whole, from its first block, as stock's
    // updater writes it.
    assert_eq!(read_part(&mut b.phone.nand, two.name, kernel.len()), kernel);
    assert!(
        b.phone.nand.contents(one.name)[..BLOCK as usize]
            .iter()
            .all(|&x| x == 0xff)
    );

    // The recovery program skips block 129, and the boot state's first copy
    // block 256.
    let recovery = &b.visit.files[RECOVERY_IMAGE];
    let rel = (b.layouts.odp.recovery.offset - one.offset) as usize;
    let slot1 = b.phone.nand.contents(one.name);
    let block = BLOCK as usize;
    let skipped = [
        &slot1[rel..rel + block],
        &slot1[rel + 2 * block..rel + block + recovery.len()],
    ]
    .concat();
    assert_eq!(skipped, *recovery);
    let mut s = flash.clone();
    let mut f = odp_boot_slots::nand::PartFlash {
        nand: &mut s,
        part: b.layouts.odp.bootenv,
    };
    assert_eq!(store::load(&mut f).env, Some(sample::migration_env()));
    assert_eq!(migration_env(None), sample::migration_env());

    let backups: Vec<&str> = b.visit.backups.keys().map(String::as_str).collect();
    assert_eq!(
        backups,
        [
            "bootrom.bin",
            "cmdline",
            "cpuinfo",
            "ffs0.tar",
            "kallsyms",
            "manifest",
            "mtd",
            "mtd0-boot.bin",
            "mtd0-boot.oob",
            "regs",
            "stock-kernel.bin",
            "uname",
        ]
    );
    let mtd0 = &b.visit.backups["mtd0-boot.bin"];
    let uboot_config = b.layouts.stock.uboot_config().name;
    assert_eq!(mtd0[..], b.phone.nand.contents(uboot_config)[..0x28_0000]);
    let oob = &b.visit.backups["mtd0-boot.oob"];
    assert_eq!(oob.len(), 0x28_0000 / PAGE_LEN * 64);
    // Block 5's page 0 carries the kernel's bad block mark.
    assert_eq!(oob[5 * 64 * 64], 0);
    assert_eq!(b.visit.backups["stock-kernel.bin"], kernel);
    let mut tar = tar::Archive::new(&b.visit.backups["ffs0.tar"][..]);
    let files: Vec<(String, Vec<u8>)> = tar
        .entries()
        .unwrap()
        .map(|e| {
            let mut e = e.unwrap();
            let mut data = Vec::new();
            e.read_to_end(&mut data).unwrap();
            (e.path().unwrap().to_string_lossy().into_owned(), data)
        })
        .collect();
    let want: Vec<(String, Vec<u8>)> = b
        .phone
        .ffs0
        .iter()
        .map(|(n, d)| ((*n).into(), d.clone()))
        .collect();
    assert_eq!(files, want);

    let manifest = b.manifest();
    let lines: Vec<&str> = manifest.lines().collect();
    for line in [
        "model VVX400",
        "hwdesc 21 00:04:f2:01:02:03 3111-46157-002;3;14",
        "bad-blocks 5,65,129,256,321",
        "marked-blocks 5,65,129,256,321",
        "bootblock-payload u-boot",
        "stock-slot 1",
        "loader 3.5.0",
    ] {
        assert!(lines.contains(&line), "{line}\n{manifest}");
    }
    for (name, data) in &b.visit.backups {
        if name != "manifest" {
            let line = format!("file {name} {} {}", data.len(), hex::encode(sha256(data)));
            assert!(lines.contains(&line.as_str()), "{line}");
        }
    }
}

#[test]
fn migrates_an_entry_phone() {
    let mut b = Bench::of(VVX201, &[5, 65, 112, 161], Slot::One);
    b.phone.mark(152 * PAGES_PER_BLOCK + 63);
    b.run().unwrap();
    assert_eq!(b.boots(), Outcome::Stock(Some(Slot::Two)));

    let one = b.layouts.stock.kernels[0];
    let recovery = &b.visit.files[RECOVERY_IMAGE];
    let rel = (b.layouts.odp.recovery.offset - one.offset) as usize;
    let slot1 = b.phone.nand.contents(one.name);
    let block = BLOCK as usize;
    let skipped = [
        &slot1[rel..rel + block],
        &slot1[rel + 2 * block..rel + block + recovery.len()],
    ]
    .concat();
    assert_eq!(skipped, *recovery);
    let mut f = odp_boot_slots::nand::PartFlash {
        nand: &mut b.flash(),
        part: b.layouts.odp.bootenv,
    };
    assert_eq!(store::load(&mut f).env, Some(sample::migration_env()));

    assert_eq!(b.visit.backups["mtd0-boot.bin"].len(), 0x2a_0000);
    let manifest = b.manifest();
    for line in [
        "model VVX201",
        "hwdesc 24 00:04:f2:01:02:03 3111-40450-001;1;14",
        "marked-blocks 5,65,112,152,161",
    ] {
        assert!(manifest.lines().any(|l| l == line), "{line}\n{manifest}");
    }

    let mut b = Bench::of(VVX201, &[], Slot::Two);
    b.phone.mark(151 * PAGES_PER_BLOCK + 63);
    let why = b.refused(Step::Check);
    assert!(why.contains("disagree on blocks 151"), "{why}");
}

/// `len` bytes from the start of `part` in `s`, skipping bad blocks.
fn read_skip_bad(s: &Snapshot, part: &Partition, len: usize) -> Vec<u8> {
    let first = part.offset / BLOCK;
    (first..first + part.size / BLOCK)
        .filter(|&b| !s.is_marked_bad(b))
        .flat_map(|b| b * PAGES_PER_BLOCK..(b + 1) * PAGES_PER_BLOCK)
        .flat_map(|p| s.read(p).unwrap())
        .take(len)
        .collect()
}

/// The VVX 101's slots in two halves each, and `recovery` across slot 1's
/// halves.
#[test]
fn migrates_a_split_slot() {
    let mut b = Bench::of(VVX101, &[33, 97, 161, 225], Slot::One);
    b.run().unwrap();
    assert_eq!(b.boots(), Outcome::Stock(Some(Slot::Two)));

    let flash = b.flash();
    let mut fs = sample::stock_fs();
    fs.resize(fs.len().next_multiple_of(PAGE_LEN), 0xff);
    let two = b.layouts.stock.fs(Slot::Two).unwrap();
    assert_eq!(read_skip_bad(&flash, &two, fs.len()), fs);
    let recovery = &b.visit.files[RECOVERY_IMAGE];
    for copy in b.layouts.odp.recovery_copies() {
        assert_eq!(read_skip_bad(&flash, &copy, recovery.len()), *recovery);
    }

    let kernel = &b.visit.backups["stock-kernel.bin"];
    let element = kernel.len() - fs.len();
    assert_eq!(kernel[element..], fs);
    let line = format!("stock-fs {element} {}", fs.len());
    assert!(b.manifest().lines().any(|l| l == line), "{line}");
}

#[test]
fn saves_where_the_package_is() {
    let mut b = Bench::of(VVX400, &[], Slot::One);
    let routes = "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\n\
                  eth0\t0004000A\t00000000\t0001\t0\t0\t0\t00FFFFFF\n\
                  eth0\t00000000\t0104000A\t0003\t0\t0\t0\t00000000\n";
    b.phone.files.insert(ROUTES, routes.into());
    let sha256 = "5a".repeat(32);
    b.args.package = Some(format!("10.0.7.2:41234/4096/{sha256}").parse().unwrap());
    b.run().unwrap();
    let mut f = odp_boot_slots::nand::PartFlash {
        nand: &mut b.flash(),
        part: b.layouts.odp.bootenv,
    };
    let env = store::load(&mut f).env.unwrap();
    let want = format!("10.0.4.17/24 10.0.4.1 10.0.7.2:41234 4096 {sha256}");
    assert_eq!(env.get("odp_tftp"), Some(want.as_bytes()));
}

#[test]
fn refuses_another_models_firmware() {
    let mut b = Bench::of(VVX201, &[], Slot::Two);
    b.args.model = "VVX400";
    b.args.force = true;
    let why = b.refused(Step::Check);
    assert!(why.contains("the flash is 0x8000000 bytes"), "{why}");

    let mut b = Bench::of(VVX201, &[], Slot::Two);
    b.args.model = "VVX150";
    let why = b.refused(Step::Check);
    assert!(why.contains("not the VVX150"), "{why}");
    b.args.force = true;
    b.run().unwrap();
}

#[test]
fn a_kernel_in_slot_2_stays() {
    let mut b = Bench::new(&[], Slot::Two);
    b.run_recorded().unwrap();
    assert_eq!(b.visit.ops(Step::Normalize), []);
    assert_eq!(b.phone.stopped.len(), 3);
    assert_eq!(b.boots(), Outcome::Stock(Some(Slot::Two)));
    assert!(b.manifest().lines().any(|l| l == "stock-slot 2"));
}

#[test]
fn refuses_what_the_check_finds() {
    type Change = fn(&mut Bench);
    let cases: [(Change, &str); 20] = [
        (
            |b| {
                b.phone
                    .files
                    .insert("/proc/sys/kernel/osrelease", "2.6.32\n".into())
                    .map(drop)
                    .unwrap()
            },
            "not 2.6.27.18",
        ),
        (
            |b| {
                b.phone
                    .files
                    .insert("/proc/sys/kernel/version", "#1 Fri Jan 9\n".into())
                    .map(drop)
                    .unwrap()
            },
            "not preemptible",
        ),
        (
            |b| {
                b.phone
                    .files
                    .insert("/proc/kallsyms", "c0034a10 T printk\n".into())
                    .map(drop)
                    .unwrap()
            },
            "lacks __arm_ioremap",
        ),
        (
            |b| {
                b.phone
                    .files
                    .insert("/proc/mounts", "ubi1:ffs0 /ffs0 jffs2 rw 0 0\n".into())
                    .map(drop)
                    .unwrap()
            },
            "/ffs0 is not mounted from UBI",
        ),
        (
            |b| {
                b.phone
                    .files
                    .insert(
                        "/proc/meminfo",
                        "MemFree: 1000 kB\nCached: 2000 kB\n".into(),
                    )
                    .map(drop)
                    .unwrap()
            },
            "RAM free",
        ),
        (
            |b| b.phone.mark(100 * PAGES_PER_BLOCK + 63),
            "disagree on blocks 100",
        ),
        (
            |b| b.phone.mark(327 * PAGES_PER_BLOCK + 1),
            "disagree on blocks 327",
        ),
        (
            |b| {
                let mut code = bootl1_code();
                code[0x100..0x10a].copy_from_slice(b"No DSA Key");
                b.start.erase(2);
                b.start.put(&sample::at(2), &bootl1(&code));
                b.reload();
            },
            "security build",
        ),
        (
            |b| {
                let mut code = bootl1_code();
                code[0x100] ^= 1;
                b.start.erase(3);
                b.start.put(&sample::at(3), &bootl1(&code));
                b.reload();
            },
            "copies of BootL1 differ",
        ),
        (
            |b| {
                b.start.erase(0);
                b.start.put(&sample::at(0), &[0; 16]);
                b.reload();
            },
            "page 0 of BootL1's block 0",
        ),
        (
            |b| {
                b.start.erase(1);
                b.start.put(&sample::at(1), &bootl1(&[0x11; 0x4000]));
                b.reload();
            },
            "lacks its version mark",
        ),
        (|b| b.args.model = "VVX410", "not the VVX410"),
        (
            |b| {
                let block = 20;
                let mut page = [0xff; PAGE_LEN];
                page[..6].copy_from_slice(&[0x00, 0x04, 0xf2, 1, 2, 3]);
                let text = b"Part number=3111-46162-001;Revision=1;Region=14;";
                page[6..6 + text.len()].copy_from_slice(text);
                b.start.erase(block);
                b.start.put(&sample::at(block), &page);
                b.reload();
                b.args.force = true;
            },
            "display Open Desk Phone does not drive",
        ),
        (|b| b.args.loader_sha256[0] ^= 1, "the loader arrived with"),
        (
            |b| {
                let image = bootblock::wrap(&[0; 64]);
                b.args.loader_sha256 = sha256(&image);
                b.visit.files.insert(LOADER, image);
            },
            "no loader id",
        ),
        (
            |b| b.args.recovery_sha256[0] ^= 1,
            "the recovery program arrived with",
        ),
        (
            |b| {
                let image = sample::stock_kernel(&stock::VVX400);
                b.args.recovery_sha256 = sha256(&image);
                b.visit.files.insert(RECOVERY_IMAGE, image);
            },
            "the recovery program: unsupported image",
        ),
        (|b| b.args.module.clear(), "lacks the RAM-boot module"),
        (
            |b| {
                b.start.erase(b.layouts.stock.kernels[1].offset / BLOCK);
                b.reload();
            },
            "neither stock slot",
        ),
        (
            |b| {
                let other = sample::element(
                    "BootRom",
                    &sample::odp_kernel("other"),
                    stock::Checksum::WithPayloadSum,
                );
                b.start.put(&b.layouts.stock.kernels[0], &other);
                b.reload();
            },
            "different valid kernels",
        ),
    ];
    for (change, want) in cases {
        let mut b = Bench::new(&[], Slot::Two);
        change(&mut b);
        let why = b.refused(Step::Check);
        assert!(why.contains(want), "{want:?}: {why}");
    }
}

#[test]
fn takes_marks_outside_the_writes() {
    let mut b = Bench::new(&[], Slot::Two);
    b.phone.mark(328 * PAGES_PER_BLOCK + 63);
    b.args.model = "VVX410";
    b.args.force = true;
    b.phone.bootrom = None;
    b.run().unwrap();
    let manifest = b.manifest();
    assert!(
        manifest.lines().any(|l| l == "marked-blocks 328"),
        "{manifest}"
    );
    assert!(manifest.lines().any(|l| l == "model VVX400"), "{manifest}");
    assert!(
        manifest.lines().any(|l| l.starts_with("no bootrom.bin ")),
        "{manifest}"
    );
}

#[test]
fn a_wrong_backup_stops_with_the_flash_unchanged() {
    let mut b = Bench::new(&[], Slot::One);
    b.visit.garble = Some("ffs0.tar");
    let why = b.refused(Step::Backup);
    assert!(why.contains("ffs0.tar: the installer stored"), "{why}");
    assert!(!b.visit.backups.contains_key("manifest"));
}

#[test]
fn a_file_that_grows_stops_the_backup() {
    let mut b = Bench::new(&[], Slot::One);
    let entries = b.phone.files("/ffs0").unwrap();
    b.phone.ffs0[0].1.push(b'!');
    let mut archive = crate::tar::Archive::new(&mut b.phone, "/ffs0", &entries);
    let err = archive.read_to_end(&mut Vec::new()).unwrap_err();
    assert!(err.to_string().contains("phone.id grew"), "{err}");
}

#[test]
fn the_installer_stops_a_later_step() {
    let mut b = Bench::new(&[], Slot::One);
    b.visit.stop_at = Some(Step::Recovery);
    let why = b.failed(Step::Recovery);
    assert!(
        why.starts_with("the installer stopped the migration"),
        "{why}"
    );
    assert_eq!(b.boots(), Outcome::Stock(Some(Slot::Two)));
    assert_eq!(b.phone.module, None);
}

#[test]
fn a_copy_that_does_not_read_back_keeps_slot_1() {
    let mut b = Bench::new(&[], Slot::One);
    b.phone
        .nand
        .corrupt_writes(b.layouts.stock.kernels[1].name, 1);
    let why = b.failed(Step::Normalize);
    assert!(why.contains("did not read back"), "{why}");
    assert_eq!(b.boots(), Outcome::Stock(Some(Slot::One)));
}

#[test]
fn ramboot_failures_leave_stock() {
    let mut b = Bench::new(&[], Slot::One);
    b.visit.stop_ready = true;
    b.failed(Step::Ramboot);
    assert_eq!(b.phone.module, None);

    let mut b = Bench::new(&[], Slot::One);
    b.phone.init_error = Some(libc::EINVAL);
    let why = b.failed(Step::Ramboot);
    assert!(why.starts_with("init_module: "), "{why}");
    assert!(b.phone.module.is_some());
    assert_eq!(
        b.visit.statuses[b.visit.statuses.len() - 2..],
        [
            Status::Ready,
            Status::Failed {
                step: Step::Ramboot,
                why,
            }
        ]
    );
}

/// Each power cut leaves stock starting, as [`sim`] models the start,
/// and the flash the migration leaves starts the recovery program once the
/// loader is written.
#[test]
fn power_cuts_keep_stock() {
    for (model, bad) in [
        (VVX400, &[][..]),
        (VVX400, &[4, 70, 130, 257, 321]),
        (VVX201, &[4, 70, 113, 161]),
        (VVX101, &[4, 70, 97, 113, 225]),
    ] {
        let mut b = Bench::of(model, bad, Slot::One);
        b.run_recorded().unwrap();
        for step in [Step::Check, Step::Backup, Step::Ramboot] {
            assert_eq!(b.visit.ops(step), [], "{step:?}");
        }

        let normalize = sim_ops(b.layouts.stock, &b.visit.ops(Step::Normalize));
        let slot2 = (b.layouts.stock.kernels[1].offset / BLOCK..)
            .find(|b| !bad.contains(b))
            .unwrap();
        let first = normalize
            .iter()
            .position(|op| matches!(op, sim::Op::Program(p, _) if *p == slot2 * PAGES_PER_BLOCK))
            .unwrap();
        let erase = normalize.len() - 1;
        assert!(matches!(normalize[erase], sim::Op::Erase(_)));
        let cuts = sim::cuts(&b.start, &normalize);
        let mut at = cuts.last().unwrap().1.clone();
        for (cut, s) in cuts {
            let want = match cut.done {
                d if d <= first => Outcome::Stock(Some(Slot::One)),
                d if d < erase || (d == erase && !cut.torn) => Outcome::Stock(None),
                _ => Outcome::Stock(Some(Slot::Two)),
            };
            assert_eq!(sim::boot(&b.layouts, &s), want, "{bad:?} {cut:?}");
        }

        for step in [Step::Recovery, Step::Bootenv] {
            let ops = sim_ops(b.layouts.stock, &b.visit.ops(step));
            assert!(!ops.is_empty());
            let cuts = sim::cuts(&at, &ops);
            at = cuts.last().unwrap().1.clone();
            for (cut, s) in cuts {
                assert_eq!(
                    sim::boot(&b.layouts, &s),
                    Outcome::Stock(Some(Slot::Two)),
                    "{bad:?} {step:?} {cut:?}"
                );
            }
        }
        assert!(at == b.flash());

        let block = bootblock::block(|b| at.is_marked_bad(b)).unwrap();
        let element = bootblock::element(&b.visit.files[LOADER]).unwrap();
        sample::write_element(&mut at, &sample::at(block), &element).unwrap();
        assert_eq!(
            sim::boot(&b.layouts, &at),
            Outcome::Stock(Some(Slot::Two)),
            "{bad:?}"
        );
        // Recovery's installation, after the loader.
        let mut buf = vec![0; b.layouts.stock.kernels[0].size as usize];
        stock::leave(&mut at, b.layouts.stock, &mut buf).unwrap();
        assert_eq!(sim::boot(&b.layouts, &at), Outcome::OdpRecovery, "{bad:?}");
    }
}

/// A phone in stock mode, after a return to stock that kept the loader or
/// a cut between an installation's loader write and the erase of the
/// stock slots, starts stock through each cut, and recovery once the
/// RAM-boot module starts the loader.
#[test]
fn migrates_a_phone_in_stock_mode() {
    let bad = [4, 70, 130, 257];
    let old = LoaderId { minor: 4, ..ID };
    let start = with_bootl1(sample::stock_mode(VVX400, &bad, Slot::One, old), &bad);
    let mut b = Bench::from(VVX400, start);
    b.run_recorded().unwrap();
    let manifest = b.manifest();
    assert!(
        manifest.lines().any(|l| l == "bootblock-payload odp 3.4.0"),
        "{manifest}"
    );

    let mut at = b.start.clone();
    for step in [Step::Normalize, Step::Recovery, Step::Bootenv] {
        let ops = sim_ops(b.layouts.stock, &b.visit.ops(step));
        assert!(!ops.is_empty());
        let cuts = sim::cuts(&at, &ops);
        at = cuts.last().unwrap().1.clone();
        for (cut, s) in cuts {
            let got = sim::boot(&b.layouts, &s);
            assert!(
                matches!(got, Outcome::Stock(Some(_))),
                "{step:?} {cut:?} {got:?}"
            );
        }
    }
    assert!(at == b.flash());
    assert_eq!(b.boots(), Outcome::Stock(Some(Slot::Two)));
    assert_eq!(sim::ram_boot(&b.layouts, &at), Outcome::OdpRecovery);
}

#[test]
fn runs_again_after_a_cut_between_the_copies() {
    let mut b = Bench::new(&[], Slot::One);
    b.run_recorded().unwrap();
    let normalize = sim_ops(b.layouts.stock, &b.visit.ops(Step::Normalize));
    // The cut after slot 2's first page, before slot 1's erase.
    let cut = &sim::cuts(&b.start, &normalize)[2 * (normalize.len() - 1)];
    assert_eq!(sim::boot(&b.layouts, &cut.1), Outcome::Stock(None));

    let mut again = Bench::from(VVX400, cut.1.clone());
    again.run().unwrap();
    assert!(again.manifest().lines().any(|l| l == "stock-slot 1"));
    assert_eq!(again.boots(), Outcome::Stock(Some(Slot::Two)));
}
