//! The copies of the environment in the partition `userenv`, or `env`, as
//! [`crate::block`] describes them.

use opendeskphone_hal::{HalError, MtdPartition, Result};

use crate::{ENV_LEN, Error, Form, UserEnv};

/// The partition that holds the environment.
pub const PARTITION: &str = "userenv";

/// Whether U-Boot skips the block at `offset`.  When writing the marker
/// fails, Linux reports the block as bad until the next restart, but U-Boot
/// goes on to use the block.
fn is_marked(part: &mut dyn MtdPartition, offset: u64) -> Result<bool> {
    if !part.is_bad(offset)? {
        return Ok(false);
    }
    let page = part.info().write_size as usize;
    let mut raw = vec![0; page + part.info().oob_size as usize];
    // A driver without raw reads leaves only Linux's word.
    Ok(part.read_raw(offset, &mut raw).is_err() || raw.get(page) != Some(&0xff))
}

/// The first block from `start` that U-Boot does not skip.
fn first_good(part: &mut dyn MtdPartition, start: u64) -> Result<u64> {
    let (size, block) = (part.info().size, part.info().erase_size);
    for offset in (start..size).step_by(block as usize) {
        if !is_marked(part, offset)? {
            return Ok(offset);
        }
    }
    Err(HalError::Unavailable(format!(
        "a good block in {}",
        part.info().name
    )))
}

/// The block that U-Boot uses after the one at `offset`.
fn next_good(part: &mut dyn MtdPartition, offset: u64) -> Result<u64> {
    let start = offset + u64::from(part.info().erase_size);
    first_good(part, start)
}

/// Reads the copy at `offset`; `None` when the copy is corrupt.
fn read_copy(part: &mut dyn MtdPartition, offset: u64) -> Result<Option<UserEnv>> {
    let mut data = vec![0; ENV_LEN];
    if part.read(offset, &mut data).is_ok()
        && let Ok(env) = UserEnv::parse(&data)
    {
        return Ok(Some(env));
    }
    // U-Boot writes no ECC bytes, so the correction can damage good data.
    let (page, oob) = (
        part.info().write_size as usize,
        part.info().oob_size as usize,
    );
    let mut raw = vec![0; ENV_LEN.div_ceil(page) * (page + oob)];
    part.read_raw(offset, &mut raw)?;
    let data: Vec<u8> = raw
        .chunks(page + oob)
        .flat_map(|p| &p[..page])
        .copied()
        .collect();
    Ok(UserEnv::parse(&data).ok())
}

/// Reads the environment; `None` when every copy is corrupt.
pub fn load(part: &mut dyn MtdPartition) -> Result<Option<UserEnv>> {
    let first = first_good(part, 0)?;
    let env = read_copy(part, first);
    if let Ok(Some(_)) = env {
        return env;
    }
    let second = next_good(part, first).and_then(|at| read_copy(part, at));
    match second {
        Ok(Some(_)) => second,
        _ => env,
    }
}

