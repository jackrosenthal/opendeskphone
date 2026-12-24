//! U-Boot's environment and the backup.

use std::fs::{File, OpenOptions, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

use odp_t5x_boot::{Bank, UserEnv, clear_bootmode, early_step, flash, on_trial, restore, select};
use opendeskphone_hal::{Mtd, MtdPartition};

const BACKUP: &str = "userenv.bak";

/// U-Boot's environment.  The default, without a partition, is never
/// written.
#[derive(Default)]
pub struct Env {
    part: Option<Box<dyn MtdPartition>>,
    /// What U-Boot reads; `None` when corrupt.
    current: Option<UserEnv>,
}

impl Env {
    pub fn open(mtd: &mut dyn Mtd) -> opendeskphone_hal::Result<Env> {
        let mut part = mtd.open(flash::PARTITION)?;
        let current = flash::load(&mut *part)?;
        Ok(Env {
            part: Some(part),
            current,
        })
    }

    pub fn on_trial(&self, running: Bank) -> bool {
        self.current.as_ref().is_some_and(|e| on_trial(e, running))
    }

    fn write(&mut self, next: UserEnv) -> bool {
        let Some(part) = &mut self.part else {
            return false;
        };
        if let Err(e) = flash::save(&mut **part, &next) {
            say!("userenv: {e}");
            self.current = flash::load(&mut **part).ok().flatten();
            return false;
        }
        self.current = Some(next);
        true
    }

    /// Starts the trial of `running` that the entry stub could not start.
    pub fn step(&mut self, running: Bank) {
        if let Some(next) = self.current.as_ref().and_then(|e| early_step(e, running)) {
            self.write(next);
        }
    }

    /// Restores the environment from the backup in `dir`, or makes the
    /// backup.  With a backup, the environment may take other writes.
    pub fn back_up_or_restore(&mut self, dir: &Path, running: Bank) {
        let path = dir.join(BACKUP);
        // A stock upgrade opens every file here to the group.
        for (path, mode) in [(dir, 0o700), (&path, 0o600)] {
            let _ = std::fs::set_permissions(path, Permissions::from_mode(mode));
        }
        let backup = std::fs::read(&path)
            .ok()
            .and_then(|b| UserEnv::parse(&b).ok());
        if let Some(backup) = backup {
            if let Some(next) = restore(self.current.as_ref(), &backup, running) {
                say!("restoring U-Boot's variables from the backup");
                self.write(next);
            }
        } else if let Some(env) = &self.current
            && let Err(e) = store_backup(dir, env)
        {
            say!("{}: {e}", path.display());
            return;
        }
        if let Some(next) = self.current.as_ref().and_then(clear_bootmode) {
            self.write(next);
        }
    }

    /// Makes U-Boot start `bank`, without a trial, since stock cannot
    /// confirm one.
    pub fn select(&mut self, bank: Bank) -> bool {
        let Some(env) = &self.current else {
            return false;
        };
        let mut next = clear_bootmode(env).unwrap_or_else(|| env.clone());
        select(&mut next, bank, false);
        self.write(next)
    }
}

fn store_backup(dir: &Path, env: &UserEnv) -> io::Result<()> {
    let block = env.to_block().map_err(io::Error::other)?;
    let tmp = dir.join(format!("{BACKUP}.tmp"));
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)?;
    file.write_all(&block)?;
    file.sync_all()?;
    std::fs::rename(&tmp, dir.join(BACKUP))?;
    File::open(dir)?.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;
    use odp_t5x_boot::block::encode;
    use odp_t5x_boot::{ENV_LEN, Form, Trial};
    use opendeskphone_hal::memnand::MemNand;

    fn flash(vars: &[(&str, &str)]) -> (MemNand, UserEnv) {
        let mut nand = MemNand::with_layout(2048, 0x20000, &[(flash::PARTITION, 4)], Vec::new());
        let mut block = [0; ENV_LEN];
        let crc = crc::Crc::<u32>::new(&crc::CRC_32_ISO_HDLC).checksum(&block[4..]);
        block[..4].copy_from_slice(&crc.to_le_bytes());
        let mut env = UserEnv::parse(&block).unwrap();
        for (name, value) in vars {
            env.set(name, Some(value));
        }
        flash::save(&mut *nand.open(flash::PARTITION).unwrap(), &env).unwrap();
        (nand, env)
    }

    fn load(nand: &mut MemNand) -> Option<UserEnv> {
        flash::load(&mut *nand.open(flash::PARTITION).unwrap()).unwrap()
    }

    const PENDING: &[(&str, &str)] = &[
        ("clientkey", "secret"),
        ("fwup_sys_mode", "1"),
        ("odp_trial", "b:0"),
    ];

    #[test]
    fn restores_what_a_failed_write_lost() {
        let dir = tempfile::tempdir().unwrap();
        let (mut nand, env) = flash(PENDING);
        store_backup(dir.path(), &env).unwrap();
        // Both writes to the first block, and the one to the next.
        nand.corrupt_next_writes(flash::PARTITION, 0, 2);
        nand.corrupt_next_writes(flash::PARTITION, 1, 1);

        let mut early = Env::open(&mut nand).unwrap();
        early.step(Bank::Two);
        assert_eq!(load(&mut nand), None);
        early.back_up_or_restore(dir.path(), Bank::Two);
        assert!(early.on_trial(Bank::Two));
        let restored = load(&mut nand).unwrap();
        assert_eq!(restored.trial(), Trial::Tried(Bank::Two));
        assert_eq!(restored.get("fwup_sys_mode"), Some("0"));
        assert_eq!(restored.get("clientkey"), Some("secret"));
    }

    #[test]
    fn keeps_an_encrypted_environment_encrypted() {
        let (mut nand, env) = flash(PENDING);
        let mut block = env.to_block().unwrap();
        encode(&mut block, Form::Encrypted);
        nand.load(flash::PARTITION, &block);

        let dir = tempfile::tempdir().unwrap();
        let mut early = Env::open(&mut nand).unwrap();
        early.step(Bank::Two);
        early.back_up_or_restore(dir.path(), Bank::Two);
        let stepped = load(&mut nand).unwrap();
        assert_eq!(stepped.form(), Form::Encrypted);
        assert_eq!(stepped.trial(), Trial::Tried(Bank::Two));

        // U-Boot's defaults, in the phone's form.
        let mut block = flash(&[("bootdelay", "1")]).1.to_block().unwrap();
        encode(&mut block, Form::Encrypted);
        nand.load(flash::PARTITION, &block);
        // As made before the phone got an encrypting U-Boot.
        store_backup(dir.path(), &env).unwrap();
        let mut early = Env::open(&mut nand).unwrap();
        early.back_up_or_restore(dir.path(), Bank::One);
        assert_eq!(load(&mut nand), Some(stepped));
    }

    #[test]
    fn bootmode_stays_until_the_backup_exists() {
        let vars = [("clientkey", "secret"), ("BOOTMODE", "resumemode")];
        let (mut nand, env) = flash(&vars);
        let mut early = Env::open(&mut nand).unwrap();
        early.step(Bank::One);
        early.back_up_or_restore(Path::new("/nonexistent"), Bank::One);
        assert_eq!(load(&mut nand), Some(env.clone()));

        let dir = tempfile::tempdir().unwrap();
        early.back_up_or_restore(dir.path(), Bank::One);
        let backup = std::fs::read(dir.path().join(BACKUP)).unwrap();
        assert_eq!(UserEnv::parse(&backup).unwrap(), env);
        assert_eq!(load(&mut nand), clear_bootmode(&env));
    }
}
