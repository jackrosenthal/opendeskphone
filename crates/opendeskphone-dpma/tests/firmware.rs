//! Provisioned firmware end to end: the decision by image checksum, a
//! fake HTTP server, and the real updater on the HAL's simulated flash.  After every scenario the flash must still boot.
#![cfg(feature = "update")]

mod common;
#[cfg(feature = "https")]
#[path = "common/https.rs"]
mod https;

use common::{FakeNet, MemSink, Served};
use dpma_proto::config::Firmware;
use eff::EffHeader;
use eff::ctrl::{CtrlRecord, Side};
use opendeskphone_dpma::fetch::Connect;
use opendeskphone_dpma::firmware::{
    Attempt, FirmwareInstaller, ImageChecksum, Outcome, Policy, Runner,
};
use opendeskphone_dpma::install::{MtdInstaller, checksum_of};
use opendeskphone_hal::Hal;
use opendeskphone_state::{Bank, Command, Domain, Model, Store};
use opendeskphone_update::{boot2, ctrl};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const BLOCK: usize = 128 * 1024;
const CMDLINE_A: &str = "console=ttyAMA0,115200n8 root=/dev/mtdblock6 rootfstype=jffs2 ro";
const CMDLINE_B: &str = "console=ttyAMA0,115200n8 root=/dev/mtdblock7 rootfstype=jffs2 ro";

fn prng(seed: u32, len: usize) -> Vec<u8> {
    let mut x = seed | 1;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            (x >> 8) as u8
        })
        .collect()
}

fn kernel(seed: u32) -> Vec<u8> {
    let len = 300_000;
    let mut k = prng(seed, len);
    k[0x24..0x28].copy_from_slice(&boot2::ZIMAGE_MAGIC.to_le_bytes());
    k[0x28..0x2c].copy_from_slice(&0x0200_0000u32.to_le_bytes());
    k[0x2c..0x30].copy_from_slice(&(0x0200_0000u32 + len as u32).to_le_bytes());
    k
}

/// An EFF for `model` labeled `version`, with contents chosen by `seed`.
fn image(model: &str, version: &str, seed: u32) -> (Vec<u8>, ImageChecksum) {
    let (k, r) = (kernel(seed), prng(seed + 100, 2 * BLOCK + 17));
    let ota = eff::ota::pack(&k, &r, "now", &format!("{version}_{model}_firmware.bin")).unwrap();
    let sum = checksum_of(&eff::ota::Ota::parse(&ota).unwrap().header.app);
    (
        eff::envelope::pack(&EffHeader::new(model, version).unwrap(), &ota, [7; 8]).unwrap(),
        sum,
    )
}

struct Rig {
    store: Store,
    sim: opendeskphone_hal::sim::SimHandle,
    mtd: Arc<Mutex<Box<dyn opendeskphone_hal::Mtd>>>,
    net: FakeNet,
    /// Holds the attempt record.
    sink: MemSink,
    running: ImageChecksum,
    /// The EFF of the image in the running bank.
    running_eff: Vec<u8>,
    dir: std::path::PathBuf,
    reboots: Arc<Mutex<Vec<String>>>,
}

