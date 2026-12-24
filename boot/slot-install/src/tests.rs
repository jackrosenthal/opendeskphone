use std::collections::{BTreeMap, BTreeSet};
use std::io::Cursor;
use std::string::{String, ToString};
use std::vec;
use std::vec::Vec;

use odp_boot_recovery::Error;
use odp_boot_slots::cmdline::Cause;
use odp_boot_slots::image::{self, HEADER_LEN, Header, Ram, uimage};
use odp_boot_slots::nand::{BLOCK, Nand, PAGE_LEN, PAGES_PER_BLOCK, PartFlash};
use odp_boot_slots::staged::{self, Staged};
use odp_boot_slots::{Env, Mode, Partition, Slot, Target, decide, policy, store};
use odp_boot_ubi::{self as ubi, LEB};
use opendeskphone_ota::proto::{self, MigrationProgram};
use opendeskphone_ota::{Input, Target as For};
use semver::Version;

use crate::flash::Chip;
use crate::*;

const RAM: Ram = Ram {
    kernel: 0x1000_0000..0x1100_0000,
    buffer: 0x1100_0000..0x1200_0000,
};
const fn partition(name: &'static str, first: u32, blocks: u32) -> Partition {
    Partition {
        name,
        offset: first * BLOCK,
        size: blocks * BLOCK,
    }
}
const LAYOUT: Layout = Layout {
    bootenv: partition("bootenv", 0, 8),
    kernels: [partition("kernel_a", 8, 4), partition("kernel_b", 12, 4)],
    kernel_max: 2 * BLOCK,
    ubi: partition("ubi", 16, 50),
    volumes: [
        volume("rootfs_a", Some(4)),
        volume("rootfs_b", Some(4)),
        volume("data", None),
    ],
    reserve: 4,
};
const fn volume(name: &'static str, blocks: Option<u32>) -> Volume {
    Volume { name, blocks }
}
const BLOCKS: u32 = 66;
const UBI: core::ops::Range<u32> = 16..BLOCKS;
const DATA: &[u8] = b"the phone's settings";

#[derive(Clone)]
struct Flash {
    data: Vec<u8>,
    bad: BTreeSet<u32>,
    /// The changes until the power is cut.
    power: Option<u32>,
    /// The blocks whose nth change fails.
    worn: BTreeMap<u32, u32>,
}

#[derive(Debug, PartialEq)]
enum Failure {
    Chip,
    Power,
}

impl Flash {
    fn page(&mut self, page: u32) -> &mut [u8] {
        assert!(!self.bad.contains(&(page / PAGES_PER_BLOCK)), "a bad block");
        &mut self.data[page as usize * PAGE_LEN..][..PAGE_LEN]
    }

    fn change(&mut self, block: u32) -> Result<(), Failure> {
        if let Some(power) = &mut self.power {
            *power = power.checked_sub(1).ok_or(Failure::Power)?;
        }
        match self.worn.get_mut(&block) {
            Some(0 | 1) => Err(Failure::Chip),
            Some(left) => {
                *left -= 1;
                Ok(())
            }
            None => Ok(()),
        }
    }
}

impl Nand for Flash {
    type Error = Failure;

    fn is_bad(&mut self, block: u32) -> Result<bool, Failure> {
        Ok(self.bad.contains(&block))
    }

    fn read_page(&mut self, page: u32, buf: &mut [u8; PAGE_LEN]) -> Result<(), Failure> {
        buf.copy_from_slice(self.page(page));
        Ok(())
    }

    fn program_page(&mut self, page: u32, data: &[u8; PAGE_LEN]) -> Result<(), Failure> {
        let result = self.change(page / PAGES_PER_BLOCK);
        let len = if result.is_ok() {
            PAGE_LEN
        } else {
            PAGE_LEN / 3
        };
        let out = self.page(page);
        assert!(out.iter().all(|&b| b == 0xff), "a second write to {page}");
        out[..len].copy_from_slice(&data[..len]);
        result
    }

    fn erase_block(&mut self, block: u32) -> Result<(), Failure> {
        let result = self.change(block);
        if result.is_ok() {
            for page in block * PAGES_PER_BLOCK..(block + 1) * PAGES_PER_BLOCK {
                self.page(page).fill(0xff);
            }
        }
        result
    }
}

