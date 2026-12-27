use std::os::unix::fs::PermissionsExt;

use odp_t5x_boot::block::{Form, encode};
use odp_t5x_boot::restore;
use opendeskphone_hal::HalError;
use opendeskphone_hal::memnand::{Call, MemNand, Op};
use opendeskphone_ota::Input;
use opendeskphone_ota::proto::{KernelPart, Version, Volume};
use opendeskphone_state::Model;
use opendeskphone_yealink_image::{Block, BlockCipher, HEADER_LEN, Kind, Rom, Text, ubifs};

use super::*;
use crate::memnand;
use crate::{Installed, Updater};

const PEB: usize = 128 * 1024;
/// Enough blocks for the volumes of a bank, and few enough for many tests.
const SMALL: u32 = 100;

fn cmdline(running: Bank) -> String {
    let mtd = match running {
        Bank::One => 8,
        Bank::Two => 17,
    };
    format!("console=ttyS2 ubi.mtd={mtd} root=ubi0:rootfs hwversion=96.0.1.0.0.0.0 blversion=")
}

fn bytes(len: usize, seed: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 31 + i / 251 + seed) as u8).collect()
}

struct Odp {
    kernel: Vec<u8>,
    rootfs: Vec<u8>,
    version: u32,
}

fn odp(version: u32) -> Odp {
    let mut kernel = bytes(200_000, version as usize);
    kernel[0x24..0x28].copy_from_slice(&0x016f_2818u32.to_le_bytes());
    Odp {
        kernel,
        rootfs: bytes(700_000, 3 + version as usize),
        version,
    }
}

impl Odp {
    fn rom(&self) -> Rom {
        self.rom_with(None, false)
    }

    /// The file with a second image like `entry`, the last image.
    fn rom_with_second(&self, entry: Option<&str>) -> Rom {
        self.rom_with(entry, false)
    }

    /// The file with a second image like `entry`, the last image, and with
    /// the loader and the migration program that the installer's migration
    /// takes from a release's file.
    fn rom_with(&self, entry: Option<&str>, carried: bool) -> Rom {
        let part = |board: &str, stub| {
            opendeskphone_ota::Target::from(KernelPart {
                board: board.into(),
                stub,
                ..Default::default()
            })
        };
        let root = Volume {
            name: "odp".into(),
            ..Default::default()
        };
        let trees = [bytes(4000, 7), bytes(4100, 8)];
        let stub = bytes(512, 9);
        let (loader, program) = (bytes(2000, 11), bytes(3000, 12));
        let mut images: Vec<(&str, _, _)> = vec![];
        if carried {
            images.push((
                "t5x-boot0.img",
                opendeskphone_ota::proto::Loader::default().into(),
                &loader,
            ));
            images.push((
                "odp-t5x-migrate",
                opendeskphone_ota::proto::MigrationProgram::default().into(),
                &program,
            ));
        }
        images.extend([
            ("stub", part("", true), &stub),
            ("kernel", part("", false), &self.kernel),
            ("dtb-t57w", part("t57w", false), &trees[0]),
            ("dtb-t54w", part("t54w", false), &trees[1]),
            ("rootfs", root.into(), &self.rootfs),
        ]);
        if let Some(i) = images.iter().position(|(e, ..)| Some(*e) == entry) {
            let (_, target, data) = images[i].clone();
            images.push(("second", target, data));
        }
        let inputs: Vec<_> = images
            .iter()
            .map(|(entry, target, data)| Input {
                entry,
                target: target.clone(),
                data,
            })
            .collect();
        let version = Version {
            major: 3,
            minor: self.version,
            ..Default::default()
        };
        let manifest =
            opendeskphone_ota::manifest(&["T57W", "T54W"], version, None, &inputs).unwrap();
        let tool = bytes(1000, 1);
        let blocks = [
            ("manifest", Kind::NAND_RAW, &manifest),
            ("version", Kind::TOOL, &tool),
        ]
        .into_iter()
        .chain(images.iter().map(|(n, _, d)| (*n, Kind::NAND_RAW, *d)))
        .map(|(name, kind, data)| {
            Block::new(kind, 0xff, name, "3.5.0.0", BlockCipher::None, data.clone()).unwrap()
        })
        .collect();
        let mut header = Header::t5x("3.5.0.0").unwrap();
        header.device = Text::new(odp_t5x_boot::ROM_DEVICE).unwrap();
        Rom {
            header,
            blocks,
            trailer: Vec::new(),
        }
    }

    fn file(&self) -> Vec<u8> {
        self.rom().encode().unwrap()
    }

    /// The bank holds this firmware, whole.
    fn is_in(&self, nand: &MemNand, bank: Bank) -> bool {
        let part = bank.partition();
        nand.volume_data(part, "odp").as_ref() == Some(&self.rootfs)
            && inspect(&mut nand.clone(), bank).1.is_ok()
    }
}

/// A phone whose `running` bank holds `odp(1)`, selected.
fn phone(running: Bank, blocks: u32) -> MemNand {
    let mut nand = memnand::t5x(blocks);
    put_env(&nand, |env| select(env, running.other(), false));
    install(&mut nand, running.other(), &odp(1).file()).unwrap();
    put_env(&nand, |env| select(env, running, false));
    nand.restart();
    nand.record_ops();
    nand
}

fn new_env(vars: &[u8]) -> UserEnv {
    let mut data = vec![0; odp_t5x_boot::ENV_LEN - 4];
    data[..vars.len()].copy_from_slice(vars);
    let crc = crc::Crc::<u32>::new(&crc::CRC_32_ISO_HDLC).checksum(&data);
    UserEnv::parse(&[&crc.to_le_bytes()[..], &data].concat()).unwrap()
}

