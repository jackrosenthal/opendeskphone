//! The flash controller with a SPI NAND chip, and the tests of the stub on
//! that chip.  The chip panics on a command that a real one would not take.

use std::collections::BTreeMap;

use crc::{CRC_32_ISO_HDLC, Crc};
use odp_t5x_boot::block::ENV_LEN;
use odp_t5x_boot::block::{Form, encode};
use odp_t5x_boot::{Bank, Trial, UserEnv, early_step, on_trial, restore, select};

use crate::Registers;
use crate::trial::{Env, Outcome, Report, run};

const PAGE: usize = 2048;
const SPARE: usize = 64;
const BLOCK_PAGES: u32 = 64;
const FIRST_BLOCK: u32 = 24;

const ECC: u8 = 1 << 4;
const BUFFER: u8 = 1 << 3;

type Page = Vec<u8>;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Operation {
    /// Of a block.
    Erase(u32),
    /// Of a page.
    Program(u32),
}

struct Chip {
    id: [u8; 2],
    planes: bool,
    dies: bool,
    die: u8,
    /// By page; a page that is not here is erased.
    pages: BTreeMap<u32, Page>,
    /// Each plane's.
    caches: [Page; 2],
    /// Each die's.
    config: [u8; 2],
    /// The bits of `config` that can change.
    writable: u8,
    /// Data went out with the ECC off.
    read_raw: bool,
    status: u8,
    write_enabled: bool,
    log: Vec<Operation>,
    /// The numbers in `log` of the operations that fail.
    failures: Vec<usize>,
    /// How many operations end before the power goes.
    power: usize,
    /// Pages whose ECC bytes make a read with ECC corrupt the data.
    bad_ecc: bool,

    command: u32,
    address_bits: u32,
    address: u32,
    received: Vec<u8>,
    sent: Vec<u8>,
}

fn erased() -> Page {
    vec![0xff; PAGE + SPARE]
}

impl Chip {
    fn new(id: [u8; 2]) -> Chip {
        Chip {
            id,
            planes: false,
            dies: false,
            die: 0,
            pages: BTreeMap::new(),
            caches: [erased(), erased()],
            config: [ECC; 2],
            writable: !0,
            read_raw: false,
            status: 0,
            write_enabled: false,
            log: vec![],
            failures: vec![],
            power: usize::MAX,
            bad_ecc: false,
            command: 0,
            address_bits: 0,
            address: 0,
            received: vec![],
            sent: vec![],
        }
    }

    /// The bench phone's.
    fn esmt() -> Chip {
        Chip::new([0xc8, 0x01])
    }

    fn with(mut self, block: u32, env: &UserEnv) -> Chip {
        self.put(block, &env.to_block().unwrap());
        self
    }

    fn put(&mut self, block: u32, env: &[u8; ENV_LEN]) {
        for (data, page) in env.chunks(PAGE).zip(block * BLOCK_PAGES..) {
            let mut content = erased();
            content[..PAGE].copy_from_slice(data);
            self.pages.insert(page, content);
        }
    }

    fn mark_bad(mut self, block: u32) -> Chip {
        let mut content = erased();
        content[PAGE] = 0;
        self.pages.insert(block * BLOCK_PAGES, content);
        self
    }

    fn bytes(&self, block: u32) -> Vec<u8> {
        (block * BLOCK_PAGES..)
            .take(ENV_LEN / PAGE)
            .flat_map(|p| self.pages.get(&p).cloned().unwrap_or_else(erased)[..PAGE].to_vec())
            .collect()
    }

    fn env(&self, block: u32) -> Option<UserEnv> {
        UserEnv::parse(&self.bytes(block)).ok()
    }

    /// The environment that U-Boot 2.6.10 and later take.
    fn counts(&self) -> Option<UserEnv> {
        self.env(FIRST_BLOCK).or_else(|| self.env(FIRST_BLOCK + 1))
    }

    fn report(&mut self) -> Report {
        let (mut env, mut check) = (Env([0; ENV_LEN]), Env([0; ENV_LEN]));
        run(self, &mut env, &mut check)
    }

