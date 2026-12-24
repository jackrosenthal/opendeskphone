//! U-Boot's environment in the `userenv` partition, which selects the bank
//! and holds the phone's TLS key, and the trial of a bank in it.

use std::fmt;

use crate::block::{BANK, ENV_LEN, Form, TRIAL, decode, encode, mode, trial};
use crate::{Bank, CRC32, Error};

/// Set by U-Boot after a recovery: the next start of stock then reformats
/// the partition `cfg`.
const BOOTMODE: &str = "BOOTMODE";
/// What the factory wrote, and what U-Boot's defaults lack.  Other missing
/// variables do not tell a reset, since stock deletes some.
const FACTORY: &[&str] = &["clientkey", "phoneoem", "phonesid"];

#[derive(Clone, Default, PartialEq, Eq)]
pub struct UserEnv {
    /// In order.
    vars: Vec<(Vec<u8>, Vec<u8>)>,
    form: Form,
}

/// The names alone: a value may be a secret.
impl fmt::Debug for UserEnv {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(self.vars.iter().map(|(k, _)| String::from_utf8_lossy(k)))
            .finish()
    }
}

impl UserEnv {
    /// Parses the first [`ENV_LEN`] bytes of `block`, in either [`Form`].
    pub fn parse(block: &[u8]) -> Result<UserEnv, Error> {
        let mut block = *block
            .first_chunk::<ENV_LEN>()
            .ok_or_else(|| Error::Invalid(format!("userenv has only {} bytes", block.len())))?;
        let form = decode(&mut block).ok_or(Error::Crc)?;
        Ok(UserEnv {
            form,
            ..UserEnv::from_vars(&block[4..])
        })
    }

    /// Parses the variables as they are in a block, after the CRC.
    pub fn from_vars(data: &[u8]) -> UserEnv {
        let vars = data
            .split(|&b| b == 0)
            .take_while(|v| !v.is_empty())
            .filter_map(|v| {
                let eq = v.iter().position(|&b| b == b'=')?;
                Some((v[..eq].into(), v[eq + 1..].into()))
            });
        UserEnv {
            vars: vars.collect(),
            form: Form::Plain,
        }
    }

    /// In the form that was parsed.  Variables that do not fit are an error.
    pub fn to_block(&self) -> Result<[u8; ENV_LEN], Error> {
        let mut data = Vec::with_capacity(ENV_LEN);
        for (name, value) in &self.vars {
            data.extend_from_slice(name);
            data.push(b'=');
            data.extend_from_slice(value);
            data.push(0);
        }
        // An empty variable ends the list.
        if data.len() + 1 > ENV_LEN - 4 {
            return Err(Error::Invalid("the variables do not fit in userenv".into()));
        }
        data.resize(ENV_LEN - 4, 0);
        let mut block = [0; ENV_LEN];
        block[..4].copy_from_slice(&CRC32.checksum(&data).to_le_bytes());
        block[4..].copy_from_slice(&data);
        encode(&mut block, self.form);
        Ok(block)
    }

    pub fn is_empty(&self) -> bool {
        self.vars.is_empty()
    }

    pub fn form(&self) -> Form {
        self.form
    }

    /// `None` when `name` is missing or is not UTF-8.
    pub fn get(&self, name: &str) -> Option<&str> {
        let (_, value) = self.vars.iter().find(|(k, _)| k == name.as_bytes())?;
        std::str::from_utf8(value).ok()
    }

    /// Sets `name` in its place, or at the end when missing; `None` removes
    /// `name`.
    pub fn set(&mut self, name: &str, value: Option<&str>) {
        let at = self.vars.iter().position(|(k, _)| k == name.as_bytes());
        match (at, value) {
            (Some(i), Some(v)) => self.vars[i].1 = v.into(),
            (Some(i), None) => drop(self.vars.remove(i)),
            (None, Some(v)) => self.vars.push((name.into(), v.into())),
            (None, None) => {}
        }
    }

