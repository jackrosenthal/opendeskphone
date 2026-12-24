use std::cell::RefCell;
use std::collections::BTreeSet;
use std::io::Cursor;
use std::rc::Rc;

use odp_edge_b_boot::image::uimage::{self, HEADER_LEN, Header};
use odp_edge_b_boot::layout::{
    BLOCK, BOOTENV, KERNEL_A, LOADER, PAGE, Placement, RECOVERY, UBI, UBI_LEB,
};
use odp_edge_b_boot::mtd0::sample;
use odp_edge_b_boot::scan::{self, PAGES_PER_BLOCK, Snapshot, State};
use odp_edge_b_boot::store::{RECORD, Record};
use odp_edge_b_boot::{Env, Slot, SlotPartition, mtd0, policy, store};
use opendeskphone_hal::memnand::Op as NandOp;
use opendeskphone_hal::{Mtd, UbiVolumeInfo};
use opendeskphone_ota::proto::{self, Version};
use opendeskphone_ota::{Input, Target as OtaTarget};
use opendeskphone_state::Model;

use odp_edge_b_stock::{self as stock_code, restore, ubootenv};

use super::*;
use crate::install::{Installed, Options, Target, Updater};
use crate::memnand::{self, MemNand, put_mtd0, stock_file};
use opendeskphone_hal::MtdFlash;

const GOOD_A: &str = "root=/dev/ubiblock0_0 odp.slot=a odp.boot=good odp.loader=3.3.0";
const RECOVERY_BOOT: &str = "odp.boot=recovery odp.loader=3.3.0";

fn version(major: u32, minor: u32, patch: u32) -> Version {
    Version {
        major,
        minor,
        patch,
        ..Default::default()
    }
}

fn kernel(len: usize, seed: u8) -> Vec<u8> {
    let data: Vec<u8> = (0..len).map(|i| (i as u8).wrapping_mul(seed)).collect();
    let h = Header {
        time: 0,
        size: len as u32,
        load: 0xcc00_0040,
        entry: 0xcc00_0040,
        data_crc: uimage::data_crc(&data),
        os: uimage::OS_LINUX,
        arch: uimage::ARCH_ARM,
        kind: uimage::TYPE_KERNEL,
        comp: uimage::COMP_NONE,
        name: [0; uimage::NAME_LEN],
    };
    let mut image = h.to_bytes().to_vec();
    image.extend_from_slice(&data);
    image
}

fn partition(name: &str, slotted: bool) -> OtaTarget {
    proto::Partition {
        name: name.into(),
        slotted,
        ..Default::default()
    }
    .into()
}

fn rootfs() -> OtaTarget {
    proto::Volume {
        name: "rootfs".into(),
        slotted: true,
        ..Default::default()
    }
    .into()
}

struct Images {
    kernel: Vec<u8>,
    rootfs: Vec<u8>,
    recovery: Vec<u8>,
}

fn images() -> Images {
    Images {
        kernel: kernel(3 * BLOCK as usize + 100, 3),
        rootfs: (0..200_000u32).map(|i| (i % 249) as u8).collect(),
        recovery: kernel(BLOCK as usize + 7, 5),
    }
}

fn package(models: &[&str], min_loader: Option<Version>, inputs: &[Input]) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    opendeskphone_ota::write(&mut out, models, version(3, 4, 0), min_loader, inputs).unwrap();
    out.into_inner()
}

fn firmware(i: &Images) -> Vec<u8> {
    package(
        &["B10"],
        None,
        &[
            Input {
                entry: "kernel.uimage",
                target: partition("kernel", true),
                data: &i.kernel,
            },
            Input {
                entry: "rootfs.squashfs",
                target: rootfs(),
                data: &i.rootfs,
            },
            Input {
                entry: "recovery.uimage",
                target: partition("recovery", false),
                data: &i.recovery,
            },
        ],
    )
}

fn env(pairs: &[(&str, &str)]) -> Env {
    let mut e = Env::new();
    for (k, v) in pairs {
        e.set(k, v.as_bytes()).unwrap();
    }
    e
}

fn put_env(nand: &mut MemNand, e: &Env) {
    let mut part = nand.open(BOOTENV.name).unwrap();
    let mut flash = MtdFlash(part.as_mut());
    let mut loaded = store::load(&mut flash);
    store::save(&mut flash, &mut loaded, e).unwrap();
}

fn get_env(nand: &mut MemNand) -> Env {
    let mut part = nand.open(BOOTENV.name).unwrap();
    store::load(&mut MtdFlash(part.as_mut())).env.unwrap()
}

/// A B10 after the flip, running slot A, confirmed, with slot B holding
/// 3.2.0.
fn phone() -> MemNand {
    phone_on(memnand::edge_b())
}

/// [`phone`] on `nand`.
fn phone_on(mut nand: MemNand) -> MemNand {
    put_env(
        &mut nand,
        &env(&[("odp_slot", "a"), ("odp_a", "3.3.0"), ("odp_b", "3.2.0")]),
    );
    put_mtd0(&nand, &sample::flipped(&[], &old()).0);
    nand
}

fn updater<'a>(nand: &'a mut MemNand, cmdline: &str, dir: &std::path::Path) -> Updater<'a> {
    Updater::new(nand, Model::B10, cmdline, dir)
}

fn start(nand: &MemNand, part: &str, len: usize) -> Vec<u8> {
    nand.contents(part)[..len].to_vec()
}

#[test]
fn installs_into_the_slot_not_running() {
    let dir = tempfile::tempdir().unwrap();
    let i = images();
    for (cmdline, slot) in [(GOOD_A, Slot::B), ("odp.slot=b odp.boot=good", Slot::A)] {
        let mut nand = phone();
        let done = updater(&mut nand, cmdline, dir.path())
            .install_eff(&firmware(&i)[..])
            .unwrap();
        assert_eq!(done.version, "3.4.0");
        assert!(matches!(done.target, Target::Slot { slot: s, .. } if s == bank(slot)));
        let k = slot.partition().name;
        assert_eq!(start(&nand, k, i.kernel.len()), i.kernel);
        assert_eq!(
            nand.volume(&format!("rootfs_{}", slot.name())),
            Some(i.rootfs.clone())
        );
        assert_eq!(start(&nand, RECOVERY.name, i.recovery.len()), i.recovery);
        let e = get_env(&mut nand);
        assert_eq!(policy::version(&e, slot), Some(&b"3.4.0"[..]));
        assert_eq!(e.get("odp_slot"), Some(slot.name().as_bytes()));
        assert!(policy::on_trial(&e));
        assert_eq!(e.get("bootcount"), Some(&b"0"[..]));
    }
}

#[test]
fn slot_choice() {
    let running = |cmdline| Running::from_cmdline(cmdline).unwrap();
    let confirmed_a = env(&[("odp_slot", "a"), ("odp_a", "1"), ("odp_b", "2")]);
    let trial_b = env(&[
        ("odp_slot", "b"),
        ("odp_a", "1"),
        ("odp_b", "2"),
        ("upgrade_available", "1"),
    ]);
    let empty_b = env(&[("odp_slot", "b"), ("odp_a", "1")]);
    for (cmdline, e, want) in [
        ("odp.slot=a odp.boot=good", &confirmed_a, Some(Slot::B)),
        ("odp.slot=b odp.boot=good", &confirmed_a, Some(Slot::A)),
        ("odp.slot=b odp.boot=trial", &trial_b, None),
        ("odp.slot=a odp.boot=good odp.rollback=b", &trial_b, None),
        ("odp.boot=recovery", &confirmed_a, Some(Slot::B)),
        ("odp.boot=recovery", &trial_b, Some(Slot::B)),
        ("odp.boot=xmodem", &empty_b, Some(Slot::A)),
        ("odp.boot=recovery", &Env::new(), Some(Slot::A)),
    ] {
        let got = package::target(&running(cmdline), e);
        match want {
            Some(s) => assert_eq!(got.unwrap(), s, "{cmdline} {e:?}"),
            None => assert!(matches!(got, Err(UpdateError::Refused(_))), "{cmdline}"),
        }
    }
}

#[test]
fn refusals_leave_the_flash_alone() {
    let dir = tempfile::tempdir().unwrap();
    let i = images();
    let input = |entry, target, data| Input {
        entry,
        target,
        data,
    };
    let k = || input("kernel.uimage", partition("kernel", true), &i.kernel[..]);
    let r = || input("rootfs.squashfs", rootfs(), &i.rootfs[..]);
    let loader = vec![9u8; BLOCK as usize + 1];
    let big = kernel(7 * BLOCK as usize, 1);
    let cases: Vec<(&str, Vec<u8>, &str)> = vec![
        (
            "another model",
            package(&["B20"], None, &[k(), r()]),
            "wrong",
        ),
        (
            "an unknown target",
            package(
                &["B10"],
                None,
                &[k(), r(), input("f", partition("factory", false), b"x")],
            ),
            "image",
        ),
        (
            "a newer loader",
            package(&["B10"], Some(version(3, 3, 1)), &[k(), r()]),
            "refused",
        ),
        (
            "no root file system",
            package(&["B10"], None, &[k()]),
            "image",
        ),
        (
            "a loader too big for a copy",
            package(
                &["B10"],
                None,
                &[
                    k(),
                    r(),
                    input("l", proto::Loader::default().into(), &loader),
                ],
            ),
            "layout",
        ),
        (
            "a kernel too big",
            package(
                &["B10"],
                None,
                &[input("k", partition("kernel", true), &big), r()],
            ),
            "layout",
        ),
        (
            "a kernel that is not a uImage",
            package(
                &["B10"],
                None,
                &[input("k", partition("kernel", true), &[0x55; 4096]), r()],
            ),
            "image",
        ),
    ];
    for (what, pkg, kind) in cases {
        let mut nand = phone();
        let before = nand.snapshot();
        let e = updater(&mut nand, GOOD_A, dir.path())
            .install_eff(&pkg[..])
            .unwrap_err();
        let ok = match kind {
            "wrong" => matches!(e, UpdateError::WrongModel { .. }),
            "image" => matches!(e, UpdateError::Image(_)),
            "refused" => matches!(e, UpdateError::Refused(_)),
            _ => matches!(e, UpdateError::Layout(_)),
        };
        assert!(ok, "{what}: {e}");
        assert!(nand.snapshot() == before, "{what}: flash changed");
    }

    let mut nand = phone();
    put_env(
        &mut nand,
        &env(&[
            ("odp_slot", "a"),
            ("odp_a", "3.3.0"),
            ("upgrade_available", "1"),
        ]),
    );
    let before = nand.snapshot();
    let e = updater(&mut nand, "odp.slot=a odp.boot=trial", dir.path())
        .install_eff(&firmware(&i)[..])
        .unwrap_err();
    assert!(matches!(e, UpdateError::Refused(_)), "{e}");
    assert!(nand.snapshot() == before);

    let mut nand = phone();
    let pkg = package(&["B10"], Some(version(3, 3, 0)), &[k(), r()]);
    updater(&mut nand, GOOD_A, dir.path())
        .install_eff(&pkg[..])
        .unwrap();
}

#[test]
fn allow_other_model_takes_another_models_package() {
    let dir = tempfile::tempdir().unwrap();
    let i = images();
    let input = |entry, target, data| Input {
        entry,
        target,
        data,
    };
    let k = || input("kernel.uimage", partition("kernel", true), &i.kernel[..]);
    let r = || input("rootfs.squashfs", rootfs(), &i.rootfs[..]);
    let other = || Options {
        allow_other_model: true,
        ..Default::default()
    };
    let mut nand = phone();
    let done = updater(&mut nand, GOOD_A, dir.path())
        .options(other())
        .install_eff(&package(&["B20"], None, &[k(), r()])[..])
        .unwrap();
    assert!(matches!(done.target, Target::Slot { slot: Bank::B, .. }));
    assert_eq!(nand.volume("rootfs_b"), Some(i.rootfs.clone()));

    // The loader check still refuses.
    let mut nand = phone();
    let newer = package(&["B20"], Some(version(3, 3, 1)), &[k(), r()]);
    let e = updater(&mut nand, GOOD_A, dir.path())
        .options(other())
        .install_eff(&newer[..])
        .unwrap_err();
    assert!(matches!(e, UpdateError::Refused(_)), "{e}");
}

#[test]
fn a_bad_image_leaves_the_slot_invalid() {
    let dir = tempfile::tempdir().unwrap();
    let i = images();
    let mut pkg = firmware(&i);
    // A byte of the root file system's compressed data, after its name in
    // the manifest and in its local header.
    let name = b"rootfs.squashfs";
    let mut found = pkg
        .windows(name.len())
        .enumerate()
        .filter(|(_, w)| w == name);
    let at = found.nth(1).unwrap().0 + name.len() + 20;
    pkg[at] ^= 0x55;
    let mut nand = phone();
    assert!(
        updater(&mut nand, GOOD_A, dir.path())
            .install_eff(&pkg[..])
            .is_err()
    );
    let e = get_env(&mut nand);
    assert_eq!(policy::version(&e, Slot::B), None);
    assert_eq!(e.get("odp_slot"), Some(&b"a"[..]));
    assert!(!policy::on_trial(&e));
}

