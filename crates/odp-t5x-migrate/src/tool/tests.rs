use std::cell::Cell;
use std::io::{Cursor, Read};
use std::time::Duration;

use odp_t5x_boot::loader::{BLOCK, BLOCKS, HEADER, Header, OOB, PAGE, SIZE};
use odp_t5x_migrate::protocol::{LOADER, Status, Step};
use opendeskphone_hal::Mtd;
use opendeskphone_ota::Input;
use opendeskphone_ota::proto::{KernelPart, Version, Volume};
use opendeskphone_state::UpdatePhase;
use opendeskphone_update::memnand::{self, MemNand};
use opendeskphone_update::t5x::install_from_stock;
use opendeskphone_yealink_image::{Block, BlockCipher, Header as RomHeader, Kind, Rom, Text};
use sha2::{Digest, Sha256};

use super::steps::{self, Args, migrate};
use super::system::{Installer, System};

/// What the chip writes as a page is programmed: a function of the data,
/// blank for a blank page.
fn ecc(data: &[u8], oob: &mut [u8]) {
    if data.iter().all(|&b| b == 0xff) {
        oob.fill(0xff);
        return;
    }
    let sum = data
        .iter()
        .fold(0u32, |s, b| s.wrapping_mul(31).wrapping_add(u32::from(*b)));
    oob[..4].copy_from_slice(&sum.to_le_bytes());
}

fn image(len: usize, own: bool) -> Vec<u8> {
    let body: Vec<u8> = (0..len).map(|i| (i * 7) as u8).collect();
    let mut image = [Header::build(&body).as_slice(), &body].concat();
    if !own {
        image[8..12].fill(0);
    }
    image
}

const STOCK: usize = 3 * BLOCK - HEADER;
const OURS: usize = BLOCK - HEADER;

/// A phone on stock firmware: a T54W that runs from bank 1, with stock's
/// U-Boot in the first block of the partition `uboot`.
struct Phone {
    nand: MemNand,
    cmdline: String,
    restarted: Cell<bool>,
}

impl Phone {
    fn new(uboot: &[(usize, Vec<u8>)]) -> Phone {
        let nand = memnand::t5x(100).with_oob(OOB as u32, ecc);
        let mut data = vec![0xff; SIZE];
        for (block, each) in uboot {
            data[block * BLOCK..block * BLOCK + each.len()].copy_from_slice(each);
        }
        nand.load("uboot", &data);
        Phone {
            nand,
            cmdline: "console=ttyS2 ubi.mtd=8 root=ubi0:rootfs ro hwversion=96.0.1.0.0.0.0 \
                      blversion=2.6.12.9-RK-T5XW (Nov 26 2021)"
                .into(),
            restarted: Cell::new(false),
        }
    }

    fn stock() -> Phone {
        Phone::new(&[(0, image(STOCK, false))])
    }

    /// The images that start in the blocks of the partition `uboot`.
    fn images(&self) -> Vec<Option<Header>> {
        let partition = super::uboot::Partition::read(&mut Flash::of(&self.nand)).unwrap();
        (0..BLOCKS)
            .map(|b| {
                let data = &partition.data()[b * BLOCK..];
                Header::parse(data).filter(|h| h.check(data))
            })
            .collect()
    }
}

/// The partition `uboot` of the simulated phone.
struct Flash {
    nand: MemNand,
    part: Box<dyn opendeskphone_hal::MtdPartition>,
}

impl Flash {
    fn of(nand: &MemNand) -> Flash {
        let mut nand = nand.clone();
        let part = nand.open("uboot").unwrap();
        Flash { nand, part }
    }
}

impl super::uboot::Flash for Flash {
    fn part(&mut self) -> &mut dyn opendeskphone_hal::MtdPartition {
        self.part.as_mut()
    }

    fn oob(&mut self, offset: u64, spare: &mut [u8]) -> Result<(), String> {
        let raw = self.nand.raw_page("uboot", offset as usize / PAGE);
        spare.copy_from_slice(&raw[PAGE..]);
        Ok(())
    }
}

impl System for Phone {
    fn cmdline(&mut self) -> Result<String, String> {
        Ok(self.cmdline.clone())
    }

