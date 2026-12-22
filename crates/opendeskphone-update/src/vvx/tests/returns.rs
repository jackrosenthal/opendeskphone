use std::path::Path;

use odp_vvx_boot::layout::{PAGE, PAGES_PER_BLOCK};
use odp_vvx_boot::sim::{self, Outcome};
use odp_vvx_boot::stock::Slot as Stock;
use opendeskphone_state::Bank;
use sha2::{Digest, Sha256};

use super::*;
use crate::edge_b::StockSystem;
use crate::vvx::chip::Chip;
use crate::vvx::sip::sample as sip;

/// A model's board and its images' keys.
#[derive(Clone, Copy)]
struct Phone {
    model: sample::Model,
    keys: &'static str,
}

const VVX201: Phone = Phone {
    model: sample::VVX201,
    keys: sip::VVX201,
};
const VVX101: Phone = Phone {
    model: sample::VVX101,
    keys: sip::VVX101,
};

impl Phone {
    fn layout(&self) -> &'static flash::Layout {
        self.model.board().layout
    }

    fn file(&self) -> Vec<u8> {
        sip::file(self.keys, self.model.stock)
    }

    /// The phone running slot A, confirmed, with ODP's kernels in both
    /// slots and recovery.
    fn odp(&self) -> MemNand {
        let mut nand = memnand::vvx(self.model.part, self.model.revision);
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
        let l = self.layout();
        for p in [l.kernel_a, l.kernel_b, l.recovery] {
            nand.load(p.name, &sample::odp_kernel(p.name));
        }
        nand
    }

    /// What a start from `nand` boots.
    fn boots(&self, nand: &MemNand) -> Outcome {
        let mut s = sim::Snapshot::new();
        for p in self.layout().partitions() {
            let first = p.offset / BLOCK;
            let data = nand.contents(p.name);
            for (b, block) in data.chunks(BLOCK as usize).enumerate() {
                let n = first + b as u32;
                if nand.is_bad(p.name, b) {
                    s.mark_bad(n);
                }
                for (i, page) in block.chunks(PAGE as usize).enumerate() {
                    if page.iter().any(|&x| x != 0xff) {
                        s.program(n * PAGES_PER_BLOCK + i as u32, page.try_into().unwrap());
                    }
                }
            }
        }
        sim::boot(&self.model.layouts(), &s)
    }
}

fn system(dir: &Path) -> StockSystem {
    StockSystem {
        mem_available: || Ok(1 << 30),
        scratch: dir.join("scratch"),
    }
}

fn recovery<'a>(nand: &'a mut MemNand, dir: &Path) -> Updater<'a> {
    updater(nand, RECOVERY_BOOT, dir).stock_system(system(dir))
}

fn ffs0(nand: &MemNand) -> opendeskphone_hal::memnand::Ubifs {
    nand.ubifs("UserFiles").expect("UserFiles")
}

#[test]
fn recovery_returns_the_phone_to_stock() {
    for phone in [VVX201, VVX101] {
        let dir = tempfile::tempdir().unwrap();
        let file = phone.file();
        let mut nand = phone.odp();
        assert_eq!(phone.boots(&nand), Outcome::OdpSlot(Slot::A));
        recovery(&mut nand, dir.path())
            .install_eff(&file[..])
            .unwrap();
        assert_eq!(phone.boots(&nand), Outcome::Stock(Some(Stock::Two)));
        let e = get_env(&mut nand);
        assert_eq!(policy::version(&e, Slot::A), None);
        assert_eq!(policy::version(&e, Slot::B), None);

        if let Some(fs) = phone.model.stock.fs(Stock::Two) {
            let want = sample::stock_fs();
            let mut got = vec![0; want.len()];
            let mut chip = Chip::open(&mut nand, phone.layout()).unwrap();
            odp_boot_slots::nand::read(&mut chip, &fs, &mut got).unwrap();
            assert!(got == want, "the SquashFS half");
        }

        let fs = ffs0(&nand);
        assert_eq!((fs.version, fs.options.as_str()), (4, "compr=none"));
        for (path, data) in sip::APP_FILES {
            assert_eq!(fs.files[&format!(".phone.d/{path}")], data, "{path}");
        }
        let app = sip::application(phone.keys);
        assert_eq!(fs.files["phone.app"], app[..app.len().min(0x920)]);
        assert_eq!(fs.files["phone.id2"], ffs0::id2(&file).to_le_bytes());
        assert_eq!(fs.files["phone.id3"], [0xff; 4]);
    }
}

