//! The migration, step by step ([`Step`]).  Each step reports its start to
//! the installer, which may stop the migration there.

use std::io::{self, Read};
use std::time::{Duration, Instant};

use odp_boot_slots::download::route::{ROUTES, route};
use odp_boot_slots::download::{self, Download, Package};
use odp_boot_slots::env::Env;
use odp_boot_slots::image::{self, Kind, uimage};
use odp_boot_slots::store;
use odp_vvx_boot::bbm;
use odp_vvx_boot::bootblock::{self, LoaderId, Payload};
use odp_vvx_boot::hwdesc::{self, Board, HwDesc};
use odp_vvx_boot::layout::{BLOCK, Layout, PAGE, PAGES_PER_BLOCK, Partition};
use odp_vvx_boot::ram::RAM;
use odp_vvx_boot::sim::{self, Outcome, Snapshot, sample};
use odp_vvx_boot::stock::{self, Checksum, Element};
use odp_vvx_migrate::protocol::{LOADER, RECOVERY as RECOVERY_IMAGE, Status, Step};
use odp_vvx_migrate::ramboot;
use opendeskphone_hal::{MtdFlash, MtdPartition};
use sha2::{Digest, Sha256};

use crate::flash::{self, Flash, Window};
use crate::system::{Installer, System};
use crate::tar;

pub struct Args {
    /// The board name the installer expects, such as `VVX400`.
    pub model: &'static str,
    pub loader_sha256: [u8; 32],
    pub recovery_sha256: [u8; 32],
    pub force: bool,
    /// What the recovery program fetches.  Without a package, the program
    /// waits for a server at the recovery's usual address.
    pub package: Option<Package>,
    /// The RAM-boot module, without the loader.
    pub module: Vec<u8>,
}

#[derive(Debug, PartialEq)]
pub struct Failure {
    pub step: Step,
    pub why: String,
}

/// Marks of `BootL1` in its first page.
const BOOT1_MARK: &[u8] = b"@#()BOOT1:";
/// Strings of the paths in Broadcom's boot1 that authenticate or decrypt
/// the next stage, which a security build of `BootL1` has.
const SECURE_MARKERS: [&[u8]; 5] = [
    b"Image Authenticat",
    b"No DSA Key",
    b"encryptType",
    b"Erasing ARAM",
    b"disPerh",
];
const BOOTROM: u32 = 0x3000_0000;
const BOOTROM_LEN: usize = 0x1_0000;
/// ChipC, from ChipId through the clocks, PLLs, resets, and Sticky, to
/// SoftStraps and PinStraps.
const CHIPC: u32 = 0x8000_0000;
const CHIPC_WORDS: usize = 0x104 / 4;
const FFS0: &str = "/ffs0";
/// Stock's processes, the launcher first, so that the launcher sees no
/// other stop.
const PROCESSES: [&str; 3] = ["polylauncher", "polyupdater", "polyapp"];

fn sha256(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

fn text(data: Vec<u8>) -> String {
    String::from_utf8_lossy(&data).into_owned()
}

fn blocks(list: &[u32]) -> String {
    match list {
        [] => "none".into(),
        _ => list
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(","),
    }
}

/// Reports to the installer, at most once a second within a step.
struct Report<'a> {
    installer: &'a mut dyn Installer,
    step: Step,
    sent: Option<Instant>,
}

impl Report<'_> {
    /// Starts `step`, unless the installer says stop.
    fn start(&mut self, step: Step, text: &str) -> Result<(), String> {
        self.step = step;
        self.sent = Some(Instant::now());
        let status = Status::Running {
            step,
            done: None,
            text: text.into(),
        };
        self.ask(&status)
    }

    fn ask(&mut self, status: &Status) -> Result<(), String> {
        match self.installer.report(status) {
            Ok(true) => Ok(()),
            Ok(false) => Err("the installer stopped the migration".into()),
            Err(e) => Err(format!("reporting to the installer: {e}")),
        }
    }

    /// Reports progress; the installer's answer waits until the next step.
    fn progress(&mut self, done: f64, text: &str) {
        if self
            .sent
            .is_some_and(|at| at.elapsed() < Duration::from_secs(1))
        {
            return;
        }
        self.sent = Some(Instant::now());
        let status = Status::Running {
            step: self.step,
            done: Some(done),
            text: text.into(),
        };
        if let Err(e) = self.installer.report(&status) {
            eprintln!("reporting to the installer: {e}");
        }
    }
}

