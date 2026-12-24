//! The kernel command line a loader passes, which tells Linux the slot,
//! the boot mode, and the loader.

use core::fmt::{self, Write};

use crate::policy::{Mode, Slot};

/// What the kernel boots as.
pub enum Boot<'a> {
    Slot {
        slot: Slot,
        mode: Mode,
        bootcount: u32,
        rollback: Option<Slot>,
        /// `odp_args`.
        args: Option<&'a [u8]>,
    },
    Recovery(Cause),
    Xmodem,
}

/// Why the loader starts recovery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cause {
    /// Somebody held the key for recovery.
    Key,
    /// The boot state's `odp_recovery`.
    Request,
    NoSlot,
}

impl Cause {
    const KEY: &str = "odp.recovery=key";
    const REQUEST: &str = "odp.recovery=request";

    /// The cause on the command line that the loader passes to recovery.
    pub fn parse(cmdline: &str) -> Cause {
        let has = |word| cmdline.split(' ').any(|w| w == word);
        match (has(Cause::KEY), has(Cause::REQUEST)) {
            (true, _) => Cause::Key,
            (false, true) => Cause::Request,
            (false, false) => Cause::NoSlot,
        }
    }
}

/// A kernel command line, which fits the kernel's 1024 bytes with its NUL.
pub struct Cmdline {
    buf: [u8; 1023],
    len: usize,
}

impl Write for Cmdline {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.push(s.as_bytes()).then_some(()).ok_or(fmt::Error)
    }
}

impl Cmdline {
    /// The command line for `boot` from loader `version`, whose RAM log is
    /// `log`, as base and length.  `platform` follows the keys every loader
    /// passes; `odp_args` goes last, and only if the arguments fit.
    pub fn new(
        boot: &Boot,
        bootenv_ro: bool,
        version: &str,
        log: (usize, usize),
        platform: &str,
    ) -> Cmdline {
        let mut c = Cmdline {
            buf: [0; 1023],
            len: 0,
        };
        // Everything but `odp_args` fits in a few hundred bytes.
        let _ = c.write_fixed(boot, bootenv_ro, version, log);
        if !platform.is_empty() {
            let _ = write!(c, " {platform}");
        }
        if let Boot::Slot {
            args: Some(args), ..
        } = boot
        {
            let len = c.len;
            if !(c.push(b" ") && c.push(args)) {
                c.len = len;
            }
        }
        c
    }

    fn write_fixed(
        &mut self,
        boot: &Boot,
        bootenv_ro: bool,
        version: &str,
        (log, log_len): (usize, usize),
    ) -> fmt::Result {
        match boot {
            Boot::Slot {
                slot,
                mode,
                bootcount,
                ..
            } => {
                let name = slot.name();
                write!(
                    self,
                    "ubi.mtd=ubi ubi.block=0,rootfs_{name} root={} \
                     rootfstype=squashfs ro rootwait panic=10 odp.slot={name} odp.boot={}",
                    slot.root(),
                    mode.as_str()
                )?;
                if *mode == Mode::Trial {
                    write!(self, " odp.bootcount={bootcount}")?;
                }
            }
            Boot::Recovery(_) => self.write_str("panic=10 odp.boot=recovery")?,
            Boot::Xmodem => self.write_str("panic=10 odp.boot=xmodem")?,
        }
        write!(self, " odp.loader={version} odp.log={log:#x},{log_len:#x}")?;
        if let Boot::Slot {
            rollback: Some(slot),
            ..
        } = boot
        {
            write!(self, " odp.rollback={}", slot.name())?;
        }
        match boot {
            Boot::Recovery(Cause::Key) => write!(self, " {}", Cause::KEY)?,
            Boot::Recovery(Cause::Request) => write!(self, " {}", Cause::REQUEST)?,
            _ => {}
        }
        if bootenv_ro {
            self.write_str(" odp.bootenv=ro")?;
        }
        Ok(())
    }