    /// Every run ends with the ECC on, unless the power went.
    fn run(&mut self) -> Outcome {
        let report = self.report();
        if !self.dead() {
            assert!(!report.ecc_failed);
            assert!(self.config.iter().all(|c| c & ECC != 0));
        }
        report.outcome
    }

    fn config(&mut self) -> &mut u8 {
        &mut self.config[self.die as usize]
    }

    fn dead(&self) -> bool {
        self.log.len() > self.power
    }

    /// Counts an operation, and tells whether the operation succeeds.
    fn operate(&mut self, operation: Operation) -> bool {
        assert!(self.write_enabled, "{operation:x?} without write enable");
        self.write_enabled = false;
        self.log.push(operation);
        let ok = !self.failures.contains(&(self.log.len() - 1));
        self.status = match (ok, operation) {
            (true, _) => 0,
            (false, Operation::Erase(_)) => 1 << 2,
            (false, Operation::Program(_)) => 1 << 3,
        };
        ok && !self.dead()
    }

    fn cache(&mut self, page: u32) -> &mut Page {
        &mut self.caches[(self.planes && page / BLOCK_PAGES % 2 == 1) as usize]
    }

    /// The cache and the offset in it of a column address.
    fn column(&self, column: u32) -> (usize, usize) {
        let (plane, offset) = (column as usize >> 12, column as usize & 0xfff);
        (if self.planes { plane } else { 0 }, offset)
    }

    fn execute(&mut self) {
        let len = (self.command >> 16 & 0x3fff) as usize;
        let address = self.address;
        let bits = |want| assert_eq!(self.address_bits, want, "{:#x}", self.command);
        match self.command as u8 {
            0x9f => {
                bits(8);
                self.received = vec![self.id[0], self.id[1], 0x7f, 0x7f];
            }
            0x0f => {
                bits(8);
                self.received = vec![match address {
                    0xb0 => *self.config(),
                    0xc0 => self.status,
                    _ => panic!("feature {address:#x}"),
                }];
            }
            0x1f => {
                bits(8);
                assert_eq!((address, self.sent.len()), (0xb0, 1));
                let (new, writable) = (self.sent[0], self.writable);
                let config = self.config();
                *config = *config & !writable | new & writable;
            }
            0xc2 => {
                bits(8);
                assert!(self.dies);
                self.die = address as u8;
            }
            0x06 => {
                bits(0);
                self.write_enabled = true;
            }
            0x13 => {
                bits(24);
                let mut content = self.pages.get(&address).cloned().unwrap_or_else(erased);
                if self.dies && self.die != 0 {
                    content = erased();
                }
                if *self.config() & ECC == 0 {
                    self.read_raw = true;
                } else if self.bad_ecc {
                    content[100] ^= 1;
                }
                *self.cache(address) = content;
            }
            0x03 => {
                bits(24);
                let (plane, mut offset) = self.column(address >> 8);
                if self.id[0] == 0xef && *self.config() & BUFFER == 0 {
                    offset = 0;
                }
                self.received = self.caches[plane][offset..][..len].to_vec();
            }
            0x02 => {
                bits(16);
                let (plane, offset) = self.column(address);
                self.caches[plane] = erased();
                self.caches[plane][offset..][..len].copy_from_slice(&self.sent[..len]);
            }
            0xd8 => {
                bits(24);
                assert_eq!(address % BLOCK_PAGES, 0);
                if self.operate(Operation::Erase(address / BLOCK_PAGES)) {
                    self.pages
                        .retain(|p, _| p / BLOCK_PAGES != address / BLOCK_PAGES);
                }
            }
            0x10 => {
                bits(24);
                assert_ne!(*self.config() & ECC, 0, "a program operation without ECC");
                if self.operate(Operation::Program(address)) {
                    assert!(!self.pages.contains_key(&address), "not erased");
                    let content = self.cache(address).clone();
                    self.pages.insert(address, content);
                }
            }
            op => panic!("command {op:#x}"),
        }
    }
}

impl Registers for Chip {
    fn read(&mut self, addr: usize) -> u32 {
        if self.dead() {
            return 0;
        }
        match addr - 0xff4c_0000 {
            0x10 | 0x24 => 0,
            0x20 => {
                let words = self.received.len().div_ceil(4).min(16) as u32;
                1 << 1 | u32::from(words == 0) << 2 | 16 << 8 | words << 16
            }
            0x108 => {
                let n = self.received.len().min(4);
                let mut word = [0; 4];
                word[..n].copy_from_slice(&self.received[..n]);
                self.received.drain(..n);
                u32::from_le_bytes(word)
            }
            register => panic!("read of {register:#x}"),
        }
    }