/// Runs the steps, and on success loads the RAM-boot module, which starts
/// the loader and does not return on the phone.
pub fn migrate(
    system: &mut dyn System,
    installer: &mut dyn Installer,
    args: &Args,
) -> Result<(), Failure> {
    let mut report = Report {
        installer,
        step: Step::Check,
        sent: None,
    };
    let outcome = steps(system, &mut report, args).and_then(|module| {
        report.ask(&Status::Ready).map_err(|why| Failure {
            step: Step::Ramboot,
            why: again(why),
        })?;
        system.sync();
        system.init_module(&module).map_err(|e| Failure {
            step: Step::Ramboot,
            why: again(format!("init_module: {e}")),
        })
    });
    if let Err(failure) = &outcome {
        system.resume();
        let status = Status::Failed {
            step: failure.step,
            why: failure.why.clone(),
        };
        if let Err(e) = report.installer.report(&status) {
            eprintln!("reporting to the installer: {e}");
        }
    }
    outcome
}

fn unchanged(why: String) -> String {
    format!("{why}; flash unchanged")
}

fn again(why: String) -> String {
    format!("{why}; stock starts as before, and the migration can run again")
}

/// Answers the RAM-boot module, patched with the loader.
fn steps(
    system: &mut dyn System,
    report: &mut Report<'_>,
    args: &Args,
) -> Result<Vec<u8>, Failure> {
    let fail = |step, suffix: fn(String) -> String| {
        move |why| Failure {
            step,
            why: suffix(why),
        }
    };

    report
        .start(Step::Check, "Checking the phone")
        .map_err(fail(Step::Check, unchanged))?;
    let (mut flash, mut c) = check(system, report, args).map_err(fail(Step::Check, unchanged))?;

    report
        .start(Step::Backup, "Backing up the phone")
        .map_err(fail(Step::Backup, unchanged))?;
    backup(system, report, &mut flash, &c).map_err(fail(Step::Backup, unchanged))?;

    let steps: [(Step, &str, Writer); 3] = [
        (
            Step::Normalize,
            "Moving the stock kernel to slot 2",
            normalize,
        ),
        (Step::Recovery, "Writing the recovery program", recovery),
        (Step::Bootenv, "Writing the boot state", bootenv),
    ];
    for (step, what, run) in steps {
        report.start(step, what).map_err(fail(step, again))?;
        run(system, report, &mut flash, &mut c).map_err(fail(step, again))?;
    }

    report
        .start(Step::Ramboot, "Starting the loader from RAM")
        .map_err(fail(Step::Ramboot, again))?;
    ramboot(&mut flash, &c).map_err(fail(Step::Ramboot, again))?;
    Ok(c.module)
}

