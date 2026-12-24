use odp_vvx_boot::stock::Slot as Stock;
use opendeskphone_state::Bank;
use sha2::{Digest, Sha256};

use super::*;
use crate::vvx::chip::Chip;
use odp_vvx_stock::sample as sip;

#[test]
fn a_slot_stages_a_stock_file_for_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let model = sample::VVX201;
    let file = sip::file(sip::VVX201, model.stock);
    let mut nand = memnand::vvx(model.part, model.revision);
    put_env(
        &mut nand,
        &env(&[
            ("odp_slot", "a"),
            ("odp_a", "3.4.0"),
            ("odp_b", "3.3.0"),
            (RECORD, "4"),
        ]),
    );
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
    let mut e = get_env(&mut nand);
    let sha256 = hex::encode(Sha256::digest(&file));
    let want = format!("b {} {sha256} 0", file.len());
    assert_eq!(e.get("odp_stock"), Some(want.as_bytes()));
    assert_eq!(e.get("odp_recovery"), Some(&b"1"[..]));

    // The loader's save, and a cut before the recovery program's.
    e.remove("odp_recovery");
    put_env(&mut nand, &e);
    let staged = updater(&mut nand, GOOD_A, dir.path())
        .stage_eff(&file[..])
        .unwrap();
    assert!(staged.is_stock);
    assert_eq!(get_env(&mut nand).get("odp_stock"), None);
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