fn put_env(nand: &MemNand, change: impl FnOnce(&mut UserEnv)) {
    let mut env = env::load(&mut nand.clone()).unwrap_or_else(|_| {
        new_env(b"clientkey=secret\0phoneoem=0\0phonesid=1\0BOOTMODE=resumemode\0\0")
    });
    change(&mut env);
    nand.load("userenv", &env.to_block().unwrap());
}

/// Stores the environment in `form`, twice, as U-Boot 2.6.10 and later do.
fn put_two_copies(nand: &MemNand, form: Form) {
    let mut block = get_env(nand).to_block().unwrap();
    encode(&mut block, form);
    let mut data = vec![0xff; PEB];
    data[..block.len()].copy_from_slice(&block);
    nand.load("userenv", &data.repeat(2));
}

fn assert_two_copies(nand: &MemNand, form: Form) {
    let data = nand.contents("userenv");
    assert_eq!(get_env(nand).form(), form);
    assert!(data[..PEB] == data[PEB..2 * PEB]);
}

fn get_env(nand: &MemNand) -> UserEnv {
    env::load(&mut nand.clone()).unwrap()
}

fn install(nand: &mut MemNand, running: Bank, file: &[u8]) -> Result<Installed> {
    let dir = tempfile::tempdir().unwrap();
    Updater::new(nand, Model::T54W, &cmdline(running), dir.path()).install_eff(file)
}

/// Updates a phone that runs Open Desk Phone, with `config` for the copy of
/// the environment.
fn update(nand: &mut MemNand, running: Bank, file: &[u8], config: &Path) -> Result<()> {
    let job = Job {
        running,
        model: "T54W",
        board: "t54w",
        any_model: false,
        write: true,
    };
    let mut before_save = |_: &UserEnv| Ok(());
    let mut saver = saver(config, &mut before_save);
    let staged = job.stage(nand, RomReader::new(file).unwrap(), &mut saver, &mut |_| {})?;
    commit_with(nand, running, &staged, &mut saver).map(drop)
}

fn saver<'a>(
    config: &'a Path,
    before_save: &'a mut dyn FnMut(&UserEnv) -> Result<()>,
) -> Saver<'a> {
    Saver {
        config: Some(config),
        before_save,
        fallback: &|| None,
    }
}

fn copy(config: &Path) -> UserEnv {
    UserEnv::parse(&std::fs::read(config.join("userenv.bak")).unwrap()).unwrap()
}

fn install_as_stock(
    nand: &mut MemNand,
    running: Bank,
    file: &[u8],
    dry_run: bool,
) -> Result<String> {
    install_from(nand, running, file, dry_run, false)
}

fn install_from(
    nand: &mut MemNand,
    running: Bank,
    file: impl Read,
    dry_run: bool,
    fifo: bool,
) -> Result<String> {
    install_from_stock(
        nand,
        file,
        FromStock {
            cmdline: &cmdline(running),
            config: None,
            before_save: &mut |_| Ok(()),
            fallback: &|| None,
            dry_run,
            fifo,
            phase: &mut |_| {},
        },
    )
}

/// Every write since [`phone`] went to the other bank or to `userenv`.
fn assert_writes(nand: &MemNand, running: Bank) {
    for op in nand.take_ops() {
        let (Op::Erase { part, .. }
        | Op::Write { part, .. }
        | Op::StuckErase { part, .. }
        | Op::WeakWrite { part, .. }
        | Op::MarkBad { part, .. }) = op;
        assert!(
            part == "userenv" || part == running.other().partition(),
            "a write to {part}"
        );
    }
}

#[test]
fn a_second_image_of_a_kind_is_refused() {
    let entries = ["stub", "kernel", "dtb-t57w", "dtb-t54w", "rootfs"];
    for entry in entries {
        let mut nand = phone(Bank::One, SMALL);
        let file = odp(2).rom_with_second(Some(entry)).encode().unwrap();
        let e = install(&mut nand, Bank::One, &file).unwrap_err();
        assert!(matches!(e, UpdateError::Image(_)), "{entry}: {e}");
        assert!(nand.take_ops().is_empty());
    }
}

/// The loader and the migration program that a `.rom` carries for the
/// installer's migration: an installation checks both against the manifest,
/// writes neither, and refuses a damaged one before the first write.
#[test]
fn an_install_leaves_out_the_loader_and_the_migration_program() {
    let file = odp(2).rom_with(None, true).encode().unwrap();
    let mut nand = phone(Bank::One, SMALL);
    install(&mut nand, Bank::One, &file).unwrap();
    assert_writes(&nand, Bank::One);
    assert!(odp(2).is_in(&nand, Bank::Two));

    for name in ["t5x-boot0.img", "odp-t5x-migrate"] {
        let rom = odp(2).rom_with(None, true);
        let i = rom
            .blocks
            .iter()
            .position(|b| b.header.name.is(name))
            .unwrap();
        let at: usize = rom.blocks[..i]
            .iter()
            .map(|b| b.header.total as usize)
            .sum();
        let mut bad = file.clone();
        bad[HEADER_LEN + at + 0x80 + 100] ^= 0x10;
        let mut nand = phone(Bank::One, SMALL);
        let e = install(&mut nand, Bank::One, &bad).unwrap_err();
        assert!(matches!(e, UpdateError::Image(_)), "{name}: {e}");
        assert!(nand.take_ops().is_empty(), "{name}");
    }
}