#[test]
fn recovery_only_from_a_confirmed_slot() {
    let dir = tempfile::tempdir().unwrap();
    let i = images();
    let old = kernel(BLOCK as usize, 7);

    let mut nand = phone();
    nand.load(RECOVERY.name, &old);
    let done = updater(&mut nand, "odp.boot=recovery odp.loader=3.3.0", dir.path())
        .install_eff(&firmware(&i)[..])
        .unwrap();
    assert!(matches!(done.target, Target::Slot { slot: Bank::B, .. }));
    assert_eq!(start(&nand, RECOVERY.name, old.len()), old);

    let mut nand = phone();
    nand.load(RECOVERY.name, &copies(&i.recovery));
    let erases = nand.erases(RECOVERY.name);
    updater(&mut nand, GOOD_A, dir.path())
        .install_eff(&firmware(&i)[..])
        .unwrap();
    assert_eq!(nand.erases(RECOVERY.name), erases);

    // A trial confirmed since boot.
    let mut nand = phone();
    nand.load(RECOVERY.name, &old);
    updater(
        &mut nand,
        "odp.slot=a odp.boot=trial odp.loader=3.3.0",
        dir.path(),
    )
    .install_eff(&firmware(&i)[..])
    .unwrap();
    let both = copies(&i.recovery);
    assert_eq!(start(&nand, RECOVERY.name, both.len()), both);
}

/// Half of the small `recovery` partition of [`phone`].
const HALF: usize = 3 * BLOCK as usize;

/// Two copies of a recovery image, as the partition holds them.
fn copies(image: &[u8]) -> Vec<u8> {
    let mut data = vec![0xff; HALF];
    data[..image.len()].copy_from_slice(image);
    [&data, image].concat()
}

#[test]
fn a_cut_leaves_one_copy_of_the_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let i = images();
    let old = kernel(BLOCK as usize, 7);
    let fresh = || {
        let nand = phone();
        nand.load(RECOVERY.name, &copies(&old));
        nand
    };
    let mut nand = fresh();
    nand.record_ops();
    updater(&mut nand, GOOD_A, dir.path())
        .install_eff(&firmware(&i)[..])
        .unwrap();
    let ops = nand.take_ops().len();
    for cut in 0..ops as u64 {
        let mut nand = fresh();
        nand.cut_after(cut, cut);
        let _ = updater(&mut nand, GOOD_A, dir.path()).install_eff(&firmware(&i)[..]);
        nand.power_on();
        let data = nand.contents(RECOVERY.name);
        let is_whole = |image: &[u8]| data.starts_with(image) || data[HALF..].starts_with(image);
        assert!(is_whole(&old) || is_whole(&i.recovery), "cut {cut}");
    }
}

#[test]
fn the_recovery_goes_around_failing_blocks() {
    let dir = tempfile::tempdir().unwrap();
    // A half has 3 blocks, and the image takes 2.
    let mut i = images();
    i.recovery = kernel(BLOCK as usize + 1, 9);
    let install =
        |nand: &mut MemNand| updater(nand, GOOD_A, dir.path()).install_eff(&firmware(&i)[..]);
    let mut good = Vec::new();
    for block in (0..6).filter(|b| b % 3 != 2) {
        let mut nand = phone();
        nand.corrupt_writes(RECOVERY.name, block);
        install(&mut nand).unwrap();
        assert!(nand.is_bad(RECOVERY.name, block));
        good.push(recovery_copies(&nand, &i.recovery));
    }
    assert_eq!(good, [2; 4]);

    for (blocks, want) in [([0, 1], Some(1)), ([3, 4], Some(1)), ([1, 4], Some(2))] {
        let mut nand = phone();
        for block in blocks {
            nand.fail_erases(RECOVERY.name, block);
        }
        let done = install(&mut nand);
        assert_eq!(done.is_ok(), want.is_some(), "{blocks:?}");
        assert_eq!(recovery_copies(&nand, &i.recovery), want.unwrap_or(0));
    }

    let mut nand = phone();
    for block in 0..6 {
        nand.fail_erases(RECOVERY.name, block);
    }
    install(&mut nand).unwrap_err();
}

/// The halves of the partition that hold `image` in their good blocks.
fn recovery_copies(nand: &MemNand, image: &[u8]) -> usize {
    let data = nand.contents(RECOVERY.name);
    let blocks: Vec<_> = data.chunks(BLOCK as usize).enumerate().collect();
    let good = |half: &[(usize, &[u8])]| {
        let good = half.iter().filter(|(b, _)| !nand.is_bad(RECOVERY.name, *b));
        good.flat_map(|(_, d)| *d).copied().collect::<Vec<_>>()
    };
    let halves = blocks.chunks(3).map(good);
    halves.filter(|half| half.starts_with(image)).count()
}

#[test]
fn a_large_recovery_has_one_copy() {
    let dir = tempfile::tempdir().unwrap();
    let mut i = images();
    i.recovery = kernel(HALF, 9);
    let mut nand = phone();
    updater(&mut nand, GOOD_A, dir.path())
        .install_eff(&firmware(&i)[..])
        .unwrap();
    assert_eq!(start(&nand, RECOVERY.name, i.recovery.len()), i.recovery);
}

#[test]
fn a_staged_slot_commits_after_a_read_back() {
    let dir = tempfile::tempdir().unwrap();
    let i = images();
    let mut nand = phone();
    let staged = updater(&mut nand, GOOD_A, dir.path())
        .stage_eff(&firmware(&i)[..])
        .unwrap();
    assert_eq!(policy::version(&get_env(&mut nand), Slot::B), None);

    let mut damaged = nand.clone_contents();
    damaged.flip_bit("kernel_b", 1000);
    let e = updater(&mut damaged, GOOD_A, dir.path())
        .commit(&staged)
        .unwrap_err();
    assert!(matches!(e, UpdateError::Verify(_)), "{e}");
    assert_eq!(policy::version(&get_env(&mut damaged), Slot::B), None);

    updater(&mut nand, GOOD_A, dir.path())
        .commit(&staged)
        .unwrap();
    let e = get_env(&mut nand);
    assert_eq!(policy::version(&e, Slot::B), Some(&b"3.4.0"[..]));
    assert!(policy::on_trial(&e));
}

#[test]
fn a_slot_reads_as_the_package_it_holds() {
    let dir = tempfile::tempdir().unwrap();
    let package = firmware(&images());
    let info = package_info(Model::B10, &package, "").unwrap();
    assert_eq!(
        (info.models, &info.version[..]),
        (vec!["B10".into()], "3.4.0")
    );
    let mut nand = phone();
    updater(&mut nand, GOOD_A, dir.path())
        .install_eff(&package[..])
        .unwrap();
    let trial_b = Running::from_cmdline("odp.slot=b odp.boot=trial").unwrap();
    assert_eq!(running_image(&mut nand, &trial_b).unwrap(), info.image);

    let recovery = Running::from_cmdline(RECOVERY_BOOT).unwrap();
    let e = running_image(&mut nand, &recovery).unwrap_err();
    assert!(matches!(e, UpdateError::Refused(_)), "{e}");
    assert!(package_info(Model::B10, &loader_package(&old(), version(3, 4, 0)), "").is_err());
    assert!(package_info(Model::B10, &package[..100], "").is_err());
}

#[test]
fn confirm_ends_only_the_running_trial() {
    let trial_b = env(&[
        ("odp_slot", "b"),
        ("odp_a", "1"),
        ("odp_b", "2"),
        ("upgrade_available", "1"),
        ("bootcount", "1"),
    ]);
    for (cmdline, want) in [
        ("odp.slot=b odp.boot=trial", true),
        ("odp.slot=a odp.boot=good odp.rollback=b", false),
        ("odp.boot=recovery", false),
    ] {
        let mut nand = phone();
        put_env(&mut nand, &trial_b);
        let running = Running::from_cmdline(cmdline).unwrap();
        assert_eq!(confirm(&mut nand, &running).unwrap(), want, "{cmdline}");
        assert_eq!(policy::on_trial(&get_env(&mut nand)), !want, "{cmdline}");
    }
}

#[test]
fn a_failed_save_moves_to_the_next_block() {
    let mut nand = memnand::edge_b();
    nand.fail_erases(BOOTENV.name, 0);
    request_recovery(&mut nand).unwrap();
    assert!(nand.is_bad(BOOTENV.name, 0));
    assert_eq!(get_env(&mut nand).get("odp_recovery"), Some(&b"1"[..]));
}

#[test]
fn repair_saves_what_the_loader_reads() {
    let mut nand = phone();
    let before = get_env(&mut nand);
    let mut part = nand.open(BOOTENV.name).unwrap();
    let mut flash = MtdFlash(part.as_mut());
    let loaded = store::load(&mut flash);
    let next = (store::next_block(&mut flash, &loaded).unwrap().unwrap() / BLOCK as u64) as usize;
    drop(part);
    nand.fail_erases(BOOTENV.name, next);
    repair(&mut nand).unwrap();
    assert!(nand.is_bad(BOOTENV.name, next));
    assert_eq!(get_env(&mut nand), before);

    let mut blank = memnand::edge_b();
    repair(&mut blank).unwrap();
    assert_eq!(get_env(&mut blank), policy::default_env());
}

#[test]
fn ubi_is_formatted_unless_it_holds_the_layout() {
    let layout = memnand::edge_b().ubi_volumes(UBI.name).unwrap();
    let stock = phone();
    stock.stock_ubi(b"stock firmware");
    stock.fail_erases(UBI.name, 1);
    let other = phone();
    other.set_ubi_volumes(vec![UbiVolumeInfo {
        id: 0,
        name: "rootfs".into(),
        size: 100 * u64::from(UBI_LEB),
        is_static: false,
    }]);
    let small = phone();
    let mut vols = layout.clone();
    vols[1].size -= u64::from(UBI_LEB);
    small.set_ubi_volumes(vols);
    for (what, mut nand, formats) in [
        ("the layout", phone(), false),
        ("stock data", stock.clone(), true),
        ("other volumes", other, true),
        ("a small root volume", small, true),
    ] {
        nand.ubi_detach(UBI.name).unwrap();
        let erases = nand.erases(UBI.name);
        assert_eq!(
            ubi::prepare(&mut nand, &mut |_| {}).unwrap(),
            formats,
            "{what}"
        );
        assert_eq!(nand.erases(UBI.name) > erases, formats, "{what}");
        assert_eq!(nand.ubi_volumes(UBI.name).unwrap(), layout, "{what}");
    }
    assert!(stock.is_bad(UBI.name, 1));
}

#[test]
fn recovery_installs_over_stock_firmware() {
    let dir = tempfile::tempdir().unwrap();
    let i = images();
    let mut nand = phone();
    nand.stock_ubi(b"stock firmware");
    updater(&mut nand, RECOVERY_BOOT, dir.path())
        .install_eff_file(Cursor::new(firmware(&i)))
        .unwrap();
    assert_eq!(nand.volume("rootfs_b"), Some(i.rootfs.clone()));
}

#[test]
fn a_dry_run_in_odp_args_leaves_ubi_alone() {
    let dir = tempfile::tempdir().unwrap();
    let mut nand = phone();
    put_env(
        &mut nand,
        &env(&[("odp_args", "quiet odp.recovery=dry-run")]),
    );
    nand.stock_ubi(b"stock firmware");
    let ubi = nand.contents(UBI.name);
    let options = Options {
        dry_run: recovery_dry_run(&mut nand, RECOVERY_BOOT),
        ..Default::default()
    };
    updater(&mut nand, RECOVERY_BOOT, dir.path())
        .options(options)
        .install_eff(&firmware(&images())[..])
        .unwrap();
    assert_eq!(nand.contents(UBI.name), ubi);
    assert!(!nand.ubi_attached());
}

#[test]
fn a_dry_run_leaves_ubi_alone() {
    let dir = tempfile::tempdir().unwrap();
    let i = images();
    let dry_run = || Options {
        dry_run: true,
        ..Default::default()
    };
    let mut nand = phone();
    put_env(&mut nand, &Env::new());
    nand.stock_ubi(b"stock firmware");
    let ubi = nand.contents(UBI.name);
    let done = updater(&mut nand, RECOVERY_BOOT, dir.path())
        .options(dry_run())
        .install_eff(&firmware(&i)[..])
        .unwrap();
    let Target::Slot {
        slot: Bank::A,
        written,
        ..
    } = done.target
    else {
        panic!("{:?}", done.target);
    };
    let names: Vec<_> = written.iter().map(|w| w.name.as_str()).collect();
    assert_eq!(names, [KERNEL_A.name]);
    assert_eq!(start(&nand, KERNEL_A.name, i.kernel.len()), i.kernel);
    assert_eq!(
        policy::version(&get_env(&mut nand), Slot::A),
        Some(&b"3.4.0"[..])
    );
    assert_eq!(nand.contents(UBI.name), ubi);
    assert!(!nand.ubi_attached());

    let e = Updater::new(&mut nand, Model::D60, "", dir.path())
        .options(dry_run())
        .install_eff(&firmware(&i)[..])
        .unwrap_err();
    assert!(matches!(e, UpdateError::Refused(_)), "{e}");
}

