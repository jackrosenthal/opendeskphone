//! What `odp-edge-b-migrate` and the installer exchange over HTTP.
//!
//! The installer serves a visit's files from one directory.  The program
//! fetches [`LOADER`] and [`RECOVERY`] from it, uploads each backup with a
//! `PUT` to [`BACKUP`]`<name>`, which the installer answers with the
//! SHA-256 of what it stored, in hex, and reports with a `POST` of a
//! [`Status`] to [`STATUS`].  The installer answers a status with 200 to
//! let the program go on, and with any other code to stop it before its
//! next step.

use std::fmt;
use std::str::FromStr;

/// The program, in the visit's directory and on the phone.
pub const TOOL: &str = "odp-edge-b-migrate";
/// edge-b-boot0's image.
pub const LOADER: &str = "loader.bin";
/// The recovery system's uImage for the phone's model.
pub const RECOVERY: &str = "recovery.uimage";
pub const STATUS: &str = "status";
pub const BACKUP: &str = "backup/";
/// What the script asks for when the program does not arrive whole.
pub const NO_TOOL: &str = "no-tool";

/// The program's steps, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// The model, the boot code, the layout, and the inputs.
    Check,
    /// Every partition but swap, the boot ROM, and the vendor's CSS
    /// firmware, to the installer.
    Backup,
    /// Stock's swap cut to end below the partitions Open Desk Phone adds.
    Swap,
    /// Those partitions erased and read back.
    Test,
    Recovery,
    Bootenv,
    /// The two block 0 images in stock's `/boot`.
    Stage,
    /// The flip's variables in stock U-Boot's environment.
    Arm,
}

impl Step {
    pub const ALL: [Step; 8] = [
        Step::Check,
        Step::Backup,
        Step::Swap,
        Step::Test,
        Step::Recovery,
        Step::Bootenv,
        Step::Stage,
        Step::Arm,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Step::Check => "check",
            Step::Backup => "backup",
            Step::Swap => "swap",
            Step::Test => "test",
            Step::Recovery => "recovery",
            Step::Bootenv => "bootenv",
            Step::Stage => "stage",
            Step::Arm => "arm",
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
    /// The flip is armed.  The program restarts the phone once the
    /// installer has answered.
    Armed,
}

/// The status line: `<step> run <permille or -> <text>`,
/// `<step> fail <why>`, or `arm done`.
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
            Status::Armed => f.write_str("arm done"),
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
            (Some("done"), "") if step == Step::Arm => Ok(Status::Armed),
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
                    text: "rootfs".into(),
                },
                "backup run 250 rootfs",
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
                    step: Step::Test,
                    why: "kernel_a has 5 bad blocks".into(),
                },
                "test fail kernel_a has 5 bad blocks",
            ),
            (Status::Armed, "arm done"),
        ] {
            assert_eq!(status.to_string(), line);
            assert_eq!(line.parse::<Status>(), Ok(status));
        }
        assert_eq!(
            Status::Failed {
                step: Step::Arm,
                why: "two\nlines".into()
            }
            .to_string(),
            "arm fail two lines"
        );
        for bad in ["", "nope run - x", "check", "check run x y", "check done"] {
            assert!(bad.parse::<Status>().is_err(), "{bad:?}");
        }
    }
}
