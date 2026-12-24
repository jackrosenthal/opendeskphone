//! How the running kernel was started, from the loader's `odp.*` kernel
//! arguments, and what the loader printed.

use std::path::Path;

use odp_boot_slots::{Env, Slot, policy};
use semver::Version;

/// Where the kernel lists NVMEM devices.
pub const NVMEM_DEVICES: &str = "/sys/bus/nvmem/devices";

/// The devicetree compatible of the loader's RAM log.
const LOADER_LOG: &[u8] = b"opendeskphone,boot-log";

/// The loader's console output from this boot, from the NVMEM device in
/// `devices` whose devicetree node is the loader's RAM log.  `None` when the
/// kernel has no such device or it cannot be read.
pub fn loader_log(devices: &Path) -> Option<String> {
    let dev = std::fs::read_dir(devices)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .find(|d| {
            std::fs::read(d.join("of_node/compatible"))
                .is_ok_and(|c| c.split(|&b| b == 0).any(|s| s == LOADER_LOG))
        })?;
    let log = std::fs::read(dev.join("nvmem")).ok()?;
    let text = log.split(|&b| b == 0).next().unwrap_or_default();
    Some(String::from_utf8_lossy(text).into_owned())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Boot {
    /// A confirmed slot.
    Good(Slot),
    /// A slot on trial.
    Trial(Slot),
    /// A slot that stock's U-Boot started, on the Yealink T5 series.  The
    /// kernel arguments do not tell whether the slot is on trial.
    Bank(Slot),
    Recovery,
    /// A kernel received over XMODEM.
    Xmodem,
}

impl Boot {
    /// The slot running, for a slot boot.
    pub fn slot(self) -> Option<Slot> {
        match self {
            Boot::Good(s) | Boot::Trial(s) | Boot::Bank(s) => Some(s),
            Boot::Recovery | Boot::Xmodem => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Running {
    /// `odp.boot` and `odp.slot`.
    pub boot: Boot,
    /// `odp.loader`: the loader's version.
    pub loader: Option<Version>,
    /// `odp.rollback`: the slot the loader abandoned.
    pub rollback: Option<Slot>,
    /// `odp.bootenv=ro`: the loader could not save the boot state this
    /// boot.
    pub bootenv_ro: bool,
}

impl Running {
    /// Whether a confirmed slot runs, with no slot on trial.  A slot
    /// confirmed since the kernel started still boots as a trial, so `env`
    /// decides for a trial boot.
    pub fn confirmed(&self, env: &Env) -> bool {
        !policy::on_trial(env)
            && match self.boot {
                Boot::Good(_) => true,
                Boot::Trial(s) => policy::confirmed(env) == s,
                Boot::Bank(_) | Boot::Recovery | Boot::Xmodem => false,
            }
    }

    /// `None` unless the loader started the kernel: `odp.boot` is missing,
    /// unknown, or names a slot boot without `odp.slot`.  The last of each
    /// argument wins, as in the kernel.
    pub fn from_cmdline(cmdline: &str) -> Option<Running> {
        let arg = |key: &str| {
            cmdline
                .split_ascii_whitespace()
                .filter_map(|w| w.strip_prefix(key)?.strip_prefix('='))
                .next_back()
        };
        let slot = |key| match arg(key)? {
            "a" => Some(Slot::A),
            "b" => Some(Slot::B),
            _ => None,
        };
        let boot = match arg("odp.boot")? {
            "good" => Boot::Good(slot("odp.slot")?),
            "trial" => Boot::Trial(slot("odp.slot")?),
            "recovery" => Boot::Recovery,
            "xmodem" => Boot::Xmodem,
            _ => return None,
        };
        Some(Running {
            boot,
            loader: arg("odp.loader").and_then(|v| Version::parse(v).ok()),
            rollback: slot("odp.rollback"),
            bootenv_ro: arg("odp.bootenv") == Some("ro"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loader_log_is_the_text_before_the_nul() {
        let dir = tempfile::tempdir().unwrap();
        let dev = |name: &str, compatible: &[u8], data: &[u8]| {
            let d = dir.path().join(name);
            std::fs::create_dir_all(d.join("of_node")).unwrap();
            std::fs::write(d.join("of_node/compatible"), compatible).unwrap();
            std::fs::write(d.join("nvmem"), data).unwrap();
        };
        assert_eq!(loader_log(dir.path()), None);
        dev("mtd2", b"", b"MJ1");
        dev(
            "rmem0",
            b"opendeskphone,boot-log\0nvmem-rmem\0",
            b"edge-b-boot0\r\nslot a\0\xff\xff",
        );
        assert_eq!(
            loader_log(dir.path()).as_deref(),
            Some("edge-b-boot0\r\nslot a")
        );
    }

    #[test]
    fn from_cmdline() {
        let r = Running::from_cmdline(
            "ubi.mtd=ubi root=/dev/ubiblock0_1 odp.slot=b odp.boot=trial odp.bootcount=1 \
             odp.loader=3.3.0 odp.log=0xc9ff0000,0x10000 odp.rollback=a",
        )
        .unwrap();
        assert_eq!(r.boot, Boot::Trial(Slot::B));
        assert_eq!(r.loader, Some(Version::new(3, 3, 0)));
        assert_eq!(r.rollback, Some(Slot::A));
        assert!(!r.bootenv_ro);

        let r = Running::from_cmdline("panic=10 odp.boot=recovery odp.loader=x odp.bootenv=ro")
            .unwrap();
        assert_eq!(
            (r.boot, r.loader, r.bootenv_ro),
            (Boot::Recovery, None, true)
        );
        assert_eq!(
            Running::from_cmdline("odp.boot=xmodem").map(|r| r.boot),
            Some(Boot::Xmodem)
        );
        assert_eq!(
            Running::from_cmdline("odp.slot=a odp.boot=trial odp.boot=good").map(|r| r.boot),
            Some(Boot::Good(Slot::A))
        );
        for no in [
            "",
            "odp.boot=good",
            "odp.boot=good odp.slot=c",
            "odp.boot=other odp.slot=a",
            "odp.bootx=good odp.slot=a",
            "root=/dev/mtdblock6 digium_board=D60",
        ] {
            assert_eq!(Running::from_cmdline(no), None, "{no}");
        }
    }
}