/// Records what a loader write asked of the process.
#[derive(Clone, Default)]
struct Host(Rc<RefCell<Vec<&'static str>>>);

impl LoaderHost for Host {
    fn hold(&mut self) -> std::io::Result<()> {
        self.0.borrow_mut().push("hold");
        Ok(())
    }
    fn release(&mut self) {
        self.0.borrow_mut().push("release");
    }
    fn feed_watchdog(&mut self) {
        self.0.borrow_mut().push("feed");
    }
}

impl Host {
    /// What the host was asked while the process was held.
    fn held(&self) -> Vec<&'static str> {
        let calls = self.0.borrow();
        let from = calls.iter().position(|&c| c == "hold").expect("a hold");
        let to = calls
            .iter()
            .rposition(|&c| c == "release")
            .expect("a release");
        calls[from + 1..to].to_vec()
    }
}

fn loader_package(loader: &[u8], v: Version) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    opendeskphone_ota::write(
        &mut out,
        &["B10", "B20", "B30"],
        v,
        None,
        &[Input {
            entry: "loader.bin",
            target: proto::Loader::default().into(),
            data: loader,
        }],
    )
    .unwrap();
    out.into_inner()
}

/// The loader the flip installs.
fn old() -> Vec<u8> {
    sample::loader(70_001, 1)
}

/// The loader of the first update.
fn mid() -> Vec<u8> {
    sample::loader(64_000, 2)
}

/// The loader of the second update.
fn new() -> Vec<u8> {
    sample::loader(60_003, 3)
}

/// The boot state that `op` saves, if it saves one.
fn saved(op: &NandOp) -> Option<Env> {
    match op {
        NandOp::Write { part, data, .. } if part == BOOTENV.name => {
            let copy = data
                .get(..odp_edge_b_boot::env::COPY_LEN)?
                .try_into()
                .ok()?;
            Some(Env::decode(copy)?.0)
        }
        _ => None,
    }
}

/// The records that the boot state's saves among `ops` hold, in order.
fn records(ops: &[NandOp]) -> Vec<Option<Record>> {
    ops.iter()
        .filter_map(saved)
        .map(|env| Record::get(&env).map(|r| r.expect("a record this version knows")))
        .collect()
}

fn mtd0_of(nand: &MemNand) -> Snapshot {
    memnand::mtd0(nand)
}

/// The operations on mtd0 among `ops`, as page programs and block erases.
fn mtd0_ops(ops: Vec<NandOp>) -> Vec<scan::Op> {
    ops.into_iter()
        .flat_map(|op| match op {
            NandOp::Erase { part, offset } if part == LOADER.name => {
                vec![scan::Op::Erase {
                    block: (offset / u64::from(BLOCK)) as u32,
                }]
            }
            NandOp::StuckErase { part, offset, kept } if part == LOADER.name => {
                vec![scan::Op::StuckErase {
                    block: (offset / u64::from(BLOCK)) as u32,
                    kept: (kept / u64::from(PAGE)) as u32,
                }]
            }
            NandOp::Write { part, offset, data } if part == LOADER.name => data
                .chunks(PAGE as usize)
                .enumerate()
                .map(|(i, c)| scan::Op::Program {
                    page: (offset / u64::from(PAGE)) as u32 + i as u32,
                    data: c.to_vec(),
                })
                .collect(),
            NandOp::WeakWrite {
                part,
                offset,
                data,
                at,
                mask,
            } if part == LOADER.name => data
                .chunks(PAGE as usize)
                .enumerate()
                .map(|(i, c)| {
                    let page = (offset / u64::from(PAGE)) as u32 + i as u32;
                    match (at / u64::from(PAGE)) as u32 == page {
                        true => scan::Op::WeakProgram {
                            page,
                            data: c.to_vec(),
                            at: (at % u64::from(PAGE)) as usize,
                            mask,
                        },
                        false => scan::Op::Program {
                            page,
                            data: c.to_vec(),
                        },
                    }
                })
                .collect(),
            NandOp::MarkBad { part, .. } if part == LOADER.name => {
                panic!("a block of {} marked bad", LOADER.name)
            }
            _ => Vec::new(),
        })
        .collect()
}

fn blocks(ops: &[scan::Op]) -> BTreeSet<u32> {
    ops.iter()
        .map(|op| op.pages().start / PAGES_PER_BLOCK)
        .collect()
}

/// `ops` as erased blocks and programmed pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Did {
    Erase(u32),
    Program(u32),
}

fn did(ops: &[scan::Op]) -> Vec<Did> {
    ops.iter()
        .map(|op| match op {
            scan::Op::Erase { block }
            | scan::Op::StuckErase { block, .. }
            | scan::Op::ShortErase { block, .. } => Did::Erase(*block),
            scan::Op::Program { page, .. } | scan::Op::WeakProgram { page, .. } => {
                Did::Program(*page)
            }
        })
        .collect()
}

/// Programs of `pages`, after an erase of `erase`.
fn programs(erase: Option<u32>, pages: std::ops::Range<u32>) -> Vec<Did> {
    erase
        .map(Did::Erase)
        .into_iter()
        .chain(pages.map(Did::Program))
        .collect()
}

/// `page` as a power cut during its program can leave it: half its 0 bits
/// back at 1, with the dirty marker among them.
fn torn(page: &scan::Page) -> scan::Page {
    let mut t = page.clone();
    t.0.iter_mut().for_each(|b| *b |= 0x55);
    t.0[PAGE as usize + 2] = 0xff;
    t
}

/// Runs `f` on `nand` and checks a power cut before each of the mtd0
/// operations `f` performs: the boot code loads one of `loaders` without a
/// hang.  Returns the operations, and those that touch a page the boot
/// before them reads.
fn cuts(
    nand: &mut MemNand,
    loaders: &[&[u8]],
    f: impl FnOnce(&mut MemNand),
) -> (Vec<scan::Op>, Vec<usize>) {
    let start = mtd0_of(nand);
    nand.record_ops();
    f(nand);
    let ops = mtd0_ops(nand.take_ops());
    let mut replayed = start.clone();
    ops.iter().for_each(|op| replayed.apply(op));
    assert!(replayed == mtd0_of(nand), "the operations do not replay");
    let exposed = scan::check_cuts(&start, &ops, loaders).unwrap();
    (ops, exposed)
}

/// The copy the boot code loads from `nand`'s mtd0, and the loader.
fn loaded(nand: &MemNand) -> (State, Vec<u8>) {
    let flash = mtd0_of(nand);
    let boot = scan::boot(&flash);
    assert!(!boot.hangs());
    let state = scan::state(&boot, &flash.placement().unwrap());
    (
        state,
        boot.loaded().map(|(_, l)| l.to_vec()).unwrap_or_default(),
    )
}

/// A confirmed phone after the flip, with the blocks in `bad` marked bad.
fn front(bad: &[u32]) -> (MemNand, Placement) {
    let (flash, p) = sample::flipped(bad, &old());
    let nand = phone();
    put_mtd0(&nand, &flash);
    (nand, p)
}

/// [`front`] after an update to [`mid`].
fn back(bad: &[u32]) -> (MemNand, Placement) {
    let (mut nand, p) = front(bad);
    write_loader(&mut nand, &mid(), &mut Host::default()).unwrap();
    assert_eq!(loaded(&nand), (State::Back, mid()));
    (nand, p)
}

/// The `return` record for stock U-Boot of [`sample::stock_loader`].
fn stock_return(n: u8) -> Record {
    let l = odp_edge_b_boot::layout::STOCK_LOADER;
    Record::Return {
        size: l.size,
        addr: mtd0::LOAD_ADDR,
        crc: l.crc,
        n,
    }
}

fn with_record(nand: &mut MemNand, record: Record) {
    let mut e = get_env(nand);
    record.set(&mut e).unwrap();
    put_env(nand, &e);
}

fn install(nand: &mut MemNand, loader: &[u8], host: &Host) -> crate::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    updater(nand, GOOD_A, dir.path())
        .loader_host(host.clone())
        .install_eff(&loader_package(loader, version(3, 5, 0))[..])
        .map(|_| ())
}

#[test]
fn from_the_front_copy_writes_the_back_copy_and_erases_the_front_header() {
    let (mut nand, _) = front(&[]);
    let host = Host::default();
    nand.record_ops();
    install(&mut nand, &new(), &host).unwrap();
    let ops = mtd0_ops(nand.take_ops());
    assert_eq!(blocks(&ops), BTreeSet::from([4, 5, 6]));
    assert_eq!(ops.last(), Some(&scan::Op::Erase { block: 4 }));
    assert_eq!(loaded(&nand), (State::Back, new()));
    assert_eq!(Record::get(&get_env(&mut nand)), None);
    assert_eq!(host.held(), ["feed"]);
}

#[test]
fn from_the_back_copy_writes_the_front_loader_and_programs_the_front_header() {
    let (mut nand, _) = back(&[]);
    nand.record_ops();
    install(&mut nand, &new(), &Host::default()).unwrap();
    let ops = mtd0_ops(nand.take_ops());
    assert_eq!(ops.first(), Some(&scan::Op::Erase { block: 7 }));
    assert_eq!(blocks(&ops), BTreeSet::from([4, 7]));
    assert!(
        matches!(ops.last(), Some(scan::Op::Program { page, .. }) if page / PAGES_PER_BLOCK == 4)
    );
    assert_eq!(loaded(&nand), (State::Front, new()));
}

#[test]
fn with_block_0_erased_builds_from_the_chosen_header_block() {
    let (flash, p) = sample::flipped(&[], &old());
    let mut erased = flash.clone();
    erased.erase(0);
    let mut nand = phone();
    put_mtd0(&nand, &erased);
    install(&mut nand, &new(), &Host::default()).unwrap();
    let after = mtd0_of(&nand);
    assert!(after.is_erased(0));
    assert_eq!(loaded(&nand), (State::Back, new()));
    let pre = 0x26c..0x26c + sample::PRELOADER_LEN;
    let header = after.read(p.back_header, BLOCK as usize).unwrap();
    let device = flash.read(p.front_header, BLOCK as usize).unwrap();
    assert_eq!(header[pre.clone()], device[pre]);
}

#[test]
fn with_block_5_bad_writes_the_placed_blocks() {
    let (mut nand, p) = front(&[5]);
    assert_eq!((p.back_loader, p.back_header), (6, 7));
    nand.record_ops();
    install(&mut nand, &new(), &Host::default()).unwrap();
    assert_eq!(
        blocks(&mtd0_ops(nand.take_ops())),
        BTreeSet::from([4, 6, 7])
    );
    assert_eq!(loaded(&nand), (State::Back, new()));
    assert!(nand.is_bad(LOADER.name, 5));
}

#[test]
fn loader_refusals() {
    let pkg = loader_package(&new(), version(3, 5, 0));
    let trial = "odp.slot=a odp.boot=trial odp.loader=3.3.0";
    let recovery = "odp.boot=recovery odp.loader=3.3.0";
    let (flipped, p) = sample::flipped(&[], &old());
    let stock = sample::stock_flash(&[]);
    let mut unknown = flipped.clone();
    unknown.erase(p.front_loader);
    let on_trial = env(&[
        ("odp_slot", "a"),
        ("odp_a", "3.3.0"),
        ("odp_b", "3.2.0"),
        ("upgrade_available", "1"),
    ]);
    for (what, cmdline, flash, record) in [
        ("on trial", trial, &flipped, None),
        ("from recovery", recovery, &flipped, None),
        ("a stock mtd0", GOOD_A, &stock, None),
        ("an unknown state", GOOD_A, &unknown, None),
        ("a record", GOOD_A, &flipped, Some(Record::Back)),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut nand = phone();
        if cmdline == trial {
            put_env(&mut nand, &on_trial);
        }
        put_mtd0(&nand, flash);
        if let Some(r) = record {
            with_record(&mut nand, r);
        }
        let before = nand.snapshot();
        let e = updater(&mut nand, cmdline, dir.path())
            .loader_host(Host::default())
            .install_eff(&pkg[..])
            .unwrap_err();
        assert!(matches!(e, UpdateError::Refused(_)), "{what}: {e}");
        assert!(nand.snapshot() == before, "{what}: flash changed");
    }

    let dir = tempfile::tempdir().unwrap();
    let (mut nand, _) = front(&[]);
    let e = updater(&mut nand, GOOD_A, dir.path())
        .install_eff(&pkg[..])
        .unwrap_err();
    assert!(matches!(e, UpdateError::Refused(_)), "{e}");
}