#[test]
fn a_kernel_that_does_not_fit_is_refused_before_the_erase() {
    let mut odp = odp(2);
    odp.kernel
        .resize(odp_t5x_boot::rootfs::KERNEL_MAX as usize, 0);
    let mut nand = phone(Bank::One, SMALL);
    install(&mut nand, Bank::One, &odp.file()).unwrap_err();
    assert!(nand.take_ops().is_empty());
}

/// The file as stock's updater leaves it for the program it runs: without
/// the tool, and without ciphers, but with the length of the whole file.
fn stripped(odp: &Odp) -> Vec<u8> {
    let mut rom = odp.rom();
    rom.header.crypto = opendeskphone_yealink_image::cypher::Crypto::None;
    (rom.header.signature, rom.header.format) = (0, 2);
    let whole = rom.encode().unwrap();
    let at = HEADER_LEN + rom.blocks[0].header.total as usize;
    let tool = rom.blocks[1].header.total as usize;
    [&whole[..at], &whole[at + tool..]].concat()
}

#[test]
fn reads_the_factory_settings_from_a_protected_partition() {
    let mut nand = memnand::t5x(8);
    nand.protect("env");
    assert!(factory_settings(&mut nand).is_err());
    let env = new_env(b"ethaddr=00:11:22:33:44:55\0\0");
    let mut block = env.to_block().unwrap();
    nand.load("env", &block);
    assert_eq!(factory_settings(&mut nand).unwrap(), env);

    encode(&mut block, Form::Encrypted);
    // The first copy is damaged.
    nand.load("env", &[&[0; PEB][..], &block].concat());
    let settings = factory_settings(&mut nand).unwrap();
    assert_eq!(settings.get("ethaddr"), Some("00:11:22:33:44:55"));
}

#[test]
fn an_install_keeps_the_form_of_the_environment() {
    for form in [Form::Plain, Form::Encrypted] {
        let config = tempfile::tempdir().unwrap();
        let mut nand = phone(Bank::Two, SMALL);
        put_two_copies(&nand, form);
        install_as_stock(&mut nand, Bank::Two, &stripped(&odp(2)), false).unwrap();
        assert_two_copies(&nand, form);
        assert_eq!(get_env(&nand).trial(), Trial::Pending(Bank::One));

        let mut before_save = |_: &UserEnv| Ok(());
        let mut saver = saver(config.path(), &mut before_save);
        assert!(confirm_with(&mut nand, Bank::One, &mut saver).unwrap());
        assert_two_copies(&nand, form);
        let env = get_env(&nand);
        assert_eq!((env::selected(&env), env.trial()), (Bank::One, Trial::None));
        assert_eq!(env.get("clientkey"), Some("secret"));
        assert_eq!(copy(config.path()), env);
    }
}

#[test]
fn installs_without_an_environment() {
    let file = stripped(&odp(2));
    let in_ram = new_env(b"clientkey=secret\0fwup_sys_mode=0\0odp_trial=a:1\0\0");
    for running in [Bank::One, Bank::Two] {
        for fallback in [None, Some(in_ram.clone())] {
            let install = |nand: &mut MemNand| {
                install_from_stock(
                    nand,
                    &file[..],
                    FromStock {
                        cmdline: &cmdline(running),
                        config: None,
                        before_save: &mut |_| Ok(()),
                        fallback: &|| fallback.clone(),
                        dry_run: false,
                        fifo: false,
                        phase: &mut |_| {},
                    },
                )
            };
            let start = || {
                let nand = phone(running, SMALL).clone_contents();
                nand.load("userenv", &[0; 2 * PEB]);
                nand
            };
            let mut nand = start();
            install(&mut nand).unwrap();
            let env = get_env(&nand);
            assert_eq!(env.trial(), Trial::Pending(running.other()));
            let key = fallback.as_ref().map(|_| "secret");
            assert_eq!(env.get("clientkey"), key);

            let total = nand.ops();
            let cuts = (0..6).chain((6..total).step_by(40)).chain(total - 4..total);
            for cut in cuts {
                let mut nand = start();
                nand.cut_after(cut, cut);
                install(&mut nand).unwrap_err();
                nand.restart();
                // U-Boot starts `Bank::One` without an environment.
                let bank = env::load(&mut nand).map_or(Bank::One, |e| env::selected(&e));
                assert!(
                    odp(1).is_in(&nand, bank) || odp(2).is_in(&nand, bank) || cut < 2,
                    "cut {cut} of {total} starts {bank:?}"
                );
            }
        }
    }
}

#[test]
fn the_program_for_stock_can_come_before_the_manifest() {
    let mut rom = odp(2).rom();
    assert_eq!(manifest_offset(&rom.encode().unwrap()[..4096]), HEADER_LEN);
    rom.blocks.swap(0, 1);
    let file = rom.encode().unwrap();
    let offset = HEADER_LEN + rom.blocks[0].header.total as usize;
    assert_eq!(manifest_offset(&file[..2 * HEADER_LEN]), offset);
    let info = package_info(&file[..offset + 4096]).unwrap();
    assert_eq!(info.version, "3.2.0");

    let mut nand = phone(Bank::One, SMALL);
    install(&mut nand, Bank::One, &file).unwrap();
    assert!(odp(2).is_in(&nand, Bank::Two));
}