    fn uboot(&mut self) -> Result<Box<dyn super::uboot::Flash + '_>, String> {
        Ok(Box::new(Flash::of(&self.nand)))
    }

    fn install(
        &mut self,
        rom: &mut dyn Read,
        phase: &mut dyn FnMut(UpdatePhase),
    ) -> Result<String, String> {
        install_from_stock(
            &mut self.nand,
            rom,
            opendeskphone_update::t5x::FromStock {
                cmdline: &self.cmdline,
                config: None,
                before_save: &mut |_| Ok(()),
                fallback: &|| None,
                dry_run: false,
                fifo: false,
                phase,
            },
        )
        .map_err(|e| e.to_string())
    }

    fn restart(&mut self) {
        self.restarted.set(true);
    }
}

/// The installer's side: a release, the reports it got, and how it answers.
#[derive(Default)]
struct Release {
    loader: Vec<u8>,
    rom: Vec<u8>,
}

#[derive(Default)]
struct Fake {
    release: Release,
    statuses: Vec<Status>,
    backups: Vec<(String, Vec<u8>)>,
    /// The step at whose start the installer stops the migration.
    stop: Option<Step>,
    /// Whether the installer answers a backup with a hash of something else.
    other_backup: bool,
}

impl Installer for Fake {
    fn fetch(&mut self, name: &str) -> Result<Vec<u8>, String> {
        assert_eq!(name, LOADER);
        Ok(self.release.loader.clone())
    }

    fn rom(&mut self) -> Result<(u64, Box<dyn Read + Send>), String> {
        Ok((
            self.release.rom.len() as u64,
            Box::new(Cursor::new(self.release.rom.clone())),
        ))
    }

    fn backup(&mut self, name: &str, _len: u64, data: &mut dyn Read) -> Result<[u8; 32], String> {
        let mut bytes = Vec::new();
        data.read_to_end(&mut bytes).unwrap();
        let sha: [u8; 32] = Sha256::digest(&bytes).into();
        self.backups.push((name.into(), bytes));
        Ok(match self.other_backup {
            true => [7; 32],
            false => sha,
        })
    }

    fn report(&mut self, status: &Status) -> Result<bool, String> {
        let starts = matches!(status, Status::Running { done: None, .. });
        self.statuses.push(status.clone());
        Ok(!(starts && matches!(status, Status::Running { step, .. } if Some(*step) == self.stop)))
    }
}

/// An Open Desk Phone `.rom` of version 3.5.0 for a T54W and a T57W, with
/// what a release carries for the migration.
fn release(loader: &[u8], program: &[u8]) -> Release {
    let bytes = |len: usize, seed: usize| -> Vec<u8> {
        (0..len).map(|i| (i * 31 + i / 251 + seed) as u8).collect()
    };
    let mut kernel = bytes(200_000, 2);
    kernel[0x24..0x28].copy_from_slice(&0x016f_2818u32.to_le_bytes());
    let (rootfs, stub, tree) = (bytes(700_000, 3), bytes(512, 9), bytes(4100, 8));
    let part = |board: &str, stub| {
        opendeskphone_ota::Target::from(KernelPart {
            board: board.into(),
            stub,
            ..Default::default()
        })
    };
    let images = [
        (
            "t5x-boot0.img",
            opendeskphone_ota::proto::Loader::default().into(),
            loader,
        ),
        (
            "odp-t5x-migrate",
            opendeskphone_ota::proto::MigrationProgram::default().into(),
            program,
        ),
        ("stub", part("", true), stub.as_slice()),
        ("kernel", part("", false), kernel.as_slice()),
        ("dtb-t54w", part("t54w", false), tree.as_slice()),
        (
            "rootfs",
            Volume {
                name: "odp".into(),
                ..Default::default()
            }
            .into(),
            rootfs.as_slice(),
        ),
    ];
    let inputs: Vec<Input> = images
        .iter()
        .map(|(entry, target, data)| Input {
            entry,
            target: target.clone(),
            data,
        })
        .collect();
    let version = Version {
        major: 3,
        minor: 5,
        ..Default::default()
    };
    let manifest = opendeskphone_ota::manifest(&["T54W", "T57W"], version, None, &inputs).unwrap();
    let block = |kind, name: &str, data: &[u8]| {
        Block::new(kind, 0, name, "3.5.0.0", BlockCipher::None, data.to_vec()).unwrap()
    };
    let mut header = RomHeader::t5x("3.5.0.0").unwrap();
    header.device = Text::new(odp_t5x_boot::ROM_DEVICE).unwrap();
    header.signature = 0;
    let mut blocks = vec![
        block(Kind::TOOL, "version", b"odp-t5x-install"),
        block(Kind::NAND_RAW, "manifest", &manifest),
    ];
    blocks.extend(
        images
            .iter()
            .map(|(name, _, data)| block(Kind::NAND_RAW, name, data)),
    );
    let rom = Rom {
        header,
        blocks,
        trailer: Vec::new(),
    }
    .encode()
    .unwrap();
    assert_eq!(
        odp_t5x_migrate::carried(&rom).unwrap(),
        odp_t5x_migrate::Carried {
            loader: loader.to_vec(),
            program: program.to_vec(),
        }
    );
    Release {
        loader: loader.to_vec(),
        rom,
    }
}