#[test]
fn a_cut_update_boots_the_old_or_the_new_loader() {
    for (bad, erase_block_0, from_back) in [
        (&[][..], false, false),
        (&[], true, false),
        (&[5], false, false),
        (&[], false, true),
        (&[], true, true),
    ] {
        let (mut nand, p) = if from_back { back(bad) } else { front(bad) };
        if erase_block_0 {
            let mut f = mtd0_of(&nand);
            f.erase(0);
            put_mtd0(&nand, &f);
        }
        let (was, now) = (loaded(&nand).1, new());
        let (ops, exposed) = cuts(&mut nand, &[&was, &now], |n| {
            write_loader(n, &now, &mut Host::default()).unwrap()
        });
        let commit = match from_back {
            false => ops.iter().rposition(|op| *op == scan::Op::Erase { block: p.front_header }),
            true => ops.iter().position(
                |op| matches!(op, scan::Op::Program { page, .. } if *page == p.front_header * PAGES_PER_BLOCK),
            ),
        };
        assert_eq!(
            exposed,
            Vec::from_iter(commit),
            "{bad:?} {erase_block_0} {from_back}"
        );
    }
}

#[test]
fn a_commit_that_does_not_read_back() {
    // Byte 2 of the front header is 0, which a weak program leaves at 1.
    let weak = |nand: &MemNand, p: &Placement, times| {
        let page = (p.front_header * PAGES_PER_BLOCK) as usize;
        nand.weak_programs(LOADER.name, page, 2, 1, times);
    };
    let (mut nand, p) = back(&[]);
    weak(&nand, &p, 1);
    nand.record_ops();
    install(&mut nand, &new(), &Host::default()).unwrap();
    let header = p.front_header * PAGES_PER_BLOCK;
    let commit = did(&mtd0_ops(nand.take_ops()))
        .into_iter()
        .filter(|d| *d == Did::Program(header))
        .count();
    assert_eq!(commit, 2);
    assert_eq!(loaded(&nand), (State::Front, new()));
    assert_eq!(Record::get(&get_env(&mut nand)), None);

    let (mut nand, p) = back(&[]);
    weak(&nand, &p, 4);
    let e = install(&mut nand, &new(), &Host::default()).unwrap_err();
    assert!(matches!(e, UpdateError::Verify(_)), "{e}");
    assert!(mtd0_of(&nand).is_erased(p.front_header));
    assert_eq!(loaded(&nand), (State::Back, mid()));
    assert_eq!(Record::get(&get_env(&mut nand)), None);

    // Nor does the block erase: `back` stays for the repair.
    let (mut nand, p) = back(&[]);
    weak(&nand, &p, 4);
    let header = (p.front_header * PAGES_PER_BLOCK) as usize;
    nand.stuck_erases(LOADER.name, header, 3);
    let e = install(&mut nand, &new(), &Host::default()).unwrap_err();
    assert!(matches!(e, UpdateError::Verify(_)), "{e}");
    assert_eq!(Record::get(&get_env(&mut nand)), Some(Some(Record::Back)));
    repair_mtd0(&mut nand, &mut Host::default()).unwrap();
    assert!(mtd0_of(&nand).is_erased(p.front_header));
    assert_eq!(loaded(&nand), (State::Back, mid()));

    let (mut nand, _) = front(&[]);
    nand.fail_erases(LOADER.name, 4);
    let host = Host::default();
    let e = install(&mut nand, &new(), &host).unwrap_err();
    assert!(matches!(e, UpdateError::Verify(_)), "{e}");
    assert_eq!(host.held(), ["feed"; 4]);
    assert_eq!(loaded(&nand), (State::Front, old()));
    assert_eq!(Record::get(&get_env(&mut nand)), Some(Some(Record::Back)));
}

/// The program that moves a phone from stock, which phones skip.
const MIGRATE: &str = "odp-edge-b-migrate";

/// A firmware package of `i` that carries `loader` and a migration
/// program.
fn carrying(i: &Images, loader: &[u8], min_loader: Option<Version>) -> Vec<u8> {
    package(
        &["B10"],
        min_loader,
        &[
            Input {
                entry: "kernel.uimage",
                target: partition("kernel", true),
                data: &i.kernel,
            },
            Input {
                entry: "rootfs.squashfs",
                target: rootfs(),
                data: &i.rootfs,
            },
            Input {
                entry: "recovery.uimage",
                target: partition("recovery", false),
                data: &i.recovery,
            },
            Input {
                entry: "edge-b-boot0.bin",
                target: proto::Loader::default().into(),
                data: loader,
            },
            Input {
                entry: MIGRATE,
                target: proto::MigrationProgram::default().into(),
                data: &b"a static ARMv5TE program ".repeat(400),
            },
        ],
    )
}

/// [`updater`] with a watchdog's feeder, as every path has.
fn hosted<'a>(nand: &'a mut MemNand, cmdline: &str, dir: &std::path::Path) -> Updater<'a> {
    updater(nand, cmdline, dir).loader_host(Host::default())
}

#[derive(Clone, Copy)]
enum How {
    /// Staged, and committed by a second updater.
    Stage,
    /// Read twice from a file.
    File,
    Stream,
}

#[test]
fn every_path_writes_the_packages_loader_before_the_slot() {
    let pkg = carrying(&images(), &new(), None);
    let trial_a = "odp.slot=a odp.boot=trial odp.loader=3.3.0";
    for (what, cmdline, how) in [
        ("the web Firmware page", GOOD_A, How::Stage),
        ("dphone update install FILE", GOOD_A, How::File),
        (
            "a stream: standard input, a URL, or DPMA",
            GOOD_A,
            How::Stream,
        ),
        (
            "a slot confirmed since its trial boot",
            trial_a,
            How::Stream,
        ),
        ("the recovery's upload page", RECOVERY_BOOT, How::Stage),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut nand = phone();
        nand.record_ops();
        let dir = dir.path();
        let done = match how {
            How::Stage => {
                let staged = hosted(&mut nand, cmdline, dir).stage_eff(&pkg[..]).unwrap();
                assert!(mtd0_ops(nand.take_ops()).is_empty(), "{what}: staged");
                hosted(&mut nand, cmdline, dir).commit(&staged)
            }
            How::File => hosted(&mut nand, cmdline, dir).install_eff_file(Cursor::new(&pkg)),
            How::Stream => hosted(&mut nand, cmdline, dir).install_eff(&pkg[..]),
        }
        .unwrap();
        assert!(
            matches!(
                done.target,
                Target::Slot {
                    slot: Bank::B,
                    loader: Some(CarriedLoader::Written),
                    ..
                }
            ),
            "{what}: {}",
            done.target
        );
        assert_eq!(loaded(&nand), (State::Back, new()), "{what}");
        let ops = nand.take_ops();
        let on_mtd0 = |op: &NandOp| match op {
            NandOp::Erase { part, .. } | NandOp::Write { part, .. } => part == LOADER.name,
            _ => false,
        };
        let last_loader_op = ops.iter().rposition(on_mtd0).unwrap();
        let slot_committed = ops
            .iter()
            .position(|op| saved(op).is_some_and(|e| policy::version(&e, Slot::B).is_some()))
            .unwrap();
        assert!(last_loader_op < slot_committed, "{what}");
        let e = get_env(&mut nand);
        assert!(policy::on_trial(&e), "{what}");
        assert_eq!(Record::get(&e), None, "{what}");
    }
}

#[test]
fn a_loader_in_use_is_not_written_again() {
    for (mut nand, loader) in [(phone(), old()), (back(&[]).0, mid())] {
        let dir = tempfile::tempdir().unwrap();
        nand.record_ops();
        let done = hosted(&mut nand, GOOD_A, dir.path())
            .install_eff(&carrying(&images(), &loader, None)[..])
            .unwrap();
        assert!(mtd0_ops(nand.take_ops()).is_empty());
        assert!(matches!(
            done.target,
            Target::Slot {
                loader: Some(CarriedLoader::Current),
                ..
            }
        ));
    }
}

#[test]
fn a_package_whose_loader_cannot_be_written_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let mut nand = phone();
    with_record(&mut nand, Record::Back);
    let before = nand.snapshot();
    let e = hosted(&mut nand, GOOD_A, dir.path())
        .install_eff_file(Cursor::new(carrying(&images(), &new(), None)))
        .unwrap_err();
    assert!(matches!(e, UpdateError::Refused(_)), "{e}");
    assert!(nand.snapshot() == before);
}

#[test]
fn min_loader_is_judged_against_the_loader_after_the_install() {
    let i = images();
    // GOOD_A and RECOVERY_BOOT run loader 3.3.0.
    let needs = || Some(version(3, 4, 0));
    let dir = tempfile::tempdir().unwrap();
    let mut nand = phone();
    hosted(&mut nand, GOOD_A, dir.path())
        .install_eff(&carrying(&i, &new(), needs())[..])
        .unwrap();
    assert_eq!(loaded(&nand), (State::Back, new()));

    // A dry run leaves the loader as is.
    let dry_run = || Options {
        dry_run: true,
        ..Default::default()
    };
    let mut nand = phone();
    let e = hosted(&mut nand, RECOVERY_BOOT, dir.path())
        .options(dry_run())
        .install_eff(&carrying(&i, &new(), needs())[..])
        .unwrap_err();
    assert!(matches!(e, UpdateError::Refused(_)), "{e}");
    let done = hosted(&mut nand, RECOVERY_BOOT, dir.path())
        .options(dry_run())
        .install_eff(&carrying(&i, &new(), None)[..])
        .unwrap();
    assert!(matches!(
        done.target,
        Target::Slot {
            loader: Some(CarriedLoader::DryRun),
            ..
        }
    ));
    assert_eq!(loaded(&nand), (State::Front, old()));
}

#[test]
fn phones_skip_the_migration_program_but_check_it() {
    let mut pkg = carrying(&images(), &new(), None);
    // A byte of the program's compressed data, after its local header.
    let name = MIGRATE.as_bytes();
    let mut found = pkg
        .windows(name.len())
        .enumerate()
        .filter(|(_, w)| w == &name);
    let at = found.nth(1).unwrap().0 + name.len() + 20;
    pkg[at] ^= 0x55;
    let dir = tempfile::tempdir().unwrap();
    let mut nand = phone();
    hosted(&mut nand, GOOD_A, dir.path())
        .install_eff(&pkg[..])
        .unwrap_err();
    assert_eq!(policy::version(&get_env(&mut nand), Slot::B), None);
    assert_eq!(loaded(&nand), (State::Front, old()));
}

/// The stock U-Boot sizes of the public stock files.
const UBOOT_SIZES: [usize; 2] = [441_116, 441_640];

/// A stock U-Boot of `len` bytes, and the boot part's load fields for it.
fn uboot(len: usize) -> (Vec<u8>, mtd0::Load) {
    let u = sample::loader(len, 9);
    let crc = crc::Crc::<u32>::new(&crc::CRC_32_JAMCRC).checksum(&u);
    let load = mtd0::Load {
        size: len as u32,
        addr: mtd0::LOAD_ADDR,
        crc,
    };
    (u, load)
}

/// The return to stock with `uboot`, whose step writing stock's UBI
/// devices sets `ubi`.
fn return_to_stock(
    nand: &mut MemNand,
    (uboot, load): &(Vec<u8>, mtd0::Load),
    host: &mut dyn LoaderHost,
    ubi: &std::cell::Cell<bool>,
) -> crate::Result<()> {
    let stock = restore::Stock { uboot, load: *load };
    let write = |_: &mut dyn stock_code::Chip, _: &mut dyn FnMut(restore::Phase)| {
        ubi.set(true);
        Ok(())
    };
    let chip = &mut Chip::open(nand, Some(host))?;
    Ok(restore::restore_stock(chip, &stock, write, &mut |_| {})?)
}

/// Stock U-Boot's environment in `nand`; `None` when it fails its CRC.
fn stock_env(nand: &mut MemNand) -> Option<ubootenv::Vars> {
    ubootenv::parse(&ubootenv::read(&mut open(nand)).unwrap())
}

fn stock_var(vars: &ubootenv::Vars, key: &str) -> Option<String> {
    vars.iter()
        .find(|(k, _)| k == key.as_bytes())
        .map(|(_, v)| String::from_utf8(v.clone()).unwrap())
}

/// A firmware version record that stock U-Boot takes.
fn fwvi_record() -> Vec<u8> {
    use md5::{Digest, Md5};
    let mut r: Vec<u8> = (0..0x400u32).map(|i| (i % 7) as u8).collect();
    r[0x28..0x38].fill(0);
    let md5 = Md5::digest(&r);
    r[0x28..0x38].copy_from_slice(&md5);
    r
}

fn put_fwvi_record(nand: &mut MemNand, block: u64) {
    let mut part = nand.open(odp_edge_b_boot::layout::FWVI.name).unwrap();
    part.write(block * u64::from(BLOCK), &fwvi_record())
        .unwrap();
}