#[test]
fn an_update_goes_to_the_other_bank_on_trial() {
    for running in [Bank::One, Bank::Two] {
        let mut nand = phone(running, 444);
        let done = install(&mut nand, running, &odp(2).file()).unwrap();
        assert_eq!((done.version.as_str(), done.is_stock), ("3.2.0", false));
        assert_writes(&nand, running);
        assert!(odp(2).is_in(&nand, running.other()));
        assert!(odp(1).is_in(&nand, running));

        let env = get_env(&nand);
        assert_eq!(env::selected(&env), running.other());
        assert_eq!(env.trial(), Trial::Pending(running.other()));
        assert_eq!(env.get("clientkey"), Some("secret"));
        let files = nand
            .ubifs_files(running.other().partition(), "rootfs")
            .unwrap();
        assert!(files["uImage"].ends_with(&bytes(4100, 8)));
    }
}

#[test]
fn stock_runs_the_install() {
    let (mut nand, file) = (phone(Bank::Two, SMALL), stripped(&odp(2)));
    let before = nand.snapshot();
    let version = install_as_stock(&mut nand, Bank::Two, &file, true).unwrap();
    assert_eq!(version, "3.2.0");
    assert!(nand.snapshot() == before && nand.take_ops().is_empty());

    install_as_stock(&mut nand, Bank::Two, &file, false).unwrap();
    assert_writes(&nand, Bank::Two);
    assert!(odp(2).is_in(&nand, Bank::One));
    assert_eq!(get_env(&nand).trial(), Trial::Pending(Bank::One));

    // From 96.86.0.5 on, stock's kernel ciphers what it formats.
    let mut nand = phone(Bank::Two, SMALL);
    nand.format_ubifs_as(ubifs::MAGIC_NODES);
    install_as_stock(&mut nand, Bank::Two, &file, false).unwrap();
    let boot = nand.volume_data("rfs", "rootfs").unwrap();
    assert!(boot.starts_with(&ubifs::MAGIC_PLAIN));

    let mut nand = phone(Bank::Two, SMALL);
    let cut = &file[..file.len() - 200_000];
    assert!(install_as_stock(&mut nand, Bank::Two, cut, false).is_err());
    assert_eq!(env::selected(&get_env(&nand)), Bank::Two);
}

/// What 96.86.0.81 writes into its FIFO after the last block.
fn end_record() -> Vec<u8> {
    let mut record = [&[0xeb, 0x9f, 0x56, 0xc9, 0, 0, 0, 0x80][..], &[0; 0x50]].concat();
    record[0x0c] = 0x10;
    record.extend(bytes(0x28, 5));
    let crc = crc::Crc::<u32>::new(&crc::CRC_32_ISO_HDLC).checksum(&record);
    record[8..12].copy_from_slice(&crc.to_be_bytes());
    record
}

/// Stock keeps its FIFO open, so that a read after the last byte blocks.
struct Blocks;

impl Read for Blocks {
    fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
        panic!("a read after the end record")
    }
}

/// The file as stock writes it into the FIFO, up to the end record: as
/// [`stripped`], and without padding.
fn streamed(odp: &Odp) -> Vec<u8> {
    let file = stripped(odp);
    let (mut out, mut at) = (file[..HEADER_LEN].to_vec(), HEADER_LEN);
    for block in odp
        .rom()
        .blocks
        .iter()
        .filter(|b| b.header.kind != Kind::TOOL)
    {
        out.extend(&file[at..][..HEADER_LEN + block.header.length as usize]);
        at += block.header.total as usize;
    }
    out
}

#[test]
fn stock_streams_the_file() {
    let file = streamed(&odp(2));
    let mut nand = phone(Bank::Two, SMALL);
    let whole = [&file[..], &end_record()].concat();
    install_from(
        &mut nand,
        Bank::Two,
        whole.as_slice().chain(Blocks),
        false,
        true,
    )
    .unwrap();
    assert!(odp(2).is_in(&nand, Bank::One));
    assert_eq!(get_env(&nand).trial(), Trial::Pending(Bank::One));

    let mut bad_record = end_record();
    bad_record[0x60] ^= 1;
    for (what, sent) in [
        ("no end record", file.clone()),
        ("a bad end record", [&file[..], &bad_record].concat()),
        ("half an end record", whole[..whole.len() - 1].to_vec()),
        ("no last block", {
            let root = HEADER_LEN + odp(2).rootfs.len();
            [&file[..file.len() - root], &end_record()].concat()
        }),
        ("half of a block", whole[..whole.len() - 200_000].to_vec()),
    ] {
        let mut nand = phone(Bank::Two, SMALL);
        let before = nand.contents("userenv");
        let r = install_from(&mut nand, Bank::Two, &sent[..], false, true);
        assert!(r.is_err(), "{what}");
        assert!(nand.contents("userenv") == before, "{what}");
        assert_writes(&nand, Bank::Two);
    }
}

#[test]
fn a_flipped_byte_in_a_block_selects_no_bank() {
    let mut rom = odp(2).rom();
    let file = rom.encode().unwrap();
    let mut at = HEADER_LEN;
    for block in &rom.blocks {
        for offset in [0x20, HEADER_LEN + block.data.len() / 2] {
            let mut nand = phone(Bank::One, SMALL);
            let before = nand.contents("userenv");
            let mut bad = file.clone();
            bad[at + offset] ^= 0x10;
            let r = install(&mut nand, Bank::One, &bad);
            assert!(r.is_err(), "{} {offset:#x}", block.header.name);
            assert!(nand.contents("userenv") == before);
            assert_writes(&nand, Bank::One);
        }
        at += block.header.total as usize;
    }
}