type Writer = fn(&mut dyn System, &mut Report<'_>, &mut Flash, &mut Checked) -> Result<(), String>;

/// What the check found and fetched.
struct Checked {
    /// The phone's board, by its hardware descriptor.
    board: Board,
    /// The layout of the model the installer installs.
    layout: &'static Layout,
    stock: &'static stock::Layout,
    hwdesc: (u32, HwDesc),
    /// Blocks the kernel reports bad, and blocks bad by `BootL1`'s rule.
    bad: Vec<u32>,
    marked: Vec<u32>,
    /// The first good copy of `BootL1`'s boot image.
    bootl1: Vec<u8>,
    /// The loader's block and its element as stock left it, or the whole
    /// block when no element parses.
    bootblock: (u32, Vec<u8>),
    /// What the element in the loader's block holds.
    bootblock_payload: Payload,
    slots: Slots,
    /// The slot stock boots.
    valid: stock::Slot,
    /// The valid slot's second half, on a layout that splits the slots.
    fs: Option<Vec<u8>>,
    loader: LoaderId,
    recovery: Vec<u8>,
    download: Option<Download>,
    module: Vec<u8>,
    /// The kernel's files for the backup, by name.
    texts: Vec<(&'static str, Vec<u8>)>,
}

/// Each stock slot's element.
type Slots = [Option<Vec<u8>>; 2];

/// The stock slots' elements, and the slot stock boots: the one valid
/// slot, or slot 1 when both hold the same element, as a power cut during
/// a copy from slot 1 to slot 2 leaves them.
fn slots(flash: &mut Flash, layout: &stock::Layout) -> Result<(Slots, stock::Slot), String> {
    let slots = layout.kernels.map(|p| flash::read_element(flash.part(&p)));
    let elements = [0, 1].map(|i| slots[i].as_deref().and_then(|b| Element::parse(b).ok()));
    let valid = elements.map(|e| {
        e.is_some_and(|e| stock::score(&e) >= stock::VALID && e.payload_sum_ok() == Some(true))
    });
    let slot = match valid {
        [true, false] => stock::Slot::One,
        [false, true] => stock::Slot::Two,
        [true, true] if slots[0] == slots[1] => stock::Slot::One,
        [true, true] => return Err("both stock slots hold different valid kernels".into()),
        [false, false] => return Err("neither stock slot holds a valid kernel".into()),
    };
    let i = (slot == stock::Slot::Two) as usize;
    let payload = elements[i].and_then(|e| e.payload()).unwrap_or_default();
    uimage::parse(payload).map_err(|e| format!("the stock kernel in slot {}: {e}", i + 1))?;
    Ok((slots, slot))
}

/// The used bytes of `slot`'s second half, on a layout that splits the
/// slots.
fn read_fs(
    flash: &mut Flash,
    stock: &stock::Layout,
    slot: stock::Slot,
) -> Result<Option<Vec<u8>>, String> {
    stock
        .fs(slot)
        .map(|p| flash::read_used(flash.part(&p)).map_err(|e| format!("{}: {e}", p.name)))
        .transpose()
}

fn check(
    system: &mut dyn System,
    report: &mut Report<'_>,
    args: &Args,
) -> Result<(Flash, Checked), String> {
    let mut read = |path: &str| system.read(path).map_err(|e| format!("{path}: {e}"));
    let release = text(read("/proc/sys/kernel/osrelease")?);
    let version = text(read("/proc/sys/kernel/version")?);
    if release.trim() != "2.6.27.18" {
        return Err(format!("the kernel is {}, not 2.6.27.18", release.trim()));
    }
    if !version.contains("PREEMPT") {
        return Err(format!("the kernel is not preemptible: {}", version.trim()));
    }
    let kallsyms = read("/proc/kallsyms")?;
    let symbols = String::from_utf8_lossy(&kallsyms);
    for name in ["printk", "__arm_ioremap"] {
        let found = symbols.lines().any(|l| {
            let mut w = l.split_ascii_whitespace().skip(1);
            matches!(w.next(), Some("T")) && w.next() == Some(name)
        });
        if !found {
            return Err(format!("the kernel lacks {name}"));
        }
    }
    let texts = vec![
        ("cmdline", read("/proc/cmdline")?),
        ("mtd", read("/proc/mtd")?),
        ("cpuinfo", read("/proc/cpuinfo")?),
        ("uname", format!("{release}{version}").into_bytes()),
        ("kallsyms", kallsyms),
    ];
    let mounts = text(read("/proc/mounts")?);
    if !mounts.lines().any(|l| {
        let w: Vec<&str> = l.split_ascii_whitespace().collect();
        w.get(1) == Some(&FFS0) && w.get(2) == Some(&"ubifs")
    }) {
        return Err(format!("{FFS0} is not mounted from UBI"));
    }
    let meminfo = text(read("/proc/meminfo")?);

    let layout = Board::named(args.model)
        .ok_or_else(|| format!("the installer expected the {}, which is no VVX", args.model))?
        .layout;
    let (mut flash, stock) = Flash::open(system.mtd())?;
    if stock.size() != layout.size() {
        return Err(format!(
            "the flash is {:#x} bytes, and the {}'s layout takes {:#x}",
            stock.size(),
            args.model,
            layout.size()
        ));
    }
    let kib = |key: &str| {
        meminfo
            .lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix(':'))
            .and_then(|v| v.trim().trim_end_matches("kB").trim().parse::<u64>().ok())
            .unwrap_or(0)
    };
    let free = (kib("MemFree") + kib("Cached")) * 1024;
    // The recovery image, its read back, the module, and a split slot's
    // second half.
    let fs_max = stock.fs.map_or(0, |fs| fs[0].size);
    let need = 2 * u64::from(layout.recovery_image_max()) + (8 << 20) + u64::from(fs_max);
    if free < need {
        return Err(format!(
            "the phone has {free} bytes of RAM free, and the migration needs {need}"
        ));
    }

    // Up to `ubi`, which holds every block the migration and the loader
    // write, stock's bad blocks and `BootL1`'s rule must agree.
    let agree = layout.ubi.offset / BLOCK;
    let mut bad = Vec::new();
    let mut marked = Vec::new();
    let mut disagree = Vec::new();
    for b in 0..layout.blocks {
        report.progress(
            f64::from(b) / f64::from(layout.blocks) / 2.0,
            "Reading the bad block marks",
        );
        let is_bad = flash.is_bad(b).map_err(|e| format!("block {b}: {e}"))?;
        let (index, offset) = flash.locate(b).map_err(|e| e.to_string())?;
        let mut markers = [0; 3];
        for (m, page) in markers.iter_mut().zip(bbm::BBM_PAGES) {
            let at = offset + u64::from(page * PAGE);
            *m = system
                .oob(index, at)
                .map_err(|e| format!("the out-of-band bytes of block {b}: {e}"))?[0];
        }
        let is_marked = bbm::is_bad(markers);
        if is_bad {
            bad.push(b);
        }
        if is_marked {
            marked.push(b);
        }
        if is_bad != is_marked && b < agree {
            disagree.push(b);
        }
    }
    if !disagree.is_empty() {
        return Err(format!(
            "the kernel and BootL1's rule disagree on blocks {}, which BootL1, the loader, or the \
             migration may then skip differently",
            blocks(&disagree)
        ));
    }
    let is_bad = |b: u32| bad.contains(&b);

    let bootl1 = check_bootl1(&mut flash, &is_bad)?;

    let read_page = |flash: &mut Flash, b: u32| {
        let mut page = [0; PAGE as usize];
        flash.read(b * BLOCK, &mut page).ok().map(|()| page)
    };
    let (hw_block, hw) = hwdesc::find(layout, |b| read_page(&mut flash, b), is_bad)
        .ok_or("the hardware descriptor does not read")?;
    let board = hwdesc::board(&hw.part, &hw.revision).ok_or_else(|| {
        format!(
            "part number {} revision {} is no VVX that Open Desk Phone knows",
            hw.part, hw.revision
        )
    })?;
    if !board.supported() {
        return Err(format!(
            "the {} revision {} has a display Open Desk Phone does not drive (version {:#x})",
            board.name, hw.revision, board.lcd
        ));
    }
    if board.name != args.model && !args.force {
        return Err(format!(
            "the phone is a {}, not the {} the installer expected",
            board.name, args.model
        ));
    }

    let loader_block = bootblock::block(is_bad).ok_or("blocks 4 to 15 are all bad")?;
    let mut block = vec![0; BLOCK as usize];
    flash
        .read(loader_block * BLOCK, &mut block)
        .map_err(|e| format!("reading the loader's block {loader_block}: {e}"))?;
    let (bootblock, bootblock_payload) = match bootblock::parse_element(&block)
        .ok()
        .and_then(|e| Some((e.len(), bootblock::classify(e.payload()?))))
    {
        Some((len, payload)) => (block[..len as usize].to_vec(), payload),
        None => (block, Payload::Unknown),
    };

    let (slots, valid) = slots(&mut flash, stock)?;
    let fs = read_fs(&mut flash, stock, valid)?;

    let good = |part: &Partition, from: u32, n: u32| {
        let first = (part.offset / BLOCK) + from;
        (first..first + n).filter(|b| !is_bad(*b)).count() as u32
    };
    let copies = store::RANGE as u32;
    if good(&layout.bootenv, 0, copies) == 0 || good(&layout.bootenv, copies, copies) == 0 {
        return Err("a copy of the boot state has no good block".into());
    }

    report.progress(0.5, "Fetching the loader");
    let loader = report.installer.fetch(LOADER)?;
    let sha = sha256(&loader);
    if sha != args.loader_sha256 {
        return Err(format!(
            "the loader arrived with the SHA-256 {}, not {}",
            hex::encode(sha),
            hex::encode(args.loader_sha256)
        ));
    }
    let loader_id = match bootblock::check_boot_image(&loader) {
        Ok(Some(id)) => id,
        Ok(None) => return Err("the loader's boot image has no loader id".into()),
        Err(e) => return Err(format!("the loader: {e}")),
    };
    let element = bootblock::element(&loader).map_err(|e| format!("the loader: {e}"))?;
    if element.len() > BLOCK as usize {
        return Err(format!(
            "the loader's element takes {} bytes, more than a block",
            element.len()
        ));
    }
    let module = ramboot::patch_module(&args.module, &loader)?;

    report.progress(0.75, "Fetching the recovery program");
    let recovery = report.installer.fetch(RECOVERY_IMAGE)?;
    let sha = sha256(&recovery);
    if sha != args.recovery_sha256 {
        return Err(format!(
            "the recovery program arrived with the SHA-256 {}, not {}",
            hex::encode(sha),
            hex::encode(args.recovery_sha256)
        ));
    }
    let max = layout.recovery_image_max();
    if recovery.len() > max as usize {
        return Err(format!(
            "the recovery program is {} bytes, more than {max}",
            recovery.len()
        ));
    }
    let head = &recovery[..recovery.len().min(image::HEADER_LEN)];
    match image::check_header(&RAM, head, recovery.len() as u64) {
        Ok((_, Kind::Kernel)) => {}
        Ok(_) => return Err("the recovery program is not a kernel image".into()),
        Err(e) => return Err(format!("the recovery program: {e}")),
    }
    uimage::parse(&recovery).map_err(|e| format!("the recovery program: {e}"))?;
    for part in layout.recovery_copies() {
        let room = good(&part, 0, part.size / BLOCK) * BLOCK;
        if (recovery.len() as u64) > u64::from(room) {
            return Err(format!(
                "{} has {room} bytes in good blocks at {:#x}, and the recovery program takes {}",
                part.name,
                part.offset,
                recovery.len()
            ));
        }
    }
    let download = args.package.map(|package| download(system, package));
    let download = download.transpose()?;

    let checked = Checked {
        board,
        layout,
        stock,
        hwdesc: (hw_block, hw),
        bad,
        marked,
        bootl1,
        bootblock: (loader_block, bootblock),
        bootblock_payload,
        slots,
        valid,
        fs,
        loader: loader_id,
        recovery,
        download,
        module,
        texts,
    };
    Ok((flash, checked))
}

/// Checks the copies of `BootL1` in blocks 0–3 as RE `check-mtd0.py`
/// does, and answers the first good copy's boot image.
fn check_bootl1(flash: &mut Flash, is_bad: &dyn Fn(u32) -> bool) -> Result<Vec<u8>, String> {
    let mut copies: Vec<Vec<u8>> = Vec::new();
    for b in (0..4).filter(|&b| !is_bad(b)) {
        let mut block = vec![0; BLOCK as usize];
        flash
            .read(b * BLOCK, &mut block)
            .map_err(|e| format!("reading BootL1 in block {b}: {e}"))?;
        let (page0, rest) = block.split_at(PAGE as usize);
        if page0.iter().any(|&x| x != 0xff) {
            return Err(format!("page 0 of BootL1's block {b} is not erased"));
        }
        let w = |at: usize| u32::from_le_bytes(rest[at..at + 4].try_into().unwrap());
        let size = w(4) as usize;
        if w(8) != bootblock::MAGIC || !(16 < size && size <= rest.len()) {
            return Err(format!(
                "BootL1's block {b} holds no boot image at +{PAGE:#x}"
            ));
        }
        let image = &rest[..size];
        if stock::byte_sum(&image[..size - 4]) != w(size - 4) {
            return Err(format!("BootL1's boot image in block {b} has a bad sum"));
        }
        if !rest[..PAGE as usize]
            .windows(BOOT1_MARK.len())
            .any(|m| m == BOOT1_MARK)
        {
            return Err(format!("BootL1's block {b} lacks its version mark"));
        }
        if let Some(m) = SECURE_MARKERS
            .iter()
            .find(|m| image.windows(m.len()).any(|w| w == **m))
        {
            return Err(format!(
                "BootL1 in block {b} is a security build ({:?}), which may refuse the loader",
                String::from_utf8_lossy(m)
            ));
        }
        copies.push(image.to_vec());
    }
    match copies.first() {
        None => Err("blocks 0 to 3 are all bad".into()),
        Some(first) if copies.iter().any(|c| c != first) => {
            Err("the copies of BootL1 differ".into())
        }
        Some(first) => Ok(first.clone()),
    }
}

/// Reads `len` bytes of a partition from its start, block by block, with
/// the blocks that do not read as `0xff`.
struct PartReader<'a> {
    part: &'a mut dyn MtdPartition,
    len: u64,
    block: Vec<u8>,
    next: u64,
    pos: usize,
    unreadable: Vec<u64>,
}

