//! `/init` of the initramfs in the Yealink T5 series' kernel.
//!
//! The kernel's entry stub (`boot/t5x-stub`) has started a pending trial of
//! this bank.  This program does what the stub could not: starting the trial
//! after a failed write, restoring a lost environment from the backup, and
//! selecting the other bank when this one keeps failing.
//! Then the program mounts stock's `config` volume at `/config`, mounts the
//! root file system, the volume `odp` of the running bank, and starts its
//! init with these variables:
//!
//! - `DPHONE_EARLY=1`: always.
//! - `DPHONE_TRIAL=1`: on the one boot of a trial, which any restart ends.
//! - `DPHONE_STORAGE_FAULT`: without `/nvdata`, why: `damaged`, `encrypted`,
//!   or `full`.

use std::fs::{DirBuilder, File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::sync::OnceLock;
use std::time::Duration;

use odp_t5x_boot::{Bank, uimage};
use opendeskphone_hal::phone::{PhoneMtd, PhoneWatchdog};
use opendeskphone_hal::{Mtd, Watchdog};
use rustix::fs::Access;
use rustix::mount::{MountFlags, UnmountFlags, mount, mount_bind, mount_move, unmount};
use rustix::system::RebootCommand;

const DATA: &str = "/config/opendeskphone";
const NVDATA: &str = "/config/opendeskphone/nvdata";
/// The UBI volume of a bank that holds the root file system.
const ROOT_VOLUME: &str = "odp";
/// The UBI volume of a bank that U-Boot loads `/uImage` from.
const KERNEL_VOLUME: &str = "rootfs";
const INIT: &str = "/sbin/init";

static KMSG: OnceLock<File> = OnceLock::new();

macro_rules! say {
    ($($arg:tt)*) => {
        if let Some(mut f) = $crate::KMSG.get() {
            let _ = std::io::Write::write_all(&mut f, format!("odp-t5x-early: {}\n", format_args!($($arg)*)).as_bytes());
        }
    };
}

mod attempts;
mod env;

use attempts::Attempts;
use env::Env;

type Result<T> = std::result::Result<T, String>;

trait Context<T> {
    fn context(self, what: &str) -> Result<T>;
}

impl<T, E: std::fmt::Display> Context<T> for std::result::Result<T, E> {
    fn context(self, what: &str) -> Result<T> {
        self.map_err(|e| format!("{what}: {e}"))
    }
}

/// The most that the SoC's watchdog can do.  The init role takes over within
/// this time, since the watchdog cannot be stopped.
const WATCHDOG_SECS: u32 = 43;

fn main() {
    for (fs, dir) in [("proc", "/proc"), ("sysfs", "/sys"), ("devtmpfs", "/dev")] {
        let _ = mount(fs, dir, fs, MountFlags::empty(), None);
    }
    if let Ok(f) = OpenOptions::new().write(true).open("/dev/kmsg") {
        let _ = KMSG.set(f);
    }
    let mut watchdog = PhoneWatchdog::new();
    if let Err(e) = watchdog.start(WATCHDOG_SECS) {
        say!("{e}");
    }
    let Err(e) = start(&mut watchdog);
    say!("{e}; restarting in 10 s");
    let _ = watchdog.feed();
    std::thread::sleep(Duration::from_secs(10));
    let _ = unmount("/config", UnmountFlags::DETACH);
    rustix::fs::sync();
    let _ = rustix::system::reboot(RebootCommand::Restart);
}

fn start(watchdog: &mut PhoneWatchdog) -> Result<std::convert::Infallible> {
    let cmdline = std::fs::read_to_string("/proc/cmdline").context("/proc/cmdline")?;
    let running = Bank::running(&cmdline).ok_or("U-Boot named no bank")?;
    let mut attempts = Attempts::begin(running)
        .inspect_err(|e| say!("/dev/mem: {e}"))
        .ok();
    let mut mtd = PhoneMtd::open().context("flash")?;

    let mut env = Env::open(&mut mtd).unwrap_or_else(|e| {
        say!("{e}");
        Env::default()
    });

    // Before `config` is mounted, since a hang there must end the trial.
    let mut trial = env.on_trial(running);
    env.step(running);
    let _ = watchdog.feed();

    let mut fault = None;
    let config = mount_config(&mut mtd)
        .inspect_err(|e| {
            let why = config_fault(&mut mtd);
            say!("{e}; starting without /config ({why}), and settings will not last");
            fault = Some(why);
        })
        .is_ok();
    // Fails when `config` is full, which must not keep the backup unused.
    if config && let Err(e) = make_nvdata() {
        say!("{NVDATA}: {e}; settings will not last");
        fault = Some(match e.kind() {
            io::ErrorKind::StorageFull => "full",
            _ => "damaged",
        });
    }
    if config {
        env.back_up_or_restore(Path::new(DATA), running);
    }
    trial |= env.on_trial(running);
    if trial {
        say!("trial of {}", running.partition());
    }
    let _ = watchdog.feed();

    if attempts.as_mut().is_some_and(Attempts::take_fallback) {
        let other = running.other().partition();
        match check_kernel(&mut mtd, other) {
            Ok(()) if env.select(running.other()) => {
                return Err(format!(
                    "{} keeps failing, so U-Boot starts {other} next",
                    running.partition()
                ));
            }
            Ok(()) => {}
            Err(e) => say!("{other}: {e}"),
        }
        let _ = watchdog.feed();
    }

    mount_root(&mut mtd, running)?;
    let _ = watchdog.feed();
    if fault.is_none()
        && let Err(e) = mount_bind(NVDATA, "/root/nvdata")
    {
        say!("/nvdata: {e}");
    }
    if config && let Err(e) = mount_move("/config", "/root/config") {
        say!("/config: {e}");
    }
    switch_root().context("switching to the root file system")?;
    let _ = watchdog.feed();

    // The kernel's arguments are stray words of U-Boot's command line.
    let mut init = Command::new(INIT);
    init.env("DPHONE_EARLY", "1");
    if trial {
        init.env("DPHONE_TRIAL", "1");
    }
    if let Some(fault) = fault {
        init.env("DPHONE_STORAGE_FAULT", fault);
    }
    let error = match &mut attempts {
        Some(attempts) => attempts.succeed(|| init.exec()),
        None => init.exec(),
    };
    Err(format!("{INIT}: {error}"))
}

/// Mounts stock's `config` volume, whose files are stock's.  LZO is the
/// compression that stock reads.
fn mount_config(mtd: &mut PhoneMtd) -> Result<()> {
    mtd.ubi_attach("cfg").context("cfg")?;
    let flags = MountFlags::NOATIME | MountFlags::NOSUID | MountFlags::NODEV;
    mount("ubi1:config", "/config", "ubifs", flags, c"compr=lzo").context("ubi1:config")
}

/// Why `config` does not mount.
fn config_fault(mtd: &mut PhoneMtd) -> &'static str {
    // The superblock of the UBIFS that stock from 96.86.0.5 on makes.
    const ENCRYPTED: [u8; 4] = [0x38, 0x26, 0x90, 0x05];
    let mut magic = [0; 4];
    match mtd
        .ubi_volume_on("cfg", "config")
        .and_then(|mut volume| volume.read(0, &mut magic))
    {
        Ok(_) if magic == ENCRYPTED => "encrypted",
        _ => "damaged",
    }
}

