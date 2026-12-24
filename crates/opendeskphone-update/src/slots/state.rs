//! The boot state in `bootenv`, as Linux reads and saves it.

use odp_boot_slots::image::{self, HEADER_LEN, Header, Kind, Ram};
use odp_boot_slots::policy::Decision;
use odp_boot_slots::{Env, Loaded, SaveError, Slot, policy, store};
use opendeskphone_hal::{Mtd, MtdFlash, MtdPartition, read_skip_bad};
use opendeskphone_state::{Store, TrialBoot, Update};

use super::{BOOTENV, Boot, FlashLoader, Running, bank};
use crate::error::{Result, UpdateError};

pub(crate) struct BootState {
    part: Box<dyn MtdPartition>,
    loaded: Loaded,
}

impl BootState {
    pub(crate) fn open(mtd: &mut dyn Mtd) -> Result<BootState> {
        let mut part = mtd.open(BOOTENV)?;
        let loaded = store::load(&mut MtdFlash(part.as_mut()));
        Ok(BootState { part, loaded })
    }

    /// The current environment; the loader's defaults when neither copy
    /// is valid.
    pub(crate) fn env(&self) -> Env {
        self.loaded.env.clone().unwrap_or_else(policy::default_env)
    }

    /// Saves `env`.  A block that fails to erase, program, or read back is
    /// marked bad, and the save moves to the next good block of the copy's
    /// range, where the loader looks next.
    pub(crate) fn save(&mut self, env: &Env) -> Result<()> {
        loop {
            let mut flash = MtdFlash(self.part.as_mut());
            let block = store::next_block(&mut flash, &self.loaded)?;
            let e = match store::save(&mut flash, &mut self.loaded, env) {
                Ok(()) => return Ok(()),
                Err(SaveError::NoGoodBlock) => {
                    return Err(UpdateError::Layout(format!(
                        "{}: no good block left for the boot state",
                        BOOTENV
                    )));
                }
                Err(SaveError::Flash(e)) => UpdateError::Hal(e),
                Err(SaveError::Mismatch) => {
                    UpdateError::Verify(format!("{}: the boot state does not read back", BOOTENV))
                }
            };
            let Some(off) = block else { return Err(e) };
            log::warn!("{}: {e}; marking the block at {off:#x} bad", BOOTENV);
            self.part.mark_bad(off).map_err(|_| e)?;
        }
    }
}

/// Ends the trial of the running slot, once Open Desk Phone is healthy.
/// Returns whether a trial ended: `false` unless the running slot is the
/// one on trial.
pub fn confirm(mtd: &mut dyn Mtd, running: &Running) -> Result<bool> {
    if let Boot::Bank(slot) = running.boot {
        return crate::t5x::confirm(mtd, slot);
    }
    let Boot::Trial(slot) = running.boot else {
        return Ok(false);
    };
    let mut state = BootState::open(mtd)?;
    let mut env = state.env();
    if !policy::on_trial(&env) || policy::confirmed(&env).other() != slot {
        return Ok(false);
    }
    policy::confirm(&mut env);
    state.save(&env)?;
    log::info!("firmware update: slot {} confirmed", slot.name());
    Ok(true)
}

/// Saves the boot state as stored, once the loader could not save it
/// ([`Running::bootenv_ro`]): a block that fails is marked bad, so the
/// loader saves to the next good block at the next restart.
pub fn repair(mtd: &mut dyn Mtd) -> Result<()> {
    let mut state = BootState::open(mtd)?;
    let env = state.env();
    state.save(&env)
}

/// Boots recovery once, at the next restart.
pub fn request_recovery(mtd: &mut dyn Mtd) -> Result<()> {
    let mut state = BootState::open(mtd)?;
    let mut env = state.env();
    policy::request_recovery(&mut env)
        .map_err(|e| UpdateError::Layout(format!("{}: {e}", BOOTENV)))?;
    state.save(&env)
}

/// Seeds the `Update` topic at start-up: the running slot as its bank, and
/// the trial from the boot state.
pub fn seed_state(store: &Store, mtd: &mut dyn Mtd, running: &Running) {
    if let Boot::Bank(slot) = running.boot {
        return crate::t5x::seed_state(store, mtd, slot);
    }
    let env = BootState::open(mtd).map(|s| s.env()).ok();
    let trial = match (running.boot, &env) {
        (Boot::Trial(slot), Some(env))
            if policy::on_trial(env) && policy::confirmed(env).other() == slot =>
        {
            TrialBoot::Pending {
                boots_left: policy::trial_boots_left(env)
                    .unwrap_or(u32::MAX)
                    .min(u8::MAX as u32) as u8,
            }
        }
        _ => match running.rollback {
            Some(slot) => TrialBoot::RolledBack {
                reason: format!("slot {} did not come up", slot.name()),
            },
            None => TrialBoot::None,
        },
    };
    store.update::<Update, _>(|u| {
        u.running_bank = running.boot.slot().map(bank);
        u.trial = trial;
    });
}

/// A slot as the loader sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlotStatus {
    pub slot: Slot,
    /// `None` when the boot state marks the slot invalid.
    pub version: Option<String>,
    /// Why the loader would not start the slot's kernel.
    pub kernel: std::result::Result<(), String>,
}

/// The boot state, and what the loader starts next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    /// `false` when neither copy of the boot state is valid, so the loader
    /// starts from its defaults.
    pub valid: bool,
    pub slots: [SlotStatus; 2],
    pub next: Decision,
    /// The slot on trial, which stays `None` once the slot is confirmed,
    /// even before the restart.
    pub trial: Option<Slot>,
    /// `None` on the Edge B, which has two loader copies.
    pub loader: Option<FlashLoader>,
}

/// The boot state and slots under a loader that starts kernels in `ram`.
pub(crate) fn status(mtd: &mut dyn Mtd, ram: &Ram) -> Result<Status> {
    let env = BootState::open(mtd)?.loaded.env;
    let slots = [Slot::A, Slot::B].map(|slot| SlotStatus {
        slot,
        version: env
            .as_ref()
            .and_then(|e| policy::version(e, slot))
            .map(|v| String::from_utf8_lossy(v).into_owned()),
        kernel: kernel(mtd, slot, ram),
    });
    let next = policy::decide(env.as_ref(), |s| slots[s as usize].kernel.is_ok());
    Ok(Status {
        valid: env.is_some(),
        slots,
        next,
        trial: env
            .as_ref()
            .filter(|e| policy::on_trial(e))
            .map(|e| policy::confirmed(e).other()),
        loader: None,
    })
}

/// The loader's checks of the kernel in `slot`: the header, the kind of
/// image, and the data's CRC.
fn kernel(mtd: &mut dyn Mtd, slot: Slot, ram: &Ram) -> std::result::Result<(), String> {
    let mut part = mtd.open(slot.kernel_name()).map_err(|e| e.to_string())?;
    let mut head = [0; HEADER_LEN];
    read_skip_bad(part.as_mut(), 0, &mut head).map_err(|e| e.to_string())?;
    let h = Header::parse(&head).map_err(|e| e.to_string())?;
    if image::kind(ram, &h) != Some(Kind::Kernel) {
        return Err("not a kernel the loader starts".into());
    }
    let len = HEADER_LEN + h.size as usize;
    if len as u64 > part.info().size {
        return Err("larger than its partition".into());
    }
    let mut data = vec![0; len];
    read_skip_bad(part.as_mut(), 0, &mut data).map_err(|e| e.to_string())?;
    h.check(&data[HEADER_LEN..]).map_err(|e| e.to_string())
}