impl Rig {
    /// A D60 running image "3_0_0" (seed 1) from bank A; bank B empty.
    fn new() -> Rig {
        let model = Model::D60;
        let mut hal = Hal::sim(model);
        let sim = hal.sim.clone().expect("sim handle");
        let (k, r) = (kernel(1), prng(101, 2 * BLOCK + 17));
        let (running_eff, running) = image("D60", "3_0_0", 1);
        let ota = eff::ota::pack(&k, &r, "now", "3_0_0_D60_firmware.bin").unwrap();
        sim.mtd_load("k0", &k).unwrap();
        sim.mtd_load("root0", &r).unwrap();
        let rec = CtrlRecord {
            active: 0,
            sides: [
                Side::from_header(&eff::ota::Ota::parse(&ota).unwrap().header.app),
                Side::INVALID,
            ],
        };
        let repl = opendeskphone_update::replication_for(model.family());
        ctrl::write(hal.mtd.open("ctrl").unwrap().as_mut(), &rec, repl).unwrap();
        let store = Store::new(model);
        let reboots = catch_reboots(&store);
        let dir = std::env::temp_dir().join(format!(
            "opendeskphone-dpma-fw-{}-{:p}",
            std::process::id(),
            &sim
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Rig {
            store,
            sim,
            mtd: Arc::new(Mutex::new(hal.mtd)),
            net: FakeNet::default(),
            sink: MemSink::default(),
            running,
            running_eff,
            dir,
            reboots,
        }
    }

    fn serve(&self, url: &str, what: Served) {
        self.net.serve(url, what);
    }

    fn installer(&self, cmdline: &str) -> MtdInstaller {
        MtdInstaller::new(
            self.mtd.clone(),
            Model::D60,
            cmdline.to_string(),
            self.dir.clone(),
            self.store.clone(),
            || {},
        )
    }

    /// A check with the phone booted from `cmdline`, downloading from `net`.
    async fn run_on<C: Connect>(&self, net: &C, cmdline: &str, firmwares: &[Firmware]) -> Outcome {
        let mut policy = Policy::new("D60", "3_0_0", "00:0f:d3:aa:bb:cc");
        policy.reboot_delay = Duration::ZERO;
        policy.call_poll = Duration::from_millis(10);
        policy.busy_retry = Duration::from_millis(10);
        Runner {
            store: &self.store,
            policy,
            net,
            installer: &self.installer(cmdline),
            sink: &self.sink,
        }
        .run(firmwares)
        .await
    }

    async fn run(&self, firmwares: &[Firmware]) -> Outcome {
        self.run_on(&self.net, CMDLINE_A, firmwares).await
    }

    fn opens(&self) -> usize {
        self.net.requests().len()
    }

    fn attempt(&self) -> Option<(ImageChecksum, bool)> {
        Attempt::load(&self.sink).map(|a| (a.sum, a.installed))
    }

    /// The side boot2 would boot, and whether its kernel loads.
    fn boots(&self) -> (Bank, bool) {
        let mut mtd = self.mtd.lock().unwrap();
        let b = boot2::simulate(mtd.as_mut()).unwrap();
        (b.side, b.kernel.is_ok())
    }

    fn bank_b_untouched(&self) -> bool {
        self.sim
            .mtd_contents("k1")
            .unwrap()
            .iter()
            .all(|b| *b == 0xff)
            && self
                .sim
                .mtd_contents("root1")
                .unwrap()
                .iter()
                .all(|b| *b == 0xff)
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn firmware(model: &str, version: &str, url: &str, checksum: Option<&str>) -> Firmware {
    Firmware {
        model: Some(model.into()),
        version: Some(version.into()),
        url: Some(url.into()),
        checksum: checksum.map(Into::into),
        ..Default::default()
    }
}

fn config(version: &str, url: &str, checksum: Option<&str>) -> Vec<Firmware> {
    vec![
        firmware("D40", "1", "http://pbx/d40.eff", None),
        firmware("D60", version, url, checksum),
    ]
}

#[tokio::test(flavor = "current_thread")]
async fn same_image_under_another_version_label_is_kept() {
    let r = Rig::new();
    // The server calls it 9_9_9, but it is the image that is running.
    let (same, sum) = image("D60", "9_9_9", 1);
    assert_eq!(sum, r.running);
    r.serve("http://pbx/fw.eff", Served::Body(same));
    assert_eq!(
        r.run(&config("9_9_9", "http://pbx/fw.eff", None)).await,
        Outcome::Keep
    );
    assert_eq!(r.opens(), 1, "only the header fetch");
    assert!(r.bank_b_untouched());
    assert_eq!(r.boots(), (Bank::A, true));
    assert!(r.reboots.lock().unwrap().is_empty());
    // No entry for this model at all: nothing, not even a fetch.
    assert_eq!(
        r.run(&[firmware("D40", "1", "http://pbx/x", None)]).await,
        Outcome::Keep
    );
    assert_eq!(r.opens(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn different_image_under_the_same_version_label_is_installed() {
    let r = Rig::new();
    // Labeled 3_0_0 like the running image, but another build.
    let (other, sum) = image("D60", "3_0_0", 2);
    assert_ne!(sum, r.running);
    r.serve("http://pbx/00:0f:d3:aa:bb:cc/fw.eff", Served::Body(other));
    let outcome = r
        .run(&config("3_0_0", "http://pbx/%%MAC_ADDRESS%%/fw.eff", None))
        .await;
    assert_eq!(outcome, Outcome::Installed(sum));
    // Header fetch, then the download, with stock's User-Agent.
    let opens = r.net.requests();
    assert_eq!(opens.len(), 2);
    assert_eq!(
        opens[0],
        (
            "http://pbx/00:0f:d3:aa:bb:cc/fw.eff".to_string(),
            "Digium-D60/3_0_0".to_string()
        )
    );
    assert_eq!(
        r.boots(),
        (Bank::B, true),
        "the new image is selected and loadable"
    );
    for _ in 0..100 {
        if !r.reboots.lock().unwrap().is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        r.reboots.lock().unwrap().len(),
        1,
        "the reboot was requested"
    );
    assert_eq!(r.attempt(), Some((sum, true)));
    assert!(
        opendeskphone_update::trial::load(&r.dir).is_some(),
        "the trial boot is armed"
    );

    // The phone comes up from bank B: provisioned and running agree, and
    // the guard forgets the attempt.
    assert_eq!(
        r.run_on(
            &r.net,
            CMDLINE_B,
            &config("3_0_0", "http://pbx/%%MAC_ADDRESS%%/fw.eff", None)
        )
        .await,
        Outcome::Keep
    );
    assert!(r.attempt().is_none());
}

#[tokio::test(flavor = "current_thread")]
async fn stock_image_is_installed_when_provisioned() {
    let r = Rig::new();
    let (stock, sum) = image("D60", "2_9_28", 3);
    r.serve("http://pbx/2_9_28_D60_firmware.eff", Served::Body(stock));
    assert_eq!(
        r.run(&config(
            "2_9_28",
            "http://pbx/2_9_28_D60_firmware.eff",
            None
        ))
        .await,
        Outcome::Installed(sum)
    );
    assert_eq!(r.boots(), (Bank::B, true));
    assert!(
        r.store
            .get::<opendeskphone_state::Update>()
            .incoming_is_stock
    );
}

#[tokio::test(flavor = "current_thread")]
async fn checksum_attribute_avoids_the_fetch_but_is_not_trusted_to_flash() {
    let r = Rig::new();
    // Equal to the running image: nothing is fetched.
    let same = r.running.to_string();
    assert_eq!(
        r.run(&config("7", "http://pbx/fw.eff", Some(&same))).await,
        Outcome::Keep
    );
    assert_eq!(r.opens(), 0);
    // A stale attribute says "different", but the image at the URL is the
    // running one: the image decides, and nothing is flashed.
    r.serve("http://pbx/fw.eff", Served::Body(r.running_eff.clone()));
    assert_eq!(
        r.run(&config(
            "7",
            "http://pbx/fw.eff",
            Some("00000001-2-00000003-4")
        ))
        .await,
        Outcome::Keep
    );
    assert_eq!(r.opens(), 1);
    assert!(r.bank_b_untouched());
}

#[tokio::test(flavor = "current_thread")]
async fn unreachable_url_means_no_update_and_fallback_urls_are_tried() {
    let r = Rig::new();
    r.serve("http://pbx/fw.eff", Served::Unreachable);
    let outcome = r.run(&config("4", "http://pbx/fw.eff", None)).await;
    assert!(matches!(outcome, Outcome::Unknown(_)), "{outcome:?}");
    assert!(r.bank_b_untouched());
    assert!(
        r.attempt().is_none(),
        "an unreachable server is not held against the image"
    );
    // Something that is not firmware at the URL: also unknown.
    r.serve(
        "http://pbx/fw.eff",
        Served::Body(b"<html>404</html>".repeat(100)),
    );
    assert!(matches!(
        r.run(&config("4", "http://pbx/fw.eff", None)).await,
        Outcome::Unknown(_)
    ));
    // A busy server (503) is retried, then given up on for this check.
    r.serve("http://pbx/fw.eff", Served::Status(503));
    let before = r.opens();
    assert!(matches!(
        r.run(&config("4", "http://pbx/fw.eff", None)).await,
        Outcome::Unknown(_)
    ));
    assert_eq!(r.opens() - before, 5, "one try and four retries");
    assert_eq!(r.boots(), (Bank::A, true));

    // With a public fallback that works, the update comes from there.
    let (other, sum) = image("D60", "4", 4);
    r.serve("http://dl/fw.eff", Served::Body(other));
    let cfg = [
        firmware("D60", "4", "http://pbx/fw.eff", None),
        Firmware {
            public: Some(true),
            ..firmware("D60", "4", "http://dl/fw.eff", None)
        },
    ];
    assert_eq!(r.run(&cfg).await, Outcome::Installed(sum));
    assert_eq!(r.boots(), (Bank::B, true));
}

#[tokio::test(flavor = "current_thread")]
async fn wrong_model_is_refused_before_anything_is_written() {
    let r = Rig::new();
    let (d40, sum) = image("D40", "5", 5);
    r.serve("http://pbx/fw.eff", Served::Body(d40));
    let outcome = r.run(&config("5", "http://pbx/fw.eff", None)).await;
    assert!(
        matches!(&outcome, Outcome::GaveUp(why) if why.contains("D40")),
        "{outcome:?}"
    );
    assert!(r.bank_b_untouched());
    assert_eq!(r.boots(), (Bank::A, true));
    assert_eq!(r.opens(), 1, "refused from the header alone");
    assert_eq!(r.attempt(), Some((sum, false)));
    // And it is not looked at twice.
    assert!(matches!(
        r.run(&config("5", "http://pbx/fw.eff", None)).await,
        Outcome::GaveUp(_)
    ));
    assert!(r.reboots.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "current_thread")]
async fn corrupt_image_leaves_the_phone_bootable_and_is_not_retried() {
    let r = Rig::new();
    let (mut bad, sum) = image("D60", "6", 6);
    // Damage the root filesystem part; the headers still parse.
    let at = bad.len() - BLOCK;
    bad[at] ^= 0x55;
    r.serve("http://pbx/fw.eff", Served::Body(bad));
    let outcome = r.run(&config("6", "http://pbx/fw.eff", None)).await;
    assert!(matches!(outcome, Outcome::GaveUp(_)), "{outcome:?}");
    assert_eq!(r.boots(), (Bank::A, true), "the running bank still boots");
    assert!(r.reboots.lock().unwrap().is_empty());
    assert!(matches!(
        r.store.get::<opendeskphone_state::Update>().phase,
        opendeskphone_state::UpdatePhase::Failed(_)
    ));
    assert_eq!(r.attempt(), Some((sum, false)));
    // The same image again: only the header is fetched, nothing written.
    let (opens, erases) = (r.opens(), r.sim.mtd_erase_count("root1", 0));
    assert!(matches!(
        r.run(&config("6", "http://pbx/fw.eff", None)).await,
        Outcome::GaveUp(_)
    ));
    assert_eq!(r.opens() - opens, 1);
    assert_eq!(r.sim.mtd_erase_count("root1", 0), erases);
    // A different image under the same label is a new image: installed.
    let (good, good_sum) = image("D60", "6", 17);
    r.serve("http://pbx/fw.eff", Served::Body(good));
    assert_eq!(
        r.run(&config("6", "http://pbx/fw.eff", None)).await,
        Outcome::Installed(good_sum)
    );
    assert_eq!(r.boots(), (Bank::B, true));
}

#[tokio::test(flavor = "current_thread")]
async fn broken_download_is_not_held_against_the_image() {
    let r = Rig::new();
    let (good, sum) = image("D60", "8", 8);
    r.serve(
        "http://pbx/fw.eff",
        Served::Broken(good.clone(), good.len() / 2),
    );
    let outcome = r.run(&config("8", "http://pbx/fw.eff", None)).await;
    assert!(matches!(outcome, Outcome::Failed(_)), "{outcome:?}");
    assert_eq!(r.boots(), (Bank::A, true));
    assert!(r.attempt().is_none());
    // The next check gets the whole image and installs it.
    r.serve("http://pbx/fw.eff", Served::Body(good));
    assert_eq!(
        r.run(&config("8", "http://pbx/fw.eff", None)).await,
        Outcome::Installed(sum)
    );
}

#[tokio::test(flavor = "current_thread")]
async fn rolled_back_image_is_not_installed_again() {
    let r = Rig::new();
    let (other, sum) = image("D60", "9", 9);
    r.serve("http://pbx/fw.eff", Served::Body(other));
    assert_eq!(
        r.run(&config("9", "http://pbx/fw.eff", None)).await,
        Outcome::Installed(sum)
    );
    // The reboot into the new image was requested.
    for _ in 0..100 {
        if !r.reboots.lock().unwrap().is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    // The trial boot fails and the phone is back on bank A.
    {
        let mut mtd = r.mtd.lock().unwrap();
        opendeskphone_update::select_bank(mtd.as_mut(), Model::D60, Bank::A).unwrap();
    }
    assert_eq!(r.boots(), (Bank::A, true));
    let (opens, erases) = (r.opens(), r.sim.mtd_erase_count("k1", 0));
    let outcome = r.run(&config("9", "http://pbx/fw.eff", None)).await;
    assert!(
        matches!(&outcome, Outcome::GaveUp(why) if why.contains("did not become the running image")),
        "{outcome:?}"
    );
    assert_eq!(r.opens() - opens, 1, "only the header fetch");
    assert_eq!(
        r.sim.mtd_erase_count("k1", 0),
        erases,
        "nothing was written again"
    );
    assert_eq!(r.reboots.lock().unwrap().len(), 1, "no second reboot");
    // Once the server provisions another image, updates resume.
    let (next, next_sum) = image("D60", "10", 10);
    r.serve("http://pbx/fw.eff", Served::Body(next));
    assert_eq!(
        r.run(&config("10", "http://pbx/fw.eff", None)).await,
        Outcome::Installed(next_sum)
    );
}

#[cfg(feature = "phone")]
#[tokio::test(flavor = "current_thread")]
async fn waits_for_calls_to_end() {
    use opendeskphone_state::{Call, CallId, Calls, Direction, Party};
    let r = Rig::new();
    let (other, sum) = image("D60", "11", 11);
    r.serve("http://pbx/fw.eff", Served::Body(other));
    let call = Call::new(
        CallId(1),
        opendeskphone_state::AccountId(0),
        Direction::Outgoing,
        Party::default(),
    );
    r.store.update::<Calls, _>(|c| c.calls.push(call));
    let cfg = config("11", "http://pbx/fw.eff", None);
    let run = r.run(&cfg);
    tokio::pin!(run);
    tokio::select! {
        outcome = &mut run => panic!("no update during a call: {outcome:?}"),
        _ = tokio::time::sleep(Duration::from_millis(300)) => {}
    }
    assert!(r.bank_b_untouched());
    assert_eq!(
        r.opens(),
        1,
        "the header was looked at, the download not started"
    );
    r.store.update::<Calls, _>(|c| c.calls.clear());
    assert_eq!(run.await, Outcome::Installed(sum));
    assert_eq!(r.boots(), (Bank::B, true));
}

#[tokio::test(flavor = "current_thread")]
async fn unknown_running_image_means_no_update() {
    let r = Rig::new();
    let (other, _) = image("D60", "12", 12);
    r.serve("http://pbx/fw.eff", Served::Body(other));
    // Booted from neither bank (RAM boot): the running image is unknown.
    let ram = "console=ttyAMA0 root=/dev/ram0";
    assert!(r.installer(ram).installed().await.is_err());
    assert!(matches!(
        r.run_on(&r.net, ram, &config("12", "http://pbx/fw.eff", None))
            .await,
        Outcome::Unknown(_)
    ));
    assert_eq!(r.opens(), 0);
    assert!(r.bank_b_untouched());
}

/// Catches the reboot requests posted to `store`.
fn catch_reboots(store: &Store) -> Arc<Mutex<Vec<String>>> {
    let reboots = Arc::new(Mutex::new(Vec::new()));
    let rx = store.handle(Domain::System);
    let seen = reboots.clone();
    std::thread::spawn(move || {
        while let Some(env) = rx.recv() {
            if let Command::Reboot { reason } = &env.command {
                seen.lock().unwrap().push(reason.clone());
            }
            env.done();
        }
    });
    reboots
}

mod edge_b {
    use super::*;
    use odp_edge_b_boot::image::uimage::{self, Header};
    use odp_edge_b_boot::mtd0::sample::{flipped, loader};
    use odp_edge_b_boot::{Env, Slot, SlotPartition, policy, scan, store};
    use opendeskphone_hal::{Mtd, MtdFlash};
    use opendeskphone_ota::proto::{self, Version};
    use opendeskphone_ota::{Input, Target};
    use opendeskphone_update::memnand::{self, MemNand};

    const GOOD_A: &str = "root=/dev/ubiblock0_0 odp.slot=a odp.boot=good odp.loader=3.3.0";
    const TRIAL_B: &str = "root=/dev/ubiblock0_1 odp.slot=b odp.boot=trial odp.loader=3.3.0";

    /// A kernel and a root file system, chosen by `seed`.
    fn images(seed: u32) -> (Vec<u8>, Vec<u8>) {
        let data = prng(seed, 3 * BLOCK + 100);
        let mut kernel = Header {
            time: 0,
            size: data.len() as u32,
            load: 0xcc00_0040,
            entry: 0xcc00_0040,
            data_crc: uimage::data_crc(&data),
            os: uimage::OS_LINUX,
            arch: uimage::ARCH_ARM,
            kind: uimage::TYPE_KERNEL,
            comp: uimage::COMP_NONE,
            name: [0; uimage::NAME_LEN],
        }
        .to_bytes()
        .to_vec();
        kernel.extend_from_slice(&data);
        (kernel, prng(seed + 100, 200_000))
    }

    /// The loader that the phone runs, and that each package carries: a
    /// test process cannot hold its memory for a loader write.
    fn edge_b_boot0() -> Vec<u8> {
        loader(70_001, 1)
    }

    fn package(models: &[&str], (kernel, rootfs): &(Vec<u8>, Vec<u8>)) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        let version = Version {
            major: 3,
            minor: 4,
            patch: 0,
            ..Default::default()
        };
        let slotted = |name: &str, volume: bool| -> Target {
            match volume {
                true => proto::Volume {
                    name: name.into(),
                    slotted: true,
                    ..Default::default()
                }
                .into(),
                false => proto::Partition {
                    name: name.into(),
                    slotted: true,
                    ..Default::default()
                }
                .into(),
            }
        };
        let loader = edge_b_boot0();
        let inputs = [
            Input {
                entry: "kernel.uimage",
                target: slotted("kernel", false),
                data: kernel,
            },
            Input {
                entry: "rootfs.squashfs",
                target: slotted("rootfs", true),
                data: rootfs,
            },
            Input {
                entry: "edge-b-boot0.bin",
                target: proto::Loader::default().into(),
                data: &loader,
            },
        ];
        opendeskphone_ota::write(&mut out, models, version, None, &inputs).unwrap();
        out.into_inner()
    }

    struct Phone {
        nand: MemNand,
        store: Store,
        net: FakeNet,
        sink: MemSink,
        dir: std::path::PathBuf,
        reboots: Arc<Mutex<Vec<String>>>,
    }

    impl Phone {
        /// A B10 after the flip, running slot A, confirmed, which holds
        /// `images(1)`.
        fn new() -> Phone {
            let mut nand = memnand::edge_b_full_ubi();
            let (kernel, rootfs) = images(1);
            nand.load(Slot::A.partition().name, &kernel);
            let mut vol = nand.ubi_volume("rootfs_a").unwrap();
            vol.start_update(rootfs.len() as u64).unwrap();
            vol.write(&rootfs).unwrap();
            let mut env = Env::new();
            env.set("odp_slot", b"a").unwrap();
            env.set("odp_a", b"3.3.0").unwrap();
            let mut part = nand.open("bootenv").unwrap();
            let mut flash = MtdFlash(part.as_mut());
            let mut loaded = store::load(&mut flash);
            store::save(&mut flash, &mut loaded, &env).unwrap();
            memnand::put_mtd0(&nand, &flipped(&[], &edge_b_boot0()).0);
            let store = Store::new(Model::B10);
            let reboots = catch_reboots(&store);
            let dir = std::env::temp_dir().join(format!(
                "opendeskphone-dpma-edge-b-{}-{:p}",
                std::process::id(),
                &reboots
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Phone {
                nand,
                store,
                net: FakeNet::default(),
                sink: MemSink::default(),
                dir,
                reboots,
            }
        }

        fn installer(&self, cmdline: &str) -> MtdInstaller {
            MtdInstaller::new(
                Arc::new(Mutex::new(Box::new(self.nand.clone()))),
                Model::B10,
                cmdline.into(),
                self.dir.clone(),
                self.store.clone(),
                || {},
            )
        }

        async fn run(&self, installer: &MtdInstaller, firmwares: &[Firmware]) -> Outcome {
            let mut policy = Policy::new("B10", "3_3_0", "00:04:f2:aa:bb:cc");
            policy.reboot_delay = Duration::ZERO;
            Runner {
                store: &self.store,
                policy,
                net: &self.net,
                installer,
                sink: &self.sink,
            }
            .run(firmwares)
            .await
        }

        fn env(&self) -> Env {
            let mut nand = self.nand.clone();
            let mut part = nand.open("bootenv").unwrap();
            store::load(&mut MtdFlash(part.as_mut())).env.unwrap()
        }

        fn mtd0(&self) -> scan::Snapshot {
            memnand::mtd0(&self.nand)
        }

        fn slot_b_untouched(&self) -> bool {
            policy::version(&self.env(), Slot::B).is_none()
                && self.nand.contents("kernel_b").iter().all(|b| *b == 0xff)
        }
    }

    impl Drop for Phone {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn config(url: &str) -> Vec<Firmware> {
        vec![
            firmware("D60", "1", "http://pbx/d60.eff", None),
            firmware("B10", "3.4.0", url, None),
        ]
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_package_is_installed_into_the_other_slot_and_then_runs() {
        let p = Phone::new();
        let images = images(2);
        let pkg = package(&["B10", "B20", "B30"], &images);
        p.net.serve("http://pbx/b10.zip", Served::Body(pkg.clone()));
        let installer = p.installer(GOOD_A);
        let mtd0 = p.mtd0();
        let info = installer.peek(&mut &pkg[..]).await.unwrap();
        assert_eq!((&info.model[..], &info.version[..]), ("B10", "3.4.0"));
        assert_eq!(
            p.run(&installer, &config("http://pbx/b10.zip")).await,
            Outcome::Installed(info.sum)
        );
        assert_eq!(
            p.net.requests()[0],
            ("http://pbx/b10.zip".into(), "Digium-B10/3_3_0".into())
        );
        let (kernel, rootfs) = images;
        assert_eq!(p.nand.contents("kernel_b")[..kernel.len()], kernel[..]);
        assert_eq!(p.nand.volume("rootfs_b"), Some(rootfs));
        let env = p.env();
        assert_eq!(policy::version(&env, Slot::B), Some(&b"3.4.0"[..]));
        assert!(policy::on_trial(&env));
        assert!(p.mtd0() == mtd0, "the package's loader is in use already");
        for _ in 0..100 {
            if !p.reboots.lock().unwrap().is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(p.reboots.lock().unwrap().len(), 1);

        // Slot B comes up: its image is the provisioned one, and the guard
        // forgets the attempt.
        let trial_b = p.installer(TRIAL_B);
        assert_eq!(trial_b.installed().await, Ok(vec![info.sum]));
        assert_eq!(
            p.run(&trial_b, &config("http://pbx/b10.zip")).await,
            Outcome::Keep
        );
        assert!(Attempt::load(&p.sink).is_none());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_package_of_the_running_image_is_kept_and_another_models_refused() {
        let p = Phone::new();
        let installer = p.installer(GOOD_A);
        p.net.serve(
            "http://pbx/b10.zip",
            Served::Body(package(&["B10"], &images(1))),
        );
        assert_eq!(
            p.run(&installer, &config("http://pbx/b10.zip")).await,
            Outcome::Keep
        );
        assert_eq!(p.net.requests().len(), 1, "only the manifest's fetch");

        p.net.serve(
            "http://pbx/b10.zip",
            Served::Body(package(&["B20"], &images(3))),
        );
        let outcome = p.run(&installer, &config("http://pbx/b10.zip")).await;
        assert!(
            matches!(&outcome, Outcome::GaveUp(why) if why.contains("B20")),
            "{outcome:?}"
        );
        assert!(p.slot_b_untouched());
        assert!(p.reboots.lock().unwrap().is_empty());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_stock_file_is_staged_for_the_return_to_stock() {
        let p = Phone::new();
        let file = memnand::stock_file();
        p.net
            .serve("http://pbx/b10.bin", Served::Body(file.clone()));
        let installer = p.installer(GOOD_A);
        let info = installer.peek(&mut &file[..]).await.unwrap();
        assert_eq!(
            (&info.model[..], &info.version[..]),
            ("B10", "1.1.0 (Build: 6823)")
        );
        assert_eq!(
            p.run(&installer, &config("http://pbx/b10.bin")).await,
            Outcome::Installed(info.sum)
        );
        assert_eq!(p.nand.volume("rootfs_b"), Some(file.clone()));
        let env = p.env();
        let staged = std::str::from_utf8(env.get("odp_stock").unwrap()).unwrap();
        assert!(
            staged.starts_with(&format!("b {} ", file.len())),
            "{staged}"
        );
        assert_eq!(env.get("odp_recovery"), Some(&b"1"[..]));
        for _ in 0..100 {
            if !p.reboots.lock().unwrap().is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(p.reboots.lock().unwrap().len(), 1);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn the_running_image_is_unknown_outside_a_slot() {
        let p = Phone::new();
        let recovery = p.installer("odp.boot=recovery odp.loader=3.3.0");
        assert!(recovery.installed().await.is_err());
        assert!(p.installer("console=ttyS0").installed().await.is_err());
    }
}

/// The real download client, with every name resolving to the local server
/// and a trust policy the test changes.
#[cfg(feature = "https")]
fn https_net(
    trust: &Arc<Mutex<opendeskphone_dpma::fetch::Trust>>,
) -> opendeskphone_dpma::fetch::TokioNet {
    let trust = trust.clone();
    opendeskphone_dpma::fetch::TokioNet::with_lookup(Box::new(|_, port| {
        Ok(([127, 0, 0, 1], port).into())
    }))
    .with_trust(Box::new(move || trust.lock().unwrap().clone()))
}

#[cfg(feature = "https")]
#[tokio::test(flavor = "current_thread")]
async fn https_server_with_an_unknown_issuer_is_refused_and_nothing_is_written() {
    use opendeskphone_dpma::fetch::Trust;
    const CA: &[u8] = include_bytes!("../../opendeskphone-sip/tests/data/test-ca.pem");
    const OTHER_CA: &[u8] = include_bytes!("../../opendeskphone-sip/tests/data/wild-ca.pem");
    let (other, sum) = image("D60", "4", 4);
    let port = https::https_server(other);
    let cfg = config("4", &format!("https://pbx.test:{port}/fw.eff"), None);

    // The phone trusts other authorities than the server's: no download,
    // no write, a reason that names the certificate, and nothing held
    // against the image.
    let r = Rig::new();
    let trust = Arc::new(Mutex::new(Trust::Roots(OTHER_CA.to_vec())));
    let net = https_net(&trust);
    let outcome = r.run_on(&net, CMDLINE_A, &cfg).await;
    let Outcome::Unknown(why) = &outcome else {
        panic!("{outcome:?}")
    };
    assert!(
        why.contains("TLS handshake with pbx.test failed") && why.contains("UnknownIssuer"),
        "{why}"
    );
    assert!(r.bank_b_untouched());
    assert!(r.attempt().is_none());
    assert_eq!(r.boots(), (Bank::A, true));
    assert!(r.reboots.lock().unwrap().is_empty());

    // With the server's authority among the roots, the image is installed.
    *trust.lock().unwrap() = Trust::Roots([OTHER_CA, CA].concat());
    assert_eq!(
        r.run_on(&net, CMDLINE_A, &cfg).await,
        Outcome::Installed(sum)
    );
    assert_eq!(r.boots(), (Bank::B, true));

    // `allow_insecure_ssl`: the same server without its authority.
    let r = Rig::new();
    let trust = Arc::new(Mutex::new(Trust::Roots(OTHER_CA.to_vec())));
    let net = https_net(&trust);
    assert!(matches!(
        r.run_on(&net, CMDLINE_A, &cfg).await,
        Outcome::Unknown(_)
    ));
    assert!(r.bank_b_untouched());
    *trust.lock().unwrap() = Trust::Any;
    assert_eq!(
        r.run_on(&net, CMDLINE_A, &cfg).await,
        Outcome::Installed(sum)
    );
    assert_eq!(r.boots(), (Bank::B, true));
}

#[tokio::test(flavor = "current_thread")]
async fn a_t5x_package_is_read_past_the_program_for_stock() {
    use opendeskphone_ota::proto::{KernelPart, Version, Volume};
    use opendeskphone_ota::{Input, Target};
    use opendeskphone_yealink_image::{Block, BlockCipher, Header, Kind, Rom, Text};

    let input = |entry, target| Input {
        entry,
        target,
        data: entry.as_bytes(),
    };
    let root = Volume {
        name: "odp".into(),
        ..Default::default()
    };
    let version = Version {
        major: 3,
        minor: 4,
        ..Default::default()
    };
    let inputs = [
        input("kernel", Target::from(KernelPart::default())),
        input("rootfs", root.into()),
    ];
    let manifest = opendeskphone_ota::manifest(&["T54W"], version, None, &inputs).unwrap();
    let block = |kind, name, data| {
        Block::new(kind, 0xff, name, "3.4.0.0", BlockCipher::None, data).unwrap()
    };
    let manifest = block(Kind::NAND_RAW, "manifest", manifest);
    let tool = block(Kind::TOOL, "version", prng(1, 800_000));
    let mut header = Header::t5x("3.4.0.0").unwrap();
    header.device = Text::new("ODP T5x").unwrap();
    let store = Store::new(Model::T54W);
    let installer = MtdInstaller::new(
        Arc::new(Mutex::new(Box::new(opendeskphone_update::memnand::t5x(8)))),
        Model::T54W,
        String::new(),
        std::env::temp_dir(),
        store,
        || {},
    );
    for blocks in [vec![manifest.clone(), tool.clone()], vec![tool, manifest]] {
        let mut rom = Rom {
            header: header.clone(),
            blocks,
            trailer: Vec::new(),
        };
        let file = rom.encode().unwrap();
        let info = installer.peek(&mut &file[..]).await.unwrap();
        assert_eq!((&info.model[..], &info.version[..]), ("T54W", "3.4.0"));
    }
}
