//! The migration against a stand-in for the stock firmware and the
//! installer.

use std::collections::{BTreeMap, HashMap};
use std::io::{self, Read};

use clap::Parser;
use crc::{CRC_32_ISO_HDLC, Crc};
use odp_edge_b_boot::image::uimage::{self, Header};
use odp_edge_b_boot::layout::{BLOCK, BOOTENV, KERNEL_A, PAGE, RECOVERY};
use odp_edge_b_boot::{mtd0, policy, store};
use odp_edge_b_migrate::flip;
use odp_edge_b_migrate::protocol::{LOADER, RECOVERY as RECOVERY_IMAGE, Status, Step};
use odp_edge_b_migrate::script::Migrate;
use opendeskphone_hal::memnand::MemNand;
use opendeskphone_hal::{Mtd, MtdFlash, MtdPartition};
use opendeskphone_state::Model;
use sha2::{Digest, Sha256};

use crate::steps::{Args, Failure, migrate};
use crate::system::{Installer, System};
use crate::window::Window;
use crate::{Cli, stock};

/// A layout of the stock shape: block 0 first, the manufacturing data
/// where Open Desk Phone's `factory` lies, and swap reaching from before
/// `bootenv` to the end of flash.
const MTDPARTS: &str = "mtdparts=nand:2m(u-boot),1m(env),1m(devtree),1m(rootfs),\
                        24m@0x6800000(swap)";
const PARTS: [(&str, u32); 5] = [
    ("u-boot", 16),
    ("env", 8),
    ("devtree", 8),
    ("rootfs", 8),
    ("swap", 192),
];
const SWAP: &str = "/dev/mtdblock4";
const SWAP_KIB: u64 = 5 * 1024;
const BOOTCMD: &str = "run chk_parts; run linux_boot";