impl<'a> PartReader<'a> {
    fn new(part: &'a mut dyn MtdPartition, len: u64) -> Self {
        let size = part.info().erase_size as usize;
        PartReader {
            part,
            len,
            block: vec![0; size],
            next: 0,
            pos: size,
            unreadable: Vec::new(),
        }
    }
}

impl Read for PartReader<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.pos == self.block.len() {
            let off = self.next;
            if off >= self.len {
                return Ok(0);
            }
            if self.part.read(off, &mut self.block).is_err() {
                self.unreadable.push(off);
                self.block.fill(0xff);
            }
            self.next += self.block.len() as u64;
            self.pos = 0;
        }
        let n = out.len().min(self.block.len() - self.pos);
        out[..n].copy_from_slice(&self.block[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

/// Hashes what passes through.
struct Hashing<'a> {
    inner: &'a mut dyn Read,
    sha: Sha256,
    len: u64,
}

impl Read for Hashing<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(out)?;
        self.sha.update(&out[..n]);
        self.len += n as u64;
        Ok(n)
    }
}

/// Uploads backup `name` and checks what the installer stored.  Answers
/// the manifest's line for it.
fn upload(
    installer: &mut dyn Installer,
    name: &str,
    len: u64,
    data: &mut dyn Read,
) -> Result<String, String> {
    let mut hashing = Hashing {
        inner: data,
        sha: Sha256::new(),
        len: 0,
    };
    let stored = installer.backup(name, len, &mut hashing)?;
    let sent: [u8; 32] = hashing.sha.finalize().into();
    if hashing.len != len {
        return Err(format!("{name}: {} bytes read of {len}", hashing.len));
    }
    if stored != sent {
        return Err(format!(
            "{name}: the installer stored SHA-256 {}, not {}",
            hex::encode(stored),
            hex::encode(sent)
        ));
    }
    Ok(format!("file {name} {len} {}", hex::encode(sent)))
}

