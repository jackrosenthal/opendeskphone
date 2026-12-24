use std::cell::RefCell;
use std::io::Cursor;
use std::rc::Rc;

use odp_boot_slots::{Env, policy, store};
use odp_vvx_boot::bootblock::{self, LoaderId};
use odp_vvx_boot::layout::{BLOCK, LOADER, NAND_256M, UBI_LEB};
use odp_vvx_boot::loader::RECORD;
use odp_vvx_boot::sim::sample;
use odp_vvx_boot::stock::{self, Checksum};
use opendeskphone_hal::memnand::Op;
use opendeskphone_hal::{Mtd, MtdFlash};
use opendeskphone_ota::proto::{self, Version};
use opendeskphone_ota::{Input, Target as OtaTarget};
use opendeskphone_state::Model;

use super::*;
use crate::install::{Installed, Target, Updater};
use crate::memnand::{self, MemNand};
use crate::slots::{CarriedLoader, SlotFamily};

mod returns;

const L: &flash::Layout = &NAND_256M;
/// A VVX 400's part number and revision.
const VVX400: (&str, &str) = ("3111-46157-002", "3");
const GOOD_A: &str = "ubi.mtd=ubi odp.slot=a odp.boot=good odp.loader=3.4.0";
const TRIAL_A: &str = "ubi.mtd=ubi odp.slot=a odp.boot=trial odp.loader=3.4.0";
const RECOVERY_BOOT: &str = "panic=10 odp.boot=recovery odp.loader=3.4.0";
const XMODEM: &str = "panic=10 odp.boot=xmodem odp.loader=3.4.0";

const fn id(minor: u32) -> LoaderId {
    LoaderId {
        major: 3,
        minor,
        patch: 0,
    }
}

fn version(minor: u32) -> Version {
    Version {
        major: 3,
        minor,
        patch: 0,
        ..Default::default()
    }
}

struct Images {
    kernel: Vec<u8>,
    rootfs: Vec<u8>,
    recovery: Vec<u8>,
    loader: Vec<u8>,
}

fn images() -> Images {
    Images {
        kernel: sample::odp_kernel("ODP 3.5.0 VVX400"),
        rootfs: (0..200_000u32).map(|i| (i % 251) as u8).collect(),
        recovery: sample::odp_kernel("ODP 3.5.0 VVX400 recovery"),
        loader: sample::loader(id(5)),
    }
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

fn loader_target() -> OtaTarget {
    proto::Loader::default().into()
}

fn package(models: &[&str], min_loader: Option<Version>, inputs: &[Input]) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    opendeskphone_ota::write(&mut out, models, version(5), min_loader, inputs).unwrap();
    out.into_inner()
}

/// Where a firmware package carries its loader.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Carry {
    No,
    First,
    Last,
}

fn firmware_with(
    i: &Images,
    models: &[&str],
    min_loader: Option<Version>,
    carry: Carry,
) -> Vec<u8> {
    let loader = || Input {
        entry: "vvx-boot0.img",
        target: loader_target(),
        data: &i.loader,
    };
    let mut inputs = Vec::new();
    if carry == Carry::First {
        inputs.push(loader());
    }
    inputs.extend([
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
    ]);
    if carry == Carry::Last {
        inputs.push(loader());
    }
    package(models, min_loader, &inputs)
}

fn firmware(i: &Images, carry: Carry) -> Vec<u8> {
    firmware_with(i, &["VVX400"], None, carry)
}

