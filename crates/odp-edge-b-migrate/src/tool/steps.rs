//! The migration, step by step ([`Step`]).  Each step reports its start to
//! the installer, which may stop the migration there.

use std::io::{self, Read};
use std::time::{Duration, Instant};

use odp_edge_b_boot::download::{self, Download};
use odp_edge_b_boot::layout::{
    BLOCK, BOOTENV, FACTORY, FLASH_SIZE, IMAGE_MAX, KERNEL_A, KERNEL_B, LOADER as MTD0, MFD_MODEL,
    MFD_MODEL_LEN, PAGE, Partition, Placement, RECOVERY,
};
use odp_edge_b_boot::scan::{self, Page, Snapshot, State};
use odp_edge_b_boot::{Env, image, mtd0, policy, store};
use odp_edge_b_migrate::flip;
use odp_edge_b_migrate::protocol::{LOADER, RECOVERY as RECOVERY_IMAGE, Status, Step};
use odp_edge_b_migrate::script::Package;
use opendeskphone_hal::{self as hal, MtdFlash, MtdInfo, MtdPartition};
use opendeskphone_state::Model;
use sha2::{Digest, Sha256};

use crate::route::{self, ROUTES};
use crate::stock::{self, Layout, Part, ROOTFS};
use crate::system::{Installer, System};
use crate::window::Window;

pub struct Args {
    pub model: Model,
    pub loader_sha256: [u8; 32],
    pub recovery_sha256: [u8; 32],
    pub force: bool,
    /// The run after the flip's phase 1, [`Step::FLIP_RUN`], in place of
    /// [`Step::SPARE_RUN`].
    pub after_spare: bool,
    pub package: Option<Package>,
}

#[derive(Debug, PartialEq)]
pub struct Failure {
    pub step: Step,
    pub why: String,
    /// The phone restarts, so that stock sets its swap up again.
    pub reboot: bool,
}

/// Where stock U-Boot reads the flip's files.
const BOOT: &str = "/boot";
/// Where the vendor's firmware files for the SoC's other cores lie.
const FIRMWARE: &str = "/lib/firmware";
/// The variables of stock U-Boot's environment that the flip runs.
const STOCK_VARIABLES: [&str; 3] = ["bootcmd", "chk_parts", "linux_boot"];
/// The count of phase 1's armings, which sets phase 1's programs of the
/// filler, in stock U-Boot's environment and in [`BOOT`].  The count is the
/// larger of the two, since a failed save leaves stock U-Boot with its
/// default environment, which lacks the count.
const RUNS: &str = "odp_runs";
const RUNS_FILE: &str = "odp-runs";
/// Set in stock U-Boot's environment by every return to stock.  Over the
/// factory layout, the filler's page erased, which only an erase of mtd0
/// gives, the count restarts from 0; the first arming after removes the
/// variable.
const FILLED: &str = "odp_filled";

