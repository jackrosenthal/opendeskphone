//! What `odp-vvx-migrate` and the installer exchange over HTTP
//! ([Interface](crate#interface)).

use std::fmt;
use std::str::FromStr;

pub use odp_boot_slots::download::Package;

/// The program, in the visit's directory and on the phone.
pub const TOOL: &str = "odp-vvx-migrate";
/// `vvx-boot0.img`, the loader's boot image.
pub const LOADER: &str = "loader.img";
/// The recovery program's uImage for the phone's model.
pub const RECOVERY: &str = "recovery.uimage";
pub const STATUS: &str = "status";
pub const BACKUP: &str = "backup/";

/// The program's steps, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// The kernel, the flash, the model, `BootL1`, the stock slots, and the
    /// inputs, read only.
    Check,
    /// `BootL1`, `BootBlock`, the stock kernel, `/ffs0`, and the SoC's
    /// registers, to the installer.
    Backup,
    /// Stock's processes stopped, and the stock kernel moved to slot 2.
    Normalize,
    Recovery,
    Bootenv,
    /// The loader started from RAM by the RAM-boot module.
    Ramboot,
}

impl Step {
    pub const ALL: [Step; 6] = [
        Step::Check,
        Step::Backup,
        Step::Normalize,
        Step::Recovery,
        Step::Bootenv,
        Step::Ramboot,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Step::Check => "check",
            Step::Backup => "backup",
            Step::Normalize => "normalize",
            Step::Recovery => "recovery",
            Step::Bootenv => "bootenv",
            Step::Ramboot => "ramboot",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    /// `step` runs; `done` is its share done, from 0 to 1, when known.
    Running {
        step: Step,
        done: Option<f64>,
        text: String,
    },
    /// `step` failed, and the program stopped.
    Failed { step: Step, why: String },
    /// The flash is ready, and the program loads the RAM-boot module once
    /// the installer answers 200.
    Ready,
}

/// The status line: `<step> run <permille or -> <text>`,
/// `<step> fail <why>`, or `ramboot done`.
impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let line = |s: &str| s.replace(['\r', '\n'], " ");
        match self {
            Status::Running { step, done, text } => {
                let done = done.map_or("-".into(), |d| {
                    format!("{}", (d.clamp(0.0, 1.0) * 1000.0).round())
                });
                write!(f, "{} run {done} {}", step.name(), line(text))
            }
            Status::Failed { step, why } => write!(f, "{} fail {}", step.name(), line(why)),
            Status::Ready => write!(f, "{} done", Step::Ramboot.name()),
        }
    }
}

impl FromStr for Status {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let bad = || format!("not a status: {s:?}");
        let mut words = s.trim_end().splitn(3, ' ');
        let name = words.next().ok_or_else(bad)?;
        let step = Step::ALL
            .into_iter()
            .find(|step| step.name() == name)
            .ok_or_else(bad)?;
        match (words.next(), words.next().unwrap_or_default()) {
            (Some("run"), rest) => {
                let (done, text) = rest.split_once(' ').unwrap_or((rest, ""));
                let done = match done {
                    "-" => None,
                    n => Some(n.parse::<f64>().map_err(|_| bad())? / 1000.0),
                };
                Ok(Status::Running {
                    step,
                    done,
                    text: text.into(),
                })
            }
            (Some("fail"), why) => Ok(Status::Failed {
                step,
                why: why.into(),
            }),
            (Some("done"), "") if step == Step::Ramboot => Ok(Status::Ready),
            _ => Err(bad()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_lines() {
        for (status, line) in [
            (
                Status::Running {
                    step: Step::Backup,
                    done: Some(0.25),
                    text: "ffs0.tar".into(),
                },
                "backup run 250 ffs0.tar",
            ),
            (
                Status::Running {
                    step: Step::Check,
                    done: None,
                    text: String::new(),
                },
                "check run - ",
            ),
            (
                Status::Failed {
                    step: Step::Normalize,
                    why: "slot 2 did not read back".into(),
                },
                "normalize fail slot 2 did not read back",
            ),
            (Status::Ready, "ramboot done"),
        ] {
            assert_eq!(status.to_string(), line);
            assert_eq!(line.parse::<Status>(), Ok(status));
        }
        for bad in ["", "nope run - x", "check", "check run x y", "check done"] {
            assert!(bad.parse::<Status>().is_err(), "{bad:?}");
        }
    }
}