fn make_nvdata() -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(NVDATA)
}

/// Mounts the root file system at `/root`.
fn mount_root(mtd: &mut PhoneMtd, running: Bank) -> Result<()> {
    let id = mtd
        .ubi_volumes(running.partition())
        .context(running.partition())?
        .into_iter()
        .find(|v| v.name == ROOT_VOLUME)
        .ok_or_else(|| format!("{} has no volume {ROOT_VOLUME}", running.partition()))?
        .id;
    // The kernel attached the running bank first.
    let volume = format!("/dev/ubi0_{id}");
    let block = format!("/dev/ubiblock0_{id}");
    create_block_device(&volume).context(&volume)?;
    mount(&block, "/root", "squashfs", MountFlags::RDONLY, None).context(&block)?;
    rustix::fs::access(format!("/root{INIT}"), Access::EXEC_OK).context(INIT)
}

/// Checks that U-Boot finds a kernel in the bank `partition`, which holds
/// stock or Open Desk Phone.
fn check_kernel(mtd: &mut PhoneMtd, partition: &str) -> Result<()> {
    // The superblock of stock's root file system, which U-Boot reads, and
    // Linux does not.
    const STOCK: [u8; 4] = [0x37, 0x26, 0x90, 0x05];
    mtd.ubi_attach(partition).context("UBI")?;
    let mut magic = [0; 4];
    mtd.ubi_volume_on(partition, KERNEL_VOLUME)
        .and_then(|mut volume| volume.read(0, &mut magic))
        .context(KERNEL_VOLUME)?;
    if magic == STOCK {
        return Ok(());
    }
    let dir = Path::new("/root");
    mtd.ubifs_mount_on(partition, KERNEL_VOLUME, dir, "", true, None)
        .context(KERNEL_VOLUME)?;
    let result = File::open(dir.join("uImage"))
        .context("/uImage")
        .and_then(|mut f| uimage::check(&mut f).context("/uImage"));
    let _ = mtd.ubifs_unmount(dir);
    result
}

fn create_block_device(volume: &str) -> io::Result<()> {
    // _IOW('O', 7, struct ubi_blkcreate_req), 128 reserved bytes
    const UBI_IOCVOLCRBLK: u32 = 0x4080_4f07;
    let file = File::open(volume)?;
    let request = [0u8; 128];
    // SAFETY: `request` is the size that the ioctl reads.
    let r = unsafe { libc::ioctl(file.as_raw_fd(), UBI_IOCVOLCRBLK as _, &request) };
    if r < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn switch_root() -> io::Result<()> {
    for dir in ["/proc", "/sys", "/dev"] {
        let _ = unmount(dir, UnmountFlags::DETACH);
    }
    rustix::process::chdir("/root")?;
    mount_move(".", "/")?;
    rustix::process::chroot(".")?;
    rustix::process::chdir("/")?;
    Ok(())
}