/// Replaces the environment, and reads it back.  A block that fails twice
/// is marked bad, and the next good block takes the environment, as U-Boot
/// expects.  An error when U-Boot will not read the new environment.
///
/// A second copy is written only where one belongs, and never while the
/// first copy is damaged, so that one of the two is whole at any time.
pub fn save(part: &mut dyn MtdPartition, env: &UserEnv) -> Result<()> {
    let block = env.to_block().map_err(|e| match e {
        Error::Io(e) => HalError::io(PARTITION, e),
        e => HalError::Invalid(e.to_string()),
    })?;
    let write = |part: &mut dyn MtdPartition, offset| {
        let mut back = [0; ENV_LEN];
        part.erase(offset)?;
        part.write(offset, &block)?;
        part.read(offset, &mut back)?;
        if back != block {
            return Err(HalError::Invalid(format!(
                "{PARTITION} at {offset:#x} reads back wrong"
            )));
        }
        Ok(())
    };
    let first = first_good(part, 0)?;
    let second = next_good(part, first);
    let two_copies = env.form() == Form::Encrypted
        || matches!(second, Ok(at) if matches!(read_copy(part, at), Ok(Some(_))));
    // U-Boot repairs a second copy that fails here.
    let write_second = |part: &mut dyn MtdPartition, offset| {
        if two_copies && let Ok(at) = offset {
            let _ = write(part, at).or_else(|_| write(part, at));
        }
    };

    if write(part, first).or_else(|_| write(part, first)).is_ok() {
        write_second(part, second);
        return Ok(());
    }
    let marked = part.mark_bad(first);
    let skipped = first_good(part, 0)? != first;
    // Without the marker, U-Boot goes on to the old second copy.
    if skipped || !two_copies {
        // That one is the first copy now, and the last one to go.
        let first = second?;
        let second = next_good(part, first);
        write_second(part, second);
        if let Err(e) = write(part, first)
            && !(two_copies && matches!(load(part), Ok(Some(now)) if now == *env))
        {
            return Err(e);
        }
    }
    if !skipped {
        marked?;
        return Err(HalError::Invalid(format!(
            "{PARTITION} at {first:#x} fails, and cannot be marked bad"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::block::encode;
    use opendeskphone_hal::memnand::{MemNand, Op};
    use opendeskphone_hal::{Mtd, MtdInfo};

    const BLOCK: usize = 0x20000;

    fn nand() -> MemNand {
        MemNand::with_layout(2048, 0x20000, &[(PARTITION, 4)], Vec::new())
    }

    fn env(value: &str) -> UserEnv {
        let data = [0; ENV_LEN - 4];
        let crc = crate::CRC32.checksum(&data).to_le_bytes();
        let mut env = UserEnv::parse(&[&crc[..], &data].concat()).unwrap();
        env.set("clientkey", Some(value));
        env
    }

    fn stored(value: &str, form: Form) -> UserEnv {
        let mut block = env(value).to_block().unwrap();
        encode(&mut block, form);
        UserEnv::parse(&block).unwrap()
    }

    /// A flash with these copies; `None` is a damaged one.
    fn with_copies(copies: [Option<&UserEnv>; 2]) -> MemNand {
        let nand = nand();
        let mut data = vec![0; 2 * BLOCK];
        for (block, env) in data.chunks_mut(BLOCK).zip(copies) {
            if let Some(env) = env {
                block[..ENV_LEN].copy_from_slice(&env.to_block().unwrap());
            }
        }
        nand.load(PARTITION, &data);
        nand
    }

    fn read(nand: &MemNand) -> Option<UserEnv> {
        load(&mut *nand.clone().open(PARTITION).unwrap()).unwrap()
    }

    fn write(nand: &MemNand, env: &UserEnv) -> Result<()> {
        save(&mut *nand.clone().open(PARTITION).unwrap(), env)
    }

    /// The copies in the first `N` blocks.
    fn copies<const N: usize>(nand: &MemNand) -> [Option<UserEnv>; N] {
        let data = nand.contents(PARTITION);
        std::array::from_fn(|i| UserEnv::parse(&data[i * BLOCK..]).ok())
    }

    const FORMS: [Form; 2] = [Form::Plain, Form::Encrypted];

    #[test]
    fn the_first_whole_copy_counts() {
        for (a, b) in FORMS.into_iter().flat_map(|a| FORMS.map(|b| (a, b))) {
            let (first, second) = (stored("1", a), stored("2", b));
            for (copies, counts) in [
                ([Some(&first), Some(&second)], Some(&first)),
                ([Some(&first), None], Some(&first)),
                ([None, Some(&second)], Some(&second)),
                ([None, None], None),
            ] {
                assert_eq!(read(&with_copies(copies)).as_ref(), counts);
            }
        }
    }

    #[test]
    fn a_single_plain_copy_stays_single() {
        let nand = nand();
        nand.load(PARTITION, &env("1").to_block().unwrap());
        nand.record_ops();
        write(&nand, &env("2")).unwrap();

        let mut data = [0; ENV_LEN];
        data[4..16].copy_from_slice(b"clientkey=2\0");
        let crc = crate::CRC32.checksum(&data[4..]);
        data[..4].copy_from_slice(&crc.to_le_bytes());
        let part = || PARTITION.to_owned();
        assert_eq!(
            nand.take_ops(),
            [
                Op::Erase {
                    part: part(),
                    offset: 0
                },
                Op::Write {
                    part: part(),
                    offset: 0,
                    data: data.to_vec()
                },
            ]
        );
    }

    #[test]
    fn writes_both_copies_in_the_form_that_was_read() {
        for form in FORMS {
            let (old, new) = (stored("1", form), stored("2", form));
            for copies_before in [[Some(&old), Some(&old)], [None, Some(&old)]] {
                let nand = with_copies(copies_before);
                let mut env = read(&nand).unwrap();
                env.set("clientkey", Some("2"));
                write(&nand, &env).unwrap();
                assert_eq!(copies(&nand), [Some(new.clone()), Some(new.clone())]);
            }
        }
        // Only a U-Boot with a second copy encrypts.
        let env = stored("1", Form::Encrypted);
        let nand = with_copies([Some(&env), None]);
        write(&nand, &env).unwrap();
        assert_eq!(copies(&nand), [Some(env.clone()), Some(env)]);
    }

    #[test]
    fn a_power_cut_leaves_a_whole_copy() {
        for form in FORMS {
            let (old, new) = (stored("1", form), stored("2", form));
            // In good blocks, and with a first block that fails.
            for failing in [false, true] {
                let start = || {
                    let nand = with_copies([Some(&old), Some(&old)]);
                    if failing {
                        nand.corrupt_writes(PARTITION, 0);
                    }
                    nand
                };
                let nand = start();
                let before = nand.ops();
                write(&nand, &new).unwrap();
                assert_eq!(read(&nand).as_ref(), Some(&new));
                for cut in 0..nand.ops() - before {
                    let nand = start();
                    nand.cut_after(cut, cut);
                    let _ = write(&nand, &new);
                    nand.power_on();
                    let env = read(&nand).unwrap();
                    assert!(env == old || env == new, "cut {cut}");
                }
            }
        }
    }

    #[test]
    fn a_failing_block_leaves_the_other_copy() {
        let (old, new) = (stored("1", Form::Encrypted), stored("2", Form::Encrypted));
        let start = || with_copies([Some(&old), Some(&old)]);

        let nand = start();
        nand.corrupt_writes(PARTITION, 1);
        write(&nand, &new).unwrap();
        assert_eq!(copies(&nand), [Some(new.clone()), None]);

        let nand = start();
        nand.corrupt_writes(PARTITION, 0);
        nand.corrupt_writes(PARTITION, 1);
        write(&nand, &new).unwrap();
        assert!(nand.is_bad(PARTITION, 0));
        assert_eq!(copies::<3>(&nand)[1..], [None, Some(new.clone())]);

        // U-Boot goes on to use the block, and finds the second copy.
        let nand = start();
        nand.corrupt_writes(PARTITION, 0);
        let part = nand.clone().open(PARTITION).unwrap();
        let mut part = Faulty::new(part, Fault::NoMark);
        assert!(save(&mut part, &new).is_err());
        assert_eq!(load(&mut part).unwrap(), Some(old));
    }

    /// A partition with a fault of the chip.
    struct Faulty {
        part: Box<dyn MtdPartition>,
        fault: Fault,
        /// The blocks that Linux takes as bad.
        bad: Vec<u64>,
    }

    #[derive(PartialEq)]
    enum Fault {
        /// Reads damage pages without ECC bytes.
        NoEcc,
        /// Markers of bad blocks do not reach the flash.
        NoMark,
    }

    impl Faulty {
        fn new(part: Box<dyn MtdPartition>, fault: Fault) -> Faulty {
            Faulty {
                part,
                fault,
                bad: vec![],
            }
        }
    }

    impl MtdPartition for Faulty {
        fn info(&self) -> &MtdInfo {
            self.part.info()
        }
        fn is_bad(&mut self, offset: u64) -> Result<bool> {
            Ok(self.bad.contains(&offset) || self.part.is_bad(offset)?)
        }
        fn erase(&mut self, offset: u64) -> Result<()> {
            self.part.erase(offset)
        }
        fn read(&mut self, offset: u64, buf: &mut [u8]) -> Result<()> {
            self.part.read(offset, buf)?;
            if self.fault == Fault::NoEcc {
                buf[100] ^= 4;
            }
            Ok(())
        }
        fn write(&mut self, offset: u64, data: &[u8]) -> Result<()> {
            self.part.write(offset, data)
        }
        fn mark_bad(&mut self, offset: u64) -> Result<()> {
            if self.fault == Fault::NoMark {
                self.bad.push(offset);
                return Ok(());
            }
            self.part.mark_bad(offset)
        }
        fn read_raw(&mut self, offset: u64, buf: &mut [u8]) -> Result<()> {
            self.part.read_raw(offset, buf)
        }
    }

    #[test]
    fn reads_raw_when_the_correction_does_damage() {
        let mut nand = nand();
        let mut part = nand.open(PARTITION).unwrap();
        save(&mut *part, &env("1")).unwrap();
        let mut part = Faulty::new(part, Fault::NoEcc);
        assert_eq!(load(&mut part).unwrap(), Some(env("1")));
    }

    #[test]
    fn a_failing_block_without_a_marker_is_an_error() {
        let mut nand = nand();
        nand.corrupt_writes(PARTITION, 0);
        let part = nand.open(PARTITION).unwrap();
        let mut part = Faulty::new(part, Fault::NoMark);
        assert!(save(&mut part, &env("1")).is_err());
        // For a marker that reads as one later.
        nand.set_bad(PARTITION, 0);
        let mut part = nand.open(PARTITION).unwrap();
        assert_eq!(load(&mut *part).unwrap(), Some(env("1")));
    }

    #[test]
    fn corrupt() {
        let mut nand = nand();
        let mut part = nand.open(PARTITION).unwrap();
        assert_eq!(load(&mut *part).unwrap(), None);
    }

    #[test]
    fn moves_off_a_bad_block() {
        let mut nand = nand();
        nand.set_bad(PARTITION, 0);
        let mut part = nand.open(PARTITION).unwrap();
        save(&mut *part, &env("1")).unwrap();
        assert_eq!(load(&mut *part).unwrap(), Some(env("1")));

        nand.corrupt_writes(PARTITION, 1);
        save(&mut *part, &env("2")).unwrap();
        assert!(nand.is_bad(PARTITION, 1));
        assert_eq!(load(&mut *part).unwrap(), Some(env("2")));
    }
}