    /// Appends all of `s`, or nothing when `s` does not fit.
    fn push(&mut self, s: &[u8]) -> bool {
        let Some(dst) = self.buf.get_mut(self.len..self.len + s.len()) else {
            return false;
        };
        dst.copy_from_slice(s);
        self.len += s.len();
        true
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use std::string::String;

    use super::*;
    use Slot::{A, B};

    const LOG: (usize, usize) = (0xc9ff_0000, 0x1_0000);

    fn line(boot: &Boot, bootenv_ro: bool, platform: &str) -> String {
        let c = Cmdline::new(boot, bootenv_ro, "3.4.2", LOG, platform);
        String::from_utf8(c.as_bytes().to_vec()).unwrap()
    }

    fn slot(slot: Slot, mode: Mode, bootcount: u32, rollback: Option<Slot>) -> Boot<'static> {
        Boot::Slot {
            slot,
            mode,
            bootcount,
            rollback,
            args: Some(b"quiet loglevel=3"),
        }
    }

    /// The Edge B's lines, which pass no platform keys.
    #[test]
    fn edge_b_lines() {
        let root = "ubi.mtd=ubi ubi.block=0,rootfs_";
        let fixed = "rootfstype=squashfs ro rootwait panic=10";
        let loader = "odp.loader=3.4.2 odp.log=0xc9ff0000,0x10000";
        let long = [b'x'; 2000];
        let fits = [b'y'; 700];
        let cases = [
            (
                Boot::Slot {
                    slot: A,
                    mode: Mode::Good,
                    bootcount: 0,
                    rollback: None,
                    args: None,
                },
                false,
                std::format!(
                    "{root}a root=/dev/ubiblock0_0 {fixed} odp.slot=a odp.boot=good {loader}"
                ),
            ),
            (
                slot(B, Mode::Trial, 2, Some(A)),
                true,
                std::format!(
                    "{root}b root=/dev/ubiblock0_1 {fixed} odp.slot=b odp.boot=trial \
                     odp.bootcount=2 {loader} odp.rollback=a odp.bootenv=ro quiet loglevel=3"
                ),
            ),
            (
                Boot::Slot {
                    slot: A,
                    mode: Mode::Good,
                    bootcount: 0,
                    rollback: Some(B),
                    args: Some(&long),
                },
                false,
                std::format!(
                    "{root}a root=/dev/ubiblock0_0 {fixed} odp.slot=a odp.boot=good {loader} \
                     odp.rollback=b"
                ),
            ),
            (
                Boot::Slot {
                    slot: B,
                    mode: Mode::Good,
                    bootcount: 0,
                    rollback: None,
                    args: Some(&fits),
                },
                false,
                std::format!(
                    "{root}b root=/dev/ubiblock0_1 {fixed} odp.slot=b odp.boot=good {loader} {}",
                    "y".repeat(700)
                ),
            ),
            (
                Boot::Recovery(Cause::NoSlot),
                false,
                std::format!("panic=10 odp.boot=recovery {loader}"),
            ),
            (
                Boot::Recovery(Cause::Request),
                false,
                std::format!("panic=10 odp.boot=recovery {loader} odp.recovery=request"),
            ),
            (
                Boot::Recovery(Cause::Key),
                true,
                std::format!("panic=10 odp.boot=recovery {loader} odp.recovery=key odp.bootenv=ro"),
            ),
            (
                Boot::Xmodem,
                false,
                std::format!("panic=10 odp.boot=xmodem {loader}"),
            ),
        ];
        for (boot, ro, want) in cases {
            assert_eq!(line(&boot, ro, ""), want);
            if let Boot::Recovery(cause) = boot {
                assert_eq!(Cause::parse(&want), cause);
            }
        }
    }

    #[test]
    fn platform_keys_precede_odp_args() {
        let mtdparts = "mtdparts=nand:1m(a),-(b)";
        assert!(
            line(&slot(A, Mode::Trial, 1, None), false, mtdparts)
                .ends_with(" odp.log=0xc9ff0000,0x10000 mtdparts=nand:1m(a),-(b) quiet loglevel=3")
        );
        assert!(
            line(&Boot::Recovery(Cause::NoSlot), true, mtdparts)
                .ends_with(" odp.bootenv=ro mtdparts=nand:1m(a),-(b)")
        );
    }
}
