//! The bytes of U-Boot's environment, for code without an allocator.
//!
//! A copy of the environment is [`ENV_LEN`] bytes at the start of an erase
//! block: a CRC-32, and then the variables.  From version 2.6.10 on, U-Boot
//! has two differences:
//!
//! - **Second copy:** the next good block has another copy, which counts only
//!   when the first one is corrupt.  At every start, U-Boot writes the copy
//!   that counts over the other one if the two differ.
//! - **Encryption:** a copy may be encrypted, CRC included.  Only the CRC
//!   tells the [`Form`], which U-Boot keeps when writing.
//!
//! Older versions know only a plain first copy.

use aes::Aes256;
use aes::cipher::{Block, BlockCipherDecrypt, BlockCipherEncrypt, KeyInit};

use crate::{Bank, CRC32};

/// Bytes of the environment, from the start of the partition.
pub const ENV_LEN: usize = 0x2000;

/// Of AES-256-ECB, the same for every phone and version.
const KEY: [u8; 32] = [
    0x6e, 0x7c, 0xb0, 0xb8, 0xcd, 0x63, 0x59, 0xd2, 0x29, 0x9f, 0xc8, 0xb1, 0x44, 0xcc, 0x18, 0x20,
    0xa9, 0x62, 0xf1, 0x53, 0x20, 0xa4, 0x04, 0x9a, 0xbb, 0x04, 0x64, 0xcb, 0x68, 0x9b, 0xf0, 0x8e,
];

/// How a copy of the environment is stored.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Form {
    #[default]
    Plain,
    Encrypted,
}

pub(crate) const BANK: &str = "fwup_sys_mode";
pub(crate) const TRIAL: &str = "odp_trial";

/// U-Boot's value of [`BANK`] that selects `bank`.
pub(crate) const fn mode(bank: Bank) -> &'static str {
    match bank {
        Bank::One => "0",
        Bank::Two => "1",
    }
}

/// The value of [`TRIAL`] of a trial of `bank`: `<slot>:0`, and `<slot>:1`
/// once started.
pub(crate) const fn trial(bank: Bank, started: bool) -> &'static str {
    match (bank, started) {
        (Bank::One, false) => "a:0",
        (Bank::One, true) => "a:1",
        (Bank::Two, false) => "b:0",
        (Bank::Two, true) => "b:1",
    }
}

fn checksum(block: &[u8; ENV_LEN]) -> [u8; 4] {
    CRC32.checksum(&block[4..]).to_le_bytes()
}

fn is_valid(block: &[u8; ENV_LEN]) -> bool {
    block[..4] == checksum(block)
}

/// Decrypts `copy` if needed.  `None`, with any bytes in `copy`, when `copy`
/// is corrupt.
pub fn decode(copy: &mut [u8; ENV_LEN]) -> Option<Form> {
    if is_valid(copy) {
        return Some(Form::Plain);
    }
    Aes256::new(&KEY.into()).decrypt_blocks(Block::<Aes256>::slice_as_chunks_mut(copy).0);
    is_valid(copy).then_some(Form::Encrypted)
}

/// The reverse of [`decode`].
pub fn encode(block: &mut [u8; ENV_LEN], form: Form) {
    if form == Form::Encrypted {
        Aes256::new(&KEY.into()).encrypt_blocks(Block::<Aes256>::slice_as_chunks_mut(block).0);
    }
}

/// Where the value of `name` is in `block`.
fn find(block: &[u8; ENV_LEN], name: &str) -> Option<core::ops::Range<usize>> {
    let mut at = 4;
    loop {
        let rest = block.get(at..)?;
        let len = rest.iter().position(|&b| b == 0)?;
        if len == 0 {
            return None;
        }
        let value = rest
            .get(..len)?
            .strip_prefix(name.as_bytes())
            .and_then(|v| v.strip_prefix(b"="));
        if let Some(value) = value {
            return Some(at + len - value.len()..at + len);
        }
        at += len + 1;
    }
}

/// The value of `name` in a valid `block`.
pub fn get<'a>(block: &'a [u8; ENV_LEN], name: &str) -> Option<&'a [u8]> {
    block.get(find(block, name)?)
}

/// The bank that a valid `block` selects, as U-Boot reads the variable.
pub fn selected(block: &[u8; ENV_LEN]) -> Bank {
    match get(block, BANK) {
        Some(b"1") => Bank::Two,
        _ => Bank::One,
    }
}

/// Starts the pending trial of the selected bank in a valid `block`: the
/// trial is marked as started, and the other bank is selected.  Returns
/// `false`, with `block` unchanged, when there is no such trial.
pub fn start_trial(block: &mut [u8; ENV_LEN]) -> bool {
    let (Some(mode_at), Some(trial_at)) = (find(block, BANK), find(block, TRIAL)) else {
        return false;
    };
    let is =
        |at: &core::ops::Range<usize>, value: &str| block.get(at.clone()) == Some(value.as_bytes());
    let Some(bank) = [Bank::One, Bank::Two]
        .into_iter()
        .find(|&bank| is(&mode_at, mode(bank)) && is(&trial_at, trial(bank, false)))
    else {
        return false;
    };
    for (at, value) in [(mode_at, mode(bank.other())), (trial_at, trial(bank, true))] {
        if let Some(bytes) = block.get_mut(at) {
            bytes
                .iter_mut()
                .zip(value.bytes())
                .for_each(|(b, v)| *b = v);
        }
    }
    let crc = checksum(block);
    block[..4].copy_from_slice(&crc);
    true
}