/// Writes a file of stock's settings into `/ffs0`.
fn put_setting(nand: &mut MemNand, phone: Phone, dir: &Path) {
    let ubi = phone.model.stock.ubi();
    let at = u64::from(ubi.offset - phone.layout().ubi.offset);
    nand.add_partition("ubi", "ffs0", at, u64::from(ubi.size))
        .unwrap();
    nand.ubi_attach_with("ffs0", 2048).unwrap();
    std::fs::create_dir(dir).unwrap();
    nand.ubifs_mount("UserFiles", dir, "compr=none", Some(4))
        .unwrap();
    std::fs::write(dir.join("settings.cfg"), b"stock's settings").unwrap();
    nand.ubifs_unmount(dir).unwrap();
    nand.ubi_detach("ffs0").unwrap();
    nand.delete_partition("ubi", "ffs0").unwrap();
}

#[test]
fn a_second_return_writes_the_other_slot_and_keeps_stocks_settings() {
    let dir = tempfile::tempdir().unwrap();
    let file = VVX201.file();
    let mut nand = VVX201.odp();
    recovery(&mut nand, dir.path())
        .install_eff(&file[..])
        .unwrap();
    put_setting(&mut nand, VVX201, &dir.path().join("settings"));
    recovery(&mut nand, dir.path())
        .install_eff(&file[..])
        .unwrap();
    assert_eq!(VVX201.boots(&nand), Outcome::Stock(Some(Stock::One)));
    let fs = ffs0(&nand);
    assert_eq!(fs.files["settings.cfg"], b"stock's settings");
    assert_eq!(fs.files[".phone.d/bin/phone"], sip::APP_FILES[0].1);
}

#[test]
fn a_slot_stages_a_stock_file_for_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let file = VVX201.file();
    let mut nand = VVX201.odp();
    let staged = updater(&mut nand, GOOD_A, dir.path())
        .stage_eff(&file[..])
        .unwrap();
    assert!(staged.is_stock);
    let Target::Stock(f) = &staged.target else {
        panic!("{:?}", staged.target)
    };
    assert_eq!(f.slot(), Some(Bank::B));
    assert_eq!(policy::version(&get_env(&mut nand), Slot::B), None);

    updater(&mut nand, GOOD_A, dir.path())
        .commit(&staged)
        .unwrap();
    let e = get_env(&mut nand);
    let sha256 = hex::encode(Sha256::digest(&file));
    let want = format!("b {} {sha256} 0", file.len());
    assert_eq!(e.get("odp_stock"), Some(want.as_bytes()));
    assert_eq!(e.get("odp_recovery"), Some(&b"1"[..]));

    let version = recovery(&mut nand, dir.path()).return_staged().unwrap();
    assert_eq!(version.as_deref(), Some("5.9.8"));
    assert_eq!(VVX201.boots(&nand), Outcome::Stock(Some(Stock::Two)));
    assert_eq!(get_env(&mut nand).get("odp_stock"), None);
}

#[test]
fn a_power_cut_leaves_a_phone_that_boots_and_returns_to_stock() {
    let file = VVX201.file();
    let fresh = VVX201.odp();
    let total = {
        let dir = tempfile::tempdir().unwrap();
        let mut nand = fresh.clone_contents();
        let before = nand.ops();
        recovery(&mut nand, dir.path())
            .install_eff(&file[..])
            .unwrap();
        nand.ops() - before
    };
    for cut in (0..8).map(|i| total * i / 8).chain(total - 3..total) {
        let what = format!("cut {cut} of {total}");
        let mut nand = fresh.clone_contents();
        nand.cut_after(cut, cut);
        let dir = tempfile::tempdir().unwrap();
        assert!(
            recovery(&mut nand, dir.path())
                .install_eff(&file[..])
                .is_err(),
            "{what}"
        );
        nand.restart();
        let o = VVX201.boots(&nand);
        assert!(!matches!(o, Outcome::Dead(_)), "{what}: {o:?}");
        let dir = tempfile::tempdir().unwrap();
        recovery(&mut nand, dir.path())
            .install_eff(&file[..])
            .unwrap_or_else(|e| panic!("{what}: {e}"));
        let o = VVX201.boots(&nand);
        assert!(matches!(o, Outcome::Stock(Some(_))), "{what}: {o:?}");
    }
}

