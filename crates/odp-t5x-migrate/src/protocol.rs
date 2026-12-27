//! What `odp-t5x-migrate` and the installer exchange
//! ([Interface](crate#interface)).

use std::fmt;
use std::str::FromStr;

/// The config that the phone's auto provisioning fetches from the
/// installer, whose `openvpn.url` carries the command that starts the
/// script.
pub const CONFIG: &str = "odp-installer.cfg";
/// The program, which the phone fetches by TFTP, and the block of the `.rom`
/// that holds it.
pub const TOOL: &str = "odp-t5x-migrate";
/// The phone asks the TFTP server for this when the program did not arrive
/// whole; the installer learns so from the name.
pub const NO_PROGRAM: &str = "no-program";
/// Followed by the program's exit status, as the script asks the TFTP
/// server for it.
pub const EXITED: &str = "exited-";
/// The loader's image for the partition `uboot`: in the visit's directory,
/// and the block of the `.rom` that holds it.
pub const LOADER: &str = "t5x-boot0.img";
/// The `.rom`, as the installer serves it.
pub const ROM: &str = "firmware.rom";
pub const STATUS: &str = "status";
pub const BACKUP: &str = "backup/";

/// The program's steps, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// The kernel command line, the model, the partition `uboot`, and the
    /// loader's image, read only.
    Check,
    /// The partition `uboot`, to the installer.
    Backup,
    /// The loader in front of stock's U-Boot in the partition `uboot`.
    Loader,
    /// The `.rom` into the bank that stock does not run from.
    Firmware,
    /// The phone, through the keypad's watchdog.
    Restart,
}

impl Step {
    pub const ALL: [Step; 5] = [
        Step::Check,
        Step::Backup,
        Step::Loader,
        Step::Firmware,
        Step::Restart,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Step::Check => "check",
            Step::Backup => "backup",
            Step::Loader => "loader",
            Step::Firmware => "firmware",
            Step::Restart => "restart",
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
    /// The flash is ready, and the program restarts the phone once the
    /// installer answers 200.
    Ready,
}

/// The status line: `<step> run <permille or -> <text>`,
/// `<step> fail <why>`, or `restart done`.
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
            Status::Ready => write!(f, "{} done", Step::Restart.name()),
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
            (Some("done"), "") if step == Step::Restart => Ok(Status::Ready),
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
                    step: Step::Firmware,
                    done: Some(0.25),
                    text: "3.5.0".into(),
                },
                "firmware run 250 3.5.0",
            ),
            (
                Status::Running {
                    step: Step::Loader,
                    done: None,
                    text: String::new(),
                },
                "loader run - ",
            ),
            (
                Status::Failed {
                    step: Step::Backup,
                    why: "mtd1-uboot.oob: the installer answered 500".into(),
                },
                "backup fail mtd1-uboot.oob: the installer answered 500",
            ),
            (Status::Ready, "restart done"),
        ] {
            assert_eq!(status.to_string(), line);
            assert_eq!(line.parse::<Status>(), Ok(status));
        }
        for bad in ["", "nope run - x", "check", "check run x y", "check done"] {
            assert!(bad.parse::<Status>().is_err(), "{bad:?}");
        }
    }
}