fn loader_package(loader: &[u8]) -> Vec<u8> {
    package(
        &["VVX300", "VVX310", "VVX400", "VVX410"],
        None,
        &[Input {
            entry: "vvx-boot0.img",
            target: loader_target(),
            data: loader,
        }],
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
    let mut part = nand.open(L.bootenv.name).unwrap();
    let mut flash = MtdFlash(part.as_mut());
    let mut loaded = store::load(&mut flash);
    store::save(&mut flash, &mut loaded, e).unwrap();
}

fn get_env(nand: &mut MemNand) -> Env {
    let mut part = nand.open(L.bootenv.name).unwrap();
    store::load(&mut MtdFlash(part.as_mut())).env.unwrap()
}

/// `loader`'s block `n`, counted from the partition's start.
fn block(nand: &MemNand, n: usize) -> Vec<u8> {
    let b = BLOCK as usize;
    nand.contents(LOADER.name)[n * b..(n + 1) * b].to_vec()
}

fn put_block(nand: &mut MemNand, n: usize, data: &[u8]) {
    let mut part = nand.open(LOADER.name).unwrap();
    let at = (n * BLOCK as usize) as u64;
    part.erase(at).unwrap();
    part.write(at, data).unwrap();
}

fn element(loader: &[u8]) -> Vec<u8> {
    bootblock::element(loader).unwrap()
}

fn holds(nand: &MemNand, n: usize, loader: &[u8]) -> bool {
    block(nand, n).starts_with(&element(loader))
}

/// A VVX 400 running slot A, confirmed, with slot B holding 3.3.0, and
/// loader 3.4.0 in block 4.
fn phone() -> MemNand {
    let mut nand = memnand::vvx(VVX400.0, VVX400.1);
    put_env(
        &mut nand,
        &env(&[
            ("odp_slot", "a"),
            ("odp_a", "3.4.0"),
            ("odp_b", "3.3.0"),
            (RECORD, "4"),
        ]),
    );
    put_block(&mut nand, 0, &element(&sample::loader(id(4))));
    nand
}

/// A VVX 400 after the migration: stock U-Boot in block 4, in an element
/// whose header matches the loader's, stock's UBI, and the boot state that
/// boots recovery.
fn migrated() -> MemNand {
    migrated_on(VVX400)
}

fn migrated_on((part, revision): (&str, &str)) -> MemNand {
    let mut nand = memnand::vvx(part, revision);
    nand.stock_ubi(b"stock ffs0");
    put_env(&mut nand, &sample::migration_env());
    put_block(&mut nand, 0, &element(&sample::u_boot_image()));
    nand
}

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

fn updater<'a>(nand: &'a mut MemNand, cmdline: &str, dir: &std::path::Path) -> Updater<'a> {
    Updater::new(nand, Model::B10, cmdline, dir).family(SlotFamily::Vvx, "VVX400")
}

fn hosted<'a>(nand: &'a mut MemNand, cmdline: &str, dir: &std::path::Path) -> Updater<'a> {
    updater(nand, cmdline, dir).loader_host(Host::default())
}

fn carried(done: &Installed) -> Option<CarriedLoader> {
    match &done.target {
        Target::Slot { loader, .. } => loader.clone(),
        t => panic!("{t:?}"),
    }
}

fn start(nand: &MemNand, part: &str, len: usize) -> Vec<u8> {
    nand.contents(part)[..len].to_vec()
}

#[test]
fn installs_into_the_slot_not_running_and_writes_the_loader_last() {
    let dir = tempfile::tempdir().unwrap();
    let i = images();
    let mut nand = phone();
    nand.record_ops();
    let done = hosted(&mut nand, GOOD_A, dir.path())
        .install_eff(&firmware(&i, Carry::Last)[..])
        .unwrap();
    assert_eq!(carried(&done), Some(CarriedLoader::Written));
    assert_eq!(start(&nand, L.kernel_b.name, i.kernel.len()), i.kernel);
    assert_eq!(nand.volume("rootfs_b"), Some(i.rootfs.clone()));
    assert_eq!(start(&nand, L.recovery.name, i.recovery.len()), i.recovery);
    assert!(holds(&nand, 0, &i.loader));
    let e = get_env(&mut nand);
    assert_eq!(policy::version(&e, Slot::B), Some(&b"3.5.0"[..]));
    assert!(policy::on_trial(&e));
    assert_eq!(e.get(RECORD), Some(&b"4"[..]));

    // Page 0 of the loader's block is programmed last, after the slot.
    let writes: Vec<(String, u64)> = nand
        .take_ops()
        .into_iter()
        .filter_map(|op| match op {
            Op::Write { part, offset, .. } => Some((part, offset)),
            _ => None,
        })
        .collect();
    let loader = |p: &(String, u64)| p.0 == LOADER.name;
    let first = writes.iter().position(loader).unwrap();
    assert!(writes[..first].iter().any(|w| w.0 == L.kernel_b.name));
    let last = writes.iter().rposition(loader).unwrap();
    assert_eq!(writes[last].1, 0);
    assert!(writes[last + 1..].iter().all(|w| w.0 == L.bootenv.name));
}