#[test]
fn boot_files_write_their_element_alone() {
    let dir = tempfile::tempdir().unwrap();
    let mut nand = VVX201.odp();
    let u_boot = sip::element("BootBlock", VVX201.keys, 0x20, &sample::u_boot_image());
    // Without a stock kernel, the phone would boot neither stock nor ODP.
    let e = recovery(&mut nand, dir.path())
        .install_eff(&u_boot[..])
        .unwrap_err();
    assert!(matches!(e, UpdateError::Refused(_)), "{e}");

    recovery(&mut nand, dir.path())
        .install_eff(&VVX201.file()[..])
        .unwrap();
    recovery(&mut nand, dir.path())
        .install_eff(&u_boot[..])
        .unwrap();
    assert_eq!(
        block(&nand, 0)[4..stock::HEADER_MIN],
        u_boot[4..stock::HEADER_MIN]
    );
    assert_eq!(VVX201.boots(&nand), Outcome::Stock(Some(Stock::Two)));

    let payload: Vec<u8> = (0..0x3000u32).map(|i| (i * 3) as u8).collect();
    let l1 = sip::element("BootL1", VVX201.keys, 0x200, &payload);
    let others = |nand: &MemNand| {
        VVX201
            .layout()
            .partitions()
            .iter()
            .filter(|p| p.name != "bootl1")
            .map(|p| nand.contents(p.name))
            .collect::<Vec<_>>()
    };
    let before = others(&nand);
    nand.record_ops();
    recovery(&mut nand, dir.path())
        .install_eff(&l1[..])
        .unwrap();
    assert!(others(&nand) == before, "a partition but bootl1 changed");
    let bootl1 = nand.contents("bootl1");
    for b in 0..4 {
        let at = (b * BLOCK + PAGE) as usize;
        assert_eq!(bootl1[at..at + payload.len()], payload, "block {b}");
    }
    // Block 0's page 1, which BootL1's first copy starts in, goes last.
    let last = nand.take_ops().into_iter().rev().find_map(|op| match op {
        Op::Write { part, offset, .. } if part == "bootl1" => Some(offset),
        _ => None,
    });
    assert_eq!(last, Some(u64::from(PAGE)));
}

/// Writes a committed stock kernel into the phone's stock slot 2.
pub(super) fn put_stock_kernel(nand: &mut MemNand) {
    let kernel = sample::element(
        "BootRom",
        &sample::stock_kernel(&stock::VVX400),
        Checksum::WithPayloadSum,
    );
    let mut chip = Chip::open(nand, L).unwrap();
    sample::write_element(&mut chip, &stock::VVX400.kernel(Stock::Two), &kernel).unwrap();
}

fn is_stock_slot_2s_erase(op: &Op) -> bool {
    let at = stock::VVX400.kernel(Stock::Two).offset;
    matches!(op, Op::Erase { part, offset }
        if *part == L.kernel_b.name && u64::from(L.kernel_b.offset) + offset == u64::from(at))
}

#[test]
fn an_installation_leaves_stock_mode() {
    // With ODP's loader in flash, before any write.
    let dir = tempfile::tempdir().unwrap();
    let i = images();
    let mut nand = phone();
    put_stock_kernel(&mut nand);
    nand.record_ops();
    updater(&mut nand, GOOD_A, dir.path())
        .install_eff(&firmware(&i, Carry::No)[..])
        .unwrap();
    let ops = nand.take_ops();
    assert!(is_stock_slot_2s_erase(&ops[0]), "{:?}", ops[0]);

    // With stock U-Boot in flash, right after the loader write.
    let mut nand = migrated();
    put_stock_kernel(&mut nand);
    nand.record_ops();
    hosted(&mut nand, RECOVERY_BOOT, dir.path())
        .install_eff(&firmware(&i, Carry::First)[..])
        .unwrap();
    let ops = nand.take_ops();
    let loader = ops
        .iter()
        .rposition(|op| matches!(op, Op::Write { part, .. } if part == LOADER.name))
        .unwrap();
    let erase = ops.iter().position(is_stock_slot_2s_erase).unwrap();
    assert!(erase > loader);
    assert!(
        ops[loader + 1..erase]
            .iter()
            .all(|op| !matches!(op, Op::Write { part, .. } if part != L.bootenv.name)),
        "{:?}",
        &ops[loader + 1..erase]
    );
}
