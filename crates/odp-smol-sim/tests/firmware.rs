//! Firmware uploads through the web UI, in the application and in the
//! recovery image: the application in a firmware file goes into the slot
//! that is not newest, and the device refuses any other file.  The slot
//! boots once the upload is installed, which reboots the device.

mod common;

use common::start;
use odp_smol_image::slot::{self, COMMIT_LEN, SlotHeader};
use opendeskphone_ht5xx_image::build::update_file;
use opendeskphone_ht5xx_image::gs::{self, ID_BASE, ID_CORE, ID_PROG};
use opendeskphone_ht5xx_image::{golden_identity, uimage};
use opendeskphone_web_services::pb;

const BOARD_ID: u32 = 0x5157;
const KEY: u16 = BOARD_ID as u16;

/// A firmware file with `payload` as the application for `board`, its
/// entries for the model with `key`.
fn bundle(payload: &[u8], version: u32, board: u32, key: u16) -> Vec<u8> {
    let golden = uimage::wrap_lzma(b"golden", 0x2000, 0x8000_2000, "golden", 0);
    bundle_with(&golden, payload, version, board, key)
}

fn bundle_with(golden: &[u8], payload: &[u8], version: u32, board: u32, key: u16) -> Vec<u8> {
    let header = SlotHeader {
        load: 0x8000_2000,
        entry: 0x8000_2000,
        version,
        board,
        seq: 1,
        ..Default::default()
    };
    let app = slot::pack(header, payload);
    gs::pack_bundle(&[
        (0, "ht502boota.bin", &[]),
        (
            1,
            "ht502corea.bin",
            &update_file(key, ID_CORE, 0xA_0000, golden, version, 0),
        ),
        (
            2,
            "ht502basea.bin",
            &update_file(key, ID_BASE, 0x18_0000, &app, version, 0),
        ),
        (
            3,
            "ht502proga.bin",
            &update_file(key, ID_PROG, 0x18_0000, &[0xFF; 32], version, 0),
        ),
    ])
    .unwrap()
}

fn header(path: &std::path::Path) -> SlotHeader {
    try_header(path).unwrap()
}

/// `None` for a slot without a header.
fn try_header(path: &std::path::Path) -> Option<SlotHeader> {
    let data = std::fs::read(path).unwrap();
    SlotHeader::decode(data[..COMMIT_LEN].try_into().unwrap()).ok()
}

#[test]
fn uploads() {
    check_uploads("127.0.0.4", &[]);
}

#[test]
fn recovery_uploads() {
    check_uploads("127.0.0.5", &["--recovery"]);
}

/// Each test has its own address, so the simulators' ports cannot meet.
fn check_uploads(ip: &str, extra: &[&str]) {
    let dir = tempfile::tempdir().unwrap();
    let port = std::net::TcpListener::bind((ip, 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let boot = || start(dir.path(), ip, port, extra);
    let (mut sim, c) = boot();
    let status = c.status();
    assert_eq!(
        status
            .config_error
            .contains("Recovery image: install ht502fw.bin"),
        !extra.is_empty(),
        "{status:?}"
    );
    assert_eq!(status.system.as_option().unwrap().fxs_lines, 2);
    let (code, body) = c.post(
        "/opendeskphone.v1.AccountsService/ListAccounts",
        "application/proto",
        &[],
    );
    assert_eq!(code == 200, extra.is_empty(), "{code} {body}");

    let payload: Vec<u8> = (0..300_000u32).map(|i| (i * 7) as u8).collect();
    let v1 = slot::parse_version("3.1.2").unwrap();
    let (status, body) = c.upload(&bundle_with(&[0x55; 999], &payload, v1, BOARD_ID, KEY));
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("golden image"), "{body}");
    let golden = std::fs::read(dir.path().join("golden.bin")).unwrap();
    let file = bundle(&payload, v1, BOARD_ID, KEY);
    let (status, body) = c.upload(&file);
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("\"version\":\"3.1.2\""), "{body}");
    let up = c.uploaded().unwrap();
    assert_eq!((up.version.as_str(), up.is_stock), ("3.1.2", false));
    // Discarded, the slot stays without a header.
    let req = pb::DiscardUploadRequest {
        upload_id: up.upload_id,
    };
    let _: pb::DiscardUploadResponse = c.call("FirmwareService/DiscardUpload", &req);
    assert_eq!(c.uploaded(), None);
    assert_eq!(try_header(&dir.path().join("slot-a.bin")), None);
    assert!(sim.0.try_wait().unwrap().is_none());

    let (status, body) = c.upload(&file);
    assert_eq!(status, 200, "{body}");
    assert_eq!(try_header(&dir.path().join("slot-a.bin")), None);
    c.install();
    let a = header(&dir.path().join("slot-a.bin"));
    assert_eq!((a.version, a.seq), (v1, 1));
    // The slot records the golden image of the file, which its own header
    // leaves out.
    let (core, image) = gs::decrypt_file(gs::unpack_bundle(&file).unwrap()[1].data).unwrap();
    assert_eq!(
        (a.golden_crc32, a.golden_len),
        golden_identity(&image[..core.size_used as usize])
    );
    // Only a confirmed slot writes the golden image.
    assert_eq!(
        std::fs::read(dir.path().join("golden.bin")).unwrap(),
        golden
    );
    sim.wait_reboot();

    // The next install goes to the other slot.
    let (mut sim, c) = boot();
    let v2 = slot::parse_version("3.1.3").unwrap();
    c.upload_and_install(&bundle(&payload[..1001], v2, BOARD_ID, KEY));
    let b = header(&dir.path().join("slot-b.bin"));
    assert_eq!((b.version, b.seq), (v2, 2));
    sim.wait_reboot();

    let (mut sim, c) = boot();
    // Another board's slot, or another model's file.
    let (status, body) = c.upload(&bundle(&payload[..1000], v2, 0xFF32, KEY));
    assert_eq!(status, 400, "{body}");
    let (status, body) = c.upload(&bundle(&payload[..1000], v2, BOARD_ID, 0xFF40));
    assert_eq!(status, 400, "{body}");
    assert!(
        body.contains("model key 0xff40 (GXW4004), and this board takes 0x5157"),
        "{body}"
    );
    let mut damaged = bundle(&payload[..1000], v2, BOARD_ID, KEY);
    // In the golden image entry, before the application entry.
    let at = gs::BUNDLE_HEADER_LEN + gs::HEADER_LEN + 10;
    damaged[at] ^= 1;
    let (status, body) = c.upload(&damaged);
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("checksum"), "{body}");
    // Refused before anything is erased.
    assert_eq!(header(&dir.path().join("slot-a.bin")).version, v1);

    let (status, body) = c.upload(b"not ht502fw.bin");
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("not a firmware image"), "{body}");
    // A refused upload leaves the device running.
    assert!(sim.0.try_wait().unwrap().is_none());
}