    pub fn trial(&self) -> Trial {
        let is = |bank, started| self.get(TRIAL) == Some(trial(bank, started));
        [Bank::One, Bank::Two]
            .into_iter()
            .find_map(|bank| {
                (is(bank, false).then_some(Trial::Pending(bank)))
                    .or(is(bank, true).then_some(Trial::Tried(bank)))
            })
            .unwrap_or(Trial::None)
    }
}

/// The trial of a bank.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trial {
    None,
    /// Selected, and not started yet.
    Pending(Bank),
    /// Started once, after which U-Boot starts the other bank.
    Tried(Bank),
}

/// Makes U-Boot start `bank`, once if `on_trial`.
pub fn select(env: &mut UserEnv, bank: Bank, on_trial: bool) {
    env.set(BANK, Some(mode(bank)));
    env.set(TRIAL, on_trial.then_some(trial(bank, false)));
}

/// The trial of `bank` as the entry stub starts one.
fn start(env: &mut UserEnv, bank: Bank) {
    env.set(BANK, Some(mode(bank.other())));
    env.set(TRIAL, Some(trial(bank, true)));
}

/// Whether the system in `running` still has to [`confirm`] a trial.
pub fn on_trial(env: &UserEnv, running: Bank) -> bool {
    matches!(env.trial(), Trial::Pending(bank) | Trial::Tried(bank) if bank == running)
}

/// The environment that the early stage writes before mounting the root file
/// system of `running`, which starts a trial that the entry stub could not
/// start; `None` for no write.
pub fn early_step(env: &UserEnv, running: Bank) -> Option<UserEnv> {
    let mut next = env.clone();
    (env.trial() == Trial::Pending(running)).then(|| {
        start(&mut next, running);
        next
    })
}

/// The environment without the variable that makes stock reformat the
/// partition `cfg`; `None` for no write.
pub fn clear_bootmode(env: &UserEnv) -> Option<UserEnv> {
    let mut next = env.clone();
    next.set(BOOTMODE, None);
    (next != *env).then_some(next)
}

/// The environment that a healthy system in `running` writes, which ends a
/// trial of `running`, or forgets a failed one of the other bank; `None`
/// for no write.
pub fn confirm(env: &UserEnv, running: Bank) -> Option<UserEnv> {
    let mut next = env.clone();
    if on_trial(env, running) {
        select(&mut next, running, false);
    } else if let Trial::Tried(_) = env.trial() {
        next.set(TRIAL, None);
    } else {
        return None;
    }
    Some(next)
}