fn backup(
    system: &mut dyn System,
    report: &mut Report<'_>,
    flash: &mut Flash,
    c: &Checked,
) -> Result<(), String> {
    let (hw_block, hw) = &c.hwdesc;
    let mac = hw.mac.map(|b| format!("{b:02x}")).join(":");
    let mut manifest = vec![
        format!("model {}", c.board.name),
        format!(
            "hwdesc {hw_block} {mac} {};{};{}",
            hw.part, hw.revision, hw.region
        ),
        format!("bad-blocks {}", blocks(&c.bad)),
        format!("marked-blocks {}", blocks(&c.marked)),
        format!("bootl1-sha256 {}", hex::encode(sha256(&c.bootl1))),
        format!(
            "bootblock {} {}",
            c.bootblock.0,
            hex::encode(sha256(&c.bootblock.1))
        ),
        format!(
            "bootblock-payload {}",
            match c.bootblock_payload {
                Payload::Odp(id) => format!("odp {id}"),
                Payload::UBoot => "u-boot".into(),
                Payload::Unknown => "unknown".into(),
            }
        ),
        format!("stock-slot {}", c.valid as u8 + 1),
        format!("loader {}", c.loader),
    ];

    report.progress(0.0, "BootL1 and BootBlock");
    // `uboot-config-nand` up to the per-phone data, which stays on the
    // phone.
    let mtd0_boot = c.layout.private;
    let uboot_config = c.stock.uboot_config();
    let mtd0 = flash.part(&uboot_config);
    let mut reader = PartReader::new(mtd0, mtd0_boot.into());
    manifest.push(upload(
        report.installer,
        "mtd0-boot.bin",
        mtd0_boot.into(),
        &mut reader,
    )?);
    if !reader.unreadable.is_empty() {
        let list: Vec<String> = reader
            .unreadable
            .iter()
            .map(|o| format!("{o:#x}"))
            .collect();
        manifest.push(format!("unreadable mtd0-boot.bin {}", list.join(",")));
    }
    let index = flash.part(&uboot_config).info().index;
    let mut oob = Vec::new();
    for page in 0..mtd0_boot / PAGE {
        let bytes = system
            .oob(index, u64::from(page * PAGE))
            .map_err(|e| format!("the out-of-band bytes of page {page}: {e}"))?;
        oob.extend_from_slice(&bytes);
    }
    manifest.push(upload(
        report.installer,
        "mtd0-boot.oob",
        oob.len() as u64,
        &mut &oob[..],
    )?);

    report.progress(0.2, "The stock kernel");
    let element = c.slots[c.valid as usize]
        .as_deref()
        .expect("the valid slot's element");
    let fs = c.fs.as_deref().unwrap_or_default();
    if c.fs.is_some() {
        manifest.push(format!("stock-fs {} {}", element.len(), fs.len()));
    }
    let kernel = [element, fs].concat();
    manifest.push(upload(
        report.installer,
        "stock-kernel.bin",
        kernel.len() as u64,
        &mut &kernel[..],
    )?);

    report.progress(0.4, FFS0);
    let entries = system.files(FFS0).map_err(|e| format!("{FFS0}: {e}"))?;
    let len = tar::len(&entries);
    let mut archive = tar::Archive::new(system, FFS0, &entries);
    manifest.push(upload(report.installer, "ffs0.tar", len, &mut archive)?);

    report.progress(0.8, "The SoC's registers");
    let regs = system
        .peek(CHIPC, CHIPC_WORDS + 1)
        .map_err(|e| format!("reading ChipC: {e}"))?;
    let regs: String = regs
        .iter()
        .enumerate()
        .map(|(i, v)| format!("{:#010x} {v:#010x}\n", CHIPC + 4 * i as u32))
        .collect();
    manifest.push(upload(
        report.installer,
        "regs",
        regs.len() as u64,
        &mut regs.as_bytes(),
    )?);
    match system.phys(BOOTROM, BOOTROM_LEN) {
        Ok(rom) => manifest.push(upload(
            report.installer,
            "bootrom.bin",
            rom.len() as u64,
            &mut &rom[..],
        )?),
        Err(e) => manifest.push(format!("no bootrom.bin {e}")),
    }
    for (name, data) in &c.texts {
        manifest.push(upload(
            report.installer,
            name,
            data.len() as u64,
            &mut &data[..],
        )?);
    }
    let manifest = format!("{}\n", manifest.join("\n"));
    upload(
        report.installer,
        "manifest",
        manifest.len() as u64,
        &mut manifest.as_bytes(),
    )?;
    Ok(())
}