fn sha256(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

struct Phone {
    nand: MemNand,
    files: HashMap<String, Vec<u8>>,
    env: Vec<(String, String)>,
    bootrom: Vec<u8>,
    free: u64,
    /// The size of the active swap on [`SWAP`], in KiB.
    swap: Option<u64>,
    mkswap: Option<u64>,
    /// `mkswap` makes a swap of the whole partition, whatever size it is
    /// given.
    mkswap_ignores_size: bool,
    /// Programs that fail, with their first argument.
    failing: Vec<(&'static str, &'static str)>,
    commands: Vec<String>,
    rebooted: bool,
}

impl Phone {
    fn new() -> Phone {
        let nand = MemNand::with_layout(PAGE, BLOCK, &PARTS, Vec::new());
        let pre: Vec<u8> = (0..0x1e80).map(|i| (i * 7) as u8).collect();
        nand.load("u-boot", &mtd0::sample::block0(&pre));
        let mut mfd = vec![0xff; 0x100];
        mfd[0x64..0x74].fill(0);
        mfd[0x64..0x67].copy_from_slice(b"MJ1");
        nand.load("devtree", &mfd);
        let files = [
            (
                "/proc/cmdline",
                format!("console=ttyS0 root=ubi0:rootfs Model=MJ1 {MTDPARTS}"),
            ),
            (
                "/proc/mounts",
                "ubi0:rootfs / ubifs rw 0 0\nproc /proc proc rw 0 0\n".into(),
            ),
            ("/sys/class/ubi/ubi0/mtd_num", "3\n".into()),
            ("/lib/firmware/vendor-dsp", "dsp".into()),
        ];
        Phone {
            nand,
            files: files
                .into_iter()
                .map(|(k, v)| (k.into(), v.into_bytes()))
                .collect(),
            env: [
                ("bootcmd", BOOTCMD),
                ("chk_parts", "mtdparts default"),
                ("linux_boot", "bootm"),
            ]
            .into_iter()
            .map(|(k, v)| (k.into(), v.into()))
            .collect(),
            bootrom: (0..0x1_2000).map(|i| (i % 253) as u8).collect(),
            free: 1 << 20,
            swap: Some(24 * 1024),
            mkswap: None,
            mkswap_ignores_size: false,
            failing: Vec::new(),
            commands: Vec::new(),
            rebooted: false,
        }
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.env
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
}

impl System for Phone {
    fn mtd(&mut self) -> &mut dyn Mtd {
        &mut self.nand
    }

    fn read(&mut self, path: &str) -> io::Result<Vec<u8>> {
        if path == "/proc/swaps" {
            let mut text = "Filename Type Size Used Priority\n".to_owned();
            if let Some(kib) = self.swap {
                text += &format!("{SWAP} partition {kib} 0 -1\n");
            }
            return Ok(text.into_bytes());
        }
        self.files
            .get(path)
            .cloned()
            .ok_or_else(|| io::ErrorKind::NotFound.into())
    }

    fn write(&mut self, path: &str, data: &[u8]) -> io::Result<()> {
        self.files.insert(path.into(), data.to_vec());
        Ok(())
    }

    fn files(&mut self, dir: &str) -> io::Result<Vec<String>> {
        let prefix = format!("{dir}/");
        Ok(self
            .files
            .keys()
            .filter_map(|k| k.strip_prefix(&prefix).map(str::to_owned))
            .collect())
    }

    fn free(&mut self, _dir: &str) -> io::Result<u64> {
        Ok(self.free)
    }

    fn bootrom(&mut self) -> io::Result<Vec<u8>> {
        Ok(self.bootrom.clone())
    }

    fn oob(&mut self, index: u32) -> io::Result<(u64, Box<dyn Read + '_>)> {
        match index {
            0 => Ok((
                u64::from(16 * BLOCK / PAGE * 64),
                Box::new(io::repeat(0xff).take(u64::from(16 * BLOCK / PAGE * 64))),
            )),
            _ => Err(io::Error::other("raw mode refused")),
        }
    }

    fn run(&mut self, program: &str, args: &[&str]) -> io::Result<String> {
        self.commands
            .push(format!("{program} {}", args.join(" ")).trim_end().into());
        let first = args.first().copied().unwrap_or_default();
        if self.failing.contains(&(program, first)) {
            return Err(io::Error::other(format!("{program} failed")));
        }
        match (program, args) {
            ("fw_printenv", []) => Ok(self.env.iter().map(|(k, v)| format!("{k}={v}\n")).collect()),
            ("fw_printenv", [name]) => {
                Ok(format!("{name}={}\n", self.get(name).unwrap_or_default()))
            }
            ("fw_setenv", [name, value]) => {
                self.env.retain(|(n, _)| n != name);
                self.env.push(((*name).into(), (*value).into()));
                Ok(String::new())
            }
            ("swapoff", [SWAP]) => {
                self.swap = None;
                Ok(String::new())
            }
            ("mkswap", [SWAP, kib]) => {
                self.mkswap = Some(match self.mkswap_ignores_size {
                    true => 24 * 1024,
                    false => kib.parse().unwrap(),
                });
                Ok(String::new())
            }
            ("swapon", [SWAP]) => {
                self.swap = self.mkswap;
                Ok(String::new())
            }
            ("sync", []) => Ok(String::new()),
            _ => panic!("unexpected {program} {args:?}"),
        }
    }

    fn reboot(&mut self) -> io::Result<()> {
        self.rebooted = true;
        Ok(())
    }
}

#[derive(Default)]
struct Visit {
    files: HashMap<&'static str, Vec<u8>>,
    backups: BTreeMap<String, Vec<u8>>,
    statuses: Vec<Status>,
    /// The step whose start the installer refuses.
    stop_at: Option<Step>,
    /// The installer answers a wrong SHA-256 for this backup.
    garble: Option<&'static str>,
}

impl Installer for Visit {
    fn fetch(&mut self, name: &str) -> Result<Vec<u8>, String> {
        self.files
            .get(name)
            .cloned()
            .ok_or_else(|| format!("{name}: 404"))
    }

    fn backup(&mut self, name: &str, len: u64, data: &mut dyn Read) -> Result<[u8; 32], String> {
        let mut stored = Vec::new();
        data.read_to_end(&mut stored).unwrap();
        assert_eq!(stored.len() as u64, len, "{name}");
        let mut sha = sha256(&stored);
        if self.garble == Some(name) {
            sha[0] ^= 1;
        }
        self.backups.insert(name.into(), stored);
        Ok(sha)
    }

    fn report(&mut self, status: &Status) -> Result<bool, String> {
        self.statuses.push(status.clone());
        Ok(!matches!(
            status,
            Status::Running { step, done: None, .. } if Some(*step) == self.stop_at
        ))
    }
}

/// A uImage of `kind`, loaded at `load`.
fn image(len: usize, kind: u8, load: u32) -> Vec<u8> {
    let data: Vec<u8> = (0..len).map(|i| (i % 249) as u8).collect();
    let h = Header {
        time: 0,
        size: len as u32,
        load,
        entry: load,
        data_crc: Crc::<u32>::new(&CRC_32_ISO_HDLC).checksum(&data),
        os: uimage::OS_LINUX,
        arch: uimage::ARCH_ARM,
        kind,
        comp: uimage::COMP_NONE,
        name: [0; uimage::NAME_LEN],
    };
    let mut image = h.to_bytes().to_vec();
    image.extend_from_slice(&data);
    image
}

struct Bench {
    phone: Phone,
    visit: Visit,
    args: Args,
}

impl Bench {
    fn new() -> Bench {
        let phone = Phone::new();
        let loader: Vec<u8> = (0..0x5123).map(|i| (i % 241) as u8).collect();
        let recovery = image(3 << 20, uimage::TYPE_KERNEL, 0xcc00_0040);
        let args = Args {
            model: Model::B10,
            loader_sha256: sha256(&loader),
            recovery_sha256: sha256(&recovery),
            force: false,
        };
        let visit = Visit {
            files: [(LOADER, loader), (RECOVERY_IMAGE, recovery)].into(),
            ..Visit::default()
        };
        Bench { phone, visit, args }
    }

    fn run(&mut self) -> Result<(), Failure> {
        migrate(&mut self.phone, &mut self.visit, &self.args)
    }

    fn steps_started(&self) -> Vec<Step> {
        self.visit
            .statuses
            .iter()
            .filter_map(|s| match s {
                Status::Running {
                    step, done: None, ..
                } => Some(*step),
                _ => None,
            })
            .collect()
    }

    /// Runs the migration, which must fail in `step` without a change
    /// to the flash or stock's swap; answers why.
    fn refused(&mut self, step: Step) -> String {
        let before = self.phone.nand.snapshot();
        let failure = self.run().unwrap_err();
        assert_eq!(failure.step, step, "{}", failure.why);
        assert!(failure.why.ends_with("flash unchanged"), "{}", failure.why);
        assert!(self.phone.nand.snapshot() == before);
        assert_eq!(self.phone.swap, Some(24 * 1024));
        assert!(!self.phone.rebooted);
        assert_eq!(
            self.visit.statuses.last(),
            Some(&Status::Failed {
                step,
                why: failure.why.clone()
            })
        );
        failure.why
    }
}

fn window(phone: &mut Phone, part: &odp_edge_b_boot::layout::Partition) -> Window {
    let swap = stock::Part {
        name: "swap".into(),
        index: 4,
        offset: 0x680_0000,
        size: 24 << 20,
    };
    Window::open(&mut phone.nand, &swap, part).unwrap()
}

#[test]
fn migrates_a_phone() {
    let mut b = Bench::new();
    let stock = b.phone.nand.contents("u-boot");
    b.run().unwrap();

    assert_eq!(b.steps_started(), Step::ALL);
    assert_eq!(b.visit.statuses.last(), Some(&Status::Armed));
    assert!(b.phone.rebooted);

    let backups: Vec<&str> = b.visit.backups.keys().map(String::as_str).collect();
    assert_eq!(
        backups,
        [
            "bootrom.bin",
            "cmdline",
            "firmware/vendor-dsp",
            "fw_printenv",
            "manifest",
            "mtd0-u-boot.bin",
            "mtd0-u-boot.oob",
            "mtd1-env.bin",
            "mtd2-devtree.bin",
            "mtd3-rootfs.bin",
        ]
    );
    assert!(b.visit.backups["mtd0-u-boot.bin"] == stock);
    let manifest = String::from_utf8(b.visit.backups["manifest"].clone()).unwrap();
    assert!(
        manifest.starts_with("model B10\npreloader-sha256 "),
        "{manifest}"
    );
    assert!(
        manifest.contains("no-oob mtd1-env raw mode refused"),
        "{manifest}"
    );

    assert_eq!(
        b.phone.commands[1..4],
        [
            format!("swapoff {SWAP}"),
            format!("mkswap {SWAP} {SWAP_KIB}"),
            format!("swapon {SWAP}"),
        ]
    );

    let recovery = b.visit.files[RECOVERY_IMAGE].clone();
    let mut part = window(&mut b.phone, &RECOVERY);
    let mut back = vec![0; recovery.len()];
    opendeskphone_hal::read_skip_bad(&mut part, 0, &mut back).unwrap();
    assert!(back == recovery);

    let mut part = window(&mut b.phone, &BOOTENV);
    let env = store::load(&mut MtdFlash(&mut part)).env.unwrap();
    let decision = policy::decide(Some(&env), |_| true);
    assert_eq!(decision.target, odp_edge_b_boot::Target::Recovery);
    assert!(policy::version(&env, odp_edge_b_boot::Slot::A).is_none());
    assert!(policy::version(&env, odp_edge_b_boot::Slot::B).is_none());
    for copy in 0..2 {
        let block = copy * store::RANGE * u64::from(BLOCK);
        let mut page = [0; odp_edge_b_boot::env::COPY_LEN];
        part.read(block, &mut page).unwrap();
        assert_eq!(
            odp_edge_b_boot::Env::decode(&page).map(|(e, _)| e),
            Some(env.clone())
        );
    }

    let block = &stock[..BLOCK as usize];
    let odp = &b.phone.files["/boot/odp-mtd0.bin"];
    assert!(b.phone.files["/boot/stock-mtd0.bin"] == block);
    let (_, loader) = mtd0::check(odp).unwrap();
    assert_eq!(loader, &b.visit.files[LOADER][..]);

    let vars = flip::variables(odp, block).unwrap();
    let sets: Vec<&String> = b
        .phone
        .commands
        .iter()
        .filter(|c| c.starts_with("fw_setenv"))
        .collect();
    assert_eq!(sets.len(), vars.len());
    assert!(sets.last().unwrap().starts_with("fw_setenv bootcmd "));
    for (name, value) in &vars {
        assert_eq!(b.phone.get(name), Some(value.as_str()));
    }
    // Block 0 itself is stock U-Boot's to write.
    assert!(b.phone.nand.contents("u-boot") == stock);
}

#[test]
fn refuses_before_any_change() {
    type Spoil = fn(&mut Bench);
    let cases: [(&str, Spoil); 11] = [
        ("not the B20 the installer expected", |b| {
            b.args.model = Model::B20
        }),
        ("holds \"XX\\x00", |b| {
            let mut mfd = vec![0; 0x74];
            mfd[0x64..0x66].copy_from_slice(b"XX");
            b.phone.nand.load("devtree", &mfd);
        }),
        ("Model=MJ1P", |b| {
            let cmdline = format!("Model=MJ1P {MTDPARTS}");
            b.phone.files.insert("/proc/cmdline".into(), cmdline.into());
        }),
        ("edge-b-boot0 arrived", |b| b.args.loader_sha256[0] ^= 1),
        ("the recovery system arrived", |b| {
            b.args.recovery_sha256[0] ^= 1
        }),
        ("block 0 is marked bad", |b| {
            b.phone.nand.set_bad("u-boot", 0)
        }),
        ("block 0: the boot header's CRC", |b| {
            b.phone.nand.flip_bit("u-boot", 0x20)
        }),
        ("has no linux_boot", |b| {
            b.phone.env.retain(|(n, _)| n != "linux_boot")
        }),
        ("/boot is not on", |b| {
            let mounts = "ubi0:rootfs / ubifs rw 0 0\ntmpfs /boot tmpfs rw 0 0\n";
            b.phone.files.insert("/proc/mounts".into(), mounts.into());
        }),
        ("bytes free", |b| b.phone.free = 1000),
        ("the swap partition", |b| {
            let cmdline = "Model=MJ1 mtdparts=nand:2m(u-boot),1m(env),1m(devtree),1m(rootfs),\
                           24m@0x6000000(swap)";
            b.phone.files.insert("/proc/cmdline".into(), cmdline.into());
        }),
    ];
    for (why, spoil) in cases {
        let mut b = Bench::new();
        spoil(&mut b);
        let got = b.refused(Step::Check);
        assert!(got.contains(why), "{why:?} not in {got:?}");
        assert!(
            b.phone
                .commands
                .iter()
                .all(|c| c.starts_with("fw_printenv"))
        );
    }
}

#[test]
fn force_goes_past_the_model_checks() {
    type Spoil = fn(&mut Bench);
    let cases: [Spoil; 3] = [
        |b| b.args.model = Model::B20,
        |b| {
            let mut mfd = vec![0; 0x74];
            mfd[0x64..0x66].copy_from_slice(b"XX");
            b.phone.nand.load("devtree", &mfd);
        },
        |b| {
            let cmdline = format!("Model=MJ1P {MTDPARTS}");
            b.phone.files.insert("/proc/cmdline".into(), cmdline.into());
        },
    ];
    for spoil in cases {
        let mut b = Bench::new();
        spoil(&mut b);
        b.args.force = true;
        b.run().unwrap();
        assert_eq!(b.steps_started(), Step::ALL);
    }
}

#[test]
fn refuses_a_recovery_image_that_is_no_kernel() {
    let mut b = Bench::new();
    let image = image(4096, uimage::TYPE_STANDALONE, 0xcd00_0040);
    b.args.recovery_sha256 = sha256(&image);
    b.visit.files.insert(RECOVERY_IMAGE, image);
    let why = b.refused(Step::Check);
    assert!(why.contains("not a kernel image"), "{why}");
}

#[test]
fn refuses_a_backup_the_installer_did_not_store_whole() {
    let mut b = Bench::new();
    b.visit.garble = Some("mtd3-rootfs.bin");
    let why = b.refused(Step::Backup);
    assert!(
        why.contains("mtd3-rootfs.bin: the installer stored"),
        "{why}"
    );
}

#[test]
fn stops_where_the_installer_says() {
    let mut b = Bench::new();
    b.visit.stop_at = Some(Step::Swap);
    let why = b.refused(Step::Swap);
    assert!(why.contains("the installer stopped"), "{why}");
    assert_eq!(b.steps_started(), [Step::Check, Step::Backup, Step::Swap]);
}

#[test]
fn restarts_when_swap_keeps_its_old_size() {
    let mut b = Bench::new();
    b.phone.mkswap_ignores_size = true;
    let failure = b.run().unwrap_err();
    assert_eq!(failure.step, Step::Swap);
    assert!(failure.reboot);
    assert!(failure.why.contains("more than 5120"), "{}", failure.why);
    assert_eq!(b.phone.swap, None);
    assert!(b.phone.rebooted);
    assert_eq!(b.steps_started().last(), Some(&Step::Swap));
}

#[test]
fn marks_failing_blocks_bad_and_refuses_a_partition_without_room() {
    let mut b = Bench::new();
    let first = ((KERNEL_A.offset - 0x680_0000) / BLOCK) as usize;
    b.phone.nand.fail_erases("swap", first);
    b.run().unwrap();
    assert!(b.phone.nand.is_bad("swap", first));

    let mut b = Bench::new();
    for i in 0..5 {
        b.phone.nand.set_bad("swap", first + i);
    }
    let failure = b.run().unwrap_err();
    assert_eq!(failure.step, Step::Test);
    assert!(failure.why.contains("kernel_a has"), "{}", failure.why);
    assert!(!b.phone.commands.iter().any(|c| c.starts_with("fw_setenv")));
}

#[test]
fn puts_stock_bootcmd_back_when_arming_fails() {
    let mut b = Bench::new();
    b.phone.failing.push(("fw_setenv", "bootcmd"));
    let failure = b.run().unwrap_err();
    assert_eq!(failure.step, Step::Arm);
    // The failing program fails each time: putting bootcmd back fails too.
    assert!(
        failure.why.contains("putting stock's bootcmd back failed"),
        "{}",
        failure.why
    );
    assert_eq!(b.phone.get("bootcmd"), Some(BOOTCMD));
    assert!(!b.phone.rebooted);

    let mut b = Bench::new();
    b.phone.failing.push(("fw_setenv", "odp_write"));
    let failure = b.run().unwrap_err();
    assert!(failure.why.contains("without bootcmd"), "{}", failure.why);
    assert_eq!(b.phone.get("bootcmd"), Some(BOOTCMD));
}

#[test]
fn the_script_gives_arguments_the_program_takes() {
    let migrate = Migrate {
        installer: "http://192.0.2.1:8080/abc/".into(),
        model: "B20".into(),
        loader_sha256: [1; 32],
        recovery_sha256: [2; 32],
        force: true,
    };
    let cli =
        Cli::try_parse_from(std::iter::once("odp-edge-b-migrate".into()).chain(migrate.args()))
            .unwrap();
    assert_eq!(cli.installer, migrate.installer);
    assert_eq!(cli.model, Model::B20);
    assert_eq!(cli.loader_sha256, [1; 32]);
    assert_eq!(cli.recovery_sha256, [2; 32]);
    assert!(cli.force);
    assert!(
        Cli::try_parse_from(["odp-edge-b-migrate", "--installer", "x", "--model", "D60"]).is_err()
    );
}