#[test]
fn leaves_a_loader_in_use_as_is() {
    let dir = tempfile::tempdir().unwrap();
    let i = images();
    let mut nand = phone();
    put_block(&mut nand, 0, &element(&i.loader));
    let erases = nand.erases(LOADER.name);
    let done = hosted(&mut nand, GOOD_A, dir.path())
        .install_eff(&firmware(&i, Carry::Last)[..])
        .unwrap();
    assert_eq!(carried(&done), Some(CarriedLoader::Current));
    assert_eq!(nand.erases(LOADER.name), erases);
}

#[test]
fn a_package_without_a_loader_keeps_the_loader() {
    let dir = tempfile::tempdir().unwrap();
    let i = images();
    let mut nand = phone();
    let before = block(&nand, 0);
    let done = updater(&mut nand, GOOD_A, dir.path())
        .install_eff(&firmware(&i, Carry::No)[..])
        .unwrap();
    assert_eq!(carried(&done), None);
    assert_eq!(block(&nand, 0), before);
}

#[test]
fn the_loader_write_needs_the_watchdogs_feeder() {
    let dir = tempfile::tempdir().unwrap();
    let i = images();
    let mut nand = phone();
    let e = updater(&mut nand, GOOD_A, dir.path())
        .install_eff(&firmware(&i, Carry::Last)[..])
        .unwrap_err();
    assert!(matches!(e, UpdateError::Refused(_)), "{e}");
    assert!(holds(&nand, 0, &sample::loader(id(4))));
    assert!(!policy::on_trial(&get_env(&mut nand)));
}

#[test]
fn the_loader_goes_into_the_first_good_block() {
    let dir = tempfile::tempdir().unwrap();
    let i = images();
    let mut nand = migrated();
    nand.set_bad(LOADER.name, 0);
    nand.set_bad(LOADER.name, 1);
    let u_boot = block(&nand, 0);
    hosted(&mut nand, RECOVERY_BOOT, dir.path())
        .install_eff(&firmware(&i, Carry::First)[..])
        .unwrap();
    assert!(holds(&nand, 2, &i.loader));
    assert_eq!(block(&nand, 0), u_boot);
    assert_eq!(get_env(&mut nand).get(RECORD), Some(&b"6"[..]));
}

#[test]
fn refuses_a_loader_block_other_than_the_recorded_one() {
    let dir = tempfile::tempdir().unwrap();
    let i = images();
    let mut nand = phone();
    put_block(&mut nand, 1, &element(&sample::loader(id(4))));
    nand.set_bad(LOADER.name, 0);
    let e = hosted(&mut nand, GOOD_A, dir.path())
        .install_eff(&firmware(&i, Carry::Last)[..])
        .unwrap_err();
    assert!(matches!(e, UpdateError::Refused(_)), "{e}");
    assert!(holds(&nand, 1, &sample::loader(id(4))));
    assert!(!policy::on_trial(&get_env(&mut nand)));
}

#[test]
fn a_write_that_does_not_read_back_is_done_once_more() {
    let dir = tempfile::tempdir().unwrap();
    let i = images();
    let mut nand = phone();
    nand.corrupt_next_writes(LOADER.name, 0, 1);
    let erases = nand.erases(LOADER.name);
    hosted(&mut nand, GOOD_A, dir.path())
        .install_eff(&firmware(&i, Carry::Last)[..])
        .unwrap();
    assert!(holds(&nand, 0, &i.loader));
    assert_eq!(nand.erases(LOADER.name), erases + 2);
}