#[test]
fn the_return_to_stock_points_page_32_at_the_files_u_boot_after_the_copies() {
    for len in UBOOT_SIZES {
        let stock = uboot(len);
        for (bad, first) in [(&[][..], 8), (&[5], 9), (&[8], 9)] {
            for from_back in [false, true] {
                let what = format!("{len} bytes, {bad:?} from back: {from_back}");
                let (mut nand, p) = match from_back {
                    true => back(bad),
                    false => front(bad),
                };
                let vars = vec![(b"ethaddr".to_vec(), b"00:04:f2:00:00:01".to_vec())];
                ubootenv::save(&mut open(&mut nand), &vars).unwrap();
                put_fwvi_record(&mut nand, 0);
                let was = loaded(&nand).1;
                let ubi = std::cell::Cell::new(false);
                let (ops, exposed) = cuts(&mut nand, &[&was, &stock.0], |n| {
                    return_to_stock(n, &stock, &mut Host::default(), &ubi).unwrap()
                });
                let after = mtd0_of(&nand);
                let h0s = after.block(0)[32].read().data;
                let h = mtd0::Header::parse(&h0s);
                assert_eq!(h.load_offset, p.stock * BLOCK - 0x1_0000, "{what}");
                assert_eq!(
                    blocks(&ops).into_iter().find(|&b| b > 0),
                    Some(first),
                    "{what}"
                );
                assert_eq!(
                    scan::boot(&after).loaded().map(|(step, _)| step),
                    Some(0x1_0000),
                    "{what}"
                );
                assert_eq!(loaded(&nand), (State::Stock, stock.0.clone()), "{what}");
                let program = did(&ops).iter().position(|d| *d == Did::Program(32));
                assert_eq!(exposed, Vec::from_iter(program), "{what}");
                assert_eq!(Record::get(&get_env(&mut nand)), None, "{what}");

                // The one-shot programs page 32 from a page that holds H0s.
                let vars = stock_env(&mut nand).unwrap();
                assert_eq!(
                    stock_var(&vars, "ethaddr").as_deref(),
                    Some("00:04:f2:00:00:01")
                );
                assert_eq!(stock_var(&vars, "odp_runs"), None, "{what}");
                assert_eq!(stock_var(&vars, "odp_filled").as_deref(), Some("1"));
                assert_eq!(
                    stock_var(&vars, "bootcmd").as_deref(),
                    Some("env default bootcmd; if saveenv; then run odp_p32; fi; run linux_boot")
                );
                let one_shot = stock_var(&vars, "odp_p32").unwrap();
                let words: Vec<&str> = one_shot.split(' ').collect();
                let copy = u32::from_str_radix(words[3].trim_start_matches("0x"), 16).unwrap();
                let crc = crc::Crc::<u32>::new(&crc::CRC_32_ISO_HDLC).checksum(&h0s);
                assert_eq!(
                    one_shot,
                    format!(
                        "nand read 0xcc000000 {copy:#x} 0x800 && crc32 0xcc000000 0x800 0xcc000800 \
                         && itest.l *0xcc000800 == {crc:#010x} && nand write 0xcc000000 0x10000 0x800"
                    ),
                    "{what}"
                );
                assert_ne!(copy % 0x1_0000, 0, "{what}");
                assert_eq!(after.at(copy / PAGE).read().data, h0s, "{what}");
                if bad.is_empty() {
                    assert_eq!(copy, 0x16_c000, "{what}");
                }

                let env = get_env(&mut nand);
                assert_eq!(env.get("odp_a"), None, "{what}");
                assert_eq!(env.get("odp_b"), None, "{what}");
                assert!(ubi.get(), "{what}");
                let fwvi = nand.contents(odp_edge_b_boot::layout::FWVI.name);
                assert!(fwvi.iter().all(|&b| b == 0xff), "{what}");
            }
        }
    }
}

#[test]
fn a_return_over_a_lost_stock_environment_saves_the_default() {
    let (mut nand, _) = front(&[]);
    let ubi = std::cell::Cell::new(false);
    return_to_stock(
        &mut nand,
        &uboot(UBOOT_SIZES[1]),
        &mut Host::default(),
        &ubi,
    )
    .unwrap();
    let vars = stock_env(&mut nand).unwrap();
    assert_eq!(
        vars[0],
        (b"sdramtype".to_vec(), b"sdramtype=2x32m".to_vec())
    );
    assert_eq!(stock_var(&vars, "odp_runs").as_deref(), Some("2"));
    assert_eq!(stock_var(&vars, "odp_filled").as_deref(), Some("1"));
    assert!(stock_var(&vars, "odp_p32").is_some());
    assert_eq!(vars.len(), ubootenv::DEFAULT.len() + 3);
}

#[test]
fn the_return_writes_h0_into_block_0_first_when_block_0_needs_it() {
    let stock = uboot(UBOOT_SIZES[0]);
    // Block 0 erased, as phase 2's last resort leaves the block.
    let (mut nand, _) = front(&[]);
    let mut f = mtd0_of(&nand);
    f.erase(0);
    put_mtd0(&nand, &f);
    let ubi = std::cell::Cell::new(false);
    nand.record_ops();
    let (ops, _) = cuts(&mut nand, &[&old(), &stock.0], |n| {
        return_to_stock(n, &stock, &mut Host::default(), &ubi).unwrap()
    });
    assert_eq!(did(&ops)[..2], [Did::Erase(0), Did::Program(0)]);
    assert_eq!(loaded(&nand), (State::Stock, stock.0.clone()));

    // Page 32 holding a 0 bit: the `flip` repair's erase and write first.
    let (mut nand, _) = front(&[]);
    let mut f = mtd0_of(&nand);
    let mut page = [0xff; PAGE as usize];
    page[100] = 0xfe;
    f.program(32, &page);
    put_mtd0(&nand, &f);
    nand.record_ops();
    let (ops, _) = cuts(&mut nand, &[&old(), &stock.0], |n| {
        return_to_stock(n, &stock, &mut Host::default(), &ubi).unwrap()
    });
    assert_eq!(did(&ops)[..2], [Did::Erase(0), Did::Program(0)]);
    assert_eq!(loaded(&nand), (State::Stock, stock.0.clone()));
}

#[test]
fn a_page_32_that_an_erase_leaves_programmed_refuses_later_returns_without_the_erase() {
    let stock = uboot(UBOOT_SIZES[0]);
    let (mut nand, _) = front(&[]);
    let mut f = mtd0_of(&nand);
    let mut page = [0xff; PAGE as usize];
    page[100] = 0xfe;
    f.program(32, &page);
    put_mtd0(&nand, &f);
    nand.stuck_erases(LOADER.name, 32, 3);
    let ubi = std::cell::Cell::new(false);
    nand.record_ops();
    let e = return_to_stock(&mut nand, &stock, &mut Host::default(), &ubi).unwrap_err();
    assert!(matches!(e, UpdateError::Verify(_)), "{e}");
    assert_eq!(did(&mtd0_ops(nand.take_ops())), [Did::Erase(0); 3]);
    let env = get_env(&mut nand);
    assert!(env.get(store::PAGE32).is_some());
    assert_eq!(Record::get(&env), None);
    assert!(!ubi.get());

    // A later return: refused before any write.
    let before = nand.snapshot();
    let e = return_to_stock(&mut nand, &stock, &mut Host::default(), &ubi).unwrap_err();
    assert!(matches!(e, UpdateError::Refused(_)), "{e}");
    assert!(nand.snapshot() == before);
}

#[test]
fn a_refused_return_leaves_the_flash_alone() {
    // H0's page 1 failing ECC: block 0 holds neither H0 nor erased bytes.
    let (mut nand, _) = front(&[]);
    let mut f = mtd0_of(&nand);
    let mut page = f.at(1).clone();
    (0..5).for_each(|i| page.0[i * 50] ^= 1);
    f.set(1, page);
    put_mtd0(&nand, &f);
    put_fwvi_record(&mut nand, 0);
    let before = nand.snapshot();
    let ubi = std::cell::Cell::new(false);
    let e = return_to_stock(
        &mut nand,
        &uboot(UBOOT_SIZES[0]),
        &mut Host::default(),
        &ubi,
    )
    .unwrap_err();
    assert!(matches!(e, UpdateError::Refused(_)), "{e}");
    assert!(nand.snapshot() == before);
    assert!(!ubi.get());
}

#[test]
fn page_32_takes_two_programs_again_before_the_return_stops() {
    let stock = uboot(UBOOT_SIZES[1]);
    let ret = |n| Record::Return {
        size: stock.1.size,
        addr: stock.1.addr,
        crc: stock.1.crc,
        n,
    };
    let ubi = std::cell::Cell::new(false);
    // Byte 2 of H0s holds a 0 bit, which each weak program leaves at 1.
    // The first save, of no record, removes the slots.
    let (mut nand, _) = front(&[]);
    nand.weak_programs(LOADER.name, 32, 2, 1, 2);
    nand.record_ops();
    return_to_stock(&mut nand, &stock, &mut Host::default(), &ubi).unwrap();
    assert_eq!(
        records(&nand.take_ops()),
        [None, Some(ret(0)), Some(ret(1)), Some(ret(2)), None]
    );
    assert_eq!(loaded(&nand), (State::Stock, stock.0.clone()));

    let (mut nand, _) = front(&[]);
    nand.weak_programs(LOADER.name, 32, 2, 1, 3);
    nand.record_ops();
    let e = return_to_stock(&mut nand, &stock, &mut Host::default(), &ubi).unwrap_err();
    assert!(matches!(e, UpdateError::Verify(_)), "{e}");
    assert_eq!(
        records(&nand.take_ops()),
        [
            None,
            Some(ret(0)),
            Some(ret(1)),
            Some(ret(2)),
            Some(Record::Flip { n: 0 }),
            None
        ]
    );
    let after = mtd0_of(&nand);
    assert_eq!(after.block0(), mtd0::Block0::H0);
    assert!(after.block(0)[32].is_erased());
    assert_eq!(loaded(&nand), (State::Front, old()));
}

#[test]
fn the_fwvi_erase_stops_only_on_a_record_stock_u_boot_takes() {
    use odp_edge_b_boot::layout::FWVI;
    let mut nand = memnand::edge_b();
    put_fwvi_record(&mut nand, 0);
    put_fwvi_record(&mut nand, 2);
    nand.set_bad(FWVI.name, 3);
    restore::erase_fwvi(&mut open(&mut nand)).unwrap();
    let fwvi = nand.contents(FWVI.name);
    assert!(fwvi[..3 * BLOCK as usize].iter().all(|&b| b == 0xff));

    // A block that does not erase: a record stops the return, other bytes
    // do not.
    for (record, stops) in [(fwvi_record(), true), (vec![0x55; 0x400], false)] {
        let mut nand = memnand::edge_b();
        nand.open(FWVI.name).unwrap().write(0, &record).unwrap();
        nand.fail_erases(FWVI.name, 0);
        let r = restore::erase_fwvi(&mut open(&mut nand));
        assert_eq!(r.is_err(), stops, "{r:?}");
    }
}

/// `flash` with a copy of `loader`, front or back, from the header of the
/// copy in use.
fn with_copy(flash: &mut Snapshot, p: &Placement, front: bool, loader: &[u8]) -> Vec<u8> {
    let (chosen, header, at) = match front {
        true => (p.back_header, p.front_header, p.front_loader),
        false => (p.front_header, p.back_header, p.back_loader),
    };
    let device = flash.read(chosen, BLOCK as usize).unwrap();
    let mut out = vec![0; BLOCK as usize];
    let n = mtd0::copy_header(&device, p.meet(header), at * BLOCK, loader, &mut out).unwrap();
    out.truncate(n);
    flash.erase(at);
    flash.write(at * BLOCK, loader);
    out
}

/// What a repair starts from: a record, mtd0, and what the repair must
/// do.
struct RepairCase<'a> {
    what: &'a str,
    record: Record,
    flash: Snapshot,
    did: Vec<Did>,
    /// The copy that boots after, and its loader.
    boots: (State, Vec<u8>),
    /// The repair stops the sequence, as the return's last resort does.
    stops: bool,
}