fn bench() -> (Phone, Fake) {
    (
        Phone::stock(),
        Fake {
            release: release(&image(OURS, true), &[9; 1500]),
            ..Fake::default()
        },
    )
}

fn args() -> Args<'static> {
    Args {
        model: "T54W",
        force: false,
        pace: Duration::ZERO,
    }
}

/// The out-of-band bytes of every page of the partition `uboot`.
fn oob(nand: &MemNand) -> Vec<u8> {
    (0..SIZE / PAGE)
        .flat_map(|page| nand.raw_page("uboot", page)[PAGE..].to_vec())
        .collect()
}

/// Every status that names what runs: the start of a step, a part of a
/// step, and the end.
fn shown(statuses: &[Status]) -> Vec<String> {
    statuses
        .iter()
        .filter(|s| {
            matches!(s, Status::Running { done: None, .. } | Status::Ready)
                || matches!(s, Status::Running { text, .. } if !text.is_empty())
        })
        .map(ToString::to_string)
        .collect()
}

fn why(failure: steps::Failure) -> String {
    format!("{}: {}", failure.step.name(), failure.why)
}

#[test]
fn moves_the_phone_to_the_loader_and_the_firmware() {
    let (mut phone, mut installer) = bench();
    let before = (phone.nand.contents("uboot"), oob(&phone.nand));
    assert!(migrate(&mut phone, &mut installer, &args()).unwrap());
    assert!(!phone.restarted.get(), "restarting is the caller's step");
    assert_eq!(
        installer.statuses.last(),
        Some(&Status::Ready),
        "{:#?}",
        installer.statuses
    );
    assert_eq!(
        shown(&installer.statuses),
        [
            "check run - Checking the phone",
            "backup run - Backing up the boot loader",
            "loader run - Installing the boot loader",
            "loader run - Copying stock's U-Boot to the second half",
            "loader run - Writing the loader to the first block",
            "firmware run - Installing Open Desk Phone",
            "firmware run - Erasing the other bank",
            "firmware run - Writing the kernel",
            "firmware run - Writing the file system",
            "firmware run - Verifying",
            "firmware run - Selecting the new bank",
            "firmware run 1000 Open Desk Phone 3.5.0 is in the other bank",
            "restart done",
        ]
    );
    // The firmware reports how far the file went.
    assert!(installer.statuses.iter().any(|s| matches!(
        s,
        Status::Running {
            step: Step::Firmware,
            done: Some(d),
            ..
        } if *d > 0.3 && *d < 0.7
    )));

    // The backups are the partition as it was.
    assert_eq!(
        installer.backups,
        [
            ("mtd1-uboot.bin".to_owned(), before.0),
            ("mtd1-uboot.oob".to_owned(), before.1),
        ]
    );
    // Stock's U-Boot stays, with the loader in front of it.
    let images = phone.images();
    assert!(images[0].is_some_and(|h| h.is_own()));
    assert!(images[4].is_some_and(|h| !h.is_own()));
    // The firmware is in the bank that stock does not run from, on trial.
    assert_eq!(
        phone.nand.volume_data("rfs2", "odp"),
        Some((0..700_000).map(|i| (i * 31 + i / 251 + 3) as u8).collect())
    );
    assert!(
        phone
            .nand
            .contents("userenv")
            .windows(13)
            .any(|w| w == b"odp_trial=b:0")
    );

    // Once more, with the loader in place: stock's U-Boot has a copy, so
    // another loader goes in front without one.
    installer.release.loader = image(OURS - PAGE, true);
    installer.statuses.clear();
    migrate(&mut phone, &mut installer, &args()).unwrap();
    assert_eq!(
        shown(&installer.statuses),
        [
            "check run - Checking the phone",
            "backup run - Backing up the boot loader",
            "loader run - Installing the boot loader",
            "loader run - Writing the loader to the first block",
            "firmware run - Installing Open Desk Phone",
            "firmware run - Erasing the other bank",
            "firmware run - Writing the kernel",
            "firmware run - Writing the file system",
            "firmware run - Verifying",
            "firmware run - Selecting the new bank",
            "firmware run 1000 Open Desk Phone 3.5.0 is in the other bank",
            "restart done",
        ]
    );
    assert!(phone.images()[0].is_some_and(|h| h.is_own()));
    assert!(phone.images()[4].is_some_and(|h| !h.is_own()));
}