#[test]
fn a_second_failed_write_fails_without_a_bad_block_mark() {
    let dir = tempfile::tempdir().unwrap();
    let i = images();
    let mut nand = phone();
    nand.corrupt_writes(LOADER.name, 0);
    let erases = nand.erases(LOADER.name);
    let e = hosted(&mut nand, GOOD_A, dir.path())
        .install_eff(&firmware(&i, Carry::Last)[..])
        .unwrap_err();
    assert!(matches!(e, UpdateError::Verify(_)), "{e}");
    assert!(e.to_string().contains("install the package again"), "{e}");
    assert_eq!(nand.erases(LOADER.name), erases + 2);
    assert!(!nand.is_bad(LOADER.name, 0));
    assert!(!policy::on_trial(&get_env(&mut nand)));
}

#[test]
fn refuses_to_replace_stock_u_boot_in_another_header() {
    let dir = tempfile::tempdir().unwrap();
    let i = images();
    let mut nand = migrated();
    returns::put_stock_kernel(&mut nand);
    let mut u_boot = block(&nand, 0);
    // The header checksum and the metadata's Checksum= leave out word 0x20.
    u_boot[0x20..0x24].copy_from_slice(&0x20u32.to_le_bytes());
    put_block(&mut nand, 0, &u_boot);
    let slots = |n: &MemNand| [L.kernel_a.name, L.kernel_b.name].map(|p| n.contents(p));
    let stock_slots = slots(&nand);
    for dry_run in [true, false] {
        let e = hosted(&mut nand, RECOVERY_BOOT, dir.path())
            .options(crate::install::Options {
                dry_run,
                ..Default::default()
            })
            .install_eff(&firmware(&i, Carry::First)[..])
            .unwrap_err();
        assert!(matches!(e, UpdateError::Refused(_)), "{e}");
        assert!(
            e.to_string()
                .contains("options: 0x20 in stock's, 0x0 in ours"),
            "{e}"
        );
        assert_eq!(block(&nand, 0), u_boot);
        assert!(slots(&nand) == stock_slots);
    }
}

#[test]
fn refuses_a_loader_without_a_loader_id() {
    let dir = tempfile::tempdir().unwrap();
    let mut i = images();
    i.loader = bootblock::wrap(&[0; 64]);
    let mut nand = phone();
    let e = hosted(&mut nand, GOOD_A, dir.path())
        .install_eff(&firmware(&i, Carry::Last)[..])
        .unwrap_err();
    assert!(matches!(e, UpdateError::Image(_)), "{e}");
}

#[test]
fn the_migration_state_writes_the_loader_before_the_slot() {
    let dir = tempfile::tempdir().unwrap();
    let i = images();
    let mut nand = migrated();
    nand.record_ops();
    let done = hosted(&mut nand, RECOVERY_BOOT, dir.path())
        .install_eff(&firmware(&i, Carry::First)[..])
        .unwrap();
    assert_eq!(carried(&done), Some(CarriedLoader::Written));
    assert!(holds(&nand, 0, &i.loader));
    assert_eq!(start(&nand, L.kernel_a.name, i.kernel.len()), i.kernel);
    assert_eq!(nand.volume("rootfs_a"), Some(i.rootfs.clone()));
    let e = get_env(&mut nand);
    assert_eq!(e.get(RECORD), Some(&b"4"[..]));
    assert_eq!(policy::version(&e, Slot::A), Some(&b"3.5.0"[..]));
    assert!(policy::on_trial(&e));

    // Nothing but the boot state is written before the loader's block is
    // whole.
    let ops = nand.take_ops();
    let page0 = ops
        .iter()
        .position(|op| matches!(op, Op::Write { part, offset: 0, .. } if part == LOADER.name))
        .unwrap();
    for op in &ops[..page0] {
        let part = match op {
            Op::Erase { part, .. } | Op::Write { part, .. } => part,
            op => panic!("{op:?}"),
        };
        assert!(
            [LOADER.name, L.bootenv.name].contains(&part.as_str()),
            "{op:?}"
        );
    }
    assert!(
        ops[page0..]
            .iter()
            .any(|op| matches!(op, Op::Erase { part, .. } if part == L.ubi.name))
    );
}