impl NandMut for Flash {
    fn mark_bad(&mut self, block: u32) -> Result<(), Failure> {
        self.change(BLOCKS)?;
        self.bad.insert(block);
        Ok(())
    }

    fn answered(error: &Failure) -> bool {
        *error == Failure::Chip
    }
}

fn bytes(seed: u32, len: usize) -> Vec<u8> {
    let mut x = seed;
    let next = |_| {
        x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
        (x >> 16) as u8
    };
    (0..len).map(next).collect()
}

fn kernel(seed: u32) -> Vec<u8> {
    let data = bytes(seed, BLOCK as usize + 5000);
    let header = Header {
        time: 0,
        size: data.len() as u32,
        load: RAM.kernel.start,
        entry: RAM.kernel.start,
        data_crc: uimage::data_crc(&data),
        os: uimage::OS_LINUX,
        arch: uimage::ARCH_ARM,
        kind: uimage::TYPE_KERNEL,
        comp: uimage::COMP_NONE,
        name: [0; uimage::NAME_LEN],
    };
    let mut image = header.to_bytes().to_vec();
    assert_eq!(image.len(), HEADER_LEN);
    image.extend(data);
    image
}

fn rootfs(seed: u32) -> Vec<u8> {
    bytes(seed, LEB + 3000)
}

fn target(name: &str, variant: &str) -> For {
    match name {
        "rootfs" => proto::Volume {
            name: name.into(),
            slotted: true,
            ..Default::default()
        }
        .into(),
        "migrate" => MigrationProgram::default().into(),
        _ => proto::Partition {
            name: name.into(),
            slotted: name == "kernel",
            variant: variant.into(),
            ..Default::default()
        }
        .into(),
    }
}

fn version(major: u32) -> proto::Version {
    proto::Version {
        major,
        ..Default::default()
    }
}

/// A package for the model "X1" of images, each with its partition or volume
/// and its variant.
fn file(min_loader: Option<u32>, images: &[(&str, &str, &[u8])]) -> Vec<u8> {
    let names: Vec<String> = images
        .iter()
        .map(|(n, v, _)| std::format!("{n}{v}.img"))
        .collect();
    let inputs = images
        .iter()
        .zip(&names)
        .map(|((name, variant, data), entry)| Input {
            entry,
            target: target(name, variant),
            data,
        });
    let inputs: Vec<_> = inputs.collect();
    let mut out = Cursor::new(Vec::new());
    let min_loader = min_loader.map(version);
    opendeskphone_ota::write(&mut out, &["X1", "X2"], version(7), min_loader, &inputs).unwrap();
    out.into_inner()
}

fn package(seed: u32) -> Vec<u8> {
    let (kernel, rootfs) = (kernel(seed), rootfs(seed));
    let other = bytes(9, 100);
    file(
        Some(2),
        &[
            ("migrate", "", &other),
            ("kernel", "", &kernel),
            ("rootfs", "", &rootfs),
            ("recovery", "", &other),
        ],
    )
}

fn check_as<'a>(file: &'a [u8], model: &str, variant: &str) -> Result<Package<'a>, Error> {
    let phone = Phone {
        model,
        variant,
        loader: Version::new(2, 0, 0),
        ram: &RAM,
    };
    Package::check(file, &phone, &mut || ())
}

fn check(file: &[u8]) -> Result<Package<'_>, Error> {
    check_as(file, "X1", "")
}

fn blank() -> Flash {
    Flash {
        data: vec![0xff; (BLOCKS * BLOCK) as usize],
        bad: BTreeSet::new(),
        power: None,
        worn: BTreeMap::new(),
    }
}

/// The boot state's partition.
fn bootenv(flash: &mut Flash) -> PartFlash<'_, Flash> {
    PartFlash {
        nand: flash,
        part: LAYOUT.bootenv,
    }
}

/// Ends the trial of the slot in use.
fn confirm(flash: &mut Flash) {
    let mut state = store::load(&mut bootenv(flash));
    let mut env = state.env.clone().unwrap();
    policy::confirm(&mut env);
    store::save(&mut bootenv(flash), &mut state, &env).unwrap();
}

