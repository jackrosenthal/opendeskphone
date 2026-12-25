//! The device's commands: its settings, provisioning, and log level.  dphone answers [`ConfigCommand`] as `dphone config`, parsed by
//! clap (the `clap` feature); odp-smol's console takes a line of
//! [`Command`] from [`parse_line`].  Both run them with [`run_config`] or
//! [`run`], which write to an [`Output`].

#![cfg_attr(not(feature = "clap"), no_std)]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use core::fmt::{self, Write as _};

use dpma_proto::config::{Config, Fields as _};
use log::LevelFilter;

/// Where a command's text goes.  Each call is whole lines.
pub trait Output {
    fn out(&mut self, text: fmt::Arguments<'_>);
    /// What went wrong: standard error, where the device has one.
    fn err(&mut self, text: fmt::Arguments<'_>);
}

/// Both streams in one.
impl Output for String {
    fn out(&mut self, text: fmt::Arguments<'_>) {
        let _ = self.write_fmt(text);
    }
    fn err(&mut self, text: fmt::Arguments<'_>) {
        let _ = self.write_fmt(text);
    }
}

/// The device's settings.
#[allow(async_fn_in_trait)]
pub trait Settings {
    /// Calls `f` with the configuration in effect.
    fn effective<T>(&self, f: impl FnOnce(&Config) -> T) -> T;
    /// Sets a setting on the device and applies it, or with `None` drops
    /// what the device sets, so the provisioned or default value applies.
    /// The error names the path.
    async fn change(&self, path: &str, value: Option<&str>) -> Result<(), String>;
    /// Starts fetching the provisioned configuration again.
    async fn provision(&self) -> Result<(), String>;
}

/// The commands on the settings.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "clap", derive(clap::Subcommand))]
pub enum ConfigCommand {
    /// Print the value in effect of one setting, by its dotted path (e.g.,
    /// audio.ringer_volume)
    Get { path: String },
    /// List the settings in effect as PATH=VALUE (secrets are masked)
    List {
        /// Only the settings whose path starts with this (e.g., network.)
        prefix: Option<String>,
    },
    /// Set a setting on the device and apply it
    Set {
        path: String,
        #[cfg_attr(feature = "clap", arg(allow_hyphen_values = true))]
        value: String,
    },
    /// Drop a setting made on the device, so the provisioned or default
    /// value applies
    Unset { path: String },
    /// Fetch the DPMA configuration again
    Provision,
}

/// Every command, as the console takes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Config(ConfigCommand),
    /// Shows the log level, or changes it until reboot.
    Log {
        level: Option<LevelFilter>,
    },
}

/// The console's help for [`Command`].
pub const HELP: &str = "\
get <path>           one setting in effect
list [prefix]        the settings in effect; secrets are masked
set <path> <value>   set a setting; the value is the rest of the line
unset <path>         drop a setting, so the provisioned or default
                     value applies
provision            fetch the DPMA configuration again
log [level]          show or change the log level until reboot:
                     off, error, warn, info, debug, or trace
";

/// The first word of `s`, and the rest without leading spaces.  Words
/// end at a space only: the console takes printable ASCII, and a Unicode
/// search costs the golden image room.
fn word(s: &str) -> (&str, &str) {
    match s.trim_start().split_once(' ') {
        Some((w, rest)) => (w, rest.trim_start()),
        None => (s.trim_start(), ""),
    }
}

/// Parses a console line.  The words are dphone's, without shell quoting:
/// `set`'s value is the rest of the line.  The error is a line to show.
pub fn parse_line(line: &str) -> Result<Command, String> {
    let line = line.trim();
    let (cmd, rest) = word(line);
    let (arg, more) = word(rest);
    let config = |c| Ok(Command::Config(c));
    match (cmd, arg, more) {
        ("get", path, "") if !path.is_empty() => config(ConfigCommand::Get { path: path.into() }),
        ("list", prefix, "") => config(ConfigCommand::List {
            prefix: Some(prefix).filter(|p| !p.is_empty()).map(Into::into),
        }),
        ("set", path, value) if !value.is_empty() => config(ConfigCommand::Set {
            path: path.into(),
            value: value.into(),
        }),
        ("unset", path, "") if !path.is_empty() => {
            config(ConfigCommand::Unset { path: path.into() })
        }
        ("provision", "", "") => config(ConfigCommand::Provision),
        ("log", "", "") => Ok(Command::Log { level: None }),
        ("log", level, "") => level
            .parse()
            .map(|l| Command::Log { level: Some(l) })
            .map_err(|_| "levels: off, error, warn, info, debug, trace".into()),
        _ => Err(format!("{line}: unknown command or arguments; try help")),
    }
}

/// Whether a setting is a secret, which a list does not show.
fn secret(path: &str) -> bool {
    let leaf = &path[path.bytes().rposition(|b| b == b'.').map_or(0, |i| i + 1)..];
    [
        "password",
        "passcode",
        "passphrase",
        "secret",
        "credentials",
    ]
    .iter()
    .any(|w| leaf.contains(w))
}

fn report(out: &mut impl Output, r: Result<(), String>) -> bool {
    match r {
        Ok(()) => true,
        Err(e) => {
            out.err(format_args!("{e}\n"));
            false
        }
    }
}

/// Runs a settings command; false when it failed.
pub async fn run_config(dev: &impl Settings, cmd: &ConfigCommand, out: &mut impl Output) -> bool {
    match cmd {
        ConfigCommand::Get { path } => match dev.effective(|c| c.get_path(path)) {
            Ok(Some(v)) => {
                out.out(format_args!("{v}\n"));
                true
            }
            Ok(None) => report(out, Err(format!("{path}: not set"))),
            Err(e) => report(out, Err(format!("{path}: {e}"))),
        },
        ConfigCommand::List { prefix } => {
            let prefix = prefix.as_deref().unwrap_or("");
            for (path, value) in dev.effective(|c| c.settings()) {
                if !path.starts_with(prefix) {
                    continue;
                }
                let shown = if secret(&path) { "********" } else { &value };
                out.out(format_args!("{path}={shown}\n"));
            }
            true
        }
        ConfigCommand::Set { path, value } => report(out, dev.change(path, Some(value)).await),
        ConfigCommand::Unset { path } => report(out, dev.change(path, None).await),
        ConfigCommand::Provision => {
            let r = dev.provision().await;
            if r.is_ok() {
                out.out(format_args!("provisioning\n"));
            }
            report(out, r)
        }
    }
}

/// Runs a command; false when it failed.
pub async fn run(dev: &impl Settings, cmd: &Command, out: &mut impl Output) -> bool {
    match cmd {
        Command::Config(c) => run_config(dev, c, out).await,
        Command::Log { level: None } => {
            out.out(format_args!("{}\n", log::max_level()));
            true
        }
        Command::Log { level: Some(l) } => {
            log::set_max_level(*l);
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::cell::RefCell;
    use embassy_futures::block_on;

    #[derive(Default)]
    struct Mock(RefCell<Config>);

    impl Settings for Mock {
        fn effective<T>(&self, f: impl FnOnce(&Config) -> T) -> T {
            f(&self.0.borrow())
        }
        async fn change(&self, path: &str, value: Option<&str>) -> Result<(), String> {
            let mut c = self.0.borrow_mut();
            let r = match value {
                Some(v) => c.set_path(path, v),
                None => c.clear_path(path),
            };
            r.map_err(|e| format!("{path}: {e}"))
        }
        async fn provision(&self) -> Result<(), String> {
            Err("DPMA is off.".into())
        }
    }

    fn text(m: &Mock, line: &str) -> (bool, String) {
        let mut out = String::new();
        let ok = match parse_line(line) {
            Ok(cmd) => block_on(run(m, &cmd, &mut out)),
            Err(e) => {
                out = e;
                false
            }
        };
        (ok, out)
    }

    #[test]
    fn settings() {
        let m = Mock::default();
        assert_eq!(
            text(&m, "set accounts.1.display  Front  desk "),
            (true, "".into())
        );
        assert_eq!(text(&m, "get accounts.1.display").1, "Front  desk\n");
        m.0.borrow_mut()
            .set_path("accounts.1.password", "hunter2")
            .unwrap();
        let (_, list) = text(&m, "list accounts.1.");
        assert!(list.contains("accounts.1.display=Front  desk\n"), "{list}");
        assert!(list.contains("accounts.1.password=********\n"), "{list}");
        assert_eq!(text(&m, "list network.").1, "");
        let (ok, e) = text(&m, "set nonsense 1");
        assert!(!ok && e.starts_with("nonsense:"), "{e}");
        assert_eq!(text(&m, "unset accounts.1.display"), (true, "".into()));
        assert_eq!(
            text(&m, "get accounts.1.display"),
            (false, "accounts.1.display: not set\n".into())
        );
    }

    #[test]
    fn commands() {
        let m = Mock::default();
        assert_eq!(text(&m, "provision"), (false, "DPMA is off.\n".into()));
        for bad in ["set path", "get", "get a b", "nope"] {
            assert!(text(&m, bad).1.contains("unknown command"), "{bad}");
        }
        assert!(text(&m, "log loud").1.starts_with("levels:"));
        assert_eq!(
            parse_line("log debug"),
            Ok(Command::Log {
                level: Some(LevelFilter::Debug)
            })
        );
    }

    /// dphone's parse of a command line is the console's.
    #[cfg(feature = "clap")]
    #[test]
    fn clap_agrees() {
        use clap::Parser;
        #[derive(Parser)]
        struct Cli {
            #[command(subcommand)]
            c: ConfigCommand,
        }
        for words in [
            &["get", "a.b"][..],
            &["list"],
            &["list", "a."],
            &["set", "a.b", "-1"],
            &["unset", "a.b"],
            &["provision"],
        ] {
            let clap = Cli::try_parse_from(core::iter::once("config").chain(words.iter().copied()))
                .unwrap()
                .c;
            assert_eq!(parse_line(&words.join(" ")), Ok(Command::Config(clap)));
        }
    }
}
