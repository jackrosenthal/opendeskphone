//! The migration, step by step ([`Step`]).  Each step reports its start to
//! the installer, which may stop the migration there.

use std::cell::RefCell;
use std::io::Read;
use std::time::{Duration, Instant};

use odp_t5x_boot::loader::{BLOCK, Header};
use odp_t5x_migrate::protocol::{LOADER, Status, Step};
use opendeskphone_state::UpdatePhase;
use sha2::{Digest, Sha256};

use crate::system::{Installer, System};
use crate::uboot::{self, Plan};

pub struct Args<'a> {
    /// The model the installer expects, such as `T54W`.
    pub model: &'a str,
    /// Go on when the phone is another model of the series.
    pub force: bool,
    /// How often a step reports its progress.
    pub pace: Duration,
}

#[derive(Debug, PartialEq)]
pub struct Failure {
    pub step: Step,
    pub why: String,
}

/// The backups of the partition `uboot`: its bytes as stored, and the
/// out-of-band bytes of its pages.
const BACKUPS: [&str; 2] = ["mtd1-uboot.bin", "mtd1-uboot.oob"];

/// Reports to the installer, at most every `pace` within a step.
struct Report<'a> {
    installer: &'a mut dyn Installer,
    pace: Duration,
    sent: Option<Instant>,
}

impl Report<'_> {
    fn ask(&mut self, status: &Status) -> Result<bool, String> {
        self.installer
            .report(status)
            .map_err(|e| format!("reporting to the installer: {e}"))
    }

    /// Starts `step`, unless the installer says stop.
    fn start(&mut self, step: Step, text: &str) -> Result<(), String> {
        self.sent = Some(Instant::now());
        match self.ask(&Status::Running {
            step,
            done: None,
            text: text.into(),
        })? {
            true => Ok(()),
            false => Err("the installer stopped the migration".into()),
        }
    }

    /// Reports progress, at most every `pace`; the installer's answer waits
    /// until the next step.  With `text`, the report names the part of the
    /// step that runs.
    fn progress(&mut self, step: Step, done: Option<f64>, text: &str) {
        if text.is_empty() && self.sent.is_some_and(|at| at.elapsed() < self.pace) {
            return;
        }
        self.sent = Some(Instant::now());
        let status = Status::Running {
            step,
            done,
            text: text.into(),
        };
        if let Err(e) = self.installer.report(&status) {
            eprintln!("reporting to the installer: {e}");
        }
    }
}