/// A phone with settings and the firmware `package(1)` in slot A.
fn phone(bad: &[u32]) -> Flash {
    let mut flash = blank();
    flash.bad.extend(bad);
    let file = package(1);
    let slot = install(&mut flash, &check(&file).unwrap(), &LAYOUT, |_| ());
    assert_eq!(slot, Ok(Slot::A));
    confirm(&mut flash);
    let source = |out: &mut [u8]| {
        out.copy_from_slice(DATA);
        Ok::<_, ()>(())
    };
    ubi::replace(
        &mut Chip(&mut flash),
        UBI,
        b"data",
        DATA.len(),
        source,
        |_| (),
    )
    .unwrap();
    flash
}

fn is_whole(flash: &mut Flash, slot: Slot, seed: u32) -> bool {
    let part = LAYOUT.kernels[slot as usize];
    let mut buf = vec![0; 2 * BLOCK as usize];
    let kernel = kernel(seed);
    if image::read(&RAM, flash, &part, &mut buf).is_err() || !buf.starts_with(&kernel) {
        return false;
    }
    let name = LAYOUT.volumes[slot as usize].name.as_bytes();
    let mut chip = Chip(flash);
    let Ok(volume) = ubi::Volume::attach(&mut chip, UBI, name) else {
        return false;
    };
    rootfs(seed).chunks(LEB).zip(0..).all(|(want, leb)| {
        let mut data = vec![0; want.len()];
        volume.read(&mut chip, leb, 0, &mut data).is_ok() && data == want
    })
}

fn has_settings(flash: &mut Flash) -> bool {
    let mut chip = Chip(flash);
    let mut data = vec![0; DATA.len()];
    let volume = ubi::Volume::attach(&mut chip, UBI, b"data").unwrap();
    volume.read(&mut chip, 0, 0, &mut data).is_ok() && data == DATA
}

/// What the loader starts next.
fn start(flash: &mut Flash) -> (Target, Mode) {
    let env: Option<Env> = store::load(&mut bootenv(flash)).env;
    let decision = decide(env.as_ref(), |slot| {
        let mut buf = vec![0; 2 * BLOCK as usize];
        image::read(&RAM, flash, &LAYOUT.kernels[slot as usize], &mut buf).is_ok()
    });
    (decision.target, decision.mode)
}

#[test]
fn installs_into_the_slot_that_is_not_confirmed() {
    let mut flash = phone(&[]);
    for (slot, seed) in [(Slot::B, 2), (Slot::A, 3), (Slot::B, 4)] {
        let file = package(seed);
        let mut shown = Vec::new();
        let result = install(&mut flash, &check(&file).unwrap(), &LAYOUT, |p| {
            shown.push(p)
        });
        assert_eq!(result, Ok(slot));
        assert!(shown.is_sorted() && shown.last() == Some(&100));
        assert_eq!(start(&mut flash), (Target::Slot(slot), Mode::Trial));
        assert!(is_whole(&mut flash, slot, seed));
        assert!(is_whole(&mut flash, slot.other(), seed - 1));
        assert!(has_settings(&mut flash));
        confirm(&mut flash);
    }
}

/// Cuts the power at each change of an installation of `package(2)`.
fn cut_everywhere(before: &Flash, slot: Slot, keeps_other: bool) {
    let file = package(2);
    let package = check(&file).unwrap();
    for power in 0.. {
        let mut flash = before.clone();
        flash.power = Some(power);
        let result = install(&mut flash, &package, &LAYOUT, |_| ());
        flash.power = None;
        if result.is_ok() {
            assert!(power > 100);
            return;
        }
        assert_eq!(result, Err(Error::WriteTimeout), "change {power}");
        match start(&mut flash).0 {
            Target::Slot(s) if s == slot => assert!(is_whole(&mut flash, slot, 2)),
            Target::Slot(s) => assert!(keeps_other && is_whole(&mut flash, s, 1)),
            Target::Recovery => assert!(!keeps_other),
        }
        let result = install(&mut flash, &package, &LAYOUT, |_| ());
        let slot = result.unwrap_or_else(|e| panic!("change {power}: {e}"));
        assert!(is_whole(&mut flash, slot, 2), "change {power}");
        assert!(!keeps_other || has_settings(&mut flash));
    }
}

#[test]
fn power_cuts() {
    cut_everywhere(&phone(&[]), Slot::B, true);
}

#[test]
fn power_cuts_without_volumes() {
    cut_everywhere(&blank(), Slot::A, false);
}