#[test]
fn an_image_that_does_not_read_back_is_not_selected() {
    for file in ["uImage", "manifest.binpb", "odp"] {
        let mut nand = phone(Bank::One, SMALL);
        nand.corrupt_files(file);
        nand.corrupt_updates(file);
        let e = install(&mut nand, Bank::One, &odp(2).file()).unwrap_err();
        assert!(matches!(e, UpdateError::Verify(_)), "{e}");
        assert_eq!(env::selected(&get_env(&nand)), Bank::One);
    }
}

#[test]
fn bad_blocks() {
    for running in [Bank::One, Bank::Two] {
        let other = running.other().partition();
        let mut nand = phone(running, SMALL);
        for part in ["rfs", "rfs2"] {
            nand.set_bad(part, 0);
            nand.set_bad(part, 7);
        }
        nand.fail_erases(other, 3);
        install(&mut nand, running, &odp(2).file()).unwrap();
        assert!(odp(2).is_in(&nand, running.other()));
        assert!(nand.is_bad(other, 3));

        // 80 blocks for the volume `rootfs`, 4 for UBI, and 6 for the root.
        let mut full = phone(running, SMALL);
        (0..11).for_each(|b| full.set_bad(other, b));
        let e = install(&mut full, running, &odp(2).file()).unwrap_err();
        assert!(matches!(e, UpdateError::Layout(_)), "{e}");
        assert!(full.take_ops().is_empty());
    }
}

#[test]
fn a_rollback_starts_only_a_complete_bank() {
    let dir = tempfile::tempdir().unwrap();
    for (file, is_stock) in [(odp(2).file(), false), (stock_file(&as_shipped()), true)] {
        // The other bank holds the opposite before the install.
        let start = || {
            let mut nand = phone(Bank::One, SMALL);
            if !is_stock {
                install(&mut nand, Bank::One, &stock_file(&as_shipped())).unwrap();
                put_env(&nand, |env| select(env, Bank::One, false));
            }
            nand.clone_contents()
        };
        let mut whole = start();
        update(&mut whole, Bank::One, &file, dir.path()).unwrap();
        let total = whole.ops();
        for cut in (3..total - 3).step_by(7) {
            let mut nand = start();
            nand.cut_after(cut, cut);
            update(&mut nand, Bank::One, &file, dir.path()).unwrap_err();
            nand.restart();
            assert!(
                roll_back(&mut nand, Slot::A).is_err(),
                "cut {cut} of {total}"
            );
        }

        put_env(&whole, |env| select(env, Bank::One, false));
        assert_eq!(roll_back(&mut whole, Slot::A).unwrap(), Slot::B);
        let want = if is_stock {
            Trial::None
        } else {
            Trial::Pending(Bank::Two)
        };
        assert_eq!(get_env(&whole).trial(), want);
        assert_eq!(env::selected(&get_env(&whole)), Bank::Two);
    }

    let mut nand = phone(Bank::One, SMALL);
    nand.corrupt_updates("odp");
    install(&mut nand, Bank::One, &odp(2).file()).unwrap_err();
    assert!(roll_back(&mut nand, Slot::A).is_err());

    // A bank on trial goes back to the one that worked.
    let mut nand = phone(Bank::One, SMALL);
    install(&mut nand, Bank::One, &odp(2).file()).unwrap();
    assert_eq!(roll_back(&mut nand, Slot::B).unwrap(), Slot::A);
    assert_eq!(get_env(&nand).trial(), Trial::None);
}

/// What U-Boot and the early stage of `nand`'s banks make of the flash: the
/// environment, after U-Boot's defaults for a corrupt one, and the copy.
fn restart(nand: &MemNand, config: &Path) -> UserEnv {
    nand.restart();
    let env = env::load(&mut nand.clone()).unwrap_or_else(|_| new_env(b"bootdelay=1\0\0"));
    match std::fs::read(config.join("userenv.bak")) {
        Ok(_) => restore(Some(&env), &copy(config), env::selected(&env)).unwrap_or(env),
        Err(_) => env,
    }
}

#[test]
fn a_power_cut_leaves_a_whole_bank_selected() {
    std::thread::scope(|s| {
        for running in [Bank::One, Bank::Two] {
            for form in [None, Some(Form::Plain), Some(Form::Encrypted)] {
                s.spawn(move || cut_everywhere(running, form, odp(2).file(), false));
                s.spawn(move || cut_everywhere(running, form, stock_file(&as_shipped()), true));
            }
        }
    });
}

/// `two_copies` is the form of the environment with a second copy.  Such a
/// phone needs no copy in `config`.
fn cut_everywhere(running: Bank, two_copies: Option<Form>, file: Vec<u8>, stock: bool) {
    let (new, shipped) = (odp(2), as_written(&as_shipped()));
    // An update that did not start yet selects the bank to overwrite.
    let fresh = phone(running, SMALL);
    put_env(&fresh, |env| select(env, running.other(), true));
    if let Some(form) = two_copies {
        put_two_copies(&fresh, form);
    }
    let start = || {
        let config = tempfile::tempdir().unwrap();
        let env = get_env(&fresh).to_block().unwrap();
        std::fs::write(config.path().join("userenv.bak"), env).unwrap();
        (fresh.clone_contents(), config)
    };
    let (mut nand, config) = start();
    update(&mut nand, running, &file, config.path()).unwrap();
    let total = nand.ops();
    // The erases and writes of the bank between are alike.
    let cuts = (0..8)
        .chain((8..total - 8).step_by(9))
        .chain(total - 8..total);
    for cut in cuts {
        let (mut nand, config) = start();
        nand.cut_after(cut, cut);
        let done = update(&mut nand, running, &file, config.path());
        let mut env = restart(&nand, config.path());
        if two_copies.is_some() {
            env = get_env(&nand);
        } else {
            done.unwrap_err();
        }
        let bank = env::selected(&env);
        assert_eq!(env.get("clientkey"), Some("secret"), "cut {cut} of {total}");
        let holds_new = match stock {
            true => nand.contents(bank.partition()).starts_with(&shipped),
            false => new.is_in(&nand, bank),
        };
        // Until the first erase, the other bank holds the old update, which
        // this test leaves out.
        let untouched = cut < 2 && bank == running.other();
        assert!(
            odp(1).is_in(&nand, bank) || holds_new || untouched,
            "cut {cut} of {total} starts {bank:?}"
        );
    }
}