    fn write(&mut self, addr: usize, value: u32) {
        if self.dead() {
            return;
        }
        let out = self.command & 1 << 12 != 0 && self.command >> 16 != 0;
        match addr - 0xff4c_0000 {
            0x0 | 0x8 | 0x10 => {}
            0x18 => self.address_bits = value + 1,
            0x100 => {
                assert!(self.received.is_empty(), "data left of {:#x}", self.command);
                self.command = value;
                self.sent.clear();
                match value >> 14 & 3 {
                    0 => {
                        self.address_bits = 0;
                        self.execute();
                    }
                    1 => self.address_bits = 24,
                    3 => {}
                    mode => panic!("address mode {mode}"),
                }
            }
            0x104 => {
                self.address = value;
                if !out {
                    self.execute();
                }
            }
            0x108 => {
                assert!(out);
                let len = (self.command >> 16) as usize;
                let left = len - self.sent.len();
                self.sent
                    .extend_from_slice(&value.to_le_bytes()[..left.min(4)]);
                if self.sent.len() == len {
                    self.execute();
                }
            }
            register => panic!("write of {register:#x}"),
        }
    }
}

fn phone() -> UserEnv {
    let mut block = [0; ENV_LEN];
    let crc = Crc::<u32>::new(&CRC_32_ISO_HDLC).checksum(&block[4..]);
    block[..4].copy_from_slice(&crc.to_le_bytes());
    let mut env = UserEnv::parse(&block).unwrap();
    env.set("fwup_sys_mode", Some("0"));
    // Data in every page.
    env.set("clientkey", Some(&"key".repeat(2500)));
    env
}

/// An environment with a pending trial.
fn pending(bank: Bank) -> UserEnv {
    let mut env = phone();
    select(&mut env, bank, true);
    env
}

/// `env` in `form`.
fn stored(env: &UserEnv, form: Form) -> UserEnv {
    assert_eq!(env.form(), Form::Plain);
    let mut block = env.to_block().unwrap();
    encode(&mut block, form);
    UserEnv::parse(&block).unwrap()
}

/// The operations of `attempts` writes of the environment.
fn writes(block: u32, attempts: usize) -> Vec<Operation> {
    let first = block * BLOCK_PAGES;
    let one =
        std::iter::once(Operation::Erase(block)).chain((first..first + 4).map(Operation::Program));
    one.collect::<Vec<_>>().repeat(attempts)
}

#[test]
fn starts_a_trial_of_either_bank_once() {
    for bank in [Bank::One, Bank::Two] {
        let mut chip = Chip::esmt().with(FIRST_BLOCK, &pending(bank));
        assert_eq!(chip.run(), Outcome::Started);
        assert_eq!(chip.log, writes(FIRST_BLOCK, 1));
        assert_eq!(chip.env(FIRST_BLOCK), early_step(&pending(bank), bank));

        assert_eq!(chip.run(), Outcome::NoTrial);
        assert_eq!(chip.log, writes(FIRST_BLOCK, 1));
        assert!(!chip.read_raw);
    }
}

#[test]
fn turns_the_ecc_on() {
    let unknown = [0xc8, 0x99];
    for (id, env, outcome) in [
        ([0xc8, 0x01], phone(), Outcome::NoTrial),
        ([0xc8, 0x01], pending(Bank::Two), Outcome::Started),
        ([0xc8, 0x0a], phone(), Outcome::NoTrial),
        ([0xef, 0xaa], phone(), Outcome::NoTrial),
        (unknown, phone(), Outcome::UnknownChip),
    ] {
        let mut chip = Chip::new(id).with(FIRST_BLOCK, &env);
        chip.dies = id == [0xc8, 0x0a];
        chip.config = [1; 2];
        let want = |ecc_was_off| Report {
            outcome,
            ecc_was_off,
            ecc_failed: false,
        };
        assert_eq!(chip.report(), want(true), "{id:x?}");
        assert!(!chip.read_raw);
        // The other bits stay.
        assert_eq!(chip.config, [1 | ECC, if chip.dies { 1 | ECC } else { 1 }]);
        if outcome != Outcome::Started {
            assert_eq!(chip.report(), want(false), "{id:x?}");
        }
    }
}