#[test]
fn works_around_bad_blocks() {
    // In each partition of slot B, at the start and in the middle.
    let mut flash = phone(&[4, 12, 14, 16, 30]);
    // One fails in an erase, one in a write, and one in the boot state.
    flash.worn.extend([(20, 1), (40, 5), (5, 1)]);
    let file = package(2);
    let result = install(&mut flash, &check(&file).unwrap(), &LAYOUT, |_| ());
    assert_eq!(result, Ok(Slot::B));
    assert_eq!(start(&mut flash), (Target::Slot(Slot::B), Mode::Trial));
    assert!(is_whole(&mut flash, Slot::B, 2) && is_whole(&mut flash, Slot::A, 1));
    assert!(has_settings(&mut flash));

    // The kernel's blocks fail in an erase and in a write.
    let mut flash = phone(&[]);
    flash.worn.extend([(12, 1), (13, 2)]);
    let result = install(&mut flash, &check(&file).unwrap(), &LAYOUT, |_| ());
    assert_eq!(result, Ok(Slot::B));
    assert!(is_whole(&mut flash, Slot::B, 2));

    // Too many fail.
    let mut flash = phone(&[]);
    flash.worn.extend((12..16).map(|block| (block, 2)));
    let result = install(&mut flash, &check(&file).unwrap(), &LAYOUT, |_| ());
    assert!(matches!(result, Err(Error::BadBlocks { .. })), "{result:?}");
    assert_eq!(start(&mut flash), (Target::Slot(Slot::A), Mode::Good));
}

#[test]
fn too_large_for_the_slot() {
    let mut flash = phone(&[]);
    let before = flash.data.clone();
    let rootfs = bytes(1, 4 * LEB + 1);
    let file = file(None, &[("kernel", "", &kernel(1)), ("rootfs", "", &rootfs)]);
    assert_eq!(
        install(&mut flash, &check(&file).unwrap(), &LAYOUT, |_| ()),
        Err(Error::TooLarge {
            limit: 4 * LEB,
            got: 4 * LEB + 1,
        })
    );
    assert!(flash.data == before);
}

#[test]
fn refuses_other_and_damaged_files() {
    let message = |file: &[u8]| check(file).map(|_| ()).unwrap_err().to_string();
    let good = package(1);
    assert_eq!(message(b"<html>"), "Unknown file format");
    assert_eq!(message(&good[..good.len() / 2]), "File truncated");
    assert_eq!(message(&good[..good.len() - 1]), "File truncated");
    assert_eq!(
        check_as(&good, "Y1", "").unwrap_err().to_string(),
        "Incorrect model.  Expected Y1, got X1, X2."
    );
    // The images cover all but the manifest and zip's headers.
    for at in (0..good.len()).step_by(997) {
        let mut bad = good.clone();
        bad[at] ^= 0x10;
        let package = check(&bad);
        if at > 1000 && at < good.len() - 1000 {
            assert!(package.is_err(), "byte {at}");
        }
    }

    let (kernel, rootfs) = (kernel(1), rootfs(1));
    let both = [("kernel", "", &kernel[..]), ("rootfs", "", &rootfs)];
    assert_eq!(
        message(&file(Some(3), &both)),
        "Loader too old.  3.0.0 required, 2.0.0 installed."
    );
    assert_eq!(
        message(&file(None, &both[..1])),
        "Missing from file: rootfs"
    );
    let twice = [both[0], both[1], ("other", "", &[1])];
    assert_eq!(message(&file(None, &twice)), "Invalid data: other.img");
    let swapped = [("kernel", "", &rootfs[..]), ("rootfs", "", &rootfs)];
    assert_eq!(message(&file(None, &swapped)), "Invalid data: kernel.img");
}

#[test]
fn takes_the_kernel_of_the_board() {
    let (plain, special, rootfs) = (kernel(1), kernel(2), rootfs(1));
    let file = file(
        None,
        &[
            ("kernel", "", &plain),
            ("kernel", "swapped", &special),
            ("rootfs", "", &rootfs),
        ],
    );
    for (variant, want) in [("", &plain), ("swapped", &special), ("else", &plain)] {
        let mut got = vec![0; want.len()];
        let package = check_as(&file, "X2", variant).unwrap();
        package.kernel.open().unwrap().fill(&mut got).unwrap();
        assert!(got == *want, "{variant}");
    }
}

