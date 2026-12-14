//! The shell script that starts `odp-edge-b-migrate` on the stock firmware.
//!
//! The stock busybox fetches the program from the installer's TFTP server,
//! checks the program's SHA-256, and starts the program in the background
//! with its log in [`DIR`].  When the program does not arrive whole, the
//! script asks the TFTP server for [`NO_TOOL`]; when the program exits, for
//! [`EXITED`] and the exit status.  The installer learns both from the
//! names asked for.
//!
//! A job that the stock shell puts in the background with `&` dies at
//! once when obiapp runs the script, so `start-stop-daemon -b` starts the
//! program.  The pid file that `-p` names does not exist, so
//! `start-stop-daemon` starts the program although `/bin/sh` already runs.

use std::fmt;
use std::net::SocketAddr;

use crate::protocol::{NO_TOOL, TOOL};

/// Where the program and its log go on the phone.
pub const DIR: &str = "/tmp/odp-edge-b-migrate";
/// Followed by the program's exit status.
pub const EXITED: &str = "exited-";

/// What the program migrates with: its arguments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Migrate {
    /// The installer's URL for the visit's directory, ending in `/`.
    pub installer: String,
    /// The model the installer expects, such as `B10`.
    pub model: String,
    pub loader_sha256: [u8; 32],
    pub recovery_sha256: [u8; 32],
    /// Go on when the phone's model is not [`Migrate::model`], or unknown.
    pub force: bool,
    /// The run after the flip's phase 1 wrote the loader's front copy.
    pub after_spare: bool,
}

impl Migrate {
    pub fn args(&self) -> Vec<String> {
        let mut args = vec![
            "--installer".into(),
            self.installer.clone(),
            "--model".into(),
            self.model.clone(),
            "--loader-sha256".into(),
            hex::encode(self.loader_sha256),
            "--recovery-sha256".into(),
            hex::encode(self.recovery_sha256),
        ];
        if self.force {
            args.push("--force".into());
        }
        if self.after_spare {
            args.push("--after-spare".into());
        }
        args
    }
}

pub struct Payload<'a> {
    /// The installer's TFTP server, as the phone reaches it.
    pub tftp: SocketAddr,
    /// The visit's directory on the installer's servers, without slashes
    /// at either end.
    pub dir: &'a str,
    pub tool_sha256: [u8; 32],
    pub migrate: &'a Migrate,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unsafe(pub String);

impl fmt::Display for Unsafe {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} cannot go into the script unquoted", self.0)
    }
}

impl std::error::Error for Unsafe {}

/// Every word of the script goes in unquoted, so a word holds only these.
fn safe(word: &str) -> Result<&str, Unsafe> {
    let ok = |c: char| c.is_ascii_alphanumeric() || "-._~:/".contains(c);
    match !word.is_empty() && word.chars().all(ok) {
        true => Ok(word),
        false => Err(Unsafe(word.into())),
    }
}

pub fn payload(p: &Payload<'_>) -> Result<String, Unsafe> {
    let dir = safe(p.dir)?;
    let args = p
        .migrate
        .args()
        .iter()
        .map(|a| safe(a).map(str::to_owned))
        .collect::<Result<Vec<_>, _>>()?
        .join(" ");
    let (host, port) = (p.tftp.ip(), p.tftp.port());
    let sha = hex::encode(p.tool_sha256);
    Ok(format!(
        "PATH=/sbin:/bin:/usr/sbin:/usr/bin
export PATH
t() {{ tftp -g -l \"$1\" -r {dir}/\"$2\" {host} {port}; }}
rm -rf {DIR}
mkdir -p {DIR} && cd {DIR} && t {TOOL} {TOOL} && echo '{sha}  {TOOL}' | sha256sum -c -s \
&& chmod 700 {TOOL} || {{ t /dev/null {NO_TOOL}; exit 1; }}
start-stop-daemon -S -b -p {DIR}/pid -x /bin/sh -- -c \
'cd {DIR} && ./{TOOL} {args} >log 2>&1; tftp -g -l /dev/null -r {dir}/{EXITED}$? {host} {port}'
"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_words_that_need_quotes() {
        let migrate = Migrate {
            installer: "http://192.0.2.1:8080/abc/".into(),
            model: "B10".into(),
            loader_sha256: [1; 32],
            recovery_sha256: [2; 32],
            force: false,
            after_spare: false,
        };
        let p = |dir, migrate| Payload {
            tftp: "192.0.2.1:6969".parse().unwrap(),
            dir,
            tool_sha256: [3; 32],
            migrate,
        };
        assert!(payload(&p("abc", &migrate)).is_ok());
        for dir in ["", "a b", "a;b", "$x"] {
            assert_eq!(payload(&p(dir, &migrate)), Err(Unsafe(dir.into())));
        }
        let quote = Migrate {
            model: "B10'".into(),
            ..migrate.clone()
        };
        assert_eq!(payload(&p("abc", &quote)), Err(Unsafe("B10'".into())));
    }
}
