use std::cell::RefCell;
use std::io::Cursor;
use std::rc::Rc;

use odp_edge_b_boot::image::uimage::{self, HEADER_LEN, Header};
use odp_edge_b_boot::layout::{BLOCK, BOOTENV, KERNEL_A, LOADER, RECOVERY, UBI, UBI_LEB};
use odp_edge_b_boot::{Env, Slot, mtd0, policy, store};
use opendeskphone_hal::{Mtd, UbiVolumeInfo};
use opendeskphone_ota::proto::{self, Version};
use opendeskphone_ota::{Input, Target as OtaTarget};
use opendeskphone_state::Model;

use super::*;
use crate::install::{Options, Target, Updater};
use crate::memnand::{self, MemNand};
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

/// A B10 running slot A, confirmed, with slot B holding 3.2.0.
fn phone() -> MemNand {
    let mut nand = memnand::edge_b();
    put_env(
        &mut nand,
        &env(&[("odp_slot", "a"), ("odp_a", "3.3.0"), ("odp_b", "3.2.0")]),
    );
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
    let loader = vec![9u8; 1000];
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
            "a loader in a firmware package",
            package(
                &["B10"],
                None,
                &[
                    k(),
                    r(),
                    input("l", proto::Loader::default().into(), &loader),
                ],
            ),
            "image",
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
    nand.load(RECOVERY.name, &i.recovery);
    let erases = nand.erases(RECOVERY.name);
    updater(&mut nand, GOOD_A, dir.path())
        .install_eff(&firmware(&i)[..])
        .unwrap();
    assert_eq!(nand.erases(RECOVERY.name), erases);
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

/// A block 0 of the device's shape holding `loader`.
fn block_zero(loader: &[u8]) -> Vec<u8> {
    let pre: Vec<u8> = (0..0x1e80).map(|i| (i * 13) as u8).collect();
    let mut b = mtd0::sample::block0(&pre);
    let mut out = vec![0; BLOCK as usize];
    let n = mtd0::pack(&b, loader, &mut out).unwrap();
    b[..n].copy_from_slice(&out[..n]);
    b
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

#[test]
fn writes_the_loader_into_block_zero() {
    let dir = tempfile::tempdir().unwrap();
    let old = vec![1u8; 50_000];
    let new: Vec<u8> = (0..60_001u32).map(|i| (i % 241) as u8).collect();
    let mut nand = phone();
    nand.load(LOADER.name, &block_zero(&old));
    let host = Host::default();
    updater(&mut nand, GOOD_A, dir.path())
        .loader_host(host.clone())
        .install_eff(&loader_package(&new, version(3, 3, 0))[..])
        .unwrap();
    let b = nand.contents(LOADER.name);
    assert_eq!(mtd0::check(&b).unwrap().1, &new[..]);
    let device = block_zero(&old);
    assert_eq!(b[..0x14], device[..0x14]);
    assert_eq!(b[0x26c..0x26c + 0x1e80], device[0x26c..0x26c + 0x1e80]);
    assert_eq!(*host.0.borrow(), ["hold", "feed", "release"]);
}

#[test]
fn loader_refusals() {
    let dir = tempfile::tempdir().unwrap();
    let old = vec![1u8; 50_000];
    let new = vec![2u8; 50_000];
    let pkg = loader_package(&new, version(3, 3, 0));
    let mut broken = block_zero(&old);
    broken[0x30] ^= 1;
    let trial = "odp.slot=a odp.boot=trial odp.loader=3.3.0";
    let recovery = "odp.boot=recovery odp.loader=3.3.0";
    for (what, cmdline, block, bad) in [
        ("on trial", trial, block_zero(&old), false),
        ("from recovery", recovery, block_zero(&old), false),
        ("installed already", GOOD_A, block_zero(&new), false),
        ("a broken header", GOOD_A, broken.clone(), false),
        ("a bad block 0", GOOD_A, block_zero(&old), true),
    ] {
        let mut nand = phone();
        nand.load(LOADER.name, &block);
        if bad {
            nand.set_bad(LOADER.name, 0);
        }
        let before = nand.snapshot();
        let e = updater(&mut nand, cmdline, dir.path())
            .loader_host(Host::default())
            .install_eff(&pkg[..])
            .unwrap_err();
        assert!(matches!(e, UpdateError::Refused(_)), "{what}: {e}");
        assert!(nand.snapshot() == before, "{what}: flash changed");
    }

    let mut nand = phone();
    nand.load(LOADER.name, &block_zero(&old));
    let e = updater(&mut nand, GOOD_A, dir.path())
        .install_eff(&pkg[..])
        .unwrap_err();
    assert!(matches!(e, UpdateError::Refused(_)), "{e}");
}

#[test]
fn a_loader_that_does_not_read_back_puts_block_zero_back() {
    let dir = tempfile::tempdir().unwrap();
    let old = block_zero(&[1u8; 50_000]);
    let mut nand = phone();
    nand.load(LOADER.name, &old);
    nand.corrupt_next_writes(LOADER.name, 0, 3);
    let host = Host::default();
    let e = updater(&mut nand, GOOD_A, dir.path())
        .loader_host(host.clone())
        .install_eff(&loader_package(&[2u8; 50_000], version(3, 3, 0))[..])
        .unwrap_err();
    assert!(matches!(e, UpdateError::Verify(_)), "{e}");
    assert_eq!(nand.contents(LOADER.name)[..BLOCK as usize], old[..]);
    assert!(!nand.is_bad(LOADER.name, 0));
    assert_eq!(
        *host.0.borrow(),
        ["hold", "feed", "feed", "feed", "feed", "release"]
    );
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