/// Stops stock's processes and feeds the watchdog, then, when slot 1
/// holds the stock kernel, copies the kernel to slot 2 and erases slot 1's
/// first good block, as stock's updater does.
fn normalize(
    system: &mut dyn System,
    report: &mut Report<'_>,
    flash: &mut Flash,
    c: &mut Checked,
) -> Result<(), String> {
    for name in PROCESSES {
        system
            .stop(name)
            .map_err(|e| format!("stopping {name}: {e}"))?;
    }
    system
        .feed_watchdog()
        .map_err(|e| format!("feeding the watchdog: {e}"))?;
    let stock = c.stock;
    if slots(flash, stock)? != (c.slots.clone(), c.valid) || read_fs(flash, stock, c.valid)? != c.fs
    {
        return Err("the stock slots changed since the check".into());
    }
    if c.valid == stock::Slot::Two {
        return Ok(());
    }
    // A split slot's second half goes first, so that slot 2 is whole once
    // its element is.
    let mut start = 0.0;
    if let (Some(fs), Some(to)) = (&c.fs, stock.fs(stock::Slot::Two)) {
        flash::copy_to(flash.part(&to), fs, |done, _| {
            report.progress(done / 2.0, "Copying the stock file system to slot 2")
        })?;
        start = 0.5;
    }
    let element = c.slots[0].clone().expect("the valid slot's element");
    flash::write_element(
        flash.part(&stock.kernel(stock::Slot::Two)),
        &element,
        |done| {
            report.progress(
                start + done * (1.0 - start),
                "Copying the stock kernel to slot 2",
            )
        },
    )?;
    let off = flash::erase_first(flash.part(&stock.kernel(stock::Slot::One)))
        .map_err(|e| format!("erasing slot 1's first good block: {e}"))?;
    let after = slots(flash, stock)?;
    if after.1 != stock::Slot::Two {
        return Err(format!(
            "slot 1 still holds a valid kernel after erasing {off:#x}"
        ));
    }
    (c.slots, c.valid) = after;
    Ok(())
}