/// The environment to write when U-Boot has replaced a corrupt one with
/// defaults, so that variables from the factory are in `backup` and not in
/// `current`, or when `current` is `None`, i.e., does not parse.  `None` for
/// no write.
///
/// The result is `backup` with `running` selected.  If `backup` has a trial,
/// the loss came before a confirmation, so the result has that trial as
/// started, whichever bank runs: U-Boot starts [`Bank::One`] after a loss,
/// which may be the bank on trial.  A trial in `current` goes first, and so
/// does the form of `current`.
pub fn restore(current: Option<&UserEnv>, backup: &UserEnv, running: Bank) -> Option<UserEnv> {
    let lost = |env: &UserEnv| {
        let has = |env: &UserEnv, name: &str| env.vars.iter().any(|(k, _)| k == name.as_bytes());
        FACTORY.iter().any(|n| has(backup, n) && !has(env, n))
    };
    if current.is_some_and(|env| !lost(env)) {
        return None;
    }
    let mut next = backup.clone();
    match backup.trial() {
        Trial::Pending(bank) | Trial::Tried(bank) => start(&mut next, bank),
        Trial::None => select(&mut next, running, false),
    }
    next.set(BOOTMODE, None);
    if let Some(env) = current {
        next.form = env.form;
    }
    if let Some(env) = current.filter(|env| env.trial() != Trial::None) {
        next.set(BANK, env.get(BANK));
        next.set(TRIAL, env.get(TRIAL));
    }
    Some(next)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::block::start_trial;

    fn env(vars: &[(&str, &str)]) -> UserEnv {
        UserEnv {
            vars: vars
                .iter()
                .map(|(k, v)| (k.as_bytes().into(), v.as_bytes().into()))
                .collect(),
            form: Form::Plain,
        }
    }

    fn state(e: &UserEnv) -> (Option<&str>, Option<&str>) {
        (e.get(BANK), e.get(TRIAL))
    }

    const PHONE: &[(&str, &str)] = &[
        ("ipaddr", "192.0.2.1"),
        ("fwup_sys_mode", "0"),
        ("clientkey", "a=b\nc"),
        ("other", ""),
    ];

    #[test]
    fn block() {
        let mut data = b"ipaddr=192.0.2.1\0fwup_sys_mode=0\0clientkey=a=b\nc\0other=\0".to_vec();
        data.push(0);
        data.resize(ENV_LEN - 4, 0);
        let mut block = CRC32.checksum(&data).to_le_bytes().to_vec();
        block.extend(data);

        // The partition goes on after the environment.
        let e = UserEnv::parse(&[&block[..], &[0xff; 64]].concat()).unwrap();
        assert_eq!(e, env(PHONE));
        assert_eq!(e.to_block().unwrap()[..], block);

        block[9] ^= 1;
        assert!(matches!(UserEnv::parse(&block), Err(Error::Crc)));
        assert!(matches!(
            UserEnv::parse(&block[1..]),
            Err(Error::Invalid(_))
        ));
    }

    #[test]
    fn encrypted_block() {
        // U-Boot 2.6.10.36 writes these defaults, with this checksum.
        let defaults = [
            ("ipaddr", "192.168.0.100"),
            ("serverip", "192.168.0.23"),
            ("gatewayip", "192.168.0.1"),
            ("netmask", "255.255.0.0"),
            ("hostname", "RK3308"),
            ("NeedSync", "1"),
            ("fwup_sys_mode", "0"),
        ];
        let mut block = env(&defaults).to_block().unwrap();
        encode(&mut block, Form::Encrypted);
        assert_eq!(CRC32.checksum(&block), 0x2843_eb8e);

        let mut e = UserEnv::parse(&block).unwrap();
        assert_eq!(e.form(), Form::Encrypted);
        assert_eq!(e.to_block().unwrap(), block);
        e.form = Form::Plain;
        assert_eq!(e, env(&defaults));

        block[100] ^= 1;
        assert!(matches!(UserEnv::parse(&block), Err(Error::Crc)));
    }

    #[test]
    fn block_size() {
        let mut e = env(&[]);
        // The CRC, the name, "=", and two NULs.
        let most = ENV_LEN - 4 - 1 - 1 - 2;
        e.set("x", Some(&"y".repeat(most)));
        assert_eq!(UserEnv::parse(&e.to_block().unwrap()).unwrap(), e);
        e.set("x", Some(&"y".repeat(most + 1)));
        assert!(e.to_block().is_err());
    }

    #[test]
    fn set_keeps_the_order() {
        let mut e = env(PHONE);
        e.set("ipaddr", Some("192.0.2.2"));
        e.set("clientkey", None);
        e.set("new", Some("1"));
        assert_eq!(
            e,
            env(&[
                ("ipaddr", "192.0.2.2"),
                ("fwup_sys_mode", "0"),
                ("other", ""),
                ("new", "1"),
            ])
        );
    }

    #[test]
    fn a_trial_runs_once_unless_confirmed() {
        for (new, mode, old_mode, slot) in
            [(Bank::One, "0", "1", "a:0"), (Bank::Two, "1", "0", "b:0")]
        {
            let mut e = env(PHONE);
            select(&mut e, new, true);
            assert_eq!(state(&e), (Some(mode), Some(slot)));
            assert_eq!(e.trial(), Trial::Pending(new));
            // The system that installed the update, before the restart.
            assert_eq!(confirm(&e, new.other()), None);

            let tried = early_step(&e, new).unwrap();
            assert_eq!(tried.get(BANK), Some(old_mode));
            assert_eq!(tried.trial(), Trial::Tried(new));
            let mut block = e.to_block().unwrap();
            assert!(start_trial(&mut block));
            assert_eq!(UserEnv::parse(&block).unwrap(), tried);

            let confirmed = confirm(&tried, new).unwrap();
            assert_eq!(state(&confirmed), (Some(mode), None));
            assert_eq!(early_step(&confirmed, new), None);
            assert_eq!(confirm(&confirmed, new), None);

            // Back in the old bank, which can still tell that the trial
            // failed until it confirms.
            assert_eq!(early_step(&tried, new.other()), None);
            let forgotten = confirm(&tried, new.other()).unwrap();
            assert_eq!(state(&forgotten), (Some(old_mode), None));
        }
    }

    #[test]
    fn the_stub_starts_only_a_pending_trial_of_the_selected_bank() {
        for (mode, trial) in [
            ("1", None),
            ("0", Some("b:0")),
            ("0", Some("b:1")),
            ("1", Some("b:1")),
            ("1", Some("b:00")),
            ("1", Some("b")),
        ] {
            let mut e = env(PHONE);
            e.set("not_odp_trial", Some("b:0"));
            e.set(BANK, Some(mode));
            e.set(TRIAL, trial);
            let before = e.to_block().unwrap();
            let mut block = before;
            assert!(!start_trial(&mut block), "{mode} {trial:?}");
            assert_eq!(block, before);
        }
    }

    #[test]
    fn confirms_a_trial_that_the_early_stage_could_not_write() {
        let mut e = env(PHONE);
        select(&mut e, Bank::Two, true);
        let confirmed = confirm(&e, Bank::Two).unwrap();
        assert_eq!(state(&confirmed), (Some("1"), None));
    }

    #[test]
    fn bootmode_is_deleted() {
        let mut e = env(PHONE);
        e.set(BOOTMODE, Some("resumemode"));
        assert_eq!(clear_bootmode(&e), Some(env(PHONE)));
        assert_eq!(clear_bootmode(&env(PHONE)), None);
    }

    #[test]
    fn restores_what_a_reset_lost() {
        let mut backup = env(PHONE);
        backup.set(BOOTMODE, Some("resumemode"));
        let defaults = env(&[("ipaddr", "192.0.2.9"), ("fwup_sys_mode", "0")]);

        for current in [None, Some(&defaults)] {
            for (running, mode) in [(Bank::One, "0"), (Bank::Two, "1")] {
                let mut want = env(PHONE);
                want.set(BANK, Some(mode));
                assert_eq!(restore(current, &backup, running), Some(want));
            }
        }

        // Stock deletes variables of its own.
        let mut current = env(PHONE);
        current.set("other", None);
        assert_eq!(restore(Some(&current), &backup, Bank::One), None);
        // The backup has nothing more to give.
        assert_eq!(restore(Some(&defaults), &defaults, Bank::One), None);
    }

    #[test]
    fn restores_a_loss_during_an_update() {
        for (new, old_mode) in [(Bank::One, "1"), (Bank::Two, "0")] {
            let mut backup = env(PHONE);
            select(&mut backup, new, true);
            for running in [Bank::One, Bank::Two] {
                let restored = restore(None, &backup, running).unwrap();
                assert_eq!(restored.get(BANK), Some(old_mode));
                assert_eq!(restored.trial(), Trial::Tried(new));
                assert_eq!(on_trial(&restored, running), running == new);
            }
        }
    }

    #[test]
    fn restoring_keeps_a_trial() {
        let mut current = env(&[]);
        select(&mut current, Bank::Two, true);
        let current = early_step(&current, Bank::Two).unwrap();
        let restored = restore(Some(&current), &env(PHONE), Bank::Two).unwrap();
        assert_eq!(state(&restored), state(&current));
        assert_eq!(restored.get("clientkey"), Some("a=b\nc"));
    }
}
