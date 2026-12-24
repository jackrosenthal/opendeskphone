//! What the loader boots, decided from the environment.
//!
//! Keys:
//!
//! - `odp_slot`: the slot to boot, `a` or `b`.
//! - `odp_a`, `odp_b`: each slot's version; empty marks the slot invalid.
//! - `upgrade_available`: `1` when `odp_slot` is on trial.
//! - `bootcount`: trial boots so far, in decimal.
//! - `bootlimit`: trial boots allowed, in decimal.
//! - `odp_rollback`: the slot the loader abandoned, `a` or `b`.
//! - `odp_recovery`: `1` to boot recovery once.
//! - `odp_stock`: with `odp_recovery`, the stock firmware file for a return
//!   to stock ([`crate::staged`]).  Without `odp_recovery`, a request that a
//!   power cut stopped, which recovery ignores.
//! - `odp_standalone`: `kernel_a` or `kernel_b` to run the standalone
//!   program in that partition once, before the rules below
//!   ([`standalone`]).
//! - `odp_args`: appended to the kernel command line by the loader, and
//!   ignored here.
//!
//! [`decide`] applies these rules in order:
//!
//! 0. With no environment, start from `odp_slot=a`, `odp_a=unknown`,
//!    `odp_b=unknown`, `upgrade_available=1`, and `bootcount=0`, and go to
//!    rule 2.
//! 1. With `odp_recovery=1`, remove `odp_recovery` and boot recovery.
//! 2. The slot is B when `odp_slot` is `b`, and A otherwise.  With
//!    `upgrade_available=1`, add 1 to `bootcount` (absent or unparseable
//!    counts as 0).  When `bootcount` then exceeds `bootlimit` (3 when
//!    absent or unparseable; 0 means no limit), roll back: set `odp_slot` to
//!    the other slot, `upgrade_available=0`, `bootcount=0`, and
//!    `odp_rollback` to the failed slot, and continue with the other slot,
//!    not on trial.  Otherwise this boot is a trial.
//! 3. The candidates are the slot, then the other slot unless `odp_rollback`
//!    names the other slot.  A candidate is bootable when its `odp_a` or
//!    `odp_b` is non-empty and its image passes the check; an empty key
//!    skips the check.
//!    - First candidate bootable: boot the first candidate, on trial or not
//!      as rule 2 decided.
//!    - Second candidate bootable: set `odp_slot` to the second candidate,
//!      `odp_rollback` to the first, `upgrade_available=1`, and
//!      `bootcount=1`, and boot the second candidate on trial.
//!    - Neither: boot recovery.
//!
//! A trial boots only after its incremented `bootcount` is saved; when the
//! save fails, [`unsaved_trial`] picks what boots instead.
//!
//! Linux changes the environment through [`invalidate`] and [`install`]
//! (the updater), [`confirm`], [`roll_back`], and [`request_recovery`].

use crate::env::{Env, Full};
use crate::staged;

const SLOT: &str = "odp_slot";
const UPGRADE: &str = "upgrade_available";
const BOOTCOUNT: &str = "bootcount";
const BOOTLIMIT: &str = "bootlimit";
const ROLLBACK: &str = "odp_rollback";
const RECOVERY: &str = "odp_recovery";
const STANDALONE: &str = "odp_standalone";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    A,
    B,
}

impl Slot {
    pub const fn other(self) -> Slot {
        match self {
            Slot::A => Slot::B,
            Slot::B => Slot::A,
        }
    }

