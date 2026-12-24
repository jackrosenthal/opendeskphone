mod returns;

use odp_vvx_boot::hwdesc;
use odp_vvx_boot::sim::sample as boot;

use std::string::{String, ToString};

use super::file::{BOOTL1_MAX, Result};
use super::sample::{self, *};
use super::{Plan, Refusal, compat, is_stock_file, plan};
use odp_vvx_boot::compat::Phone;
use odp_vvx_boot::stock;

fn phone(part: &str, revision: &str) -> Phone {
    let board = hwdesc::board(part, revision).unwrap();
    Phone {
        board,
        flash: compat::flash_id(board.layout),
        region: 0,
    }
}

fn vvx400() -> Phone {
    phone("3111-46157-002", "3")
}

/// A VVX 301: a VVX 400's flash, another phone type.
fn vvx301() -> Phone {
    phone("3111-48300-001", "1")
}

fn refusal(r: Result<Plan>) -> String {
    match r {
        Err(Refusal::Refused(why) | Refusal::Model(why)) => why,
        r => panic!("{r:?}"),
    }
}

#[test]
fn plans_a_container() {
    let rom = boot_rom(VVX400, &stock::VVX400);
    let app = application(VVX400);
    let file = container(VVX400, &[rom.clone(), app.clone()]);
    assert!(is_stock_file(&file));
    let p = plan(&file, &vvx400(), &stock::VVX400, false).unwrap();
    let at = file.len() - app.len() - rom.len();
    assert_eq!(p.boot_rom, Some(at..at + rom.len()));
    assert_eq!(p.application, Some(at + rom.len()..file.len()));
    assert_eq!(p.version, "5.9.8");
    assert!(p.forced.is_empty());
}

#[test]
fn another_models_file_takes_force() {
    let file = file(VVX400, &stock::VVX400);
    let why = refusal(plan(&file, &vvx301(), &stock::VVX400, false));
    assert!(why.contains("PhoneType"), "{why}");
    let p = plan(&file, &vvx301(), &stock::VVX400, true).unwrap();
    assert!(p.forced.contains(&"PhoneType"), "{:?}", p.forced);
    assert!(p.boot_rom.is_some() && p.application.is_some());
}

#[test]
fn refuses_the_other_flash_size_and_a_bad_metadata_checksum_even_forced() {
    let file = file(VVX400, &stock::VVX400);
    let vvx201 = phone("3111-40450-001", "1");
    let why = refusal(plan(&file, &vvx201, &stock::VVX201, true));
    assert!(why.contains("flash size"), "{why}");

    let mut rom = boot_rom(VVX400, &stock::VVX400);
    let (at, _) = stock::metadata_checksum(&rom).unwrap();
    rom[at.start + 9] ^= 1;
    let why = refusal(plan(&rom, &vvx400(), &stock::VVX400, true));
    assert!(why.contains("Checksum"), "{why}");
}

#[test]
fn a_chain_gives_the_first_image_that_fits() {
    let other = file(VVX201, &stock::VVX201);
    let own = file(VVX400, &stock::VVX400);
    let file = chain(&[other.clone(), own]);
    let p = plan(&file, &vvx400(), &stock::VVX400, false).unwrap();
    assert!(p.boot_rom.unwrap().start > other.len());

    // On the VVX 301, the second image passes forced, and the first
    // never does.
    let why = refusal(plan(&file, &vvx301(), &stock::VVX400, false));
    assert!(why.contains("flash size"), "{why}");
    let p = plan(&file, &vvx301(), &stock::VVX400, true).unwrap();
    assert!(p.boot_rom.unwrap().start > other.len());
}

#[test]
fn refuses_what_open_desk_phone_does_not_write() {
    let p = vvx400();
    let block = sample::element("BootBlock", VVX400, 0x20, &boot::u_boot_image());
    let rom = boot_rom(VVX400, &stock::VVX400);
    let mixed = container(VVX400, &[rom, block]);
    let why = refusal(plan(&mixed, &p, &stock::VVX400, false));
    assert!(why.contains("BootBlock"), "{why}");

    let flash = sample::element("FlashImage", VVX400, 0x40, &[0; 64]);
    let why = refusal(plan(&flash, &p, &stock::VVX400, false));
    assert!(why.contains("FlashImage"), "{why}");

    let squashfs = sample::element("Application", VVX400, 0x02, &boot::stock_fs());
    let why = refusal(plan(&squashfs, &p, &stock::VVX400, false));
    assert!(why.contains("SquashFS"), "{why}");

    let vvx201 = phone("3111-40450-001", "1");
    let rom = boot_rom(VVX201, &stock::VVX400);
    let why = refusal(plan(&rom, &vvx201, &stock::VVX201, false));
    assert!(why.contains("load address"), "{why}");
}

#[test]
fn refuses_a_container_that_does_not_check() {
    let p = vvx400();
    let rom = boot_rom(VVX400, &stock::VVX400);
    let app = application(VVX400);
    let file = container(VVX400, &[rom.clone(), app.clone()]);

    // The index's copy of the BootRom header.
    let mut copy = file.clone();
    let h = stock::word(&file, 0x08) as usize;
    copy[h + 12 + 0x24] ^= 1;
    let e = plan(&copy, &p, &stock::VVX400, false).unwrap_err();
    assert!(e.to_string().contains("index copy"), "{e}");

    // A byte of the BootRom's payload.
    let mut payload = file.clone();
    let at = file.len() - app.len() - 10;
    payload[at] ^= 1;
    let e = plan(&payload, &p, &stock::VVX400, false).unwrap_err();
    assert!(e.to_string().contains("byte sum"), "{e}");
}

#[test]
fn checks_a_split_boot_rom() {
    let p = phone("3111-40250-001", "1");
    let rom = boot_rom(VVX101, &stock::VVX101);
    assert!(plan(&rom, &p, &stock::VVX101, false).is_ok());
    let mut payload = boot::stock_kernel(&stock::VVX101);
    payload.extend_from_slice(b"not a SquashFS");
    let rom = sample::element("BootRom", VVX101, 0x10, &payload);
    let e = plan(&rom, &p, &stock::VVX101, false).unwrap_err();
    assert!(e.to_string().contains("SquashFS"), "{e}");
}

#[test]
fn boot_l1_and_boot_block_fit_their_room() {
    let p = vvx400();
    let l1 = sample::element("BootL1", VVX400, 0x200, &[0x5a; BOOTL1_MAX]);
    let at = stock::word(&l1, 0x08) as usize;
    let planned = plan(&l1, &p, &stock::VVX400, false).unwrap();
    assert_eq!(planned.boot_l1, Some(at..at + BOOTL1_MAX));
    let l1 = sample::element("BootL1", VVX400, 0x200, &[0x5a; BOOTL1_MAX + 1]);
    let e = plan(&l1, &p, &stock::VVX400, false).unwrap_err();
    assert!(matches!(e, Refusal::Layout(_)), "{e}");

    let block = sample::element("BootBlock", VVX400, 0x20, &[0x5a; 0x400]);
    let e = plan(&block, &p, &stock::VVX400, false).unwrap_err();
    assert!(e.to_string().contains("BootBlock payload"), "{e}");
}