fn sha256(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

fn text(data: Vec<u8>) -> String {
    String::from_utf8_lossy(&data).into_owned()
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
        match self.installer.report(&status) {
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

/// Runs [`Step::SPARE_RUN`] or [`Step::FLIP_RUN`], which arm one of the
/// flip's phases, and restarts the phone into the phase.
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
    let outcome = steps(system, &mut report, args);
    let installer = report.installer;
    match outcome {
        Ok(armed) => {
            // The installer answers once the phone may restart.
            if let Err(e) = installer.report(&Status::Armed(armed)) {
                eprintln!("reporting to the installer: {e}; restarting all the same");
            }
            if let Err(e) = system.reboot() {
                eprintln!("restarting: {e}; the flip runs at the next start");
            }
            Ok(())
        }
        Err(failure) => {
            let status = Status::Failed {
                step: failure.step,
                why: failure.why.clone(),
            };
            if let Err(e) = installer.report(&status) {
                eprintln!("reporting to the installer: {e}");
            }
            if failure.reboot
                && let Err(e) = system.reboot()
            {
                eprintln!("restarting: {e}");
            }
            Err(failure)
        }
    }
}

/// Answers the step that armed a phase.
fn steps(system: &mut dyn System, report: &mut Report<'_>, args: &Args) -> Result<Step, Failure> {
    let fail = |step| {
        move |why: String| Failure {
            step,
            why,
            reboot: false,
        }
    };
    let unchanged = |step| move |why: String| fail(step)(format!("{why}; flash unchanged"));
    let again = |step| {
        move |why: String| {
            fail(step)(format!(
                "{why}; stock starts as before, and the migration can run again"
            ))
        }
    };

    report
        .start(Step::Check, "Checking the phone")
        .map_err(unchanged(Step::Check))?;
    let checked = check(system, report, args).map_err(unchanged(Step::Check))?;
    if args.after_spare {
        check_h0(system, &checked).map_err(unchanged(Step::Check))?;
        let download = args.package.map(|package| download(system, package));
        let download = download.transpose().map_err(unchanged(Step::Check))?;

        report
            .start(Step::VerifySpare, "Checking the boot loader's front copy")
            .map_err(unchanged(Step::VerifySpare))?;
        verify_spare(&checked).map_err(unchanged(Step::VerifySpare))?;

        report
            .start(Step::Flip, "Arming the boot loader's installation")
            .map_err(unchanged(Step::Flip))?;
        record_flip(system, &checked, download).map_err(again(Step::Flip))?;
        arm(system, &checked, &flip::flip(&checked.staged)).map_err(fail(Step::Flip))?;
        return Ok(Step::Flip);
    }
    let first = check_first(system, report, args, &checked).map_err(unchanged(Step::Check))?;

    report
        .start(Step::Backup, "Backing up the phone")
        .map_err(unchanged(Step::Backup))?;
    backup(system, report, &checked, &first).map_err(unchanged(Step::Backup))?;

    report
        .start(Step::Swap, "Shrinking stock's swap")
        .map_err(unchanged(Step::Swap))?;
    swap(system, &checked.layout)?;

    report
        .start(Step::Test, "Testing the flash for Open Desk Phone")
        .map_err(again(Step::Test))?;
    test(system, report, &checked.layout).map_err(again(Step::Test))?;

    report
        .start(Step::Recovery, "Writing the recovery program")
        .map_err(again(Step::Recovery))?;
    recovery(system, report, &checked.layout, &first.recovery).map_err(again(Step::Recovery))?;

    report
        .start(Step::Bootenv, "Writing the boot state")
        .map_err(again(Step::Bootenv))?;
    bootenv(system, &checked.layout).map_err(again(Step::Bootenv))?;

    report
        .start(Step::Stage, "Staging the boot loader")
        .map_err(again(Step::Stage))?;
    stage(system, &checked).map_err(again(Step::Stage))?;

    report
        .start(Step::Spare, "Arming the boot loader's front copy")
        .map_err(again(Step::Spare))?;
    let runs = checked.runs + 1;
    // The file first: a cut in `fw_setenv` can lose stock's environment,
    // and one in `replace` leaves the old count.
    let path = format!("{BOOT}/{RUNS_FILE}");
    system
        .replace(&path, format!("{runs}\n").as_bytes())
        .map_err(|e| again(Step::Spare)(format!("{path}: {e}")))?;
    let mut vars = vec![(RUNS, runs.to_string())];
    // After the count: a cut between the two restarts the count again.
    if checked.restarted {
        vars.push((FILLED, String::new()));
    }
    vars.extend(flip::spare(
        &checked.placement,
        &checked.staged,
        checked.filler,
        runs,
    ));
    arm(system, &checked, &vars).map_err(fail(Step::Spare))?;
    Ok(Step::Spare)
}

/// What the check found and fetched.
struct Checked {
    model: Model,
    layout: Layout,
    cmdline: String,
    /// mtd0's pages as stored.
    flash: Snapshot,
    placement: Placement,
    filler: flip::Filler,
    preloader: [u8; 32],
    staged: flip::Staged,
    /// `fw_printenv`'s output.
    printenv: String,
    bootcmd: String,
    /// Phase 1's armings so far.
    runs: u32,
    /// The count restarted from 0 over the factory layout.
    restarted: bool,
}

/// What the first run's check fetched besides.
struct First {
    bootrom: Vec<u8>,
    recovery: Vec<u8>,
}

/// The stock partitions, from `mtdparts=` and the kernel's partitions,
/// which must agree.
fn layout(cmdline: &str, kernel: &[MtdInfo]) -> Result<Layout, String> {
    let named = stock::mtdparts(cmdline)?;
    if kernel.len() < named.len() {
        return Err(format!(
            "the kernel has {} partitions, and mtdparts= names {}",
            kernel.len(),
            named.len()
        ));
    }
    let mut parts = Vec::new();
    for ((name, offset, size), info) in named.into_iter().zip(kernel) {
        if info.name != name || info.size != size {
            return Err(format!(
                "the kernel's mtd{} is {} of {:#x} bytes, and mtdparts= names {name} of {size:#x}",
                info.index, info.name, info.size
            ));
        }
        if info.erase_size != BLOCK {
            return Err(format!(
                "{name} has {}-byte blocks, not {BLOCK}",
                info.erase_size
            ));
        }
        parts.push(Part {
            name,
            index: info.index,
            offset,
            size,
        });
    }
    let layout = Layout { parts };
    layout.check()?;
    Ok(layout)
}

/// Reads `buf.len()` bytes at `offset` in the whole flash.
fn read_flash(
    system: &mut dyn System,
    layout: &Layout,
    offset: u64,
    buf: &mut [u8],
) -> Result<(), String> {
    let part = layout
        .containing(offset)
        .ok_or_else(|| format!("no partition holds {offset:#x}"))?;
    system
        .mtd()
        .open(&part.name)
        .and_then(|mut p| p.read(offset - part.offset, buf))
        .map_err(|e| e.to_string())
}

fn check(system: &mut dyn System, report: &mut Report<'_>, args: &Args) -> Result<Checked, String> {
    let cmdline = system
        .read("/proc/cmdline")
        .map(text)
        .map_err(|e| format!("/proc/cmdline: {e}"))?;
    let kernel = system.mtd().partitions().map_err(|e| e.to_string())?;
    let layout = layout(&cmdline, &kernel)?;

    let mut field = [0; MFD_MODEL_LEN];
    read_flash(
        system,
        &layout,
        u64::from(FACTORY.offset + MFD_MODEL),
        &mut field,
    )?;
    let mfd = Model::from_edge_b_mfd(&field);
    let named = stock::cmdline_value(&cmdline, "Model").unwrap_or_default();
    let wrong = match mfd {
        None => Some(format!(
            "the manufacturing data's model field holds \"{}\", which names no Poly Edge B model",
            field.escape_ascii()
        )),
        Some(m) if Model::from_edge_b_mfd(named.as_bytes()) != Some(m) => Some(format!(
            "the manufacturing data names the {}, and the command line Model={named}",
            m.name()
        )),
        Some(m) if m != args.model => Some(format!(
            "the phone is a {}, not the {} the installer expected",
            m.name(),
            args.model.name()
        )),
        Some(_) => None,
    };
    // The recovery program takes a package only for the model in the
    // manufacturing data.
    if let Some(why) = wrong
        && (!args.force || args.package.is_some() && mfd != Some(args.model))
    {
        return Err(why);
    }
    let model = mfd.unwrap_or(args.model);

    let first = layout.containing(0).expect("checked");
    let mut part = system.mtd().open(&first.name).map_err(|e| e.to_string())?;
    let info = part.info();
    if info.write_size != PAGE || info.oob_size as usize != scan::OOB {
        return Err(format!(
            "the flash has pages of {} bytes and {} out-of-band bytes, not {PAGE} and {}",
            info.write_size,
            info.oob_size,
            scan::OOB
        ));
    }
    let mut raw = vec![0; (MTD0.size / PAGE) as usize * scan::RAW];
    part.read_raw(0, &mut raw)
        .map_err(|e| format!("reading {}: {e}", first.name))?;
    let flash = Snapshot::from_raw(&raw);
    if flash.at(0).bad_mark() {
        return Err("block 0 is marked bad".into());
    }
    let placement = flash
        .placement()
        .ok_or("mtd0 lacks the good blocks for the loader's copies")?;
    let fill = placement.filler();
    let mut reads = vec![flash.at(fill / PAGE).clone()];
    for _ in 0..2 {
        let mut page = Page::ERASED;
        part.read_raw(u64::from(fill), &mut page.0)
            .map_err(|e| format!("reading {}: {e}", first.name))?;
        reads.push(page);
    }
    drop(part);
    let filler = flip::filler(&reads).ok_or_else(|| {
        format!(
            "the filler at {fill:#x} reads as neither erased, zeros, nor stock's page of 0xff, or \
             its three reads differ"
        )
    })?;
    if flash.at(0).is_erased() && scan::state(&scan::boot(&flash), &placement) == State::Stock {
        return Err(
            "block 0 is erased, and the scan's second step loads stock U-Boot: phase 1 would \
             erase the only header block the boot ROM passes"
                .into(),
        );
    }
    let device = flash
        .read(0, BLOCK as usize)
        .ok_or("block 0 holds a page that fails ECC")?;
    let header = mtd0::device(&device).map_err(|e| format!("block 0: {e}"))?;
    let pre = header.pre_offset as usize..(header.pre_offset + header.pre_size) as usize;
    let preloader = sha256(&device[pre]);

    let printenv = system
        .run("fw_printenv", &[])
        .map_err(|e| format!("reading stock U-Boot's environment: {e}"))?;
    let env = stock::env(&printenv);
    let value = |name: &str| env.iter().find(|(n, _)| *n == name).map(|(_, v)| *v);
    if let Some(name) = STOCK_VARIABLES.into_iter().find(|n| value(n).is_none()) {
        return Err(format!("stock U-Boot's environment has no {name}"));
    }
    let bootcmd = value("bootcmd").unwrap_or_default().to_owned();
    let runs = match value(RUNS) {
        None => 0,
        Some(v) => v
            .parse()
            .map_err(|_| format!("stock U-Boot's environment holds {RUNS}={v}, not a count"))?,
    };

    let mounts = system
        .read("/proc/mounts")
        .map(text)
        .map_err(|e| format!("/proc/mounts: {e}"))?;
    let rootfs = format!("ubi0:{ROOTFS}");
    if stock::mount_of(&mounts, BOOT) != Some((&rootfs, "/", "ubifs")) {
        return Err(format!(
            "{BOOT} is not on the UBIFS root file system {rootfs}, where stock U-Boot reads it"
        ));
    }
    let ubi = system
        .read("/sys/class/ubi/ubi0/mtd_num")
        .map(text)
        .map_err(|e| format!("UBI device 0: {e}"))?;
    let on = ubi.trim().parse::<u32>().ok();
    if !layout
        .parts
        .iter()
        .any(|p| Some(p.index) == on && p.name == ROOTFS)
    {
        return Err(format!(
            "UBI device 0 lies on mtd{}, not on {ROOTFS}",
            ubi.trim()
        ));
    }
    let path = format!("{BOOT}/{RUNS_FILE}");
    let held = match system.read(&path) {
        Ok(data) => {
            let held = text(data);
            Some(
                held.trim()
                    .parse()
                    .map_err(|_| format!("{path} holds {:?}, not a count", held.trim()))?,
            )
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("{path}: {e}")),
    };
    let p = &placement;
    let factory = [p.front_header, p.back_loader, p.back_header, p.front_loader]
        .into_iter()
        .all(|b| flash.is_erased(b))
        && flash.at(p.filler() / PAGE).is_erased();
    let runs = runs.max(held.unwrap_or(0));
    let restarted = factory && value(FILLED).is_some();
    if restarted && runs > 0 {
        eprintln!(
            "mtd0 holds the factory layout, and {FILLED} is set: counting phase 1's armings \
             from 0, not {runs}"
        );
    }
    let runs = if restarted { 0 } else { runs };

    report.progress(0.25, "Fetching the boot loader");
    let loader = report.installer.fetch(LOADER)?;
    let sha = sha256(&loader);
    if sha != args.loader_sha256 {
        return Err(format!(
            "edge-b-boot0 arrived with the SHA-256 {}, not {}",
            hex::encode(sha),
            hex::encode(args.loader_sha256)
        ));
    }
    let staged = flip::stage(&device, &placement, &loader).map_err(|e| e.to_string())?;

    Ok(Checked {
        model,
        layout,
        cmdline,
        flash,
        placement,
        filler,
        preloader,
        staged,
        printenv,
        bootcmd,
        runs,
        restarted,
    })
}

fn describe(state: State) -> &'static str {
    match state {
        State::Stock => "stock U-Boot",
        State::Front => "the loader's front copy",
        State::Back => "the loader's back copy",
        State::Unknown => "no loader",
    }
}

/// The flash after phase 1 writes the filler and the front copy.
fn spared(c: &Checked) -> Snapshot {
    let (p, s) = (&c.placement, &c.staged);
    let mut flash = c.flash.clone();
    if c.filler == flip::Filler::Zeros {
        flash.write(p.filler(), &[0; PAGE as usize]);
    }
    for (block, data) in [(p.front_header, &s.header), (p.front_loader, &s.loader)] {
        flash.erase(block);
        flash.write(block * BLOCK, data);
    }
    flash
}

/// The first run's check: the boot ROM, the recovery program, the room for
/// the flip's files, and the boots after phase 1.
fn check_first(
    system: &mut dyn System,
    report: &mut Report<'_>,
    args: &Args,
    c: &Checked,
) -> Result<First, String> {
    let filler = &c.flash.at(c.placement.filler() / PAGE);
    if c.filler == flip::Filler::Zeros && c.runs >= 2 && !filler.holds(&[0; PAGE as usize]) {
        return Err(format!(
            "the filler at {:#x} does not read as zeros after {} armings of phase 1, which \
             leave the page no more programs",
            c.placement.filler(),
            c.runs
        ));
    }

    let bootrom = system
        .bootrom()
        .map_err(|e| format!("reading the boot ROM: {e}"))?;

    report.progress(0.5, "Fetching the recovery program");
    let recovery = report.installer.fetch(RECOVERY_IMAGE)?;
    let sha = sha256(&recovery);
    if sha != args.recovery_sha256 {
        return Err(format!(
            "the recovery program arrived with the SHA-256 {}, not {}",
            hex::encode(sha),
            hex::encode(args.recovery_sha256)
        ));
    }
    let max = RECOVERY.second_half().size;
    if recovery.len() > max as usize {
        return Err(format!(
            "the recovery program is {} bytes, more than {max}",
            recovery.len()
        ));
    }
    let head = &recovery[..recovery.len().min(image::HEADER_LEN)];
    match image::check_header(head, recovery.len() as u64) {
        Ok((_, image::Kind::Kernel)) => {}
        Ok(_) => return Err("the recovery program is not a kernel image".into()),
        Err(e) => return Err(format!("the recovery program: {e}")),
    }
    image::uimage::parse(&recovery).map_err(|e| format!("the recovery program: {e}"))?;

    let files = c.staged.files();
    let mut held = 0;
    for (file, _) in files {
        held += system
            .read(&format!("{BOOT}/{file}"))
            .map_or(0, |d| d.len() as u64);
    }
    let free = system.free(BOOT).map_err(|e| format!("{BOOT}: {e}"))?;
    let need: u64 = files.iter().map(|(_, d)| d.len() as u64).sum();
    if free + held < need {
        return Err(format!(
            "{BOOT} has {} bytes free, and the flip's files need {need}",
            free + held
        ));
    }

    let after = spared(c);
    let mut h0 = after.clone();
    h0.erase(0);
    h0.write(0, &c.staged.h0);
    let mut erased = after.clone();
    erased.erase(0);
    for (flash, block0, want) in [
        (&after, "stock's block 0", State::Stock),
        (&h0, "H0 in block 0", State::Front),
        (&erased, "block 0 erased", State::Front),
    ] {
        let got = scan::state(&scan::boot(flash), &c.placement);
        if got != want {
            return Err(format!(
                "after the flip's phase 1, with {block0}, the boot code would load {}, not {}",
                describe(got),
                describe(want)
            ));
        }
    }

    Ok(First { bootrom, recovery })
}

/// Checks that `/boot` holds the H0 that phase 2 writes.
fn check_h0(system: &mut dyn System, c: &Checked) -> Result<(), String> {
    let path = format!("{BOOT}/{}", flip::H0_FILE);
    let held = system.read(&path).map_err(|e| format!("{path}: {e}"))?;
    if held != c.staged.h0 {
        return Err(format!("{path} differs from the H0 of block 0"));
    }
    Ok(())
}

/// Checks the front copy phase 1 wrote as a write leaves it
/// ([`Page::holds`]), and that the boot code loads the front copy once
/// block 0 is erased.
fn verify_spare(c: &Checked) -> Result<(), String> {
    let p = &c.placement;
    let blocks = [
        (p.front_header, flip::HEADER_FILE, &c.staged.header),
        (p.front_loader, flip::LOADER_FILE, &c.staged.loader),
    ];
    for (block, file, data) in blocks {
        let mut chunks = data.chunks(PAGE as usize);
        for (i, page) in c.flash.block(block).iter().enumerate() {
            if !page.holds(chunks.next().unwrap_or(&[0xff])) {
                return Err(format!(
                    "page {i} of block {block} does not read as {BOOT}/{file}"
                ));
            }
        }
    }
    let filler = &c.flash.at(p.filler() / PAGE);
    if c.filler != flip::Filler::Stock && !filler.holds(&[0; PAGE as usize]) {
        return Err(format!(
            "the filler at {:#x} reads as neither zeros nor stock's page of 0xff",
            p.filler()
        ));
    }
    let mut erased = c.flash.clone();
    erased.erase(0);
    let got = scan::state(&scan::boot(&erased), p);
    if got != State::Front {
        return Err(format!(
            "with block 0 erased, the boot code loads {}",
            describe(got)
        ));
    }
    Ok(())
}

/// Reads a partition from its start, block by block, and keeps the
/// blocks marked bad and those that do not read; the latter read as
/// `0xff`.
struct PartReader {
    part: Box<dyn MtdPartition>,
    block: Vec<u8>,
    /// The offset of the block after the one in `block`.
    next: u64,
    pos: usize,
    bad: Vec<u64>,
    unreadable: Vec<u64>,
}

impl PartReader {
    fn new(part: Box<dyn MtdPartition>) -> PartReader {
        let size = part.info().erase_size as usize;
        PartReader {
            part,
            block: vec![0; size],
            next: 0,
            pos: size,
            bad: Vec::new(),
            unreadable: Vec::new(),
        }
    }
}

impl Read for PartReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.pos == self.block.len() {
            let off = self.next;
            if off >= self.part.info().size {
                return Ok(0);
            }
            if self.part.is_bad(off).map_err(io::Error::other)? {
                self.bad.push(off);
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

fn offsets(list: &[u64]) -> String {
    list.iter()
        .map(|o| format!("{o:#x}"))
        .collect::<Vec<_>>()
        .join(",")
}

/// Every partition but swap, with OOB bytes where the kernel gives them,
/// the boot ROM, the vendor's firmware files, and a manifest last.
fn backup(
    system: &mut dyn System,
    report: &mut Report<'_>,
    c: &Checked,
    first: &First,
) -> Result<(), String> {
    let swap = c.layout.swap().index;
    let parts: Vec<MtdInfo> = system
        .mtd()
        .partitions()
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|p| p.index != swap)
        .collect();
    let total: u64 = parts.iter().map(|p| p.size).sum();
    let mut manifest = vec![
        format!("model {}", c.model.name()),
        format!("preloader-sha256 {}", hex::encode(c.preloader)),
        format!("bootrom-sha256 {}", hex::encode(sha256(&first.bootrom))),
    ];
    let mut done = 0;
    for info in &parts {
        report.progress(done as f64 / total as f64, &info.name);
        let name = format!("mtd{}-{}", info.index, info.name);
        let part = system.mtd().open(&info.name).map_err(|e| e.to_string())?;
        let mut reader = PartReader::new(part);
        let file = format!("{name}.bin");
        manifest.push(upload(report.installer, &file, info.size, &mut reader)?);
        if !reader.bad.is_empty() {
            manifest.push(format!("bad {file} {}", offsets(&reader.bad)));
        }
        if !reader.unreadable.is_empty() {
            manifest.push(format!("unreadable {file} {}", offsets(&reader.unreadable)));
        }
        match system.oob(info.index) {
            Ok((len, mut oob)) => {
                manifest.push(upload(
                    report.installer,
                    &format!("{name}.oob"),
                    len,
                    &mut oob,
                )?);
            }
            Err(e) => manifest.push(format!("no-oob {name} {e}")),
        }
        done += info.size;
    }
    report.progress(1.0, "The boot ROM and the vendor's firmware");
    let rom = &first.bootrom;
    manifest.push(upload(
        report.installer,
        "bootrom.bin",
        rom.len() as u64,
        &mut &rom[..],
    )?);
    for (name, data) in [("cmdline", &c.cmdline), ("fw_printenv", &c.printenv)] {
        let data = data.as_bytes();
        manifest.push(upload(
            report.installer,
            name,
            data.len() as u64,
            &mut &data[..],
        )?);
    }
    match system.files(FIRMWARE) {
        Ok(files) => {
            for file in files {
                let data = system
                    .read(&format!("{FIRMWARE}/{file}"))
                    .map_err(|e| format!("{FIRMWARE}/{file}: {e}"))?;
                let name = format!("firmware/{file}");
                manifest.push(upload(
                    report.installer,
                    &name,
                    data.len() as u64,
                    &mut &data[..],
                )?);
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => manifest.push(format!("no {FIRMWARE}")),
        Err(e) => return Err(format!("{FIRMWARE}: {e}")),
    }
    let manifest = manifest.join("\n") + "\n";
    let data = manifest.as_bytes();
    upload(
        report.installer,
        "manifest",
        data.len() as u64,
        &mut &data[..],
    )?;
    Ok(())
}

/// Cuts stock's swap to end where `bootenv` starts.
fn swap(system: &mut dyn System, layout: &Layout) -> Result<(), Failure> {
    let fail = |why: String, reboot| Failure {
        step: Step::Swap,
        why,
        reboot,
    };
    let device = format!("/dev/mtdblock{}", layout.swap().index);
    let kib = layout.swap_kib();
    let swaps = |system: &mut dyn System| {
        system
            .read("/proc/swaps")
            .map(text)
            .map_err(|e| format!("/proc/swaps: {e}"))
    };
    let active = swaps(system).map_err(|e| fail(e, false))?;
    if stock::swaps(&active)
        .iter()
        .any(|(name, _)| *name == device)
    {
        system
            .run("swapoff", &[&device])
            .map_err(|e| fail(format!("{e}; stock's swap is unchanged"), false))?;
    }
    let restart = |why: String| {
        fail(
            format!("{why}; the phone restarts, and stock sets its swap up again"),
            true,
        )
    };
    system
        .run("mkswap", &[&device, &kib.to_string()])
        .map_err(|e| restart(e.to_string()))?;
    system
        .run("swapon", &[&device])
        .map_err(|e| restart(e.to_string()))?;
    let active = swaps(system).map_err(restart)?;
    match stock::swaps(&active)
        .into_iter()
        .find(|(name, _)| *name == device)
    {
        Some((_, size)) if size <= kib => Ok(()),
        Some((_, size)) => {
            let off = system.run("swapoff", &[&device]);
            Err(restart(format!(
                "the swap on {device} has {size} KiB, more than {kib}{}",
                off.err().map_or(String::new(), |e| format!(", and {e}"))
            )))
        }
        None => Err(restart(format!("{device} swaps no more"))),
    }
}

/// The part of the swap partition that Open Desk Phone takes.
const EARLY: Partition = Partition {
    name: "early",
    offset: BOOTENV.offset,
    size: FLASH_SIZE - BOOTENV.offset,
};

/// Erases every block Open Desk Phone takes, reads each back, and marks
/// bad the blocks that fail.  Refuses when a partition lacks room.
fn test(system: &mut dyn System, report: &mut Report<'_>, layout: &Layout) -> Result<(), String> {
    let mut early = Window::open(system.mtd(), layout.swap(), &EARLY).map_err(|e| e.to_string())?;
    let block = u64::from(BLOCK);
    let blocks = u64::from(EARLY.size) / block;
    let mut back = vec![0; BLOCK as usize];
    let mut bad = Vec::new();
    for b in 0..blocks {
        report.progress(b as f64 / blocks as f64, "Testing the flash");
        let off = b * block;
        if early.is_bad(off).map_err(|e| e.to_string())? {
            bad.push(off);
            continue;
        }
        let erased = early
            .erase(off)
            .and_then(|()| early.read(off, &mut back))
            .is_ok_and(|()| back.iter().all(|&x| x == 0xff));
        if !erased {
            early
                .mark_bad(off)
                .map_err(|e| format!("marking the block at {off:#x} bad: {e}"))?;
            bad.push(off);
        }
    }
    let good = |from: u32, count: u64| {
        let start = u64::from(from - EARLY.offset);
        (0..count)
            .filter(|i| !bad.contains(&(start + i * block)))
            .count() as u64
    };
    for copy in 0..2 {
        let from = BOOTENV.offset + (copy * store::RANGE * block) as u32;
        if good(from, store::RANGE) == 0 {
            return Err(format!(
                "every block of {}'s copy {} is bad",
                BOOTENV.name,
                copy + 1
            ));
        }
    }
    for part in [KERNEL_A, KERNEL_B, RECOVERY] {
        let room = good(part.offset, u64::from(part.size) / block) * block;
        if room < u64::from(IMAGE_MAX) {
            return Err(format!(
                "{} has {room} bytes in good blocks, and an image may take {IMAGE_MAX}",
                part.name
            ));
        }
    }
    Ok(())
}

/// Writes the recovery program to both halves of the partition, and reads
/// both back.
fn recovery(
    system: &mut dyn System,
    report: &mut Report<'_>,
    layout: &Layout,
    image: &[u8],
) -> Result<(), String> {
    let mut part =
        Window::open(system.mtd(), layout.swap(), &RECOVERY).map_err(|e| e.to_string())?;
    hal::erase_all(&mut part, |_, _| {}).map_err(|e| e.to_string())?;
    drop(part);
    let second = RECOVERY.second_half();
    let first = Partition {
        size: second.size,
        ..RECOVERY
    };
    for half in [first, second] {
        recovery_copy(system, report, layout, &half, image)?;
    }
    Ok(())
}

fn recovery_copy(
    system: &mut dyn System,
    report: &mut Report<'_>,
    layout: &Layout,
    half: &Partition,
    image: &[u8],
) -> Result<(), String> {
    let mut part = Window::open(system.mtd(), layout.swap(), half).map_err(|e| e.to_string())?;
    hal::write_skip_bad(&mut part, 0, image, |done, total| {
        report.progress(
            done as f64 / total as f64 / 2.0,
            "Writing the recovery program",
        )
    })
    .map_err(|e| e.to_string())?;
    let mut sha = Sha256::new();
    let mut buf = vec![0; BLOCK as usize];
    let (mut off, mut done) = (0, 0);
    while done < image.len() {
        report.progress(
            0.5 + done as f64 / image.len() as f64 / 2.0,
            "Reading the recovery program back",
        );
        let n = buf.len().min(image.len() - done);
        off = hal::read_skip_bad(&mut part, off, &mut buf[..n]).map_err(|e| e.to_string())?;
        sha.update(&buf[..n]);
        done += n;
    }
    let back: [u8; 32] = sha.finalize().into();
    if back != sha256(image) {
        return Err(format!(
            "the recovery program read back with the SHA-256 {}",
            hex::encode(back)
        ));
    }
    Ok(())
}

/// Writes the boot state `make` gives from the one in flash to both
/// copies, and reads the boot state back.
fn save_state(
    system: &mut dyn System,
    layout: &Layout,
    make: impl FnOnce(Option<Env>) -> Result<Env, String>,
) -> Result<(), String> {
    let mut part =
        Window::open(system.mtd(), layout.swap(), &BOOTENV).map_err(|e| e.to_string())?;
    let mut flash = MtdFlash(&mut part);
    let mut loaded = store::load(&mut flash);
    let env = make(loaded.env.clone())?;
    for _ in 0..2 {
        store::save(&mut flash, &mut loaded, &env).map_err(|e| e.to_string())?;
    }
    if store::load(&mut flash).env.as_ref() != Some(&env) {
        return Err("the boot state did not read back".into());
    }
    Ok(())
}

/// The boot state that boots the recovery program once, with both slots
/// empty.
fn bootenv(system: &mut dyn System, layout: &Layout) -> Result<(), String> {
    save_state(system, layout, |_| {
        let mut env = Env::new();
        policy::request_recovery(&mut env).map_err(|e| e.to_string())?;
        policy::confirm(&mut env);
        Ok(env)
    })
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
    let route = route::route(&routes, phone, server)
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

/// Adds the `flip` record, the bad blocks the check placed the copies from,
/// and the recovery program's `download` to the first run's boot state.
fn record_flip(
    system: &mut dyn System,
    c: &Checked,
    download: Option<Download>,
) -> Result<(), String> {
    save_state(system, &c.layout, |env| {
        let mut env = env.ok_or("the first run's boot state does not read")?;
        env.remove(download::VARIABLE);
        if let Some(d) = download {
            env.set(download::VARIABLE, d.to_string().as_bytes())
                .map_err(|e| e.to_string())?;
        }
        store::Record::Flip { n: 0 }
            .set(&mut env)
            .and_then(|()| store::set_bad(&mut env, c.placement.bad))
            .map_err(|e| e.to_string())?;
        Ok(env)
    })
}

/// Puts the flip's files in `/boot`, and reads them back from flash.
fn stage(system: &mut dyn System, c: &Checked) -> Result<(), String> {
    let files = c.staged.files();
    for (file, data) in files {
        let path = format!("{BOOT}/{file}");
        system
            .write(&path, data)
            .map_err(|e| format!("{path}: {e}"))?;
    }
    system.run("sync", &[]).map_err(|e| e.to_string())?;
    // Read back from flash, not from the page cache.
    if let Err(e) = system.write("/proc/sys/vm/drop_caches", b"3") {
        eprintln!("dropping the page cache: {e}");
    }
    for (file, data) in files {
        let path = format!("{BOOT}/{file}");
        let back = system.read(&path).map_err(|e| format!("{path}: {e}"))?;
        if back != data {
            return Err(format!("{path} did not read back"));
        }
    }
    Ok(())
}

/// Sets `vars` in stock U-Boot's environment, in order, and reads them
/// back; an empty value removes the variable.
fn arm(system: &mut dyn System, c: &Checked, vars: &[(&str, String)]) -> Result<(), String> {
    let restore = |system: &mut dyn System, why: String| {
        let back = system
            .run("fw_setenv", &["bootcmd", &c.bootcmd])
            .and_then(|_| system.run("fw_printenv", &["bootcmd"]));
        match back {
            Ok(line) if line.trim_end() == format!("bootcmd={}", c.bootcmd) => {
                format!("{why}; stock's bootcmd is back, and stock starts as before")
            }
            Ok(line) => format!(
                "{why}; putting stock's bootcmd back left {}",
                line.trim_end()
            ),
            Err(e) => format!("{why}; putting stock's bootcmd back failed too: {e}"),
        }
    };
    for (name, value) in vars {
        let args: &[&str] = match value.is_empty() {
            true => &[name],
            false => &[name, value],
        };
        if let Err(e) = system.run("fw_setenv", args) {
            let why = format!("fw_setenv {name}: {e}");
            return Err(match *name {
                "bootcmd" => restore(system, why),
                _ => format!("{why}; without bootcmd, stock starts as before"),
            });
        }
    }
    let printed = match system.run("fw_printenv", &[]) {
        Ok(printed) => printed,
        Err(e) => return Err(restore(system, format!("reading the variables back: {e}"))),
    };
    let env = stock::env(&printed);
    for (name, value) in vars {
        let back = match value.is_empty() {
            true => !env.iter().any(|(n, _)| n == name),
            false => env.contains(&(*name, value.as_str())),
        };
        if !back {
            return Err(restore(system, format!("{name} did not read back")));
        }
    }
    Ok(())
}