fn recovery(
    _system: &mut dyn System,
    report: &mut Report<'_>,
    flash: &mut Flash,
    c: &mut Checked,
) -> Result<(), String> {
    for (i, copy) in c.layout.recovery_copies().iter().enumerate() {
        let mut part = Window::new(flash, copy);
        flash::copy_to(&mut part, &c.recovery, |done, what| {
            report.progress((i as f64 + done) / 2.0, what)
        })?;
    }
    Ok(())
}

/// Where the recovery program fetches `package`, with the network settings
/// that the phone has now.
fn download(system: &mut dyn System, package: Package) -> Result<Download, String> {
    let server = *package.server.ip();
    let phone = system
        .address(server)
        .map_err(|e| format!("the phone's address: {e}"))?;
    let routes = system
        .read(ROUTES)
        .map(text)
        .map_err(|e| format!("{ROUTES}: {e}"))?;
    let route = route(&routes, phone, server)
        .ok_or_else(|| format!("{ROUTES} has no route from {phone} to {server}"))?;
    Ok(Download {
        phone,
        prefix_len: route.prefix_len,
        gateway: route.gateway,
        server: package.server,
        size: package.size,
        sha256: package.sha256,
    })
}

/// The boot state that starts the recovery program once, with both slots
/// empty.
pub fn migration_env(download: Option<&Download>) -> Env {
    let mut env = Env::new();
    for (k, v) in [
        ("odp_slot", "a"),
        ("upgrade_available", "0"),
        ("odp_recovery", "1"),
    ] {
        env.set(k, v.as_bytes()).expect("room");
    }
    if let Some(d) = download {
        env.set(download::VARIABLE, d.to_string().as_bytes())
            .expect("room");
    }
    env
}

