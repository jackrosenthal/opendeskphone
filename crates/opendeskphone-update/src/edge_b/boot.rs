//! How the running kernel was started, from the loader's `odp.*` kernel
//! arguments.

use odp_edge_b_boot::Slot;
use semver::Version;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Boot {
    /// A confirmed slot.
    Good(Slot),
    /// A slot on trial.
    Trial(Slot),
    Recovery,
    /// A kernel received over XMODEM.
    Xmodem,
}

impl Boot {
    /// The slot running, for a slot boot.
    pub fn slot(self) -> Option<Slot> {
        match self {
            Boot::Good(s) | Boot::Trial(s) => Some(s),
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
}

impl Running {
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
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

        let r = Running::from_cmdline("panic=10 odp.boot=recovery odp.loader=x").unwrap();
        assert_eq!((r.boot, r.loader), (Boot::Recovery, None));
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