/// Runs the steps, and answers whether the installer let the phone restart,
/// which is then the caller's to do.
pub fn migrate(
    system: &mut dyn System,
    installer: &mut dyn Installer,
    args: &Args<'_>,
) -> Result<bool, Failure> {
    let mut report = Report {
        installer,
        pace: args.pace,
        sent: None,
    };
    let outcome = steps(system, &mut report, args).and_then(|()| {
        report.ask(&Status::Ready).map_err(|why| Failure {
            step: Step::Restart,
            why: again(why),
        })
    });
    if let Err(failure) = &outcome {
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

/// After the first write to the partition `uboot`: the stock firmware starts
/// as before, and a new migration can run.
fn again(why: String) -> String {
    format!("{why}; stock starts as before, and the migration can run again")
}

fn steps(system: &mut dyn System, report: &mut Report<'_>, args: &Args<'_>) -> Result<(), Failure> {
    let fail = |step, suffix: fn(String) -> String| {
        move |why| Failure {
            step,
            why: suffix(why),
        }
    };

    report
        .start(Step::Check, "Checking the phone")
        .map_err(fail(Step::Check, unchanged))?;
    let (loader, plan) = check(system, report, args).map_err(fail(Step::Check, unchanged))?;

    report
        .start(Step::Backup, "Backing up the boot loader")
        .map_err(fail(Step::Backup, unchanged))?;
    backup(system, report).map_err(fail(Step::Backup, unchanged))?;

    report
        .start(Step::Loader, "Installing the boot loader")
        .map_err(fail(Step::Loader, again))?;
    {
        let mut flash = system.uboot().map_err(fail(Step::Loader, again))?;
        uboot::write(flash.as_mut(), plan, &loader, &mut |text| {
            report.progress(Step::Loader, None, text)
        })
        .map(|written| log::info!("{written:?}"))
        .map_err(fail(Step::Loader, again))?;
    }

    report
        .start(Step::Firmware, "Installing Open Desk Phone")
        .map_err(fail(Step::Firmware, again))?;
    firmware(system, report).map_err(fail(Step::Firmware, again))?;
    Ok(())
}

/// What the phone says of itself, and what the partition `uboot` needs: the
/// loader's image, and the plan for it.
type Checked = (Vec<u8>, Plan);

/// Reads what the phone and the installer say, and changes nothing.
fn check(
    system: &mut dyn System,
    report: &mut Report<'_>,
    args: &Args<'_>,
) -> Result<Checked, String> {
    let cmdline = system.cmdline()?;
    if odp_t5x_boot::Bank::running(&cmdline).is_none() {
        return Err("the kernel command line names no bank of a T5".into());
    }
    let board = odp_t5x_boot::board(&value(&cmdline, "hwversion")).map_err(|e| e.to_string())?;
    if board.model != args.model && !args.force {
        return Err(format!(
            "the phone is a {}, and the installer installs the {}",
            board.model, args.model
        ));
    }
    if value(&cmdline, "blversion").starts_with("odp-") {
        log::info!("Open Desk Phone's loader starts this stock firmware already");
    }

    let image = report.installer.fetch(LOADER)?;
    let good = Header::parse(&image).is_some_and(|h| {
        h.is_own() && h.image_len() == image.len() && h.check(&image) && image.len() <= BLOCK
    });
    if !good {
        return Err("the loader the installer sent is not an image of one block".into());
    }
    let mut flash = system.uboot()?;
    let plan = uboot::plan(flash.as_mut(), &image)?;
    Ok((image, plan))
}

/// The value of `name=` in the kernel command line.
fn value(cmdline: &str, name: &str) -> String {
    cmdline
        .split_ascii_whitespace()
        .find_map(|w| w.strip_prefix(&format!("{name}=")))
        .unwrap_or_default()
        .to_owned()
}

/// Sends the partition `uboot` to the installer, and checks that what the
/// installer took is the same.
fn backup(system: &mut dyn System, report: &mut Report<'_>) -> Result<(), String> {
    let mut flash = system.uboot()?;
    let partition = uboot::Partition::read(flash.as_mut())?;
    let (data, oob) = (partition.data(), partition.oob());
    for (name, bytes) in BACKUPS.into_iter().zip([data, oob]) {
        let mut sha = Sha256::new();
        sha.update(bytes);
        let taken = report
            .installer
            .backup(name, bytes.len() as u64, &mut &bytes[..])?;
        if taken != <[u8; 32]>::from(sha.finalize()) {
            return Err(format!(
                "the installer took a {name} that differs from the phone's"
            ));
        }
    }
    Ok(())
}

/// Reads the `.rom` from the installer into the bank that stock does not
/// run from, and tells the installer how far the file has gone and what
/// the installation does.
fn firmware(system: &mut dyn System, report: &mut Report<'_>) -> Result<(), String> {
    let (len, mut rom) = report.installer.rom()?;
    // The parts of the installation, which the reader reports with its next
    // bytes.
    let shown = RefCell::new(Vec::new());
    let version = {
        let mut counting = Counting {
            inner: &mut rom,
            len,
            read: 0,
            shown: &shown,
            report,
        };
        let mut last = None;
        system.install(&mut counting, &mut |phase: UpdatePhase| {
            if last.replace(std::mem::discriminant(&phase)) == Some(std::mem::discriminant(&phase))
            {
                return;
            }
            log::info!("{phase:?}");
            let part = match phase {
                UpdatePhase::Erasing { .. } => "Erasing the other bank",
                UpdatePhase::WritingKernel { .. } => "Writing the kernel",
                UpdatePhase::WritingRootfs { .. } => "Writing the file system",
                UpdatePhase::Verifying { .. } => "Verifying",
                UpdatePhase::Committing => "Selecting the new bank",
                _ => return,
            };
            shown.borrow_mut().push(part);
        })?
    };
    // What changed after the last byte of the file went by.
    for part in shown.borrow().iter() {
        report.progress(Step::Firmware, None, part);
    }
    report.progress(
        Step::Firmware,
        Some(1.0),
        &format!("Open Desk Phone {version} is in the other bank"),
    );
    Ok(())
}

/// The `.rom` as it comes in from the installer.
struct Counting<'a, 'i> {
    inner: &'a mut dyn Read,
    len: u64,
    read: u64,
    shown: &'a RefCell<Vec<&'static str>>,
    report: &'a mut Report<'i>,
}

impl Read for Counting<'_, '_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.read += n as u64;
        for part in self.shown.borrow_mut().drain(..) {
            self.report.progress(Step::Firmware, None, part);
        }
        let done = (self.read as f64 / self.len.max(1) as f64).min(1.0);
        self.report.progress(Step::Firmware, Some(done), "");
        Ok(n)
    }
}