#[test]
fn the_repair_finishes_each_sequence() {
    let stock = sample::stock_loader();
    let (flipped, p) = sample::flipped(&[], &old());
    let h0_pages = 0..5;
    let header_pages = p.front_header * PAGES_PER_BLOCK..p.front_header * PAGES_PER_BLOCK + 5;
    // A back copy of `mid` beside the front copy, as an update from the
    // front copy writes before its commit.
    let mut back_written = flipped.clone();
    let back_header = with_copy(&mut back_written, &p, false, &mid());
    back_written.write(p.back_header * BLOCK, &back_header);
    let mut back_erased = back_written.clone();
    back_erased.erase(p.front_header);
    // The back copy in use, and a front copy of `new` without its header.
    let mut front_written = back_erased.clone();
    let front_header = with_copy(&mut front_written, &p, true, &new());
    let front = |n| Record::Front {
        size: new().len() as u32,
        crc: mtd0::Header::parse(&front_header).load_crc,
        n,
    };
    let mut front_done = front_written.clone();
    front_done.write(p.front_header * BLOCK, &front_header);
    // V2-3's start: the front header's first page, and no more.
    let mut front_page_0 = front_written.clone();
    front_page_0.write(p.front_header * BLOCK, &front_header[..PAGE as usize]);
    let mut front_raw = front_written.clone();
    front_raw.set(
        p.front_header * PAGES_PER_BLOCK,
        torn(&scan::Page::programmed(&front_header[..PAGE as usize])),
    );

    let mut flip_erased = flipped.clone();
    flip_erased.erase(0);
    let mut flip_page_32 = flipped.clone();
    flip_page_32.write(0x1_0000, &[0x55; PAGE as usize]);
    let mut flip_raw = flip_erased.clone();
    flip_raw.set(0, torn(&flipped.block(0)[0]));
    // H0's page 0 with a 0 bit left at 1, which BCH corrects.
    let mut flip_page_0 = flip_erased.clone();
    let mut page_0 = flipped.block(0)[0].clone();
    let b = page_0.0.iter_mut().find(|b| **b != 0xff).unwrap();
    *b |= 1 << b.trailing_ones();
    flip_page_0.set(0, page_0);
    // Phase 2's erase of stock's block 0, cut: bits of every page back at 1.
    let stock_block_0 = sample::stock_flash(&[]).block(0).to_vec();
    let mut flip_stock = flipped.clone();
    for (n, page) in stock_block_0.iter().enumerate() {
        flip_stock.set(n as u32, torn(page));
    }
    // The same cut, leaving only 0 bits that H0's pages hold, and page 0 raw.
    let mut flip_stock_h0 = flipped.clone();
    for (n, page) in stock_block_0.iter().enumerate() {
        let mut within = page.clone();
        within
            .0
            .iter_mut()
            .zip(&flipped.block(0)[n].0)
            .for_each(|(b, h)| *b |= h);
        if n == 0 {
            within.0[PAGE as usize + 2] = 0xff;
        }
        flip_stock_h0.set(n as u32, within);
    }

    let (returned, _) = sample::returned(&[], &old());
    let mut return_erased = returned.clone();
    return_erased.set(32, scan::Page::ERASED);
    let mut return_torn = returned.clone();
    return_torn.set(32, torn(&returned.block(0)[32]));
    let mut return_other = return_erased.clone();
    return_other.write(0x1_0000, &[0x55; PAGE as usize]);

    let front_boots = (State::Front, old());
    let stock_boots = (State::Stock, stock.clone());
    let case = |what, record, flash: &Snapshot, did, boots: &(State, Vec<u8>)| RepairCase {
        what,
        record,
        flash: flash.clone(),
        did,
        boots: boots.clone(),
        stops: false,
    };
    let flip = |n| Record::Flip { n };
    let mut cases = vec![
        case(
            "flip, H0",
            flip(0),
            &flipped,
            programs(None, 4..5),
            &front_boots,
        ),
        case(
            "flip, page 0",
            flip(0),
            &flip_page_0,
            programs(None, h0_pages.clone()),
            &front_boots,
        ),
        case(
            "flip, erased",
            flip(0),
            &flip_erased,
            programs(Some(0), h0_pages.clone()),
            &front_boots,
        ),
        case(
            "flip, raw page 0",
            flip(0),
            &flip_raw,
            programs(Some(0), h0_pages.clone()),
            &front_boots,
        ),
        case(
            "flip, page 32",
            flip(0),
            &flip_page_32,
            programs(Some(0), h0_pages.clone()),
            &front_boots,
        ),
        case(
            "flip, stock torn",
            flip(0),
            &flip_stock,
            programs(Some(0), h0_pages.clone()),
            &front_boots,
        ),
        case(
            "flip, stock torn within H0",
            flip(0),
            &flip_stock_h0,
            programs(Some(0), h0_pages.clone()),
            &front_boots,
        ),
        case(
            "flip, 3 programs",
            flip(3),
            &flipped,
            programs(Some(0), h0_pages.clone()),
            &front_boots,
        ),
        case(
            "back, the front header",
            Record::Back,
            &back_written,
            vec![Did::Erase(p.front_header)],
            &(State::Back, mid()),
        ),
        case(
            "back, erased",
            Record::Back,
            &back_erased,
            vec![Did::Erase(p.front_header)],
            &(State::Back, mid()),
        ),
        case(
            "front, page 0",
            front(0),
            &front_page_0,
            programs(None, header_pages.clone()),
            &(State::Front, new()),
        ),
        case(
            "front, raw page 0",
            front(0),
            &front_raw,
            programs(None, header_pages.clone()),
            &(State::Front, new()),
        ),
        case(
            "front, written",
            front(0),
            &front_done,
            programs(None, header_pages.end - 1..header_pages.end),
            &(State::Front, new()),
        ),
        case(
            "front, erased",
            front(0),
            &front_written,
            programs(None, header_pages.clone()),
            &(State::Front, new()),
        ),
        case(
            "front, 3 programs",
            front(3),
            &front_done,
            programs(Some(p.front_header), header_pages.clone()),
            &(State::Front, new()),
        ),
        case(
            "return, erased",
            stock_return(0),
            &return_erased,
            programs(None, 32..33),
            &stock_boots,
        ),
        case(
            "return, written",
            stock_return(0),
            &returned,
            programs(None, 32..33),
            &stock_boots,
        ),
        case(
            "return, torn",
            stock_return(1),
            &return_torn,
            programs(None, 32..33),
            &stock_boots,
        ),
    ];
    for (what, flash, n) in [
        ("return, other bytes", &return_other, 0),
        ("return, 2 programs", &returned, 2),
    ] {
        cases.push(RepairCase {
            stops: true,
            ..case(
                what,
                stock_return(n),
                flash,
                programs(Some(0), h0_pages.clone()),
                &front_boots,
            )
        });
    }
    for c in cases {
        let what = c.what;
        let mut nand = phone();
        put_mtd0(&nand, &c.flash);
        with_record(&mut nand, c.record);
        let loaders: [&[u8]; 4] = [&old(), &mid(), &new(), &stock];
        let (ops, _) = cuts(&mut nand, &loaders, |n| {
            let r = repair_mtd0(n, &mut Host::default());
            match c.stops {
                false => assert_eq!(r.unwrap(), Repaired::Done(c.record), "{what}"),
                true => assert!(matches!(r, Err(UpdateError::Verify(_))), "{what}: {r:?}"),
            }
        });
        assert_eq!(did(&ops), c.did, "{what}");
        assert_eq!(loaded(&nand), c.boots, "{what}");
        assert_eq!(Record::get(&get_env(&mut nand)), None, "{what}");
    }

    let mut nand = phone();
    put_mtd0(&nand, &flipped);
    let mut e = get_env(&mut nand);
    e.set(RECORD, b"sideways").unwrap();
    put_env(&mut nand, &e);
    let before = nand.snapshot();
    assert!(matches!(
        repair_mtd0(&mut nand, &mut Host::default()),
        Ok(Repaired::Unknown(_))
    ));
    assert!(nand.snapshot() == before);
}

#[test]
fn a_repair_writes_nothing_when_its_check_fails() {
    let (flipped, p) = sample::flipped(&[], &old());
    let mut front_written = flipped.clone();
    let back_header = with_copy(&mut front_written, &p, false, &mid());
    front_written.write(p.back_header * BLOCK, &back_header);
    front_written.erase(p.front_header);
    let front_header = with_copy(&mut front_written, &p, true, &new());
    let front = Record::Front {
        size: new().len() as u32,
        crc: mtd0::Header::parse(&front_header).load_crc,
        n: 0,
    };
    // A word the boot ROM hangs on, at the start of stock's tail, which the
    // boot ROM reads with block 0 erased.
    let hang = |f: &Snapshot| {
        let mut f = f.clone();
        let mut data = f.read(p.tail[0], PAGE as usize).unwrap();
        data[..4].copy_from_slice(&0x26eu32.to_le_bytes());
        f.set(p.tail[0] * PAGES_PER_BLOCK, scan::Page::programmed(&data));
        f
    };
    for (what, record, flash) in [
        ("flip", Record::Flip { n: 0 }, hang(&flipped)),
        ("back", Record::Back, flipped.clone()),
        ("front", front, hang(&front_written)),
    ] {
        let mut nand = phone();
        put_mtd0(&nand, &flash);
        with_record(&mut nand, record);
        let before = nand.snapshot();
        let e = repair_mtd0(&mut nand, &mut Host::default()).unwrap_err();
        assert!(
            matches!(e, UpdateError::Verify(_) | UpdateError::Refused(_)),
            "{what}: {e}"
        );
        assert!(nand.snapshot() == before, "{what}");
    }
}

#[test]
fn a_repair_programs_nothing_into_a_block_that_does_not_erase() {
    // H0's pages took their 4 programs; a fifth would break the part's limit.
    let (flipped, _) = sample::flipped(&[], &old());
    let mut nand = phone();
    put_mtd0(&nand, &flipped);
    with_record(&mut nand, Record::Flip { n: 3 });
    nand.fail_erases(LOADER.name, 0);
    let before = mtd0_of(&nand);
    nand.record_ops();
    let e = repair_mtd0(&mut nand, &mut Host::default()).unwrap_err();
    assert!(matches!(e, UpdateError::Verify(_)), "{e}");
    assert!(mtd0_ops(nand.take_ops()).is_empty());
    assert!(mtd0_of(&nand) == before);
}

#[test]
fn a_block_0_that_never_reads_erased_stops_the_flip_repair_for_good() {
    let (mut nand, _) = front(&[]);
    let mut f = mtd0_of(&nand);
    let mut page = [0xff; PAGE as usize];
    page[100] = 0xfe;
    f.program(32, &page);
    put_mtd0(&nand, &f);
    with_record(&mut nand, Record::Flip { n: 0 });
    nand.stuck_erases(LOADER.name, 32, 3);
    nand.record_ops();
    let e = repair_mtd0(&mut nand, &mut Host::default()).unwrap_err();
    assert!(matches!(e, UpdateError::Verify(_)), "{e}");
    let ops = nand.take_ops();
    assert_eq!(records(&ops), [None]);
    assert_eq!(did(&mtd0_ops(ops)), [Did::Erase(0); 3]);
    assert!(get_env(&mut nand).get(store::PAGE32).is_some());
    assert_eq!(loaded(&nand), (State::Front, old()));

    let before = nand.snapshot();
    assert_eq!(
        repair_mtd0(&mut nand, &mut Host::default()).unwrap(),
        Repaired::Nothing
    );
    assert!(nand.snapshot() == before);
}

#[test]
fn a_cut_in_the_returns_last_resort_leaves_a_flip_repair_without_a_restart() {
    let (returned, _) = sample::returned(&[], &old());
    let fresh = || {
        let mut nand = phone();
        put_mtd0(&nand, &returned);
        with_record(&mut nand, stock_return(2));
        nand
    };
    let mut nand = fresh();
    nand.record_ops();
    let start = nand.ops();
    repair_mtd0(&mut nand, &mut Host::default()).unwrap_err();
    let ops = nand.take_ops();
    assert_eq!(ops.len() as u64, nand.ops() - start);
    let on_mtd0 = |op: &NandOp| match op {
        NandOp::Erase { part, offset } | NandOp::Write { part, offset, .. } => {
            part == LOADER.name && *offset < u64::from(BLOCK)
        }
        _ => false,
    };
    let first = ops.iter().position(on_mtd0).unwrap();
    let last = ops.iter().rposition(on_mtd0).unwrap();
    assert!(matches!(ops[first], NandOp::Erase { .. }));
    assert_eq!(records(&ops[..first]), [Some(Record::Flip { n: 0 })]);

    for cut in first..=last {
        for seed in 1..=2 {
            let what = format!("cut {cut}, seed {seed}");
            let mut nand = fresh();
            nand.cut_after(cut as u64, seed);
            assert!(
                repair_mtd0(&mut nand, &mut Host::default()).is_err(),
                "{what}"
            );
            assert!(nand.is_dead(), "{what}");
            nand.power_on();
            assert_eq!(
                Record::get(&get_env(&mut nand)),
                Some(Some(Record::Flip { n: 0 })),
                "{what}"
            );
            assert_eq!(
                repair_mtd0(&mut nand, &mut Host::default()).unwrap(),
                Repaired::Done(Record::Flip { n: 0 }),
                "{what}"
            );
            let after = mtd0_of(&nand);
            assert_eq!(after.block0(), mtd0::Block0::H0, "{what}");
            assert!(after.block(0)[32].is_erased(), "{what}");
            assert_eq!(loaded(&nand), (State::Front, old()), "{what}");
            assert_eq!(Record::get(&get_env(&mut nand)), None, "{what}");
        }
    }
}

/// A process that the system refuses to hold.
struct Unheld;

impl LoaderHost for Unheld {
    fn hold(&mut self) -> std::io::Result<()> {
        Err(std::io::Error::other("mlockall refused"))
    }
    fn release(&mut self) {}
    fn feed_watchdog(&mut self) {}
}

#[test]
fn a_hold_that_fails_leaves_the_record_unset() {
    let (mut nand, p) = front(&[]);
    let before = mtd0_of(&nand);
    write_loader(&mut nand, &new(), &mut Unheld).unwrap_err();
    assert_eq!(Record::get(&get_env(&mut nand)), None);
    assert!(mtd0_of(&nand).block(p.front_header) == before.block(p.front_header));
    assert_eq!(loaded(&nand), (State::Front, old()));

    let (mut nand, _) = front(&[]);
    let before = mtd0_of(&nand);
    let ubi = std::cell::Cell::new(false);
    return_to_stock(&mut nand, &uboot(UBOOT_SIZES[0]), &mut Unheld, &ubi).unwrap_err();
    assert_eq!(Record::get(&get_env(&mut nand)), None);
    assert!(mtd0_of(&nand).block(0) == before.block(0));
    assert_eq!(loaded(&nand), (State::Front, old()));
}