#[test]
fn formats_ubi_for_the_models_layout() {
    let i = images();
    let vvx201 = ("3111-40450-001", "1");
    for (model, board, lebs) in [("VVX400", VVX400, 512), ("VVX201", vvx201, 372)] {
        let layout = hwdesc::board(board.0, board.1).unwrap().layout;
        let dir = tempfile::tempdir().unwrap();
        let mut nand = migrated_on(board);
        Updater::new(&mut nand, Model::B10, RECOVERY_BOOT, dir.path())
            .family(SlotFamily::Vvx, model)
            .loader_host(Host::default())
            .install_eff(&firmware_with(&i, &[model], None, Carry::First)[..])
            .unwrap();
        let sizes: Vec<(String, u64)> = nand
            .ubi_volumes(L.ubi.name)
            .unwrap()
            .into_iter()
            .map(|v| (v.name, v.size / u64::from(UBI_LEB)))
            .collect();
        let data = layout.ubi_lebs() - 2 * lebs;
        let want = [("rootfs_a", lebs), ("rootfs_b", lebs), ("data", data)]
            .map(|(n, l)| (n.to_string(), u64::from(l)));
        assert_eq!(sizes, want, "{model}");
    }
}

#[test]
fn the_migration_state_refuses_a_package_it_cannot_install() {
    let dir = tempfile::tempdir().unwrap();
    let i = images();
    for (what, cmdline, package, host) in [
        ("no loader", RECOVERY_BOOT, firmware(&i, Carry::No), true),
        (
            "the loader last",
            RECOVERY_BOOT,
            firmware(&i, Carry::Last),
            true,
        ),
        (
            "no feeder",
            RECOVERY_BOOT,
            firmware(&i, Carry::First),
            false,
        ),
        ("XMODEM", XMODEM, firmware(&i, Carry::First), true),
    ] {
        let mut nand = migrated();
        let u_boot = block(&nand, 0);
        let mut u = updater(&mut nand, cmdline, dir.path());
        if host {
            u = u.loader_host(Host::default());
        }
        let e = u.install_eff(&package[..]).unwrap_err();
        drop(u);
        assert!(matches!(e, UpdateError::Refused(_)), "{what}: {e}");
        assert_eq!(block(&nand, 0), u_boot, "{what}");
        assert!(!nand.ubi_attached(), "{what}");
        assert_eq!(get_env(&mut nand), sample::migration_env(), "{what}");
    }
}

#[test]
fn a_dry_run_in_the_migration_state_leaves_the_loader_and_ubi() {
    let dir = tempfile::tempdir().unwrap();
    let i = images();
    let mut nand = migrated();
    let u_boot = block(&nand, 0);
    let done = hosted(&mut nand, RECOVERY_BOOT, dir.path())
        .options(crate::install::Options {
            dry_run: true,
            ..Default::default()
        })
        .install_eff(&firmware(&i, Carry::First)[..])
        .unwrap();
    assert_eq!(carried(&done), Some(CarriedLoader::DryRun));
    assert_eq!(block(&nand, 0), u_boot);
    assert!(!nand.ubi_attached());
    assert_eq!(get_env(&mut nand).get(RECORD), None);
}

#[test]
fn an_xmodem_boot_keeps_the_loader() {
    let dir = tempfile::tempdir().unwrap();
    let i = images();
    let mut nand = phone();
    let before = block(&nand, 0);
    let done = hosted(&mut nand, XMODEM, dir.path())
        .install_eff(&firmware(&i, Carry::Last)[..])
        .unwrap();
    assert_eq!(carried(&done), Some(CarriedLoader::Kept));
    assert_eq!(block(&nand, 0), before);
    assert_eq!(start(&nand, L.kernel_b.name, i.kernel.len()), i.kernel);
}

#[test]
fn min_loader_is_judged_against_the_loader_after_the_install() {
    let dir = tempfile::tempdir().unwrap();
    let i = images();
    for (cmdline, min, carry, ok) in [
        // The package's loader, which has the package's version, 3.5.0.
        (GOOD_A, 5, Carry::Last, true),
        (GOOD_A, 6, Carry::Last, false),
        // The running loader, 3.4.0.
        (GOOD_A, 4, Carry::No, true),
        (GOOD_A, 5, Carry::No, false),
        (XMODEM, 5, Carry::Last, false),
    ] {
        let mut nand = phone();
        let package = firmware_with(&i, &["VVX400"], Some(version(min)), carry);
        let r = hosted(&mut nand, cmdline, dir.path()).install_eff(&package[..]);
        match ok {
            true => assert!(r.is_ok(), "{cmdline} {min}: {:?}", r.err()),
            false => assert!(
                matches!(r, Err(UpdateError::Refused(_))),
                "{cmdline} {min}: {:?}",
                r.err()
            ),
        }
    }
}

