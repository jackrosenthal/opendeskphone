//! The migration, step by step ([`Step`]).  Each step reports its start to
//! the installer, which may stop the migration there.

use std::io::{self, Read};
use std::time::{Duration, Instant};

use odp_edge_b_boot::layout::{
    BLOCK, BOOTENV, FACTORY, FLASH_SIZE, IMAGE_MAX, KERNEL_A, KERNEL_B, MFD_MODEL, MFD_MODEL_LEN,
    PAGE, Partition, RECOVERY,
};
use odp_edge_b_boot::{Env, block0, image, policy, store};
use odp_edge_b_migrate::flip;
use odp_edge_b_migrate::protocol::{LOADER, RECOVERY as RECOVERY_IMAGE, Status, Step};
use opendeskphone_hal::{self as hal, MtdFlash, MtdInfo, MtdPartition};
use opendeskphone_state::Model;
use sha2::{Digest, Sha256};

use crate::stock::{self, Layout, Part, ROOTFS};
use crate::system::{Installer, System};
use crate::window::Window;

pub struct Args {
    pub model: Model,
    pub loader_sha256: [u8; 32],
    pub recovery_sha256: [u8; 32],
    pub force: bool,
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

/// Moves the phone to edge-b-boot0 and the recovery system, as far as
/// arming the flip, and restarts the phone into the flip.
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
        Ok(()) => {
            // The installer answers once the phone may restart.
            if let Err(e) = installer.report(&Status::Armed) {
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

fn steps(system: &mut dyn System, report: &mut Report<'_>, args: &Args) -> Result<(), Failure> {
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

    report
        .start(Step::Backup, "Backing up the phone")
        .map_err(unchanged(Step::Backup))?;
    backup(system, report, &checked).map_err(unchanged(Step::Backup))?;

    report
        .start(Step::Swap, "Shrinking stock's swap")
        .map_err(unchanged(Step::Swap))?;
    swap(system, &checked.layout)?;

    report
        .start(Step::Test, "Testing the flash for Open Desk Phone")
        .map_err(again(Step::Test))?;
    test(system, report, &checked.layout).map_err(again(Step::Test))?;

    report
        .start(Step::Recovery, "Writing the recovery system")
        .map_err(again(Step::Recovery))?;
    recovery(system, report, &checked).map_err(again(Step::Recovery))?;

    report
        .start(Step::Bootenv, "Writing the boot state")
        .map_err(again(Step::Bootenv))?;
    bootenv(system, &checked.layout).map_err(again(Step::Bootenv))?;

    report
        .start(Step::Stage, "Staging the boot loader")
        .map_err(again(Step::Stage))?;
    stage(system, &checked).map_err(again(Step::Stage))?;

    report
        .start(Step::Arm, "Arming the boot loader's installation")
        .map_err(again(Step::Arm))?;
    arm(system, &checked).map_err(fail(Step::Arm))
}

/// What the check found and fetched.
struct Checked {
    model: Model,
    layout: Layout,
    cmdline: String,
    /// Stock's block 0.
    block0: Vec<u8>,
    /// Block 0 with edge-b-boot0, whole pages.
    odp: Vec<u8>,
    preloader: [u8; 32],
    bootrom: Vec<u8>,
    recovery: Vec<u8>,
    /// `fw_printenv`'s output.
    printenv: String,
    bootcmd: String,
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
    if let Some(why) = wrong
        && !args.force
    {
        return Err(why);
    }
    let model = mfd.unwrap_or(args.model);

    let first = layout.containing(0).expect("checked");
    let mut part = system.mtd().open(&first.name).map_err(|e| e.to_string())?;
    if part.info().write_size != PAGE {
        return Err(format!(
            "the flash has {}-byte pages, not {PAGE}",
            part.info().write_size
        ));
    }
    if part.is_bad(0).map_err(|e| e.to_string())? {
        return Err("block 0 is marked bad".into());
    }
    let mut block0 = vec![0; BLOCK as usize];
    part.read(0, &mut block0)
        .map_err(|e| format!("block 0: {e}"))?;
    drop(part);
    let header = block0::device(&block0).map_err(|e| format!("block 0: {e}"))?;
    let pre = header.pre_offset as usize..(header.pre_offset + header.pre_size) as usize;
    let preloader = sha256(&block0[pre]);
    let bootrom = system
        .bootrom()
        .map_err(|e| format!("reading the boot ROM: {e}"))?;

    let printenv = system
        .run("fw_printenv", &[])
        .map_err(|e| format!("reading stock U-Boot's environment: {e}"))?;
    let env = stock::env(&printenv);
    let value = |name: &str| env.iter().find(|(n, _)| *n == name).map(|(_, v)| *v);
    if let Some(name) = STOCK_VARIABLES.into_iter().find(|n| value(n).is_none()) {
        return Err(format!("stock U-Boot's environment has no {name}"));
    }
    let bootcmd = value("bootcmd").unwrap_or_default().to_owned();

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
    let mut odp = vec![0; BLOCK as usize];
    let n = block0::pack(&block0, &loader, &mut odp)
        .map_err(|e| format!("packing edge-b-boot0 into block 0: {e}"))?;
    odp.truncate(n);
    flip::variables(&odp, &block0).map_err(|e| e.to_string())?;

    report.progress(0.5, "Fetching the recovery system");
    let recovery = report.installer.fetch(RECOVERY_IMAGE)?;
    let sha = sha256(&recovery);
    if sha != args.recovery_sha256 {
        return Err(format!(
            "the recovery system arrived with the SHA-256 {}, not {}",
            hex::encode(sha),
            hex::encode(args.recovery_sha256)
        ));
    }
    if recovery.len() > IMAGE_MAX as usize {
        return Err(format!(
            "the recovery system is {} bytes, more than {IMAGE_MAX}",
            recovery.len()
        ));
    }
    let head = &recovery[..recovery.len().min(image::HEADER_LEN)];
    match image::check_header(head, recovery.len() as u64) {
        Ok((_, image::Kind::Kernel)) => {}
        Ok(_) => return Err("the recovery system is not a kernel image".into()),
        Err(e) => return Err(format!("the recovery system: {e}")),
    }
    image::uimage::parse(&recovery).map_err(|e| format!("the recovery system: {e}"))?;

    let mut held = 0;
    for file in [flip::ODP_FILE, flip::STOCK_FILE] {
        held += system
            .read(&format!("{BOOT}/{file}"))
            .map_or(0, |d| d.len() as u64);
    }
    let free = system.free(BOOT).map_err(|e| format!("{BOOT}: {e}"))?;
    let need = (odp.len() + block0.len()) as u64;
    if free + held < need {
        return Err(format!(
            "{BOOT} has {} bytes free, and the flip's files need {need}",
            free + held
        ));
    }

    Ok(Checked {
        model,
        layout,
        cmdline,
        block0,
        odp,
        preloader,
        bootrom,
        recovery,
        printenv,
        bootcmd,
    })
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
fn backup(system: &mut dyn System, report: &mut Report<'_>, c: &Checked) -> Result<(), String> {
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
        format!("bootrom-sha256 {}", hex::encode(sha256(&c.bootrom))),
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
    let rom = &c.bootrom;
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

/// Writes the recovery system and reads the recovery system back.
fn recovery(system: &mut dyn System, report: &mut Report<'_>, c: &Checked) -> Result<(), String> {
    let mut part =
        Window::open(system.mtd(), c.layout.swap(), &RECOVERY).map_err(|e| e.to_string())?;
    let image = &c.recovery;
    hal::erase_all(&mut part, |_, _| {}).map_err(|e| e.to_string())?;
    hal::write_skip_bad(&mut part, 0, image, |done, total| {
        report.progress(
            done as f64 / total as f64 / 2.0,
            "Writing the recovery system",
        )
    })
    .map_err(|e| e.to_string())?;
    let mut sha = Sha256::new();
    let mut buf = vec![0; BLOCK as usize];
    let (mut off, mut done) = (0, 0);
    while done < image.len() {
        report.progress(
            0.5 + done as f64 / image.len() as f64 / 2.0,
            "Reading the recovery system back",
        );
        let n = buf.len().min(image.len() - done);
        off = hal::read_skip_bad(&mut part, off, &mut buf[..n]).map_err(|e| e.to_string())?;
        sha.update(&buf[..n]);
        done += n;
    }
    let back: [u8; 32] = sha.finalize().into();
    if back != sha256(image) {
        return Err(format!(
            "the recovery system read back with the SHA-256 {}",
            hex::encode(back)
        ));
    }
    Ok(())
}

/// The boot state that boots the recovery system once, with both slots
/// empty, in both copies.
fn bootenv(system: &mut dyn System, layout: &Layout) -> Result<(), String> {
    let mut env = Env::new();
    policy::request_recovery(&mut env).map_err(|e| e.to_string())?;
    policy::confirm(&mut env);
    let mut part =
        Window::open(system.mtd(), layout.swap(), &BOOTENV).map_err(|e| e.to_string())?;
    let mut flash = MtdFlash(&mut part);
    let mut loaded = store::load(&mut flash);
    for _ in 0..2 {
        store::save(&mut flash, &mut loaded, &env).map_err(|e| e.to_string())?;
    }
    if store::load(&mut flash).env.as_ref() != Some(&env) {
        return Err("the boot state did not read back".into());
    }
    Ok(())
}

/// Puts the flip's files in `/boot`, and reads them back from flash.
fn stage(system: &mut dyn System, c: &Checked) -> Result<(), String> {
    let files = [(flip::ODP_FILE, &c.odp), (flip::STOCK_FILE, &c.block0)];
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
        if back != *data {
            return Err(format!("{path} did not read back"));
        }
    }
    Ok(())
}

/// Sets the flip's variables in stock U-Boot's environment, `bootcmd`
/// last, and reads them back.
fn arm(system: &mut dyn System, c: &Checked) -> Result<(), String> {
    let vars = flip::variables(&c.odp, &c.block0).map_err(|e| e.to_string())?;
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
    for (name, value) in &vars {
        if let Err(e) = system.run("fw_setenv", &[name, value]) {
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
    for (name, value) in &vars {
        if !env.contains(&(*name, value.as_str())) {
            return Err(restore(system, format!("{name} did not read back")));
        }
    }
    Ok(())
}