#[test]
fn from_back_a_front_header_block_not_erased_is_erased_under_back() {
    // A front header page 0 that a cut tore, which the scan skips.
    let torn_block_4 = |nand: &MemNand, p: &Placement| {
        let mut f = mtd0_of(nand);
        let header = with_copy(&mut f.clone(), p, true, &new());
        f.set(
            p.front_header * PAGES_PER_BLOCK,
            torn(&scan::Page::programmed(&header[..PAGE as usize])),
        );
        put_mtd0(nand, &f);
    };
    let (mut nand, p) = back(&[]);
    torn_block_4(&nand, &p);
    let (was, now) = (mid(), new());
    let (ops, exposed) = cuts(&mut nand, &[&was, &now], |n| {
        write_loader(n, &now, &mut Host::default()).unwrap()
    });
    let commit = ops.iter().position(
        |op| matches!(op, scan::Op::Program { page, .. } if *page == p.front_header * PAGES_PER_BLOCK),
    );
    assert_eq!(
        ops[0],
        scan::Op::Erase {
            block: p.front_header
        }
    );
    assert_eq!(
        exposed,
        [Some(0), commit].into_iter().flatten().collect::<Vec<_>>()
    );
    assert_eq!(loaded(&nand), (State::Front, new()));

    // The erase does not finish: `back` stays, and the repair erases again.
    let (mut nand, p) = back(&[]);
    torn_block_4(&nand, &p);
    let header = (p.front_header * PAGES_PER_BLOCK) as usize;
    nand.stuck_erases(LOADER.name, header, 3);
    nand.record_ops();
    let e = write_loader(&mut nand, &new(), &mut Host::default()).unwrap_err();
    assert!(matches!(e, UpdateError::Verify(_)), "{e}");
    assert_eq!(records(&nand.take_ops()), [Some(Record::Back)]);
    repair_mtd0(&mut nand, &mut Host::default()).unwrap();
    assert!(mtd0_of(&nand).is_erased(p.front_header));
    assert_eq!(loaded(&nand), (State::Back, mid()));
}

#[test]
fn n_counts_passes_and_restarts_after_an_erase() {
    let (mut nand, p) = back(&[]);
    let mut f = mtd0_of(&nand);
    let header = with_copy(&mut f, &p, true, &new());
    put_mtd0(&nand, &f);
    let front = |n| Record::Front {
        size: new().len() as u32,
        crc: mtd0::Header::parse(&header).load_crc,
        n,
    };
    // The first pass leaves a 0 bit of the last page at 1.
    let last = &header[4 * PAGE as usize..];
    let at = last.iter().position(|&b| b != 0xff).unwrap();
    let page = (p.front_header * PAGES_PER_BLOCK + 4) as usize;
    nand.weak_programs(LOADER.name, page, at, 1 << last[at].trailing_ones(), 1);
    with_record(&mut nand, front(0));
    nand.record_ops();
    repair_mtd0(&mut nand, &mut Host::default()).unwrap();
    assert_eq!(
        records(&nand.take_ops()),
        [Some(front(1)), Some(front(2)), None]
    );

    with_record(&mut nand, front(3));
    nand.record_ops();
    repair_mtd0(&mut nand, &mut Host::default()).unwrap();
    assert_eq!(records(&nand.take_ops()), [Some(front(0)), None]);
    assert_eq!(loaded(&nand), (State::Front, new()));
}

#[test]
fn writers_refuse_marks_that_differ_from_the_migrations() {
    let stock = uboot(UBOOT_SIZES[0]);
    let ubi = std::cell::Cell::new(false);
    for (what, record) in [
        ("an update", None),
        ("the return", None),
        ("a repair", Some(Record::Flip { n: 0 })),
    ] {
        let (mut nand, _) = front(&[]);
        let mut e = get_env(&mut nand);
        store::set_bad(&mut e, 1 << 9).unwrap();
        if let Some(r) = record {
            r.set(&mut e).unwrap();
        }
        put_env(&mut nand, &e);
        let before = nand.snapshot();
        let mut host = Host::default();
        let e = match what {
            "an update" => write_loader(&mut nand, &new(), &mut host).unwrap_err(),
            "the return" => return_to_stock(&mut nand, &stock, &mut host, &ubi).unwrap_err(),
            _ => repair_mtd0(&mut nand, &mut host).unwrap_err(),
        };
        assert!(matches!(e, UpdateError::Refused(_)), "{what}: {e}");
        assert!(nand.snapshot() == before, "{what}");
    }
}

#[test]
fn torn_of_finds_where_to_program_again() {
    let (flipped, _) = sample::flipped(&[], &old());
    let h0 = flipped.read(0, 5 * PAGE as usize).unwrap();
    let image = raw::Image {
        block: 0,
        first: 0,
        data: &h0,
    };
    let block = |f: &Snapshot| vec![f.block(0).to_vec(); 3];
    let mut erased = flipped.clone();
    erased.erase(0);
    let mut page_0 = erased.clone();
    page_0.set(0, flipped.block(0)[0].clone());
    let mut raw_0 = erased.clone();
    raw_0.set(0, torn(&flipped.block(0)[0]));
    let mut torn_2 = flipped.clone();
    for n in 3..5 {
        torn_2.set(n, scan::Page::ERASED);
    }
    torn_2.set(2, torn(&flipped.block(0)[2]));
    let stock = sample::stock_flash(&[]);
    for (what, flash, want) in [
        ("erased", &erased, Some(0)),
        ("a torn page 0", &raw_0, Some(0)),
        ("page 0 alone", &page_0, Some(0)),
        ("a torn page 2", &torn_2, Some(2)),
        ("stock's block 0", &stock, None),
    ] {
        assert_eq!(raw::torn_of(&block(flash), &image), want, "{what}");
    }

    let mut nand = phone();
    put_mtd0(&nand, &torn_2);
    nand.record_ops();
    assert!(raw::complete(&mut open(&mut nand), &image, 2).unwrap());
    assert_eq!(did(&mtd0_ops(nand.take_ops())), programs(None, 2..5));
}

#[test]
fn an_edge_b_updates_only_under_its_loader() {
    let dir = tempfile::tempdir().unwrap();
    let package = firmware(&images());
    let mut nand = phone();
    let before = get_env(&mut nand);
    let r = updater(&mut nand, "root=/dev/ubiblock0_0", dir.path()).install_eff(&package[..]);
    assert!(matches!(r, Err(UpdateError::Refused(_))), "{r:?}");
    let r = updater(&mut nand, GOOD_A, dir.path())
        .options(crate::Options {
            target: Some(Bank::B),
            ..Default::default()
        })
        .install_eff(&package[..]);
    assert!(matches!(r, Err(UpdateError::Refused(_))), "{r:?}");
    assert_eq!(get_env(&mut nand), before);
    assert_eq!(running(Model::D60, GOOD_A), None);
}

#[test]
fn status_follows_the_loader() {
    let dir = tempfile::tempdir().unwrap();
    let mut nand = phone();
    updater(&mut nand, GOOD_A, dir.path())
        .install_eff(&firmware(&images())[..])
        .unwrap();
    let s = status(&mut nand).unwrap();
    assert!(s.valid);
    assert_eq!(s.slots[0].version.as_deref(), Some("3.3.0"));
    assert!(s.slots[0].kernel.is_err());
    assert_eq!(s.slots[1].version.as_deref(), Some("3.4.0"));
    assert_eq!(s.slots[1].kernel, Ok(()));
    assert_eq!(
        (s.next.target, s.next.mode, s.next.bootcount),
        (policy::Target::Slot(Slot::B), policy::Mode::Trial, 1)
    );

    let mut kernel = nand.contents(Slot::B.partition().name);
    kernel[HEADER_LEN] ^= 1;
    nand.load(Slot::B.partition().name, &kernel);
    let s = status(&mut nand).unwrap();
    assert!(s.slots[1].kernel.is_err());
    assert_eq!(s.next.target, policy::Target::Recovery);
}

#[test]
fn the_flip_repair_completes_h0_only_when_every_read_decodes_into_h0() {
    let (flipped, _) = sample::flipped(&[], &old());
    let h0 = flipped.block(0)[0].clone();
    let want = h0.read().data;
    let mut failing = h0.clone();
    failing.0[..9].iter_mut().for_each(|b| *b ^= 1);
    let other = scan::Page::programmed(&[0; PAGE as usize]);
    for (reads, completes) in [
        ([&h0, &h0, &h0], true),
        ([&h0, &failing, &h0], false),
        ([&other, &other, &other], false),
    ] {
        let reads: Vec<Vec<scan::Page>> = reads.iter().map(|p| vec![(*p).clone()]).collect();
        assert_eq!(mtd0_repair::decodes_into(&reads, &want), completes);
    }
}

thread_local! {
    static FREE: std::cell::Cell<u64> = const { std::cell::Cell::new(1 << 30) };
}

/// [`FREE`] bytes of memory available, and `scratch` in `dir`.
fn system(dir: &std::path::Path) -> StockSystem {
    StockSystem {
        mem_available: || Ok(FREE.get()),
        scratch: dir.join("scratch"),
    }
}

fn odp_stock(nand: &mut MemNand) -> Option<String> {
    get_env(nand)
        .get("odp_stock")
        .map(|v| String::from_utf8(v.to_vec()).unwrap())
}

#[test]
fn a_slot_stages_a_stock_file_and_sets_odp_stock_at_the_commit() {
    use sha2::{Digest, Sha256};
    let file = stock_file();
    for allow_other_model in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut nand = phone_on(memnand::edge_b_full_ubi());
        let staged = updater(&mut nand, GOOD_A, dir.path())
            .options(Options {
                allow_other_model,
                ..Default::default()
            })
            .stage_eff(&file[..])
            .unwrap();
        assert!(staged.is_stock);
        let Target::Stock(f) = &staged.target else {
            panic!("{:?}", staged.target)
        };
        assert_eq!(f.slot(), Some(Bank::B));
        assert_eq!(policy::version(&get_env(&mut nand), Slot::B), None);
        assert_eq!(odp_stock(&mut nand), None);

        updater(&mut nand, GOOD_A, dir.path())
            .commit(&staged)
            .unwrap();
        let sha256 = hex::encode(Sha256::digest(&file));
        let other_model = u8::from(allow_other_model);
        assert_eq!(
            odp_stock(&mut nand),
            Some(format!("b {} {sha256} {other_model}", file.len()))
        );
        assert_eq!(get_env(&mut nand).get("odp_recovery"), Some(&b"1"[..]));
    }
}

#[test]
fn a_stock_file_that_fails_a_check_leaves_odp_stock_unset() {
    let dir = tempfile::tempdir().unwrap();
    let mut file = stock_file();
    *file.last_mut().unwrap() ^= 1;
    let (mut nand, _) = front(&[]);
    assert!(
        updater(&mut nand, GOOD_A, dir.path())
            .stage_eff(&file[..])
            .is_err()
    );
    assert_eq!(odp_stock(&mut nand), None);

    // mtd0's check, before the first byte is stored.
    let (mut nand, _) = front(&[]);
    with_record(&mut nand, Record::Flip { n: 0 });
    assert!(
        updater(&mut nand, GOOD_A, dir.path())
            .stage_eff(&stock_file()[..])
            .is_err()
    );
    let e = get_env(&mut nand);
    assert_eq!(policy::version(&e, Slot::B), Some(&b"3.2.0"[..]));
    assert_eq!(e.get("odp_stock"), None);
}

/// [`stock_file`] with another board's preloader in its boot part.
fn another_boards_stock_file() -> Vec<u8> {
    use odp_edge_b_stock::file::sample as s;
    let mut boot = s::boot();
    let pre = odp_edge_b_boot::mtd0::Header::parse(&boot).pre_offset as usize;
    boot[pre + 9] ^= 1;
    s::file(&boot, &s::ubifs(3), &s::obifs())
}

#[test]
fn a_stock_file_for_another_board_leaves_the_slot_as_it_was() {
    let dir = tempfile::tempdir().unwrap();
    let file = another_boards_stock_file();
    // The web upload, a stream (standard input, a URL, or DPMA), and a file.
    for path in ["upload", "stream", "file"] {
        let mut nand = phone_on(memnand::edge_b_full_ubi());
        let before = nand.snapshot();
        let mut u = updater(&mut nand, GOOD_A, dir.path()).stock_system(system(dir.path()));
        let r = match path {
            "upload" => u.stage_eff(&file[..]).map(|_| ()),
            "stream" => u.install_eff(&file[..]).map(|_| ()),
            _ => u.install_eff_file(Cursor::new(&file)).map(|_| ()),
        };
        drop(u);
        let e = r.unwrap_err();
        assert!(matches!(e, UpdateError::WrongModel { .. }), "{path}: {e}");
        assert!(nand.snapshot() == before, "{path}: flash changed");
    }

    let mut nand = phone_on(memnand::edge_b_full_ubi());
    let staged = updater(&mut nand, GOOD_A, dir.path())
        .stock_system(system(dir.path()))
        .options(Options {
            allow_other_model: true,
            ..Default::default()
        })
        .stage_eff(&file[..])
        .unwrap();
    assert!(matches!(&staged.target, Target::Stock(f) if f.slot() == Some(Bank::B)));
}