#[test]
fn refuses_a_slot_on_trial() {
    let dir = tempfile::tempdir().unwrap();
    let i = images();
    let mut nand = phone();
    put_env(
        &mut nand,
        &env(&[
            ("odp_slot", "a"),
            ("odp_a", "3.4.0"),
            ("odp_b", "3.3.0"),
            ("upgrade_available", "1"),
            (RECORD, "4"),
        ]),
    );
    let e = hosted(&mut nand, TRIAL_A, dir.path())
        .install_eff(&firmware(&i, Carry::Last)[..])
        .unwrap_err();
    assert!(matches!(e, UpdateError::Refused(_)), "{e}");
}

/// The hardware descriptor names the model a package must be for, whatever
/// the running firmware's; without a descriptor, only a forced install
/// goes on.
#[test]
fn checks_the_model_against_the_hardware_descriptor() {
    let dir = tempfile::tempdir().unwrap();
    let i = images();
    let mut nand = phone();
    fn as_vvx410<'a>(nand: &'a mut MemNand, dir: &std::path::Path) -> Updater<'a> {
        Updater::new(nand, Model::B10, GOOD_A, dir)
            .family(SlotFamily::Vvx, "VVX410")
            .loader_host(Host::default())
    }
    let vvx410 = firmware_with(&i, &["VVX410"], None, Carry::Last);
    let e = as_vvx410(&mut nand, dir.path())
        .install_eff(&vvx410[..])
        .unwrap_err();
    assert!(matches!(e, UpdateError::WrongModel { .. }), "{e}");
    nand.load(L.factory.name, &[0xff; BLOCK as usize * 6]);
    let e = as_vvx410(&mut nand, dir.path())
        .install_eff(&vvx410[..])
        .unwrap_err();
    assert!(matches!(e, UpdateError::Refused(_)), "{e}");
    as_vvx410(&mut nand, dir.path())
        .options(crate::install::Options {
            allow_other_model: true,
            ..Default::default()
        })
        .install_eff(&vvx410[..])
        .unwrap();
}

/// A board of a variant takes the package's kernel for the variant, and
/// other boards the kernel without one.
#[test]
fn installs_the_kernel_of_the_boards_variant() {
    use odp_vvx_boot::layout::PAGE;
    use sha2::{Digest, Sha256};

    let dir = tempfile::tempdir().unwrap();
    let i = images();
    let swapped = sample::odp_kernel("ODP 3.5.0 VVX250 swapped");
    let for_swapped = proto::Partition {
        name: "kernel".into(),
        slotted: true,
        variant: hwdesc::SWAPPED.into(),
        ..Default::default()
    };
    let vvx250 = package(
        &["VVX250"],
        None,
        &[
            Input {
                entry: "kernel.uimage",
                target: partition("kernel", true),
                data: &i.kernel,
            },
            Input {
                entry: "kernel-swapped.uimage",
                target: for_swapped.into(),
                data: &swapped,
            },
            Input {
                entry: "rootfs.squashfs",
                target: rootfs(),
                data: &i.rootfs,
            },
        ],
    );
    for (revision, kernel) in [("2", &i.kernel), ("1", &swapped)] {
        let mut nand = phone();
        let at = ((20 - L.factory.offset / BLOCK) * BLOCK) as usize;
        let text = format!("Part number=3111-48820-001;Revision={revision};");
        let mut factory = vec![0xff; at + PAGE as usize];
        factory[at..at + 6].copy_from_slice(&[0x00, 0x04, 0xf2, 0x01, 0x02, 0x03]);
        factory[at + 6..at + 6 + text.len()].copy_from_slice(text.as_bytes());
        nand.load(L.factory.name, &factory);

        updater(&mut nand, GOOD_A, dir.path())
            .install_eff(&vvx250[..])
            .unwrap();
        assert_eq!(start(&nand, L.kernel_b.name, kernel.len()), *kernel);
        let info = crate::slots::package_info(Model::Vvx250, &vvx250, variant(&mut nand)).unwrap();
        assert_eq!(info.image.kernel_sha256[..], Sha256::digest(kernel)[..]);
    }
}