#[test]
fn turns_the_ecc_on_after_a_corrupt_environment() {
    let mut chip = Chip::esmt();
    chip.config[0] = 0;
    assert_eq!(chip.report().to_bits(), 0x102);
    assert!(chip.read_raw);
    assert_eq!(chip.config[0], ECC);
}

#[test]
fn reports_a_chip_that_does_not_take_the_ecc_bit() {
    // Another layout, and no chip.
    for config in [0x01, 0xff] {
        let mut chip = Chip::new([0xc8, 0x99]);
        chip.config[0] = config;
        chip.writable = !ECC;
        assert_eq!(chip.report().to_bits(), 0x204);
        assert_eq!(chip.config[0], config);
    }
}

#[test]
fn writes_only_for_a_trial() {
    let mut chip = Chip::esmt().with(FIRST_BLOCK, &phone());
    assert_eq!(chip.run(), Outcome::NoTrial);

    // Neither a corrupt environment, nor one in no good block.
    chip.pages
        .get_mut(&(FIRST_BLOCK * BLOCK_PAGES + 1))
        .unwrap()[5] ^= 1;
    assert_eq!(chip.run(), Outcome::ReadFailed);
    let mut chip = (FIRST_BLOCK..FIRST_BLOCK + 4).fold(Chip::esmt(), Chip::mark_bad);
    assert_eq!(chip.run(), Outcome::ReadFailed);
    assert_eq!(chip.log, []);

    let mut chip = Chip::new([0xc8, 0x99]).with(FIRST_BLOCK, &pending(Bank::Two));
    assert_eq!(chip.run(), Outcome::UnknownChip);
    assert_eq!(chip.log, []);
}

#[test]
fn skips_a_bad_block() {
    let mut chip = Chip::esmt()
        .mark_bad(FIRST_BLOCK)
        .with(FIRST_BLOCK + 1, &pending(Bank::Two));
    assert_eq!(chip.run(), Outcome::Started);
    assert_eq!(chip.log, writes(FIRST_BLOCK + 1, 1));
}

#[test]
fn starts_the_trial_in_both_copies() {
    let second = FIRST_BLOCK + 1;
    let both = [writes(FIRST_BLOCK, 1), writes(second, 1)].concat();
    for form in [Form::Plain, Form::Encrypted] {
        let env = stored(&pending(Bank::Two), form);
        let started = early_step(&env, Bank::Two).unwrap();
        let old = stored(&phone(), form);
        let chip = Chip::esmt;
        for mut chip in [
            chip().with(FIRST_BLOCK, &env).with(second, &env),
            // The first copy counts.
            chip().with(FIRST_BLOCK, &env).with(second, &old),
            chip().with(second, &env),
        ] {
            assert_eq!(chip.run(), Outcome::Started);
            assert_eq!(chip.log, both);
            for block in [FIRST_BLOCK, second] {
                assert_eq!(chip.bytes(block), started.to_block().unwrap());
            }
            assert_eq!(chip.run(), Outcome::NoTrial);
        }
        let mut chip = chip().with(FIRST_BLOCK, &old).with(second, &env);
        assert_eq!(chip.run(), Outcome::NoTrial);
        assert_eq!(chip.log, []);
    }
    // Only a U-Boot with a second copy encrypts.
    let env = stored(&pending(Bank::Two), Form::Encrypted);
    let mut chip = Chip::esmt().with(FIRST_BLOCK, &env);
    assert_eq!(chip.run(), Outcome::Started);
    assert_eq!(chip.log, both);
}