#[test]
fn damaged_golden_image() {
    let ip = "127.0.0.7";
    let dir = tempfile::tempdir().unwrap();
    let port = std::net::TcpListener::bind((ip, 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let (sim, c) = start(dir.path(), ip, port, &[]);
    assert!(!c.status().config_error.contains("golden"));
    drop(sim);
    let path = dir.path().join("golden.bin");
    let mut golden = std::fs::read(&path).unwrap();
    golden[uimage::HEADER_LEN] ^= 1;
    std::fs::write(&path, golden).unwrap();
    let (_sim, c) = start(dir.path(), ip, port, &[]);
    let status = c.status();
    assert!(
        status.config_error.contains("golden image") && status.config_error.contains("damaged"),
        "{status:?}"
    );
}

fn firmware(c: &common::Client) -> pb::FirmwareStatus {
    let r: pb::GetFirmwareResponse = c.call(
        "FirmwareService/GetFirmware",
        &pb::GetFirmwareRequest::default(),
    );
    r.status.as_option().unwrap().clone()
}

/// The running bank and the trial from the slots, keeping a trial, and
/// rolling one back.
#[test]
fn trial() {
    let ip = "127.0.0.8";
    let dir = tempfile::tempdir().unwrap();
    let port = std::net::TcpListener::bind((ip, 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let boot = || start(dir.path(), ip, port, &["--boot-slot"]);
    let payload = [0x5a; 1000];

    // No slot: the recovery image.
    let (mut sim, c) = boot();
    let f = firmware(&c);
    assert_eq!(f.running_bank.as_known(), Some(pb::Bank::BANK_UNSPECIFIED));
    let (status, body) = c.post(
        "/opendeskphone.v1.FirmwareService/ConfirmTrial",
        "application/proto",
        &[],
    );
    assert_eq!(status, 400, "{body}");
    let v1 = slot::parse_version("3.1.2").unwrap();
    c.upload_and_install(&bundle(&payload, v1, BOARD_ID, KEY));
    sim.wait_reboot();

    let (mut sim, c) = boot();
    let f = firmware(&c);
    assert_eq!(f.running_bank.as_known(), Some(pb::Bank::BANK_A));
    assert_eq!(f.trial.as_known(), Some(pb::TrialBoot::Pending));
    assert_eq!(f.trial_boots_left, 2);
    let _: pb::ConfirmTrialResponse = c.call(
        "FirmwareService/ConfirmTrial",
        &pb::ConfirmTrialRequest::default(),
    );
    let f = firmware(&c);
    assert_eq!(f.trial.as_known(), Some(pb::TrialBoot::Unspecified));
    assert!(header(&dir.path().join("slot-a.bin")).seq == 1);
    // Slot A is the only one.
    let (status, body) = c.post(
        "/opendeskphone.v1.FirmwareService/Rollback",
        "application/proto",
        &[],
    );
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("No other firmware"), "{body}");
    let v2 = slot::parse_version("3.1.3").unwrap();
    c.upload_and_install(&bundle(&payload, v2, BOARD_ID, KEY));
    sim.wait_reboot();

    // Rolling slot B back runs slot A again.
    let (mut sim, c) = boot();
    assert_eq!(firmware(&c).running_bank.as_known(), Some(pb::Bank::BANK_B));
    let _: pb::RollbackResponse =
        c.call("FirmwareService/Rollback", &pb::RollbackRequest::default());
    sim.wait_reboot();
    let (sim, c) = boot();
    let f = firmware(&c);
    assert_eq!(f.running_bank.as_known(), Some(pb::Bank::BANK_A));
    assert_eq!(f.trial.as_known(), Some(pb::TrialBoot::Unspecified));
    drop(sim);

    // A newer slot that never starts runs out of tries.
    let v3 = slot::parse_version("3.1.4").unwrap();
    let (mut sim, c) = boot();
    c.upload_and_install(&bundle(&payload, v3, BOARD_ID, KEY));
    sim.wait_reboot();
    for left in (0..3).rev() {
        let (_sim, c) = boot();
        let f = firmware(&c);
        assert_eq!(f.running_bank.as_known(), Some(pb::Bank::BANK_B));
        assert_eq!(f.trial_boots_left, left);
    }
    let (_sim, c) = boot();
    let f = firmware(&c);
    assert_eq!(f.running_bank.as_known(), Some(pb::Bank::BANK_A));
    assert_eq!(f.trial.as_known(), Some(pb::TrialBoot::RolledBack));
    assert!(!f.rollback_reason.is_empty());
}