#[test]
fn the_installer_stops_the_migration_at_a_step() {
    for stop in [Step::Check, Step::Backup, Step::Loader, Step::Firmware] {
        let (mut phone, mut installer) = bench();
        installer.stop = Some(stop);
        let before = phone.nand.snapshot();
        let e = why(migrate(&mut phone, &mut installer, &args()).unwrap_err());
        assert_eq!(
            e,
            format!(
                "{}: the installer stopped the migration; {}",
                stop.name(),
                match stop {
                    Step::Loader | Step::Firmware =>
                        "stock starts as before, and the migration can run again",
                    _ => "flash unchanged",
                }
            ),
            "{stop:?}"
        );
        let written = matches!(stop, Step::Firmware);
        assert_eq!(phone.nand.snapshot() == before, !written, "{stop:?}");
        let why = format!(
            "the installer stopped the migration; {}",
            match stop {
                Step::Loader | Step::Firmware => {
                    "stock starts as before, and the migration can run again"
                }
                _ => "flash unchanged",
            }
        );
        assert_eq!(
            installer.statuses.last(),
            Some(&Status::Failed { step: stop, why })
        );
    }
}

/// What each refusal of the check step says.
fn check_refusal(phone: Phone, model: &'static str) -> String {
    let before = phone.nand.snapshot();
    let mut phone = phone;
    let mut installer = Fake {
        release: release(&image(OURS, true), &[9; 1500]),
        ..Fake::default()
    };
    let e = why(migrate(
        &mut phone,
        &mut installer,
        &Args {
            model,
            force: false,
            pace: Duration::ZERO,
        },
    )
    .unwrap_err());
    assert_eq!(phone.nand.snapshot(), before, "{e}");
    assert_eq!(
        installer.statuses.last(),
        Some(&Status::Failed {
            step: Step::Check,
            why: e.strip_prefix("check: ").unwrap().into(),
        }),
        "{e}"
    );
    e.strip_prefix("check: ")
        .unwrap()
        .strip_suffix("; flash unchanged")
        .unwrap()
        .to_owned()
}

