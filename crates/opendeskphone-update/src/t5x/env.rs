//! `userenv`, with its copy in the volume `config`.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

use odp_t5x_boot::{Bank, Trial, UserEnv, flash, restore, select};
use opendeskphone_hal::Mtd;

use crate::error::{Result, UpdateError};

/// The copy of `userenv`, in [`super::CONFIG_DIR`].
const BACKUP: &str = "userenv.bak";

pub(super) fn load(mtd: &mut dyn Mtd) -> Result<UserEnv> {
    let mut part = mtd.open_read_only(flash::PARTITION)?;
    flash::load(part.as_mut())?
        .ok_or_else(|| UpdateError::Layout(format!("{} is corrupt", flash::PARTITION)))
}

/// The bank that U-Boot starts next.
pub(super) fn selected(env: &UserEnv) -> Bank {
    match env.get("fwup_sys_mode") {
        Some("1") => Bank::Two,
        _ => Bank::One,
    }
}

/// What to write first.  After a loss of `userenv`, the early stage restores
/// the copy, and with the copy a trial that had not ended.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum First {
    Copy,
    Flash,
}

/// How the environment is saved.
pub(super) struct Saver<'a> {
    /// The directory of the copy, if there is one.
    pub config: Option<&'a Path>,
    /// Called with an environment before the environment is written.
    pub before_save: &'a mut dyn FnMut(&UserEnv) -> Result<()>,
    /// The environment from elsewhere, for an install without one in the
    /// flash or the copy.
    pub fallback: &'a dyn Fn() -> Option<UserEnv>,
}

struct Current {
    /// In flash; `None` when corrupt.
    flash: Option<UserEnv>,
    copy: Option<UserEnv>,
    /// The one of flash, unless U-Boot reset that one; `None` when both are
    /// corrupt.
    env: Option<UserEnv>,
}

impl Saver<'_> {
    fn current(&self, mtd: &mut dyn Mtd, running: Bank) -> Result<Current> {
        let flash = flash::load(mtd.open_read_only(flash::PARTITION)?.as_mut())
            .inspect_err(|e| log::warn!("{}: {e}", flash::PARTITION))
            .unwrap_or_default();
        let copy = self
            .config
            .and_then(|dir| std::fs::read(dir.join(BACKUP)).ok())
            .and_then(|data| UserEnv::parse(&data).ok());
        let restored = copy
            .as_ref()
            .and_then(|copy| restore(flash.as_ref(), copy, running));
        if restored.is_some() {
            log::warn!("{} lost variables, which its copy has", flash::PARTITION);
        }
        let env = restored.or_else(|| flash.clone());
        Ok(Current { flash, copy, env })
    }

    pub fn load(&self, mtd: &mut dyn Mtd, running: Bank) -> Result<UserEnv> {
        self.current(mtd, running)?.env.ok_or_else(|| {
            UpdateError::Layout(format!("{} is corrupt, without a copy", flash::PARTITION))
        })
    }

    /// A new environment that selects `running`.  U-Boot resets a corrupt one
    /// at the next start anyway, and needs no variable to start a bank.
    fn new_env(&self, running: Bank) -> UserEnv {
        let env = (self.fallback)();
        log::warn!(
            "{} is corrupt, without a copy: starting with {}",
            flash::PARTITION,
            match env {
                Some(_) => "the variables that stock has in RAM",
                None => "no variables",
            }
        );
        let mut env = env.unwrap_or_default();
        select(&mut env, running, false);
        env
    }

    /// Applies `change`, and writes the result to the flash and the copy,
    /// each only when the result differs from what is there.
    pub fn update(
        &mut self,
        mtd: &mut dyn Mtd,
        running: Bank,
        first: First,
        change: impl FnOnce(&mut UserEnv),
    ) -> Result<()> {
        let Current { flash, copy, env } = self.current(mtd, running)?;
        let mut next = env.unwrap_or_else(|| self.new_env(running));
        change(&mut next);
        let copy_is_old = copy.as_ref() != Some(&next);
        if first == First::Copy && copy_is_old {
            self.save_copy(&next);
        }
        if flash.as_ref() != Some(&next) {
            (self.before_save)(&next)?;
            let mut part = mtd.open(flash::PARTITION)?;
            if let Err(e) = flash::save(part.as_mut(), &next) {
                // Either environment can be in flash now.  A corrupt one is
                // what the copy is for.
                if let Ok(Some(env)) = flash::load(part.as_mut()) {
                    self.save_copy(&env);
                }
                return Err(e.into());
            }
        }
        if first == First::Flash && copy_is_old {
            self.save_copy(&next);
        }
        Ok(())
    }

    /// Selects `running` and ends every trial, in the flash and the copy,
    /// before the other bank is erased.
    pub fn settle(&mut self, mtd: &mut dyn Mtd, running: Bank) -> Result<()> {
        let Current { flash, copy, env } = self.current(mtd, running)?;
        let on_trial = |env: &UserEnv| env.trial() != Trial::None;
        let settled = |env: &UserEnv| selected(env) == running && !on_trial(env);
        // U-Boot starts `Bank::One` without an environment in flash.
        if flash.is_some()
            && env.as_ref().is_some_and(settled)
            && !copy.as_ref().is_some_and(on_trial)
        {
            return Ok(());
        }
        self.update(mtd, running, First::Copy, |env| select(env, running, false))
    }

    /// A failure is only logged: the phone runs without the copy.
    fn save_copy(&self, env: &UserEnv) {
        let Some(dir) = self.config else {
            log::warn!(
                "{} is not there, so the phone's key in {} has no backup",
                super::CONFIG_DIR,
                flash::PARTITION
            );
            return;
        };
        if let Err(e) = save_copy(dir, env) {
            log::warn!("{}: {e}", dir.join(BACKUP).display());
        }
    }
}

fn save_copy(dir: &Path, env: &UserEnv) -> io::Result<()> {
    let block = env.to_block().map_err(io::Error::other)?;
    let new = dir.join(format!("{BACKUP}.new"));
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&new)?;
    // The file may be left from before, with a mode that stock gave it.
    file.set_permissions(PermissionsExt::from_mode(0o600))?;
    file.write_all(&block)?;
    file.sync_all()?;
    std::fs::rename(&new, dir.join(BACKUP))?;
    File::open(dir)?.sync_all()
}