/// A start by the loader and the recovery program, up to the point where
/// the return to stock erases the file: whether the return goes on.
fn recovery_returns(flash: &mut Flash, has_key: bool) -> bool {
    let mut cause = Cause::Key;
    if !has_key {
        let mut state = store::load(&mut bootenv(flash));
        let env = state.env.clone();
        let decision = decide(env.as_ref(), |slot| {
            let mut buf = vec![0; 2 * BLOCK as usize];
            image::read(&RAM, flash, &LAYOUT.kernels[slot as usize], &mut buf).is_ok()
        });
        if decision.save && store::save(&mut bootenv(flash), &mut state, &decision.env).is_err() {
            return false;
        }
        if decision.target != Target::Recovery {
            return false;
        }
        cause = match env.as_ref().is_some_and(policy::recovery_requested) {
            true => Cause::Request,
            false => Cause::NoSlot,
        };
    }
    matches!(take_staged(flash, LAYOUT.bootenv, cause), Some(Ok(_)))
}

/// The later ways into recovery, with a phone on which `flash` stopped.
fn later_starts(flash: &Flash, what: &str) {
    let change = |flash: &mut Flash, change: fn(&mut Env)| {
        change_env(flash, LAYOUT.bootenv, change).unwrap();
    };
    let mut requested = flash.clone();
    change(&mut requested, |env| {
        policy::request_recovery(env).unwrap();
    });
    let mut without_slots = flash.clone();
    for slot in [Slot::A, Slot::B] {
        without_slots
            .erase_block(LAYOUT.kernels[slot as usize].offset / BLOCK)
            .unwrap();
    }
    for (way, mut flash, has_key) in [
        ("key", flash.clone(), true),
        ("request", requested, false),
        ("no slot", without_slots, false),
    ] {
        assert!(!recovery_returns(&mut flash, has_key), "{what}, {way}");
        assert!(!recovery_returns(&mut flash, false), "{what}, {way}, again");
    }
    let mut installed = flash.clone();
    install(
        &mut installed,
        &check(&package(2)).unwrap(),
        &LAYOUT,
        |_| (),
    )
    .unwrap();
    change(&mut installed, |env| {
        env.set("odp_recovery", b"1").unwrap();
    });
    assert!(!recovery_returns(&mut installed, false), "{what}, install");
}

#[test]
fn a_return_to_stock_follows_only_its_request() {
    let staged = Staged {
        slot: Slot::B,
        size: 1000,
        sha256: [7; 32],
        other_model: false,
    };
    let request = |flash: &mut Flash| {
        change_env(flash, LAYOUT.bootenv, |env| {
            policy::invalidate(env, Slot::B);
            policy::request_return(env, staged.to_string().as_bytes()).unwrap();
        })
    };
    let phone = phone(&[]);
    let mut asked = phone.clone();
    request(&mut asked).unwrap();

    // A cut in the updater's save: the request is whole or absent.
    for power in 0.. {
        let mut flash = phone.clone();
        flash.power = Some(power);
        let result = request(&mut flash);
        flash.power = None;
        let env = store::load(&mut bootenv(&mut flash)).env.unwrap();
        let is_whole = env.get(staged::VARIABLE).is_some();
        assert_eq!(policy::recovery_requested(&env), is_whole);
        assert_eq!(recovery_returns(&mut flash, false), is_whole);
        later_starts(&flash, &std::format!("the request, change {power}"));
        if result.is_ok() {
            break;
        }
    }

    // A cut in the loader's save or in the program's.
    for power in 0.. {
        let mut flash = asked.clone();
        flash.power = Some(power);
        let returns = recovery_returns(&mut flash, false);
        flash.power = None;
        let env = store::load(&mut bootenv(&mut flash)).env.unwrap();
        if !returns && policy::recovery_requested(&env) {
            // The loader's save never happened, so the request stands.
            assert!(recovery_returns(&mut flash, false), "change {power}");
        }
        later_starts(&flash, &std::format!("recovery, change {power}"));
        if returns {
            break;
        }
    }

    // The key first, with the request pending.
    let mut flash = asked.clone();
    assert!(!recovery_returns(&mut flash, true));
    later_starts(&flash, "the key first");
}