#[test]
fn a_power_cut_in_a_confirmation_keeps_the_way_back() {
    for running in [Bank::One, Bank::Two] {
        let new = running.other();
        for cut in 0..2 {
            let config = tempfile::tempdir().unwrap();
            let mut nand = phone(running, SMALL);
            update(&mut nand, running, &odp(2).file(), config.path()).unwrap();
            assert_eq!(copy(config.path()), get_env(&nand));
            nand.cut_after(cut, cut);
            let mut before_save = |_: &UserEnv| Ok(());
            confirm_with(&mut nand, new, &mut saver(config.path(), &mut before_save)).unwrap_err();
            let env = restart(&nand, config.path());
            assert_eq!(env.get("clientkey"), Some("secret"));
            assert!(on_trial(&env, new) || env::selected(&env) == running);
        }
    }
}

#[test]
fn an_update_given_up_before_its_start_ends_its_trial() {
    let config = tempfile::tempdir().unwrap();
    let mut nand = phone(Bank::One, SMALL);
    // The power goes after the copy is saved.
    let mut fail = |_: &UserEnv| Err(HalError::Unavailable("power is off".into()).into());
    let staged = Staged {
        version: "3.2.0".into(),
        is_stock: false,
        target: Target::Slot {
            slot: slots::bank(Slot::B),
            written: Vec::new(),
            loader: None,
        },
    };
    commit_with(
        &mut nand,
        Bank::One,
        &staged,
        &mut saver(config.path(), &mut fail),
    )
    .unwrap_err();
    assert_eq!(copy(config.path()).trial(), Trial::Pending(Bank::Two));
    assert_eq!(restart(&nand, config.path()), get_env(&nand));

    let mut before_save = |_: &UserEnv| Ok(());
    let mut saver = saver(config.path(), &mut before_save);
    commit_with(&mut nand, Bank::One, &staged, &mut saver).unwrap();
    saver.settle(&mut nand, Bank::One).unwrap();
    for env in [copy(config.path()), get_env(&nand)] {
        assert_eq!((env::selected(&env), env.trial()), (Bank::One, Trial::None));
    }

    put_env(&nand, |env| select(env, Bank::Two, true));
    assert_eq!(roll_back(&mut nand, Slot::A).unwrap(), Slot::A);
    assert_eq!(env::selected(&get_env(&nand)), Bank::One);
}

#[test]
fn a_failed_save_keeps_the_running_bank() {
    // The old environment stays in flash.
    let config = tempfile::tempdir().unwrap();
    let mut nand = phone(Bank::One, SMALL);
    nand.fail_erases("userenv", 0);
    nand.fail(Call::MarkBad, 0);
    update(&mut nand, Bank::One, &odp(2).file(), config.path()).unwrap_err();
    let env = get_env(&nand);
    assert_eq!((env::selected(&env), env.trial()), (Bank::One, Trial::None));
    assert_eq!(copy(config.path()), env);

    // No environment stays in flash.
    let config = tempfile::tempdir().unwrap();
    let mut nand = phone(Bank::One, SMALL);
    (0..4).for_each(|block| nand.fail_erases("userenv", block));
    update(&mut nand, Bank::One, &odp(2).file(), config.path()).unwrap_err();
    let env = restart(&nand, config.path());
    assert_eq!(env::selected(&env), Bank::One);
    assert_eq!(env.get("clientkey"), Some("secret"));
}

/// A UBI image with `leb0` in the volume `rootfs`, then a block of data.
fn ubi_image(leb0: &[u8]) -> Vec<u8> {
    let block = |volume: u32, lnum: u32, data: &[u8]| {
        let mut b = vec![0xff; PEB];
        b[..4].copy_from_slice(b"UBI#");
        b[2048..2052].copy_from_slice(b"UBI!");
        b[2056..2060].copy_from_slice(&volume.to_be_bytes());
        b[2060..2064].copy_from_slice(&lnum.to_be_bytes());
        b[4096..4096 + data.len()].copy_from_slice(data);
        b
    };
    let mut table = vec![0; 172];
    table[14..16].copy_from_slice(&6u16.to_be_bytes());
    table[16..22].copy_from_slice(b"rootfs");
    [
        block(0x7fff_efff, 0, &table),
        block(0x7fff_efff, 1, &table),
        block(0, 0, leb0),
        block(0, 1, &bytes(5000, 40)),
    ]
    .concat()
}

fn as_shipped() -> Vec<u8> {
    ubi_image(&[&ubifs::MAGIC_SUPERBLOCK[..], &bytes(4092, 5)].concat())
}