    /// `a` or `b`, as the environment names the slot.
    pub const fn name(self) -> &'static str {
        match self {
            Slot::A => "a",
            Slot::B => "b",
        }
    }

    /// The name of the partition that holds the slot's kernel.
    pub const fn kernel_name(self) -> &'static str {
        match self {
            Slot::A => "kernel_a",
            Slot::B => "kernel_b",
        }
    }

    /// The block device of the slot's root file system: `rootfs_a` or
    /// `rootfs_b`, UBI volume 0 or 1, through ubiblock.
    pub const fn root(self) -> &'static str {
        match self {
            Slot::A => "/dev/ubiblock0_0",
            Slot::B => "/dev/ubiblock0_1",
        }
    }

    /// The key holding the slot's version.
    const fn key(self) -> &'static str {
        match self {
            Slot::A => "odp_a",
            Slot::B => "odp_b",
        }
    }

    fn parse(name: Option<&[u8]>) -> Option<Slot> {
        match name? {
            b"a" => Some(Slot::A),
            b"b" => Some(Slot::B),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Slot(Slot),
    Recovery,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Good,
    Trial,
    Recovery,
}

impl Mode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Mode::Good => "good",
            Mode::Trial => "trial",
            Mode::Recovery => "recovery",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decision {
    pub target: Target,
    pub mode: Mode,
    /// Trial boots so far, counting this one; 0 unless `mode` is Trial.
    pub bootcount: u32,
    /// The env's `odp_rollback` after the decision.
    pub rollback: Option<Slot>,
    /// The environment after the decision.
    pub env: Env,
    /// Whether `env` differs from the stored state, so the loader must save
    /// `env` before the jump.
    pub save: bool,
}

/// Decides what to boot from `env`, the stored environment (`None` when
/// neither copy is valid).  `check(slot)` loads and checks the slot's
/// kernel image; `decide` calls `check` only as the rules require, in
/// order, and stops at the first that passes.
pub fn decide(env: Option<&Env>, mut check: impl FnMut(Slot) -> bool) -> Decision {
    let mut e = env.cloned().unwrap_or_else(defaults);
    if recovery_requested(&e) {
        e.remove(RECOVERY);
        return decision(env, e, Target::Recovery, Mode::Recovery, 0);
    }
    let mut slot = current(&e);
    let mut bootcount = 0;
    if e.get(UPGRADE) == Some(b"1") {
        bootcount = number(e.get(BOOTCOUNT)).unwrap_or(0).saturating_add(1);
        let limit = number(e.get(BOOTLIMIT)).unwrap_or(3);
        if limit > 0 && bootcount > limit {
            slot = roll_back(&mut e, slot);
            bootcount = 0;
        }
        set_number(&mut e, BOOTCOUNT, bootcount);
    }
    let second = slot.other();
    let mut bootable = |s: Slot, e: &Env| e.get(s.key()).is_some() && check(s);
    if bootable(slot, &e) {
        let mode = if bootcount > 0 {
            Mode::Trial
        } else {
            Mode::Good
        };
        decision(env, e, Target::Slot(slot), mode, bootcount)
    } else if Slot::parse(e.get(ROLLBACK)) != Some(second) && bootable(second, &e) {
        set(&mut e, SLOT, second.name());
        set(&mut e, ROLLBACK, slot.name());
        set(&mut e, UPGRADE, "1");
        set(&mut e, BOOTCOUNT, "1");
        decision(env, e, Target::Slot(second), Mode::Trial, 1)
    } else {
        decision(env, e, Target::Recovery, Mode::Recovery, 0)
    }
}

/// What the loader boots in place of a trial whose incremented `bootcount`
/// the loader could not save, from `stored`, the environment as stored:
/// the slot that `stored` confirms, as good, with the trial's slot as the
/// rollback; otherwise recovery.  The confirmed slot is `odp_slot`, or the
/// other slot while `odp_slot` is on trial, unless the confirmed slot's
/// `odp_a` or `odp_b` is empty, `odp_rollback` names the confirmed slot, or
/// its image fails `check`.  Nothing needs saving.
pub fn unsaved_trial(stored: Option<&Env>, mut check: impl FnMut(Slot) -> bool) -> Decision {
    let confirmed = stored.and_then(|e| {
        let slot = confirmed(e);
        let valid = e.get(slot.key()).is_some() && Slot::parse(e.get(ROLLBACK)) != Some(slot);
        (valid && check(slot)).then_some(slot)
    });
    Decision {
        target: confirmed.map_or(Target::Recovery, Target::Slot),
        mode: confirmed.map_or(Mode::Recovery, |_| Mode::Good),
        bootcount: 0,
        rollback: confirmed.map(Slot::other),
        env: stored.cloned().unwrap_or_default(),
        save: false,
    }
}

/// The slot `env` confirms: `odp_slot`, or the other slot while `odp_slot`
/// is on trial.
pub fn confirmed(env: &Env) -> Slot {
    match on_trial(env) {
        true => current(env).other(),
        false => current(env),
    }
}

/// The slot that an install from outside both slots writes: the slot other
/// than the confirmed one, or A when the confirmed slot is invalid.
pub fn spare(env: &Env) -> Slot {
    let confirmed = confirmed(env);
    match version(env, confirmed) {
        Some(_) => confirmed.other(),
        None => Slot::A,
    }
}

/// Whether `odp_slot` is on trial.
pub fn on_trial(env: &Env) -> bool {
    env.get(UPGRADE) == Some(b"1")
}

/// The slot's version; `None` marks the slot invalid.
pub fn version(env: &Env, slot: Slot) -> Option<&[u8]> {
    env.get(slot.key())
}

/// Trial boots left before the loader rolls back, while `odp_slot` is on
/// trial; `None` when no limit applies.
pub fn trial_boots_left(env: &Env) -> Option<u32> {
    let limit = number(env.get(BOOTLIMIT)).unwrap_or(3);
    let count = number(env.get(BOOTCOUNT)).unwrap_or(0);
    (limit > 0).then(|| limit.saturating_sub(count))
}

/// The updater, before it writes `slot`: marks the slot invalid, and
/// withdraws a request for a return to stock.
pub fn invalidate(env: &mut Env, slot: Slot) {
    env.remove(slot.key());
    withdraw_return(env);
}

/// The updater, once `slot` holds `version` and reads back: boots `slot`
/// on trial next.
pub fn install(env: &mut Env, slot: Slot, version: &[u8]) -> Result<(), Full> {
    let mut e = env.clone();
    e.set(slot.key(), version)?;
    e.set(SLOT, slot.name().as_bytes())?;
    e.set(UPGRADE, b"1")?;
    e.set(BOOTCOUNT, b"0")?;
    e.remove(ROLLBACK);
    *env = e;
    Ok(())
}

/// Linux, once the slot on trial is healthy: ends the trial.
pub fn confirm(env: &mut Env) {
    set(env, UPGRADE, "0");
    set(env, BOOTCOUNT, "0");
}

/// Gives up `from`: boots the other slot, not on trial, and returns the
/// other slot.
pub fn roll_back(env: &mut Env, from: Slot) -> Slot {
    set(env, ROLLBACK, from.name());
    set(env, SLOT, from.other().name());
    set(env, UPGRADE, "0");
    set(env, BOOTCOUNT, "0");
    from.other()
}

/// Linux: boots recovery once, without a return to stock.
pub fn request_recovery(env: &mut Env) -> Result<(), Full> {
    env.remove(staged::VARIABLE);
    env.set(RECOVERY, b"1")
}

/// Linux: boots recovery once, to return the phone to stock with `staged`,
/// a [`staged::Staged`] as text.
pub fn request_return(env: &mut Env, staged: &[u8]) -> Result<(), Full> {
    env.set(staged::VARIABLE, staged)?;
    env.set(RECOVERY, b"1")
}

/// Drops a request for a return to stock.
pub fn withdraw_return(env: &mut Env) {
    if env.get(staged::VARIABLE).is_some() {
        env.remove(staged::VARIABLE);
        env.remove(RECOVERY);
    }
}

pub fn recovery_requested(env: &Env) -> bool {
    env.get(RECOVERY) == Some(b"1")
}

/// A request to run a standalone program once: the slot whose kernel
/// partition holds the program, and `env` without the request, which the
/// loader saves before the jump.
pub fn standalone(env: &Env) -> Option<(Slot, Env)> {
    let name = env.get(STANDALONE)?;
    let slot = [Slot::A, Slot::B]
        .into_iter()
        .find(|s| s.kernel_name().as_bytes() == name)?;
    let mut e = env.clone();
    e.remove(STANDALONE);
    Some((slot, e))
}

/// `odp_slot`: B when `b`, and A otherwise.
fn current(e: &Env) -> Slot {
    match e.get(SLOT) {
        Some(b"b") => Slot::B,
        _ => Slot::A,
    }
}

fn decision(
    stored: Option<&Env>,
    env: Env,
    target: Target,
    mode: Mode,
    bootcount: u32,
) -> Decision {
    Decision {
        target,
        mode,
        bootcount,
        rollback: Slot::parse(env.get(ROLLBACK)),
        save: stored != Some(&env),
        env,
    }
}

fn defaults() -> Env {
    let mut e = Env::new();
    for (k, v) in [
        (SLOT, "a"),
        (Slot::A.key(), "unknown"),
        (Slot::B.key(), "unknown"),
        (UPGRADE, "1"),
        (BOOTCOUNT, "0"),
    ] {
        set(&mut e, k, v);
    }
    e
}

fn number(value: Option<&[u8]>) -> Option<u32> {
    core::str::from_utf8(value?).ok()?.parse().ok()
}

// A full environment keeps the old value.
fn set(e: &mut Env, key: &str, value: &str) {
    let _ = e.set(key, value.as_bytes());
}

fn set_number(e: &mut Env, key: &str, mut n: u32) {
    let mut digits = [0; 10];
    let mut i = digits.len();
    loop {
        i -= 1;
        digits[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    let _ = e.set(key, &digits[i..]);
}

/// The environment the loader assumes when neither copy is valid.
pub fn default_env() -> Env {
    defaults()
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use Slot::{A, B};
    use std::vec::Vec;

    fn env(pairs: &[(&str, &str)]) -> Env {
        let mut e = Env::new();
        for (k, v) in pairs {
            e.set(k, v.as_bytes()).unwrap();
        }
        e
    }

    /// Decides with images that pass the check only in `pass`; returns the
    /// decision and the slots checked.
    fn run(e: Option<&Env>, pass: &[Slot]) -> (Decision, Vec<Slot>) {
        let mut checked = Vec::new();
        let d = decide(e, |s| {
            checked.push(s);
            pass.contains(&s)
        });
        (d, checked)
    }

    fn get<'a>(d: &'a Decision, key: &str) -> &'a [u8] {
        d.env.get(key).unwrap_or_default()
    }

    #[test]
    fn good_boot_saves_nothing() {
        let e = env(&[
            ("odp_slot", "b"),
            ("odp_a", "1"),
            ("odp_b", "2"),
            ("upgrade_available", "0"),
        ]);
        let (d, checked) = run(Some(&e), &[A, B]);
        assert_eq!(
            (d.target, d.mode, d.bootcount),
            (Target::Slot(B), Mode::Good, 0)
        );
        assert_eq!(d.rollback, None);
        assert!(!d.save);
        assert_eq!(checked, [B]);
    }

    #[test]
    fn trial_counts_boots() {
        let e = env(&[
            ("odp_slot", "a"),
            ("odp_a", "1"),
            ("odp_b", "2"),
            ("upgrade_available", "1"),
            ("bootcount", "1"),
        ]);
        let (d, checked) = run(Some(&e), &[A, B]);
        assert_eq!(
            (d.target, d.mode, d.bootcount),
            (Target::Slot(A), Mode::Trial, 2)
        );
        assert_eq!(get(&d, "bootcount"), b"2");
        assert!(d.save);
        assert_eq!(checked, [A]);
    }

    #[test]
    fn trial_past_the_limit_rolls_back() {
        let e = env(&[
            ("odp_slot", "b"),
            ("odp_a", "1"),
            ("odp_b", "2"),
            ("upgrade_available", "1"),
            ("bootcount", "3"),
        ]);
        let (d, checked) = run(Some(&e), &[A, B]);
        assert_eq!(
            (d.target, d.mode, d.bootcount),
            (Target::Slot(A), Mode::Good, 0)
        );
        assert_eq!(d.rollback, Some(B));
        assert_eq!(get(&d, "odp_slot"), b"a");
        assert_eq!(get(&d, "upgrade_available"), b"0");
        assert_eq!(get(&d, "bootcount"), b"0");
        assert_eq!(get(&d, "odp_rollback"), b"b");
        assert!(d.save);
        assert_eq!(checked, [A]);
    }

    #[test]
    fn rollback_to_an_empty_slot_boots_recovery() {
        let e = env(&[
            ("odp_slot", "b"),
            ("odp_b", "2"),
            ("upgrade_available", "1"),
            ("bootcount", "3"),
        ]);
        let (d, checked) = run(Some(&e), &[A, B]);
        assert_eq!((d.target, d.mode), (Target::Recovery, Mode::Recovery));
        assert_eq!(get(&d, "odp_slot"), b"a");
        assert_eq!(get(&d, "odp_rollback"), b"b");
        assert!(d.save);
        assert!(checked.is_empty());
    }

    #[test]
    fn failed_check_boots_the_other_slot_on_trial() {
        for upgrade in ["0", "1"] {
            let e = env(&[
                ("odp_slot", "b"),
                ("odp_a", "1"),
                ("odp_b", "2"),
                ("upgrade_available", upgrade),
            ]);
            let (d, checked) = run(Some(&e), &[A]);
            assert_eq!(
                (d.target, d.mode, d.bootcount),
                (Target::Slot(A), Mode::Trial, 1),
                "upgrade_available={upgrade}"
            );
            assert_eq!(d.rollback, Some(B));
            assert_eq!(get(&d, "odp_slot"), b"a");
            assert_eq!(get(&d, "upgrade_available"), b"1");
            assert_eq!(get(&d, "bootcount"), b"1");
            assert_eq!(checked, [B, A]);
        }
    }

    #[test]
    fn rolled_back_slot_is_not_a_second_candidate() {
        let e = env(&[
            ("odp_slot", "a"),
            ("odp_a", "1"),
            ("odp_b", "2"),
            ("odp_rollback", "b"),
        ]);
        let (d, checked) = run(Some(&e), &[B]);
        assert_eq!((d.target, d.mode), (Target::Recovery, Mode::Recovery));
        assert!(!d.save);
        assert_eq!(checked, [A]);
    }

    #[test]
    fn empty_slot_skips_the_check() {
        let e = env(&[("odp_slot", "a"), ("odp_b", "2")]);
        let (d, checked) = run(Some(&e), &[A, B]);
        assert_eq!((d.target, d.mode), (Target::Slot(B), Mode::Trial));
        assert_eq!(d.rollback, Some(A));
        assert_eq!(checked, [B]);
    }

    #[test]
    fn recovery_request() {
        let e = env(&[
            ("odp_slot", "a"),
            ("odp_a", "1"),
            ("upgrade_available", "1"),
            ("bootcount", "1"),
            ("odp_recovery", "1"),
        ]);
        let (d, checked) = run(Some(&e), &[A, B]);
        assert_eq!((d.target, d.mode), (Target::Recovery, Mode::Recovery));
        assert_eq!(get(&d, "odp_recovery"), b"");
        assert_eq!(get(&d, "bootcount"), b"1");
        assert!(d.save);
        assert!(checked.is_empty());

        let e = env(&[("odp_slot", "a"), ("odp_a", "1"), ("odp_recovery", "2")]);
        let (d, _) = run(Some(&e), &[A, B]);
        assert_eq!((d.target, d.mode), (Target::Slot(A), Mode::Good));
        assert_eq!(get(&d, "odp_recovery"), b"2");
    }

    #[test]
    fn no_env_uses_defaults() {
        let (d, checked) = run(None, &[A, B]);
        assert_eq!(
            (d.target, d.mode, d.bootcount),
            (Target::Slot(A), Mode::Trial, 1)
        );
        let want = [
            ("odp_slot", "a"),
            ("odp_a", "unknown"),
            ("odp_b", "unknown"),
            ("upgrade_available", "1"),
            ("bootcount", "1"),
        ];
        for (k, v) in want {
            assert_eq!(get(&d, k), v.as_bytes(), "{k}");
        }
        assert!(d.save);
        assert_eq!(checked, [A]);

        let (d, checked) = run(None, &[]);
        assert_eq!((d.target, d.mode), (Target::Recovery, Mode::Recovery));
        assert!(d.save);
        assert_eq!(checked, [A, B]);
    }

    #[test]
    fn unsaved_trial_boots_the_confirmed_slot() {
        let update = env(&[
            ("odp_slot", "b"),
            ("odp_a", "1"),
            ("odp_b", "2"),
            ("upgrade_available", "1"),
            ("bootcount", "1"),
        ]);
        let mut empty = update.clone();
        empty.remove("odp_a");
        let mut abandoned = update.clone();
        abandoned.set("odp_rollback", b"a").unwrap();
        let confirmed = env(&[("odp_slot", "b"), ("odp_a", "1"), ("odp_b", "2")]);
        for (e, pass, target, want) in [
            (Some(&update), &[A, B][..], Target::Slot(A), &[A][..]),
            (Some(&update), &[B][..], Target::Recovery, &[A][..]),
            (Some(&empty), &[A, B][..], Target::Recovery, &[][..]),
            (Some(&abandoned), &[A, B][..], Target::Recovery, &[][..]),
            (Some(&confirmed), &[B][..], Target::Slot(B), &[B][..]),
            (None, &[A, B][..], Target::Recovery, &[][..]),
        ] {
            let mut checked = Vec::new();
            let d = unsaved_trial(e, |s| {
                checked.push(s);
                pass.contains(&s)
            });
            let (mode, rollback) = match target {
                Target::Slot(s) => (Mode::Good, Some(s.other())),
                Target::Recovery => (Mode::Recovery, None),
            };
            assert_eq!(
                (d.target, d.mode, d.rollback),
                (target, mode, rollback),
                "{e:?}"
            );
            assert_eq!(checked, want, "{e:?}");
            assert!(!d.save);
        }
    }

    #[test]
    fn install_then_confirm() {
        let mut e = env(&[
            ("odp_slot", "a"),
            ("odp_a", "1"),
            ("odp_b", "0"),
            ("odp_rollback", "b"),
            ("odp_args", "quiet"),
        ]);
        invalidate(&mut e, B);
        assert_eq!(version(&e, B), None);
        assert_eq!(confirmed(&e), A);
        install(&mut e, B, b"2").unwrap();
        assert!(on_trial(&e));
        assert_eq!(confirmed(&e), A);
        let (d, _) = run(Some(&e), &[A, B]);
        assert_eq!(
            (d.target, d.mode, d.bootcount, d.rollback),
            (Target::Slot(B), Mode::Trial, 1, None)
        );
        let mut e = d.env;
        assert_eq!(trial_boots_left(&e), Some(2));
        confirm(&mut e);
        assert!(!on_trial(&e));
        assert_eq!(confirmed(&e), B);
        assert_eq!(get(&decide(Some(&e), |_| true), "odp_args"), b"quiet");
        assert!(!decide(Some(&e), |_| true).save);
    }

    #[test]
    fn standalone_request() {
        let e = env(&[("odp_slot", "a"), ("odp_standalone", "kernel_b")]);
        assert_eq!(standalone(&e), Some((B, env(&[("odp_slot", "a")]))));
        assert_eq!(standalone(&env(&[("odp_standalone", "recovery")])), None);
        assert_eq!(standalone(&env(&[("odp_slot", "a")])), None);
    }

    #[test]
    fn bootlimit() {
        for (limit, stored, want) in [
            (None, "2", Some(3)),
            (None, "3", None),
            (Some("x"), "3", None),
            (Some("5"), "4", Some(5)),
            (Some("5"), "5", None),
            (Some("0"), "1000", Some(1001)),
            (Some("0"), "4294967295", Some(u32::MAX)),
            (None, "x", Some(1)),
        ] {
            let mut e = env(&[
                ("odp_slot", "a"),
                ("odp_a", "1"),
                ("odp_b", "2"),
                ("upgrade_available", "1"),
                ("bootcount", stored),
            ]);
            if let Some(limit) = limit {
                e.set("bootlimit", limit.as_bytes()).unwrap();
            }
            let (d, _) = run(Some(&e), &[A, B]);
            let got = (d.target == Target::Slot(A)).then_some(d.bootcount);
            assert_eq!(got, want, "bootlimit {limit:?}, bootcount {stored}");
            if let Some(n) = want {
                assert_eq!(d.mode, Mode::Trial);
                assert_eq!(get(&d, "bootcount"), std::format!("{n}").as_bytes());
            }
        }
    }
}