#[test]
fn what_the_check_refuses_leaves_the_flash_alone() {
    let stock = image(STOCK, false);
    let two = [(0, stock.clone()), (5, stock)];
    let bad_block = {
        let phone = Phone::new(&two);
        phone.nand.set_bad("uboot", 7);
        phone
    };
    let not_a_t5 = {
        let mut phone = Phone::stock();
        phone.cmdline = "ubi.mtd=3 root=ubi0:rootfs".into();
        phone
    };
    let other_hardware = {
        let mut phone = Phone::stock();
        phone.cmdline = "ubi.mtd=8 hwversion=66.0.1.0.0.0.0".into();
        phone
    };
    let no_uboot = "the partition uboot holds no image of stock's U-Boot for the guard to start";
    for (phone, model, expected) in [
        // Another phone than the installer installs.
        (
            Phone::stock(),
            "T57W",
            "the phone is a T54W, and the installer installs the T57W",
        ),
        // No U-Boot for the guard to start.
        (Phone::new(&[]), "T54W", no_uboot),
        (
            Phone::new(&[(0, image(OURS - PAGE, true))]),
            "T54W",
            no_uboot,
        ),
        (bad_block, "T54W", "block 7 of the partition uboot is bad"),
        (
            not_a_t5,
            "T54W",
            "the kernel command line names no bank of a T5",
        ),
        (
            other_hardware,
            "T54W",
            "no device tree is for the hardware version \"66.0.1.0.0.0.0\"",
        ),
    ] {
        assert_eq!(check_refusal(phone, model), expected);
    }
    // A loader that is not the installer's to write.
    let mut damaged = image(OURS, true);
    damaged[HEADER + 40] ^= 1;
    for loader in [image(OURS, false), damaged] {
        let (mut phone, mut installer) = bench();
        installer.release.loader = loader;
        let e = why(migrate(&mut phone, &mut installer, &args()).unwrap_err());
        assert_eq!(
            e,
            "check: the loader the installer sent is not an image of one block; flash unchanged"
        );
    }
    // `--force` takes another model of the series.
    let (mut phone, mut installer) = bench();
    assert!(
        migrate(
            &mut phone,
            &mut installer,
            &Args {
                model: "T57W",
                force: true,
                pace: Duration::ZERO,
            }
        )
        .unwrap()
    );
    // A backup that is not what the phone sent.
    let (mut phone, mut installer) = bench();
    installer.other_backup = true;
    let e = why(migrate(&mut phone, &mut installer, &args()).unwrap_err());
    assert_eq!(
        e,
        "backup: the installer took a mtd1-uboot.bin that differs from the phone's; flash unchanged"
    );
}

#[test]
fn a_loader_that_does_not_read_back_leaves_stock_starting() {
    let (mut phone, mut installer) = bench();
    phone.nand.corrupt_writes("uboot", 0);
    let e = why(migrate(&mut phone, &mut installer, &args()).unwrap_err());
    assert_eq!(
        e,
        "loader: the blocks at 0x0 do not read back at 0x0; stock starts as before, and the \
         migration can run again"
    );
    let images = phone.images();
    assert!(images[0].is_none() && images[4].is_some_and(|h| !h.is_own()));
    assert_eq!(phone.nand.volume_data("rfs2", "odp"), None);
}

#[test]
fn a_rom_that_the_phone_refuses_leaves_stock_starting() {
    let (mut phone, mut installer) = bench();
    // A file with no device tree for the phone.
    let mut rom = Rom::parse(&installer.release.rom).unwrap();
    rom.blocks.retain(|b| !b.header.name.is("dtb-t54w"));
    installer.release.rom = rom.encode().unwrap();
    let e = why(migrate(&mut phone, &mut installer, &args()).unwrap_err());
    assert!(
        e.starts_with("firmware: bad firmware image:")
            && e.ends_with("; stock starts as before, and the migration can run again"),
        "{e}"
    );
    // The loader is in front; the bank is as it was.
    assert!(phone.images()[0].is_some_and(|h| h.is_own()));
    assert!(phone.nand.volume_data("rfs2", "odp").is_none());
}

#[test]
fn a_power_cut_in_the_firmware_leaves_a_phone_that_starts_something() {
    let (mut whole, mut installer) = bench();
    whole.nand.record_ops();
    migrate(&mut whole, &mut installer, &args()).unwrap();
    let ops = whole.nand.ops();
    for cut in (0..ops).step_by(37) {
        let (mut phone, mut installer) = bench();
        phone.nand.cut_after(cut, cut + 1);
        let _ = migrate(&mut phone, &mut installer, &args());
        phone.nand.restart();
        let images = phone.images();
        let starts =
            images.iter().flatten().any(|h| !h.is_own()) || images[0].is_some_and(|h| h.is_own());
        assert!(starts, "cut {cut} of {ops}");
    }
}