fn bootenv(
    _system: &mut dyn System,
    _report: &mut Report<'_>,
    flash: &mut Flash,
    c: &mut Checked,
) -> Result<(), String> {
    let mut part = Window::new(flash, &c.layout.bootenv);
    let mut f = MtdFlash(&mut part);
    let mut loaded = store::load(&mut f);
    let env = migration_env(c.download.as_ref());
    for _ in 0..2 {
        store::save(&mut f, &mut loaded, &env).map_err(|e| e.to_string())?;
    }
    if store::load(&mut f).env.as_ref() != Some(&env) {
        return Err("the boot state did not read back".into());
    }
    Ok(())
}

/// Checks with `sim` that a start from flash boots stock's slot 2: by
/// stock U-Boot, or by an ODP loader in stock mode.
fn ramboot(flash: &mut Flash, c: &Checked) -> Result<(), String> {
    let mut s = Snapshot::new();
    for &b in &c.bad {
        s.mark_bad(b);
    }
    // `BootL1`'s model knows only one stock U-Boot, and any is replaced
    // alike, so a stand-in fills the loader's block unless the block holds
    // an ODP loader.
    let block = match c.bootblock_payload {
        Payload::Odp(_) => c.bootblock.1.clone(),
        _ => sample::element(
            "BootBlock",
            &sample::u_boot_image(),
            Checksum::WithPayloadSum,
        ),
    };
    s.put(&sample::at(c.bootblock.0), &block);
    for p in c.stock.kernels {
        let part = flash.part(&p);
        match flash::read_element(part) {
            Some(bytes) => s.put(&p, &bytes),
            None => {
                let first = (p.offset / BLOCK..)
                    .find(|&b| !s.is_marked_bad(b))
                    .expect("a good block");
                let mut head = [0; PAGE as usize];
                if part
                    .read(u64::from((first - p.offset / BLOCK) * BLOCK), &mut head)
                    .is_err()
                {
                    s.tear(&sim::Op::Program(first * PAGES_PER_BLOCK, Box::new(head)));
                } else {
                    s.put(&sample::at(first), &head);
                }
            }
        }
    }
    match sim::boot(
        &sim::Layouts {
            odp: c.layout,
            stock: c.stock,
        },
        &s,
    ) {
        Outcome::Stock(Some(stock::Slot::Two)) => Ok(()),
        other => Err(format!(
            "a start from flash would boot {other:?}, not stock's slot 2"
        )),
    }
}
