use odp_t5x_boot::block::{self, ENV_LEN, Form};

use crate::Registers;
use crate::nand::{FIRST_PAGE, Nand, enable_ecc};

/// U-Boot's environment.
#[derive(PartialEq, Eq)]
#[repr(C, align(4))]
pub struct Env(pub [u8; ENV_LEN]);

const ATTEMPTS: u32 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Outcome {
    /// No trial is pending.
    NoTrial = 0,
    Started = 1,
    /// Every copy of the environment is corrupt, or the flash does not answer.
    ReadFailed = 2,
    /// The environment may be lost.
    WriteFailed = 3,
    UnknownChip = 4,
}

/// What the stub leaves for the early stage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Report {
    pub outcome: Outcome,
    /// The chip's ECC was off at the start.
    pub ecc_was_off: bool,
    /// The chip's ECC could not be turned on.
    pub ecc_failed: bool,
}

impl Report {
    pub fn to_bits(self) -> u32 {
        self.outcome as u32 | u32::from(self.ecc_was_off) << 8 | u32::from(self.ecc_failed) << 9
    }
}

/// Turns on the chip's ECC, and starts a pending trial of this bank.  Writes
/// to the flash only for that.
pub fn run(registers: &mut impl Registers, env: &mut Env, check: &mut Env) -> Report {
    let before = enable_ecc(registers);
    let outcome = run_trial(registers, env, check);
    // Again, for a failure while the ECC was off.
    let after = enable_ecc(registers);
    Report {
        outcome,
        ecc_was_off: matches!(before, Ok(true)),
        ecc_failed: after.is_err(),
    }
}

fn run_trial(registers: &mut impl Registers, env: &mut Env, check: &mut Env) -> Outcome {
    let mut nand = match Nand::open(registers) {
        Ok(Some(nand)) => nand,
        Ok(None) => return Outcome::UnknownChip,
        Err(_) => return Outcome::ReadFailed,
    };
    let outcome = start(&mut nand, env, check);
    let _ = nand.close();
    outcome
}

fn start(nand: &mut Nand<impl Registers>, env: &mut Env, check: &mut Env) -> Outcome {
    let Ok(Some(first)) = nand.good_block(FIRST_PAGE) else {
        return Outcome::ReadFailed;
    };
    let mut form = read(nand, first, env);
    let mut second = None;
    if form.is_none() {
        second = nand.next_good_block(first).ok().flatten();
        form = second.and_then(|block| read(nand, block, env));
    }
    let Some(form) = form else {
        return Outcome::ReadFailed;
    };
    if !block::start_trial(&mut env.0) {
        return Outcome::NoTrial;
    }
    if second.is_none() {
        // Without a raw read, since that block is erased on many phones.
        second = nand.next_good_block(first).ok().flatten().filter(|&block| {
            form == Form::Encrypted
                || nand.read(block, &mut check.0).is_ok() && block::decode(&mut check.0).is_some()
        });
    }
    block::encode(&mut env.0, form);
    // The second copy stays whole until the first one is.
    if !write(nand, first, env, check) {
        return Outcome::WriteFailed;
    }
    if let Some(second) = second {
        // U-Boot repairs a second copy that fails here.
        write(nand, second, env, check);
    }
    Outcome::Started
}

/// Reads the copy at `block`; `None` when the copy is corrupt.
fn read(nand: &mut Nand<impl Registers>, block: u32, env: &mut Env) -> Option<Form> {
    if nand.read(block, &mut env.0).is_ok()
        && let Some(form) = block::decode(&mut env.0)
    {
        return Some(form);
    }
    // U-Boot writes the pages without ECC bytes, so that the chip may
    // "correct" good data.
    nand.read_raw(block, &mut env.0).ok()?;
    block::decode(&mut env.0)
}

fn write(nand: &mut Nand<impl Registers>, block: u32, env: &Env, check: &mut Env) -> bool {
    (0..ATTEMPTS).any(|_| {
        nand.write(block, &env.0).is_ok() && nand.read(block, &mut check.0).is_ok() && check == env
    })
}