#[test]
fn a_slot_short_of_memory_writes_a_stock_file_as_it_arrives() {
    let dir = tempfile::tempdir().unwrap();
    let file = stock_file();
    FREE.set(file.len() as u64 + stock::MARGIN - 1);
    let mut nand = phone_on(memnand::edge_b_full_ubi());
    let staged = updater(&mut nand, GOOD_A, dir.path())
        .stock_system(system(dir.path()))
        .stage_eff(&file[..])
        .unwrap();
    assert!(matches!(&staged.target, Target::Stock(f) if f.slot() == Some(Bank::B)));
    assert_eq!(policy::version(&get_env(&mut nand), Slot::B), None);
}

#[test]
fn recovery_refuses_a_stock_file_past_mem_available() {
    let dir = tempfile::tempdir().unwrap();
    let file = stock_file();
    let need = file.len() as u64 + stock::MARGIN;
    for (free, takes) in [(need - 1, false), (need, true)] {
        FREE.set(free);
        let mut nand = phone_on(memnand::edge_b_full_ubi());
        let r = updater(&mut nand, RECOVERY_BOOT, dir.path())
            .stock_system(system(dir.path()))
            .stage_eff(&file[..]);
        assert_eq!(r.is_ok(), takes, "{free}: {r:?}");
    }
}

#[test]
fn recovery_returns_the_phone_to_stock_with_the_file_a_slot_staged() {
    let dir = tempfile::tempdir().unwrap();
    let file = stock_file();
    let mut nand = phone_on(memnand::edge_b_full_ubi());
    let staged = updater(&mut nand, GOOD_A, dir.path())
        .stage_eff(&file[..])
        .unwrap();
    updater(&mut nand, GOOD_A, dir.path())
        .commit(&staged)
        .unwrap();
    let store = opendeskphone_state::Store::new(Model::B10);
    let mut phases = Vec::new();
    let mut recovery = |phases: &mut Vec<UpdatePhase>| {
        updater(&mut nand, RECOVERY_BOOT, dir.path())
            .loader_host(Host::default())
            .stock_system(system(dir.path()))
            .store(store.clone())
            .progress(|p| phases.push(p.clone()))
            .return_staged()
            .unwrap()
    };
    assert_eq!(recovery(&mut phases), Some(staged.version.clone()));
    assert_eq!(phases.first(), Some(&UpdatePhase::Checking));
    assert_eq!(phases.last(), Some(&UpdatePhase::Complete));
    let u = store.get::<opendeskphone_state::Update>();
    assert_eq!(
        (u.incoming_version.as_str(), u.incoming_is_stock),
        (staged.version.as_str(), true)
    );
    assert_eq!(recovery(&mut Vec::new()), None);
    assert_eq!(loaded(&nand), (State::Stock, sample::stock_loader()));
    assert_eq!(odp_stock(&mut nand), None);
}

/// A phone whose return to stock stopped at its last step: the slots
/// gone, stock's UBI in `ubi`, stock U-Boot after the loader's copies,
/// H0s in page 32 as `page_32` leaves it, and the `return` record at
/// `n` = 0.
fn returned_with_record(page_32: impl FnOnce(&scan::Page) -> scan::Page) -> MemNand {
    let (mut f, _) = sample::returned(&[], &old());
    f.set(32, page_32(f.at(32)));
    let mut nand = phone();
    put_env(&mut nand, &Env::new());
    put_mtd0(&nand, &f);
    with_record(&mut nand, stock_return(0));
    nand.stock_ubi(b"stock firmware");
    nand
}

fn install_from_recovery(nand: &mut MemNand) -> crate::Result<Installed> {
    let dir = tempfile::tempdir().unwrap();
    updater(nand, RECOVERY_BOOT, dir.path())
        .loader_host(Host::default())
        .install_eff(&firmware(&images())[..])
}

fn is_bootenv_write(op: &NandOp) -> bool {
    matches!(op, NandOp::Write { part, .. } if part == BOOTENV.name)
}

fn on_block_0(op: &NandOp) -> bool {
    match op {
        NandOp::Erase { part, offset } | NandOp::Write { part, offset, .. } => {
            part == LOADER.name && *offset < u64::from(BLOCK)
        }
        _ => false,
    }
}

#[test]
fn a_package_over_a_return_record_settles_block_0_before_writing_ubi() {
    let mut nand = returned_with_record(torn);
    nand.record_ops();
    install_from_recovery(&mut nand).unwrap();
    let ops = nand.take_ops();
    let on_ubi = |op: &NandOp| match op {
        NandOp::Erase { part, .. } | NandOp::Write { part, .. } => part == UBI.name,
        _ => false,
    };
    let switch = ops.iter().position(is_bootenv_write).unwrap();
    assert!(switch < ops.iter().position(on_block_0).unwrap());
    assert!(switch < ops.iter().position(on_ubi).unwrap());
    let saved = records(&ops);
    assert_eq!(saved[0], Some(Record::Flip { n: 0 }));
    assert!(
        saved
            .iter()
            .all(|r| matches!(r, None | Some(Record::Flip { .. })))
    );
    assert!(!did(&mtd0_ops(ops)).contains(&Did::Program(32)));
    assert_eq!(nand.volume("rootfs_a"), Some(images().rootfs));

    // The slot's start.
    nand.record_ops();
    assert_eq!(
        repair_mtd0(&mut nand, &mut Host::default()).unwrap(),
        Repaired::Nothing
    );
    assert!(mtd0_ops(nand.take_ops()).is_empty());
    let after = mtd0_of(&nand);
    assert_eq!(after.block0(), mtd0::Block0::H0);
    assert!(after.block(0)[32].is_erased());
    assert_eq!(Record::get(&get_env(&mut nand)), None);
    assert_eq!(loaded(&nand), (State::Front, old()));
}

#[test]
fn a_cut_after_a_packages_switch_leaves_a_flip_repair() {
    let fresh = || returned_with_record(torn);
    let mut nand = fresh();
    nand.record_ops();
    install_from_recovery(&mut nand).unwrap();
    // The log leaves out volume writes, which come after block 0's.
    let ops = nand.take_ops();
    let switch = ops.iter().position(is_bootenv_write).unwrap();
    let last = ops.iter().rposition(on_block_0).unwrap();

    for cut in switch + 1..=last {
        for seed in 1..=2 {
            let what = format!("cut {cut}, seed {seed}");
            let mut nand = fresh();
            nand.cut_after(cut as u64, seed);
            assert!(install_from_recovery(&mut nand).is_err(), "{what}");
            assert!(nand.is_dead(), "{what}");
            nand.power_on();
            assert_eq!(
                repair_mtd0(&mut nand, &mut Host::default()).unwrap(),
                Repaired::Done(Record::Flip { n: 0 }),
                "{what}"
            );
            let after = mtd0_of(&nand);
            assert_eq!(after.block0(), mtd0::Block0::H0, "{what}");
            assert!(after.block(0)[32].is_erased(), "{what}");
            assert_eq!(loaded(&nand), (State::Front, old()), "{what}");
        }
    }
}

#[test]
fn a_block_0_that_never_reads_erased_refuses_packages_with_ubi_unchanged() {
    let mut nand = returned_with_record(|p| p.clone());
    nand.stuck_erases(LOADER.name, 32, 3);
    let kept = |nand: &mut MemNand| {
        let env = get_env(nand);
        (
            nand.contents(UBI.name),
            nand.contents(KERNEL_A.name),
            nand.contents(odp_edge_b_boot::layout::KERNEL_B.name),
            policy::version(&env, Slot::A).map(<[u8]>::to_vec),
            policy::version(&env, Slot::B).map(<[u8]>::to_vec),
        )
    };
    let before = kept(&mut nand);
    let e = install_from_recovery(&mut nand).unwrap_err();
    assert!(matches!(e, UpdateError::Verify(_)), "{e}");
    assert!(kept(&mut nand) == before);
    assert!(!nand.ubi_attached());
    let env = get_env(&mut nand);
    assert!(env.get(store::PAGE32).is_some());
    assert_eq!(Record::get(&env), None);

    // H0s stays in page 32, where the boot code's scan meets it.
    assert!(!mtd0_of(&nand).block(0)[32].is_erased());
    let before = nand.snapshot();
    let e = install_from_recovery(&mut nand).unwrap_err();
    assert!(matches!(e, UpdateError::Refused(_)), "{e}");
    assert!(nand.snapshot() == before);
}

#[test]
fn a_package_over_a_loader_record_or_none_installs_as_before() {
    let i = images();
    let crc = crc::Crc::<u32>::new(&crc::CRC_32_JAMCRC).checksum(&new());
    let front = Record::Front {
        size: new().len() as u32,
        crc,
        n: 0,
    };
    for boot in [GOOD_A, RECOVERY_BOOT] {
        for record in [None, Some(Record::Back), Some(front)] {
            let what = format!("{boot}, {record:?}");
            let dir = tempfile::tempdir().unwrap();
            let mut nand = phone();
            if let Some(r) = record {
                with_record(&mut nand, r);
            }
            nand.record_ops();
            updater(&mut nand, boot, dir.path())
                .install_eff(&firmware(&i)[..])
                .unwrap();
            assert!(mtd0_ops(nand.take_ops()).is_empty(), "{what}");
            assert_eq!(Record::get(&get_env(&mut nand)), record.map(Some), "{what}");
            assert_eq!(nand.volume("rootfs_b"), Some(i.rootfs.clone()), "{what}");
        }
    }
}

#[test]
fn a_package_over_a_flip_record_finishes_the_flip_first() {
    let mut nand = returned_with_record(torn);
    with_record(&mut nand, Record::Flip { n: 0 });
    install_from_recovery(&mut nand).unwrap();
    let after = mtd0_of(&nand);
    assert_eq!(after.block0(), mtd0::Block0::H0);
    assert!(after.block(0)[32].is_erased());
    assert_eq!(Record::get(&get_env(&mut nand)), None);
    assert_eq!(loaded(&nand), (State::Front, old()));
}

#[test]
fn a_record_refuses_a_dry_run_and_a_package_without_the_watchdogs_feeder() {
    let dir = tempfile::tempdir().unwrap();
    for dry_run in [true, false] {
        let mut nand = returned_with_record(torn);
        let before = nand.snapshot();
        let e = {
            let mut u = updater(&mut nand, RECOVERY_BOOT, dir.path());
            if dry_run {
                u = u.loader_host(Host::default()).options(Options {
                    dry_run: true,
                    ..Default::default()
                });
            }
            u.install_eff(&firmware(&images())[..]).unwrap_err()
        };
        assert!(
            matches!(e, UpdateError::Refused(_)),
            "dry run {dry_run}: {e}"
        );
        assert!(nand.snapshot() == before, "dry run {dry_run}");
    }
}

fn open(nand: &mut MemNand) -> Chip<'_, '_> {
    Chip::open(nand, None).unwrap()
}

fn env_vars(list: &[(&str, &str)]) -> ubootenv::Vars {
    list.iter()
        .map(|(k, v)| (k.as_bytes().to_vec(), v.as_bytes().to_vec()))
        .collect()
}

#[test]
fn save_round_trips_past_a_bad_block() {
    let want = env_vars(&[("bootcmd", "run linux_boot"), ("bootdelay", "0")]);
    for bad in [false, true] {
        let mut nand = memnand::edge_b();
        if bad {
            nand.set_bad(odp_edge_b_boot::layout::RESERVED.name, 0);
        }
        ubootenv::save(&mut open(&mut nand), &want).unwrap();
        assert_eq!(
            ubootenv::parse(&ubootenv::read(&mut open(&mut nand)).unwrap()),
            Some(want.clone())
        );
    }
}

#[test]
fn a_save_that_reads_back_wrong_once_passes_at_the_second_try() {
    let want = env_vars(&[("a", "1")]);
    let mut nand = memnand::edge_b();
    nand.corrupt_next_writes(odp_edge_b_boot::layout::RESERVED.name, 0, 1);
    ubootenv::save(&mut open(&mut nand), &want).unwrap();
    assert_eq!(
        ubootenv::parse(&ubootenv::read(&mut open(&mut nand)).unwrap()),
        Some(want)
    );
}

#[test]
fn a_save_that_reads_back_wrong_refuses() {
    let mut nand = memnand::edge_b();
    nand.corrupt_writes(odp_edge_b_boot::layout::RESERVED.name, 0);
    let e = ubootenv::save(&mut open(&mut nand), &env_vars(&[("a", "1")])).unwrap_err();
    assert!(matches!(e, stock_code::Error::Verify(_)), "{e}");
}