/// `image` as an install writes it, with the superblock last.
fn as_written(image: &[u8]) -> Vec<u8> {
    [&image[3 * PEB..], &image[..3 * PEB]].concat()
}

/// A stock file whose `rfs` is `image` and the start of a signature block.
fn stock_file(image: &[u8]) -> Vec<u8> {
    let signed = [image, &bytes(8192, 6)].concat();
    let block = |kind, name, cipher, data: Vec<u8>| {
        Block::encoded(kind, 8, name, "96.87.0.20", cipher, &data).unwrap()
    };
    let tool = || block(Kind::TOOL, "version", BlockCipher::None, bytes(1000, 1));
    let loader = || {
        let data = bytes(5000, 2);
        block(Kind::NAND_RAW, "bootloader", BlockCipher::Cypher3, data)
    };
    let app = Rom {
        header: Header::t5x_app("96.87.0.20").unwrap(),
        blocks: vec![
            tool(),
            block(Kind::NAND_RAW, "rfs", BlockCipher::Lzma, signed),
            loader(),
        ],
        trailer: Vec::new(),
    }
    .encode()
    .unwrap();
    Rom {
        header: Header::t5x("96.87.0.20").unwrap(),
        blocks: vec![
            tool(),
            loader(),
            block(Kind::NAND_OOB, "app", BlockCipher::None, app),
        ],
        trailer: vec![0; 0x200],
    }
    .encode()
    .unwrap()
}

#[test]
fn stock_returns_in_the_form_its_superblock_asks_for() {
    let mut plain = bytes(0x1000, 11);
    plain[..4].copy_from_slice(&ubifs::MAGIC_PLAIN);
    let crc = crc::Crc::<u32>::new(&crc::CRC_32_JAMCRC).checksum(&plain[8..]);
    plain[4..8].copy_from_slice(&crc.to_le_bytes());
    let ciphered = ubi_image(&ubifs::cipher(1, &plain, 4));

    for running in [Bank::One, Bank::Two] {
        let other = running.other().partition();
        for (image, want) in [
            (as_shipped(), as_shipped()),
            (ciphered.clone(), ubi_image(&plain)),
        ] {
            let mut nand = phone(running, SMALL);
            nand.set_bad(other, 1);
            let done = install(&mut nand, running, &stock_file(&image)).unwrap();
            assert_eq!((done.version.as_str(), done.is_stock), ("96.87.0.20", true));
            assert_writes(&nand, running);
            let flash = nand.contents(other);
            let want = as_written(&want);
            assert!(flash[..PEB] == want[..PEB] && flash[2 * PEB..][..3 * PEB] == want[PEB..]);
            assert!(flash[5 * PEB..].iter().all(|&b| b == 0xff));

            let env = get_env(&nand);
            assert_eq!(env::selected(&env), running.other());
            assert_eq!(env.trial(), Trial::None);
            assert_eq!(env.get("NeedSync"), Some("1"));
            assert_eq!(env.get("BOOTMODE"), None);
            assert_eq!(env.get("clientkey"), Some("secret"));
        }
        let mut nand = phone(running, SMALL);
        let e = install(&mut nand, running, &stock_file(&ubi_image(b"hsqs"))).unwrap_err();
        assert!(matches!(e, UpdateError::Image(_)), "{e}");
        assert!(nand.take_ops().is_empty());
    }
}

#[test]
fn a_file_for_another_phone_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let mut stock = Rom::parse(&stock_file(&as_shipped())).unwrap();
    (stock.header.device_id, stock.header.cids) = (0x5f, [0; 16]);
    for file in [odp(2).file(), stock.encode().unwrap()] {
        let mut nand = phone(Bank::One, SMALL);
        let e = Updater::new(&mut nand, Model::T53C, &cmdline(Bank::One), dir.path())
            .install_eff(&file[..])
            .unwrap_err();
        assert!(matches!(e, UpdateError::WrongModel { .. }), "{e}");
        assert!(nand.take_ops().is_empty());
    }
}

#[test]
fn a_trial_ends_when_the_new_bank_is_healthy() {
    let config = tempfile::tempdir().unwrap();
    let mut before_save = |_: &UserEnv| Ok(());
    let mut saver = saver(config.path(), &mut before_save);
    let store = Store::new(Model::T54W);
    let trial = |nand: &MemNand, running| {
        seed_state(&store, &mut nand.clone(), running);
        store.get::<Update>().trial.clone()
    };

    let mut nand = phone(Bank::One, SMALL);
    install(&mut nand, Bank::One, &odp(2).file()).unwrap();
    assert_eq!(trial(&nand, Slot::B), TrialBoot::Pending { boots_left: 0 });
    // The bank that is not running is the way back.
    let e = install(&mut nand, Bank::Two, &odp(3).file()).unwrap_err();
    assert!(matches!(e, UpdateError::Refused(_)), "{e}");
    let failed = nand.clone_contents();
    put_env(&failed, |env| {
        env.set("odp_trial", Some("b:1"));
        env.set("fwup_sys_mode", Some("0"));
    });
    assert!(matches!(
        trial(&failed, Slot::A),
        TrialBoot::RolledBack { .. }
    ));

    assert!(confirm_with(&mut nand, Bank::Two, &mut saver).unwrap());
    let env = get_env(&nand);
    assert_eq!((env::selected(&env), env.trial()), (Bank::Two, Trial::None));
    assert_eq!(copy(config.path()), env);
    let mode = config
        .path()
        .join("userenv.bak")
        .metadata()
        .unwrap()
        .permissions();
    assert_eq!(mode.mode() & 0o777, 0o600);
    assert!(!confirm_with(&mut nand, Bank::Two, &mut saver).unwrap());

    let st = status(&mut nand).unwrap();
    assert_eq!(st.next.target, Next::Slot(Slot::B));
    assert_eq!(st.slots[1].version.as_deref(), Some("3.2.0"));
    assert_eq!(roll_back(&mut nand, Slot::B).unwrap(), Slot::A);
    assert_eq!(env::selected(&get_env(&nand)), Bank::One);

    // The copy brings back what a reset environment lost.
    nand.load("userenv", &new_env(b"bootdelay=1\0\0").to_block().unwrap());
    confirm_with(&mut nand, Bank::One, &mut saver).unwrap();
    assert_eq!(get_env(&nand).get("clientkey"), Some("secret"));
    assert_eq!(copy(config.path()).get("clientkey"), Some("secret"));
}

