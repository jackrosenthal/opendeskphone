//! End-to-end runs of the `opendeskphone-image` binary.  The vendor comparison
//! needs `test-inputs/vendor` (see the `test-inputs` crate).

use std::path::{Path, PathBuf};
use std::process::Command;

fn tool(args: &[&str]) -> (bool, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_opendeskphone-image"))
        .args(args)
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr),
    )
}

fn ok(args: &[&str]) -> String {
    let (success, text) = tool(args);
    assert!(success, "opendeskphone-image {args:?} failed: {text}");
    text
}

struct Scratch(PathBuf);
impl Scratch {
    fn new(name: &str) -> Self {
        let p =
            std::env::temp_dir().join(format!("opendeskphone-image-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Scratch(p)
    }
    fn path(&self, name: &str) -> String {
        self.0.join(name).to_str().unwrap().to_owned()
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A file that passes for a zImage: magic at 0x24, start/end at 0x28/0x2c.
fn fake_zimage(len: usize) -> Vec<u8> {
    let mut z: Vec<u8> = (0..len).map(|i| (i * 7) as u8).collect();
    z[0x24..0x28].copy_from_slice(&0x016f2818u32.to_le_bytes());
    z[0x28..0x2c].copy_from_slice(&0u32.to_le_bytes());
    z[0x2c..0x30].copy_from_slice(&(len as u32).to_le_bytes());
    z
}

fn fake_dtb(len: usize) -> Vec<u8> {
    let mut d = vec![0x5a; len];
    d[..4].copy_from_slice(&[0xd0, 0x0d, 0xfe, 0xed]);
    d[4..8].copy_from_slice(&(len as u32).to_be_bytes());
    d
}

#[test]
fn build_a_whole_image() {
    let s = Scratch::new("whole");
    std::fs::write(s.path("zImage"), fake_zimage(100_001)).unwrap();
    std::fs::write(s.path("board.dtb"), fake_dtb(9_001)).unwrap();
    ok(&[
        "kernel-image",
        "--zimage",
        &s.path("zImage"),
        "--dtb",
        &s.path("board.dtb"),
        "--model",
        "d60",
        "--out",
        &s.path("k.bin"),
    ]);
    let k = std::fs::read(s.path("k.bin")).unwrap();
    assert_eq!(k.len(), 109_004); // padded to a word
    assert_eq!(&k[0x28..0x30], &[0, 0, 0, 2, 0xcc, 0xa9, 1, 2]); // 0x02000000, 0x0201a9cc

    let root = s.0.join("root");
    std::fs::create_dir_all(root.join("sbin")).unwrap();
    std::fs::create_dir_all(root.join("lib/modules")).unwrap();
    std::fs::write(root.join("sbin/dphone"), vec![1u8; 50_000]).unwrap();
    std::os::unix::fs::symlink("dphone", root.join("sbin/init")).unwrap();

    let text = ok(&[
        "image",
        "build",
        "--kernel",
        &s.path("k.bin"),
        "--rootfs",
        root.to_str().unwrap(),
        "--model",
        "D60",
        "--out",
        &s.path("fw.eff"),
        "--ota-out",
        &s.path("fw.ota"),
        "--mtime",
        "1792415108",
        "--node",
        "dev/console:c:5:1:600",
    ]);
    assert!(text.contains("D60 3_0_0"), "{text}");
    let info = ok(&["eff", "info", &s.path("fw.eff")]);
    assert!(info.contains("model D60 version 3_0_0"), "{info}");
    assert!(info.contains("\"3_0_0_D60_firmware.bin\""), "{info}");
    assert!(info.contains("\"Mon Oct 19 13:05:08 2026\""), "{info}");
    assert!(info.contains("kernel 109004 bytes"), "{info}");

    // Reproducible, and the pieces come back out unchanged.
    ok(&[
        "image",
        "build",
        "--kernel",
        &s.path("k.bin"),
        "--rootfs",
        root.to_str().unwrap(),
        "--model",
        "d60",
        "--out",
        &s.path("fw2.eff"),
        "--mtime",
        "1792415108",
        "--node",
        "dev/console:c:5:1:600",
    ]);
    assert_eq!(
        std::fs::read(s.path("fw.eff")).unwrap(),
        std::fs::read(s.path("fw2.eff")).unwrap()
    );
    ok(&["eff", "unpack", &s.path("fw.eff"), &s.path("back.ota")]);
    assert_eq!(
        std::fs::read(s.path("back.ota")).unwrap(),
        std::fs::read(s.path("fw.ota")).unwrap()
    );
    ok(&["ota", "unpack", &s.path("back.ota"), &s.path("parts")]);
    assert_eq!(std::fs::read(s.0.join("parts/kernel.bin")).unwrap(), k);
    let listing = ok(&[
        "jffs2",
        "list",
        s.0.join("parts/rootfs.jffs2").to_str().unwrap(),
    ]);
    assert!(listing.contains("sbin/init -> dphone"), "{listing}");
    assert!(listing.contains("5,1 dev/console"), "{listing}");
    assert!(
        listing.contains("040755") && listing.contains("lib/modules"),
        "{listing}"
    );
    ok(&[
        "jffs2",
        "extract",
        s.0.join("parts/rootfs.jffs2").to_str().unwrap(),
        &s.path("out"),
    ]);
    assert_eq!(
        std::fs::read(s.0.join("out/sbin/dphone")).unwrap(),
        vec![1u8; 50_000]
    );

    // An EFF for another model carries that model inside.
    ok(&[
        "eff",
        "pack",
        &s.path("fw.ota"),
        &s.path("d40.eff"),
        "--model",
        "d40",
        "--version",
        "3_0_0",
    ]);
    assert!(ok(&["eff", "info", &s.path("d40.eff")]).contains("model D40"));
}

#[test]
fn d80_images_carry_a_zip() {
    let s = Scratch::new("d80");
    // A zip ending the way a signed package does: an end record with no
    // comment, followed by the six-byte signature footer.
    let mut zip = b"PK\x03\x04".to_vec();
    zip.extend((0..10_000).map(|i| (i * 13) as u8));
    zip.extend(b"PK\x05\x06");
    zip.extend([0u8; 18]);
    zip.extend([6, 0, 0xff, 0xff, 6, 0]);
    std::fs::write(s.path("update.zip"), &zip).unwrap();
    let key = concat!(env!("CARGO_MANIFEST_DIR"), "/keys/d80-ota.key.pem");
    // The default key is the one in the tree, so the image is signed
    // without --key, and an explicit --key produces the same bytes.
    ok(&[
        "eff",
        "pack",
        &s.path("update.zip"),
        &s.path("d80.eff"),
        "--model",
        "d80",
        "--version",
        "1_12_14",
    ]);
    ok(&[
        "eff",
        "pack",
        &s.path("update.zip"),
        &s.path("d80b.eff"),
        "--model",
        "D80",
        "--version",
        "1_12_14",
        "--key",
        key,
    ]);
    assert_eq!(
        std::fs::read(s.path("d80.eff")).unwrap(),
        std::fs::read(s.path("d80b.eff")).unwrap()
    );
    // Reproducible: with a fixed salt, nothing in the output is random.
    ok(&[
        "eff",
        "pack",
        &s.path("update.zip"),
        &s.path("d80c.eff"),
        "--model",
        "D80",
        "--version",
        "1_12_14",
        "--salt",
        "0102030405060708",
    ]);
    ok(&[
        "eff",
        "pack",
        &s.path("update.zip"),
        &s.path("d80d.eff"),
        "--model",
        "D80",
        "--version",
        "1_12_14",
        "--salt",
        "0102030405060708",
    ]);
    assert_eq!(
        std::fs::read(s.path("d80c.eff")).unwrap(),
        std::fs::read(s.path("d80d.eff")).unwrap()
    );
    let info = ok(&["eff", "info", &s.path("d80.eff")]);
    assert!(info.contains("model D80 version 1_12_14"), "{info}");
    assert!(
        info.contains(&format!("Android OTA package (zip): {} bytes", zip.len())),
        "{info}"
    );
    ok(&["eff", "unpack", &s.path("d80.eff"), &s.path("back.zip")]);
    assert_eq!(std::fs::read(s.path("back.zip")).unwrap(), zip);
    // An OTA container is not a D80 payload.
    let mut ota = 0x7d9f_8001u32.to_be_bytes().to_vec();
    ota.extend(&zip[4..]);
    std::fs::write(s.path("x.ota"), &ota).unwrap();
    let (success, text) = tool(&[
        "eff",
        "pack",
        &s.path("x.ota"),
        &s.path("x.eff"),
        "--model",
        "D80",
        "--version",
        "1_12_14",
    ]);
    assert!(!success && text.contains("Android OTA package"), "{text}");
}

#[test]
fn ota_package() {
    use opendeskphone_ota::proto::{Image, Loader, Manifest, MigrationProgram, Partition, Volume};
    use opendeskphone_ota::{Error, Handler, ImageReader, Target};
    use std::io::Read;

    #[derive(Default)]
    struct Collect {
        manifest: Manifest,
        images: Vec<Vec<u8>>,
    }
    impl Handler for Collect {
        fn manifest(&mut self, manifest: &Manifest) -> Result<(), Error> {
            self.manifest = manifest.clone();
            Ok(())
        }
        fn image(&mut self, _: &Image, data: &mut ImageReader<'_>) -> Result<(), Error> {
            let mut image = Vec::new();
            data.read_to_end(&mut image)?;
            self.images.push(image);
            Ok(())
        }
    }

    let s = Scratch::new("package");
    std::fs::write(s.path("k"), b"kernel".repeat(1000)).unwrap();
    std::fs::write(s.path("r"), b"rootfs").unwrap();
    let image = |entry: &'static str, target: &'static str, file| ["--image", entry, target, file];
    let (k, r) = (s.path("k"), s.path("r"));
    let mut args = vec![
        "package",
        "--model",
        "B10",
        "--model",
        "B20",
        "--version",
        "3.4.0",
        "--min-loader",
        "1.0.0",
    ];
    args.extend(image("kernel.uimage", "partition:kernel:slotted", &k));
    args.extend(image(
        "kernel-swapped.uimage",
        "partition:kernel:slotted@swapped",
        &k,
    ));
    args.extend(image("rootfs.squashfs", "volume:rootfs", &r));
    args.extend(image("loader.bin", "loader", &r));
    args.extend(image("migrate", "migration-program", &r));
    let out = s.path("p.zip");
    args.extend(["--out", &out]);
    ok(&args);

    let mut c = Collect::default();
    opendeskphone_ota::read(std::fs::File::open(&out).unwrap(), &mut c).unwrap();
    let m = &c.manifest;
    assert_eq!((m.version.major, m.version.minor), (3, 4));
    assert_eq!(m.min_loader.major, 1);
    assert_eq!(m.models[1].name, "B20");
    let targets: Vec<Target> = m.images.iter().map(|i| i.target.clone().unwrap()).collect();
    let partition = Partition {
        name: "kernel".into(),
        slotted: true,
        ..Default::default()
    };
    let swapped = Partition {
        variant: "swapped".into(),
        ..partition.clone()
    };
    let volume = Volume {
        name: "rootfs".into(),
        ..Default::default()
    };
    assert_eq!(
        targets,
        [
            partition.into(),
            swapped.into(),
            volume.into(),
            Loader::default().into(),
            MigrationProgram::default().into()
        ]
    );
    assert_eq!(c.images[0], b"kernel".repeat(1000));

    let (success, text) = tool(&[
        "package",
        "--model",
        "B10",
        "--version",
        "3.4.0",
        "--image",
        "a",
        "volume",
        &r,
        "--out",
        &out,
    ]);
    assert!(!success && text.contains("bad target"), "{text}");
    for target in [
        "volume:rootfs@swapped",
        "loader@swapped",
        "partition:kernel@",
    ] {
        let (success, text) = tool(&[
            "package",
            "--model",
            "B10",
            "--version",
            "3.4.0",
            "--image",
            "a",
            target,
            &r,
            "--out",
            &out,
        ]);
        assert!(!success && text.contains("bad target"), "{target}: {text}");
    }
}

#[test]
fn refusals() {
    let s = Scratch::new("refuse");
    std::fs::write(s.path("big"), fake_zimage(0x200000)).unwrap();
    std::fs::write(s.path("small"), fake_zimage(4096)).unwrap();
    std::fs::write(s.path("dtb"), fake_dtb(4096)).unwrap();
    // Too big for the slot.
    let (success, text) = tool(&[
        "kernel-image",
        "--zimage",
        &s.path("big"),
        "--dtb",
        &s.path("dtb"),
        "--model",
        "d60",
        "--out",
        &s.path("k"),
    ]);
    assert!(!success && text.contains("Flash read failed"), "{text}");
    // Unknown model, not a zImage, not a DTB.
    assert!(
        !tool(&[
            "kernel-image",
            "--zimage",
            &s.path("small"),
            "--dtb",
            &s.path("dtb"),
            "--model",
            "d99",
            "--out",
            &s.path("k")
        ])
        .0
    );
    assert!(
        !tool(&[
            "kernel-image",
            "--zimage",
            &s.path("dtb"),
            "--dtb",
            &s.path("dtb"),
            "--model",
            "d60",
            "--out",
            &s.path("k")
        ])
        .0
    );
    assert!(
        !tool(&[
            "kernel-image",
            "--zimage",
            &s.path("small"),
            "--dtb",
            &s.path("small"),
            "--model",
            "d60",
            "--out",
            &s.path("k")
        ])
        .0
    );
    // image build: unpatched kernel (header length != file length after appending), and a rootfs without /sbin/init.
    ok(&[
        "kernel-image",
        "--zimage",
        &s.path("small"),
        "--dtb",
        &s.path("dtb"),
        "--model",
        "d60",
        "--out",
        &s.path("k"),
    ]);
    let mut raw = fake_zimage(4096);
    raw.extend(fake_dtb(4096));
    std::fs::write(s.path("unpatched"), raw).unwrap();
    std::fs::create_dir_all(s.0.join("root/etc")).unwrap();
    let root = s.path("root");
    let (success, text) = tool(&[
        "image",
        "build",
        "--kernel",
        &s.path("unpatched"),
        "--rootfs",
        &root,
        "--model",
        "d60",
        "--out",
        &s.path("x.eff"),
    ]);
    assert!(!success && text.contains("kernel-image"), "{text}");
    let (success, text) = tool(&[
        "image",
        "build",
        "--kernel",
        &s.path("k"),
        "--rootfs",
        &root,
        "--model",
        "d60",
        "--out",
        &s.path("x.eff"),
    ]);
    assert!(!success && text.contains("/sbin/init"), "{text}");
    assert!(!Path::new(&s.path("x.eff")).exists());
}

#[test]
fn vendor_references() {
    let Some(dir) = test_inputs::input("vendor") else {
        return;
    };
    let s = Scratch::new("vendor");
    let p = |rel: &str| dir.join(rel).to_str().unwrap().to_owned();
    // Vendor EFF -> OTA -> parts -> OTA -> EFF, byte for byte.
    let vendor = p("D60/2_9_28_D60_firmware.eff");
    ok(&["eff", "unpack", &vendor, &s.path("v.ota")]);
    ok(&["ota", "unpack", &s.path("v.ota"), &s.path("parts")]);
    ok(&[
        "ota",
        "pack",
        "--kernel",
        &s.path("parts/kernel.bin"),
        "--rootfs",
        &s.path("parts/rootfs.jffs2"),
        "--date",
        "Tue Oct 27 13:05:08 2026",
        "--name",
        "2_9_28_D60_firmware.bin",
        &s.path("re.ota"),
    ]);
    ok(&[
        "eff",
        "pack",
        &s.path("re.ota"),
        &s.path("re.eff"),
        "--model",
        "D60",
        "--version",
        "2_9_28",
        "--salt",
        "350421cf0597008e",
    ]);
    assert!(std::fs::read(s.path("re.eff")).unwrap() == std::fs::read(&vendor).unwrap());
}

/// An ARM executable of one segment of `code` at `addr`, entered there.
fn arm_elf(addr: u32, code: &[u8]) -> Vec<u8> {
    const HEADERS: u32 = 52 + 32;
    let mut elf = vec![0x7f, b'E', b'L', b'F', 1, 1, 1];
    elf.resize(16, 0);
    // ET_EXEC, EM_ARM.
    for v in [2u16, 40] {
        elf.extend_from_slice(&v.to_le_bytes());
    }
    for v in [1, addr, 52, 0, 0x0500_0000] {
        elf.extend_from_slice(&v.to_le_bytes());
    }
    for v in [52u16, 32, 1, 40, 0, 0] {
        elf.extend_from_slice(&v.to_le_bytes());
    }
    // PT_LOAD, read, write, and execute.
    let len = code.len() as u32;
    for v in [1, HEADERS, addr, addr, len, len, 7, 4] {
        elf.extend_from_slice(&v.to_le_bytes());
    }
    elf.extend_from_slice(code);
    elf
}

#[test]
fn vvx_boot_image() {
    use odp_vvx_boot::bootblock::{self, LINK, LoaderId};

    let s = Scratch::new("vvx-boot");
    // `b` over the loader id, the id, and a little code.
    let mut code = 0xea00_0003u32.to_le_bytes().to_vec();
    code.extend_from_slice(b"ODPV");
    for v in [3u32, 5, 1, 0xe12f_ff1e] {
        code.extend_from_slice(&v.to_le_bytes());
    }
    std::fs::write(s.path("elf"), arm_elf(LINK, &code)).unwrap();
    let out = s.path("img");
    let text = ok(&["vvx", "boot-image", &s.path("elf"), "--out", &out]);
    assert!(text.contains("loader 3.5.1"), "{text}");
    let image = std::fs::read(&out).unwrap();
    let id = LoaderId {
        major: 3,
        minor: 5,
        patch: 1,
    };
    assert_eq!(bootblock::check_boot_image(&image), Ok(Some(id)));
    bootblock::element(&image).unwrap();

    std::fs::write(s.path("noid"), arm_elf(LINK, &[0; 32])).unwrap();
    let (success, text) = tool(&["vvx", "boot-image", &s.path("noid"), "--out", &out]);
    assert!(!success && text.contains("no loader id"), "{text}");
}

#[test]
fn vvx_kernel_image() {
    use odp_boot_slots::image::{Kind, check_header};
    use odp_vvx_boot::layout::NAND_256M;
    use odp_vvx_boot::ram::RAM;

    let s = Scratch::new("vvx-kernel");
    let (zimage, big, dtb, out) = (
        s.path("zimage"),
        s.path("big"),
        s.path("dtb"),
        s.path("out"),
    );
    std::fs::write(&zimage, fake_zimage(4096)).unwrap();
    std::fs::write(&big, fake_zimage(NAND_256M.image_max() as usize)).unwrap();
    std::fs::write(&dtb, fake_dtb(1024)).unwrap();
    let args = |model, zimage| {
        [
            "vvx",
            "kernel-image",
            "--model",
            model,
            "--version",
            "3.5.0",
            "--zimage",
            zimage,
            "--dtb",
            &dtb,
            "--out",
            &out,
        ]
    };

    ok(&args("VVX410", &zimage));
    let image = std::fs::read(&out).unwrap();
    let (h, kind) = check_header(&RAM, &image, image.len() as u64).unwrap();
    assert_eq!(kind, Kind::Kernel);
    assert_eq!(h.name(), b"ODP 3.5.0 VVX410");
    assert_eq!((h.load, h.entry), (0x0400_0040, 0x0400_0040));

    let (success, text) = tool(&args("D60", &zimage));
    assert!(!success && text.contains("VVX400"), "{text}");

    // Too big for a kernel partition, not for `recovery`.
    let (success, text) = tool(&args("VVX400", &big));
    assert!(!success && text.contains("a partition takes"), "{text}");
    ok(&[&args("VVX400", &big)[..], &["--recovery"]].concat());
}

#[test]
fn yealink_rom() {
    use opendeskphone_yealink_image::{HEADER_LEN, Header, Rom, TRAILER_LEN, Text};

    let s = Scratch::new("yealink");
    let (tool_elf, ubi, loader) = (s.path("tool"), s.path("ubi.img"), s.path("loader.img"));
    let elf = arm_elf(0x8000_0000, &[0xea; 3000]);
    let ubi_img: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
    let loader_img = vec![0x5a; 7000];
    std::fs::write(&tool_elf, &elf).unwrap();
    std::fs::write(&ubi, &ubi_img).unwrap();
    std::fs::write(&loader, &loader_img).unwrap();
    let (app, rom, dir) = (s.path("app.rom"), s.path("T54W.rom"), s.path("out"));

    // The nested ROM, then the file around it; the same input gives the
    // same file.
    let nested = [
        "yealink",
        "pack",
        "--nested",
        "--version",
        "96.87.0.20",
        "--block",
        &format!("tool:0:none:version={tool_elf}"),
        "--block-version",
        "version=96.0.0.10",
        "--block",
        &format!("nand_raw:8:lzma:rfs={ubi}"),
        "--block",
        &format!("nand_raw:1:cypher3:bootloader={loader}"),
        "--block-version",
        "bootloader=96.1.1.11",
        "--out",
        &app,
    ];
    let text = ok(&nested);
    assert!(
        text.contains("T54W 96.87.0.20, AES-256, 3 blocks"),
        "{text}"
    );
    ok(&nested);
    let app_again = std::fs::read(s.path("app.rom")).unwrap();
    ok(&[&nested[..nested.len() - 2], &["--out", &s.path("app2.rom")]].concat());
    assert_eq!(app_again, std::fs::read(s.path("app2.rom")).unwrap());

    let file = [
        "yealink",
        "pack",
        "--version",
        "96.87.0.20",
        "--block",
        &format!("tool:0:none:version={tool_elf}"),
        "--block-version",
        "version=96.0.0.10",
        "--block",
        &format!("nand_oob:10:none:app={app}"),
        "--out",
        &rom,
    ];
    let text = ok(&file);
    assert!(
        text.contains("T54W 96.87.0.20, CYPHER3, 2 blocks"),
        "{text}"
    );
    let packed = std::fs::read(&rom).unwrap();
    let parsed = Rom::parse(&packed).unwrap();
    let mut want = Header::t5x("96.87.0.20").unwrap();
    want.blocks = 2;
    want.length = (packed.len() - HEADER_LEN - TRAILER_LEN) as u32;
    assert_eq!(parsed.header, want);
    assert_eq!(parsed.trailer, vec![0; TRAILER_LEN]);

    let info = ok(&["yealink", "info", &rom]);
    for want in [
        "T54W.rom: T54W (device 0x60; also 0x61, 0x5f, 0x8e), OEM NULL, version 96.87.0.20, flags 0x2a, CYPHER3, 2 blocks",
        "  version: tool, id 0, version 96.0.0.10, cipher none, 0xc0c bytes\n",
        "  app: nand_oob, id 10, version 96.87.0.20, cipher none",
        "a ROM of its own:\n",
        "T54W (device 0x60; also 0x61, 0x5f, 0x8e), OEM NULL, version 96.87.0.20, flags 0x2a, AES-256, 3 blocks",
        "    rfs: nand_raw, id 8, version 96.87.0.20, cipher lzma",
        "0x186a0 unpacked\n",
        "    bootloader: nand_raw, id 1, version 96.1.1.11, cipher cypher3, 0x1b58 bytes\n",
        "trailer: 0x200 bytes\n",
    ] {
        assert!(info.contains(want), "missing {want:?} in\n{info}");
    }

    // The blocks come back out through their ciphers, and a nested ROM's
    // as the block stores it too.
    let text = ok(&["yealink", "unpack", &rom, "--out", &dir]);
    assert!(
        text.contains(&format!("0x186a0 unpacked -> {dir}/app/rfs.bin")),
        "{text}"
    );
    for (file, want) in [
        ("version.bin", &elf[..]),
        ("app.bin", &app_again[..]),
        ("app/version.bin", &elf[..]),
        ("app/rfs.bin", &ubi_img[..]),
        ("app/bootloader.bin", &loader_img[..]),
    ] {
        let got = std::fs::read(Path::new(&dir).join(file)).unwrap();
        assert_eq!(got, want, "{file}");
    }
    let nested = Path::new(&dir).join("app.bin");
    ok(&["yealink", "info", nested.to_str().unwrap()]);

    // Rebuilt without changes, the file is the same; with changes, as asked.
    ok(&["yealink", "repack", &rom, "--out", &s.path("again.rom")]);
    assert_eq!(std::fs::read(s.path("again.rom")).unwrap(), packed);
    std::fs::write(s.path("newtool"), b"new tool").unwrap();
    let text = ok(&[
        "yealink",
        "repack",
        &rom,
        "--replace",
        &format!("version={}", s.path("newtool")),
        "--drop",
        "app",
        "--block-version",
        "version=96.0.0.11",
        "--version",
        "96.87.0.21",
        "--out",
        &s.path("new.rom"),
    ]);
    assert!(
        text.contains("T54W 96.87.0.21, CYPHER3, 1 blocks"),
        "{text}"
    );
    let new = Rom::parse(&std::fs::read(s.path("new.rom")).unwrap()).unwrap();
    assert_eq!(new.blocks.len(), 1);
    assert_eq!(new.blocks[0].decode().unwrap(), b"new tool");
    assert_eq!(new.blocks[0].header.version.to_string(), "96.0.0.11");
    assert_eq!(new.header.version.to_string(), "96.87.0.21");
    assert_eq!(new.trailer.len(), TRAILER_LEN);

    // What the options refuse.
    for (args, want) in [
        (
            vec![
                "yealink",
                "pack",
                "--version",
                "96.87.0.20",
                "--block",
                "firmware:0:none:x=f",
                "--out",
                &rom,
            ],
            "bad --block",
        ),
        (
            vec![
                "yealink",
                "pack",
                "--version",
                "96.87.0.20",
                "--block",
                "tool:0:des:x=f",
                "--out",
                &rom,
            ],
            "bad --block",
        ),
        (
            vec![
                "yealink",
                "pack",
                "--version",
                "96.87.0.20",
                "--block",
                "tool:0:none:x",
                "--out",
                &rom,
            ],
            "bad --block",
        ),
        (
            vec![
                "yealink",
                "repack",
                &rom,
                "--replace",
                "nope=f",
                "--out",
                &rom,
            ],
            "no block \"nope\"",
        ),
        (
            vec!["yealink", "repack", &rom, "--drop", "nope", "--out", &rom],
            "no block of that name",
        ),
        (
            vec![
                "yealink",
                "repack",
                &rom,
                "--block-version",
                "nope=1",
                "--out",
                &rom,
            ],
            "no block of that name",
        ),
        (
            vec![
                "yealink",
                "pack",
                "--version",
                "96.87.0.20",
                "--block",
                &format!("tool:0:none:version={tool_elf}"),
                "--block-version",
                "version",
                "--out",
                &rom,
            ],
            "bad --block-version",
        ),
    ] {
        let (success, text) = tool(&args);
        assert!(!success && text.contains(want), "{args:?}: {text}");
    }

    // A corrupt file, and a block whose name would not stay in the directory.
    let mut bad = packed.clone();
    bad[0x80 + 0x80] ^= 0xff;
    std::fs::write(s.path("bad.rom"), &bad).unwrap();
    let (success, text) = tool(&["yealink", "info", &s.path("bad.rom")]);
    assert!(
        !success && text.contains("block version: checksum"),
        "{text}"
    );
    let mut evil = parsed.clone();
    evil.blocks[0].header.name = Text::new("../evil").unwrap();
    evil.blocks.truncate(1);
    std::fs::write(s.path("evil.rom"), evil.encode().unwrap()).unwrap();
    let (success, text) = tool(&["yealink", "unpack", &s.path("evil.rom"), "--out", &dir]);
    assert!(
        !success && text.contains("block name \"../evil\" is not a file name"),
        "{text}"
    );
    assert!(!Path::new(&s.path("evil.bin")).exists());
}