#[test]
fn a_loader_package_installs_only_from_a_confirmed_slot() {
    let dir = tempfile::tempdir().unwrap();
    let loader = sample::loader(id(6));
    let mut nand = phone();
    let e = hosted(&mut nand, RECOVERY_BOOT, dir.path())
        .install_eff(&loader_package(&loader)[..])
        .unwrap_err();
    assert!(matches!(e, UpdateError::Refused(_)), "{e}");
    assert!(holds(&nand, 0, &sample::loader(id(4))));
    let done = hosted(&mut nand, GOOD_A, dir.path())
        .install_eff(&loader_package(&loader)[..])
        .unwrap();
    assert!(matches!(done.target, Target::Loader { .. }));
    assert!(holds(&nand, 0, &loader));
}

#[test]
fn status_shows_the_loader_in_flash() {
    let mut nand = phone();
    let st = slots::family_status(SlotFamily::Vvx, &mut nand).unwrap();
    assert_eq!(
        st.loader,
        Some(FlashLoader {
            block: 4,
            version: Some(semver::Version::new(3, 4, 0)),
        })
    );
    let mut nand = migrated();
    let st = slots::family_status(SlotFamily::Vvx, &mut nand).unwrap();
    assert_eq!(
        st.loader,
        Some(FlashLoader {
            block: 4,
            version: None,
        })
    );
}

#[test]
fn reads_the_descriptor_past_bad_blocks() {
    let page = |part: &str| {
        let mut page = [0xff; PAGE as usize];
        let text = format!("Part number={part};Revision=3;Region=14;");
        page[..6].copy_from_slice(&[0x00, 0x04, 0xf2, 0x01, 0x02, 0x03]);
        page[6..6 + text.len()].copy_from_slice(text.as_bytes());
        page
    };
    let nand = opendeskphone_hal::memnand::MemNand::with_layout(
        PAGE,
        BLOCK,
        &[("bootl1", 4), ("loader", 12), ("factory", 48)],
        Vec::new(),
    );
    nand.protect("factory");
    let mut mtd = nand.clone();
    assert!(read_hwdesc(&mut mtd).is_err());
    // Blocks 20 and 21, `factory`'s fifth and sixth.
    let block = BLOCK as usize;
    let mut factory = vec![0xff; 6 * block];
    factory[4 * block..][..PAGE as usize].copy_from_slice(&page("3111-46162-001"));
    factory[5 * block..][..PAGE as usize].copy_from_slice(&page("3111-46157-002"));
    nand.load("factory", &factory);
    assert_eq!(
        read_hwdesc(&mut mtd).ok(),
        hwdesc::parse(&page("3111-46162-001"))
    );
    // A bad block in `loader` moves the descriptor to block 21.
    nand.set_bad("loader", 3);
    assert_eq!(
        read_hwdesc(&mut mtd).ok(),
        hwdesc::parse(&page("3111-46157-002"))
    );
}

#[test]
fn reads_an_entry_phones_descriptor_from_its_factory() {
    let mut page = [0xff; PAGE as usize];
    let text = b"Part number=3111-40450-001;Revision=1;Region=14;";
    page[..6].copy_from_slice(&[0x00, 0x04, 0xf2, 0x01, 0x02, 0x03]);
    page[6..6 + text.len()].copy_from_slice(text);
    let nand = opendeskphone_hal::memnand::MemNand::with_layout(
        PAGE,
        BLOCK,
        &[("bootl1", 4), ("loader", 12), ("factory", 16)],
        Vec::new(),
    );
    // Block 23, `factory`'s eighth.
    let block = BLOCK as usize;
    let mut factory = vec![0xff; 8 * block];
    factory[7 * block..][..PAGE as usize].copy_from_slice(&page);
    nand.load("factory", &factory);
    assert_eq!(read_hwdesc(&mut nand.clone()).ok(), hwdesc::parse(&page));
}