#[test]
fn a_package_names_its_images() {
    let info = package_info(&odp(2).file()[..4096]).unwrap();
    assert_eq!((info.version.as_str(), info.models.len()), ("3.2.0", 2));
    let mut nand = phone(Bank::Two, SMALL);
    install(&mut nand, Bank::Two, &odp(2).file()).unwrap();
    assert_eq!(running_image(&mut nand, Slot::A).unwrap(), info.image);

    let file = stock_file(&as_shipped());
    assert!(is_stock_file(&file) && package_info(&file).is_err());
    assert_eq!(stock_info(&file, "T54W").unwrap().version, "96.87.0.20");
}

/// Stock's files from `$YEALINK_FIRMWARE_DIR` go into the bank as they are,
/// or as the root image that a separate Python implementation decoded.
#[test]
fn stock_files() {
    const PLAIN: (&str, &str) = (
        "96.87.0.20",
        "9f253efd851d96592b81f0835370201a223fc869abc0c424cbc988dd963a0758",
    );
    let Some(dir) = std::env::var_os("YEALINK_FIRMWARE_DIR") else {
        eprintln!("YEALINK_FIRMWARE_DIR is not set; skipping");
        return;
    };
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|e| e != "rom") {
            continue;
        }
        let file = std::fs::read(&path).unwrap();
        let mut nand = memnand::t5x(444);
        put_env(&nand, |env| select(env, Bank::Two, false));
        nand.record_ops();
        let dir = tempfile::tempdir().unwrap();
        // Any model takes the files of the whole series.
        let model = match Header::parse(&file, 0).unwrap().device_id {
            0x61 => Model::T57W,
            0x5f => Model::T53W,
            _ => Model::T54W,
        };
        let done = Updater::new(&mut nand, model, &cmdline(Bank::Two), dir.path())
            .install_eff(&file[..])
            .unwrap();
        assert_writes(&nand, Bank::Two);
        let Target::Stock(StockFile::T5x(written)) = done.target else {
            panic!("{done:?}");
        };
        let mut flash = nand.contents("rfs");
        flash.truncate(written.len as usize);
        let head = flash.len() - 3 * PEB;
        flash.rotate_left(head);

        let block = |rom: &Rom, name| {
            let block = rom.blocks.iter().find(|b| b.header.name.is(name));
            block.map(|b| b.decode().unwrap())
        };
        // Some releases have the block `rfs` in a ROM in the block `app`.
        let mut rom = Rom::parse(&file).unwrap();
        if let Some(app) = block(&rom, "app") {
            rom = Rom::parse(&app).unwrap();
        }
        let shipped = block(&rom, "rfs").unwrap();
        let decoded = flash != shipped[..flash.len()];
        let magic = &flash[2 * PEB + 4096..][..4];
        eprintln!("{} {magic:x?}, decoded: {decoded}", done.version);
        assert_eq!(decoded, magic == ubifs::MAGIC_PLAIN);
        assert!(decoded || magic == ubifs::MAGIC_SUPERBLOCK);
        if done.version == PLAIN.0 {
            assert_eq!(hex::encode(Sha256::digest(&flash)), PLAIN.1);
        }
    }
}

#[test]
fn a_trial_is_confirmed_without_the_config_volume() {
    let mut nand = phone(Bank::One, 300);
    put_env(&nand, |env| select(env, Bank::Two, true));
    let mut before_save = |_: &UserEnv| Ok(());
    let mut saver = Saver {
        config: None,
        before_save: &mut before_save,
        fallback: &|| None,
    };
    assert!(confirm_with(&mut nand, Bank::Two, &mut saver).unwrap());
    let env = get_env(&nand);
    assert_eq!((env::selected(&env), env.trial()), (Bank::Two, Trial::None));
}

#[test]
fn formatting_config_leaves_an_empty_volume_that_stock_writes_to() {
    let mut nand = phone(Bank::One, 300);
    let dir = tempfile::tempdir().unwrap();
    nand.ubi_attach("cfg").unwrap();
    nand.ubi_create_volume("cfg", 0, "config", None, false)
        .unwrap();
    let mount = |nand: &mut MemNand| {
        nand.ubifs_mount_on("cfg", "config", dir.path(), "", false, Some(5))
            .unwrap()
    };
    mount(&mut nand);
    std::fs::write(dir.path().join("stock"), b"x").unwrap();
    nand.ubifs_unmount(dir.path()).unwrap();

    format_config(&mut nand).unwrap();
    assert!(nand.ubifs_files("cfg", "config").unwrap().is_empty());
    let fs = nand.ubifs("config").unwrap();
    assert_eq!((fs.version, fs.options.as_str()), (4, "compr=lzo"));
}