#[test]
fn a_power_cut_with_two_copies_keeps_an_environment() {
    for form in [Form::Plain, Form::Encrypted] {
        let env = stored(&pending(Bank::Two), form);
        let started = early_step(&env, Bank::Two);
        for power in 0..10 {
            let mut chip = Chip::esmt()
                .with(FIRST_BLOCK, &env)
                .with(FIRST_BLOCK + 1, &env);
            chip.power = power;
            chip.run();
            let want = if power < 5 {
                Some(&env)
            } else {
                started.as_ref()
            };
            assert_eq!(chip.counts().as_ref(), want, "{power}");

            chip.power = usize::MAX;
            chip.run();
            assert_eq!(chip.counts(), started, "{power}");
        }
    }
}

#[test]
fn reads_an_environment_without_ecc_bytes() {
    let mut chip = Chip::esmt().with(FIRST_BLOCK, &phone());
    chip.bad_ecc = true;
    assert_eq!(chip.run(), Outcome::NoTrial);
}

#[test]
fn retries_a_failed_erase_or_program() {
    let started = early_step(&pending(Bank::Two), Bank::Two);
    for (failed, operations) in [(0, 6), (1, 7), (4, 10)] {
        let mut chip = Chip::esmt().with(FIRST_BLOCK, &pending(Bank::Two));
        chip.failures = vec![failed];
        assert_eq!(chip.run(), Outcome::Started, "{failed}");
        assert_eq!(chip.log.len(), operations);
        assert_eq!(chip.env(FIRST_BLOCK), started);
    }
}

#[test]
fn three_failed_erases_keep_the_pending_trial() {
    let mut chip = Chip::esmt().with(FIRST_BLOCK, &pending(Bank::Two));
    chip.failures = vec![0, 1, 2];
    assert_eq!(chip.run(), Outcome::WriteFailed);
    assert_eq!(chip.log, [Operation::Erase(FIRST_BLOCK); 3]);
    // The early stage starts the trial.
    assert_eq!(chip.env(FIRST_BLOCK), Some(pending(Bank::Two)));
}

#[test]
fn a_loss_ends_in_a_started_trial_of_the_backup() {
    for bank in [Bank::One, Bank::Two] {
        // Three failed program operations, each after an erase.
        let mut failed = Chip::esmt().with(FIRST_BLOCK, &pending(bank));
        failed.failures = vec![1, 3, 5];
        assert_eq!(failed.run(), Outcome::WriteFailed);

        // The power goes after the erase, and in the middle of the pages.
        for power in 1..5 {
            let mut cut = Chip::esmt().with(FIRST_BLOCK, &pending(bank));
            cut.power = power;
            assert_eq!(cut.run(), Outcome::WriteFailed);

            cut.power = usize::MAX;
            let log = cut.log.clone();
            assert_eq!(cut.run(), Outcome::ReadFailed);
            assert_eq!(cut.log, log);
            assert_eq!(cut.env(FIRST_BLOCK), None);
        }

        assert_eq!(failed.env(FIRST_BLOCK), None);
        let restored = restore(None, &pending(bank), Bank::One).unwrap();
        assert_eq!(restored.trial(), Trial::Tried(bank));
        assert_eq!(on_trial(&restored, Bank::One), bank == Bank::One);
    }
}

#[test]
fn two_planes() {
    for block in [FIRST_BLOCK, FIRST_BLOCK + 1] {
        let mut chip = Chip::new([0xc2, 0x22]);
        chip.planes = true;
        if block != FIRST_BLOCK {
            chip = chip.mark_bad(FIRST_BLOCK);
        }
        let mut chip = chip.with(block, &pending(Bank::Two));
        assert_eq!(chip.run(), Outcome::Started);
        assert_eq!(chip.env(block), early_step(&pending(Bank::Two), Bank::Two));
    }
}

#[test]
fn two_dies() {
    for id in [[0xc8, 0x0a], [0xef, 0xab]] {
        let mut chip = Chip::new(id).with(FIRST_BLOCK, &pending(Bank::Two));
        chip.dies = true;
        chip.die = 1;
        assert_eq!(chip.run(), Outcome::Started);
        assert_eq!(chip.die, 0);
    }
}

#[test]
fn a_chip_that_starts_in_continuous_read_mode() {
    let mut chip = Chip::new([0xef, 0xaa])
        .mark_bad(FIRST_BLOCK)
        .with(FIRST_BLOCK + 1, &pending(Bank::Two));
    assert_eq!(chip.run(), Outcome::Started);
    assert_eq!(chip.config[0], ECC);
}
