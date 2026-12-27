//! The Yealink T5 series' `.rom`, which both stock's upgrade page and Open
//! Desk Phone install:
//!
//! | Block | Type | Holds |
//! |---|---|---|
//! | `version` | tool | `odp-t5x-install`, which stock runs |
//! | `manifest` | nand_raw | The `opendeskphone.ota.v1.Manifest` of the blocks below |
//! | `t5x-boot0.img` | nand_raw | The loader for the place of stock's U-Boot, which only the installer's migration writes |
//! | `odp-t5x-migrate` | nand_raw | The program that moves a phone on stock 96.86.0.20 and later to the loader, which only the installer runs |
//! | `stub` | nand_raw | The code that goes in front of the zImage |
//! | `kernel` | nand_raw | The zImage |
//! | `dtb-<board>` | nand_raw | A device tree, one block for each board |
//! | `rootfs` | nand_raw | The SquashFS image |
//!
//! The header's flags let stock 96.85 and later write the file into a FIFO
//! during the upload, so that the file needs no room in RAM.  Stock 96.86
//! does so only for a file that starts with `version`.

use std::path::{Path, PathBuf};

use clap::{Args, Subcommand};
use odp_t5x_boot::loader::{self, BLOCK, LOAD as LOADER_LOAD};
use odp_t5x_boot::{BOARDS, ROM_DEVICE};
use opendeskphone_ota::proto::{KernelPart, Loader, MigrationProgram, Volume};
use opendeskphone_ota::{Input, Target};
use opendeskphone_state::FirmwareVersion;
use opendeskphone_yealink_image::{Block, BlockCipher, Header, Kind, Rom, Text};

use crate::kernel::DTB_MAGIC;
use crate::{Res, package, raw_image, read, s, write};

/// The blocks that only the installer's migration takes from the file.
pub const LOADER: &str = "t5x-boot0.img";
pub const MIGRATE: &str = "odp-t5x-migrate";

/// Stock's updater erases and writes `/dev/mtd<ID>` for a `nand_raw` block.
/// No phone has this partition, so that a stock updater which gets hold of
/// the file cannot write the boot loader.
const NO_PARTITION: u32 = 0xff;

/// The parts of the uImage in front of the device tree take a multiple of
/// this many bytes.
const PART_ALIGN: usize = 8;
/// Where U-Boot copies the uImage's payload, and starts its first byte.
const UIMAGE_LOAD: u32 = 0x0200_8000;
const UIMAGE_HEADER: usize = 64;
/// Where the guard moves itself.
const GUARD_LOAD: u32 = 0x0050_0000;
/// The most that odp-t5x-install takes for the bank's UBIFS volume.
const UIMAGE_MAX: usize = 7 << 20;
/// Leaves room for bad blocks in the bank's volume `odp`.
const ROOTFS_MAX: usize = 38 << 20;

#[derive(Subcommand)]
pub enum T5xCmd {
    /// The entry stub's ELF -> the image that goes in front of the zImage
    Stub {
        elf: PathBuf,
        #[arg(long)]
        out: PathBuf,
    },
    /// The guard's and the loader's ELF -> the image that the miniloader starts, in the place of stock's U-Boot
    Loader {
        guard: PathBuf,
        elf: PathBuf,
        #[arg(long)]
        out: PathBuf,
    },
    /// Install tool + loader + migration program + entry stub + zImage + device trees + SquashFS root file system -> .rom
    Rom(RomArgs),
}

#[derive(Args)]
pub struct RomArgs {
    /// a.b.c, e.g., 3.5.0
    #[arg(long)]
    version: String,
    /// odp-t5x-install
    #[arg(long)]
    tool: PathBuf,
    /// t5x-boot0.img, made by `t5x loader`
    #[arg(long)]
    loader: PathBuf,
    /// odp-t5x-migrate
    #[arg(long)]
    migrate: PathBuf,
    /// Image made by `t5x stub`
    #[arg(long)]
    stub: PathBuf,
    #[arg(long)]
    zimage: PathBuf,
    /// A board's device tree, e.g., t54w=rk3308-yealink-t54w.dtb; repeat for each.  The .rom installs on these boards' models
    #[arg(long = "dtb", value_name = "BOARD=FILE", required = true)]
    dtbs: Vec<String>,
    /// SquashFS image of the root file system
    #[arg(long)]
    rootfs: PathBuf,
    #[arg(long)]
    out: PathBuf,
}

pub fn run(cmd: T5xCmd) -> Res<()> {
    match cmd {
        T5xCmd::Stub { elf, out } => stub(&elf, &out),
        T5xCmd::Loader { guard, elf, out } => loader(&guard, &elf, &out),
        T5xCmd::Rom(args) => build(args),
    }
}

/// The ELF file's bytes from `address`, where the entry must be.
fn image_at(elf: &Path, address: u32) -> Res<Vec<u8>> {
    let (mut raw, load, entry, _) = raw_image(elf)?;
    if entry != address {
        return Err(format!(
            "{}: the entry is {entry:#010x}, not {address:#010x}",
            elf.display()
        ));
    }
    // The first segment may start with the ELF headers.
    Ok(raw.split_off((entry - load) as usize))
}

fn stub(elf: &Path, out: &Path) -> Res<()> {
    let raw = image_at(elf, UIMAGE_LOAD)?;
    write(out, &raw)?;
    println!("{}: {} bytes", out.display(), raw.len());
    Ok(())
}

fn loader(guard: &Path, elf: &Path, out: &Path) -> Res<()> {
    let body = guarded(image_at(guard, GUARD_LOAD)?, &image_at(elf, LOADER_LOAD)?);
    // Where this word is zero, the miniloader writes 504 bytes of memory
    // settings over the image, after the check of the hash.
    if body[0x10..0x14] == [0; 4] {
        return Err("the guard's fifth word is zero".into());
    }
    let image = [loader::Header::build(&body).as_slice(), body.as_slice()].concat();
    // One block, so that stock's U-Boot stays in the second half of the
    // partition `uboot`.
    fits("the loader", image.len(), BLOCK)?;
    write(out, &image)?;
    println!("{}: {} bytes", out.display(), image.len());
    Ok(())
}

/// The guard, the loader's length, and the loader.
fn guarded(mut guard: Vec<u8>, loader: &[u8]) -> Vec<u8> {
    guard.resize(guard.len().next_multiple_of(4), 0);
    guard.extend((loader.len() as u32).to_le_bytes());
    guard.extend(loader);
    // The miniloader's hash unit takes whole words.
    guard.resize(guard.len().next_multiple_of(4), 0);
    guard
}

fn build(a: RomArgs) -> Res<()> {
    let version: FirmwareVersion = a.version.parse().map_err(s)?;
    let dtbs = a
        .dtbs
        .iter()
        .map(|spec| {
            let (board, file) = spec
                .split_once('=')
                .ok_or_else(|| format!("bad --dtb {spec:?} (expected BOARD=FILE)"))?;
            Ok((board, read(file.as_ref())?))
        })
        .collect::<Res<Vec<_>>>()?;
    let (tool, stub) = (read(&a.tool)?, read(&a.stub)?);
    let (zimage, rootfs) = (read(&a.zimage)?, read(&a.rootfs)?);
    let file = rom(
        &version,
        tool,
        Carried {
            loader: read(&a.loader)?,
            migrate: read(&a.migrate)?,
        },
        stub,
        zimage,
        dtbs,
        rootfs,
    )?
    .encode()
    .map_err(s)?;
    Rom::parse(&file).map_err(s)?;
    write(&a.out, &file)?;
    println!("{}: {version}, {} bytes", a.out.display(), file.len());
    Ok(())
}

/// The two blocks that only the installer's migration takes from the file.
struct Carried {
    loader: Vec<u8>,
    migrate: Vec<u8>,
}

fn rom(
    version: &FirmwareVersion,
    tool: Vec<u8>,
    carried: Carried,
    mut stub: Vec<u8>,
    zimage: Vec<u8>,
    dtbs: Vec<(&str, Vec<u8>)>,
    rootfs: Vec<u8>,
) -> Res<Rom> {
    // An image the miniloader starts, and no longer than one block.
    let loader = &carried.loader;
    let header = loader::Header::parse(loader).filter(|h| {
        h.is_own() && h.image_len() == loader.len() && h.check(loader) && loader.len() <= BLOCK
    });
    if header.is_none() {
        return Err(format!(
            "{} is not an image of Open Desk Phone's loader that fits one block",
            LOADER
        ));
    }
    stub.resize(stub.len().next_multiple_of(PART_ALIGN), 0);
    // No padding here: the kernel looks for the device tree at the zImage's
    // end.
    if !zimage.len().is_multiple_of(PART_ALIGN) {
        return Err(format!(
            "the zImage is {} bytes, not a multiple of {PART_ALIGN}",
            zimage.len()
        ));
    }
    let mut models = Vec::new();
    for (board, dtb) in &dtbs {
        let known = BOARDS.iter().find(|b| b.dtb == *board).ok_or_else(|| {
            let names: Vec<_> = BOARDS.iter().map(|b| b.dtb).collect();
            format!("{board:?} is not one of {}", names.join(", "))
        })?;
        if !dtb.starts_with(&DTB_MAGIC) {
            return Err(format!("the device tree of {board} is not a DTB"));
        }
        fits(
            &format!("the uImage of {board}"),
            UIMAGE_HEADER + stub.len() + zimage.len() + dtb.len(),
            UIMAGE_MAX,
        )?;
        models.push(known.model);
    }
    fits("the root file system", rootfs.len(), ROOTFS_MAX)?;

    let part = |board: &str, stub| {
        Target::from(KernelPart {
            board: board.into(),
            stub,
            ..Default::default()
        })
    };
    let Carried { loader, migrate } = carried;
    let mut images = vec![
        (LOADER.to_owned(), Loader::default().into(), loader),
        (
            MIGRATE.to_owned(),
            MigrationProgram::default().into(),
            migrate,
        ),
        ("stub".to_owned(), part("", true), stub),
        ("kernel".to_owned(), part("", false), zimage),
    ];
    for (board, dtb) in dtbs {
        images.push((format!("dtb-{board}"), part(board, false), dtb));
    }
    let root = Volume {
        name: "odp".into(),
        ..Default::default()
    };
    images.push(("rootfs".to_owned(), root.into(), rootfs));
    let inputs: Vec<Input> = images
        .iter()
        .map(|(entry, target, data)| Input {
            entry,
            target: target.clone(),
            data,
        })
        .collect();
    let manifest = opendeskphone_ota::manifest(&models, package::version(version), None, &inputs)
        .map_err(s)?;

    let rom_version = format!("{}.{}.{}.0", version.major, version.minor, version.patch);
    let block = |kind, id, name: &str, data| {
        Block::new(kind, id, name, &rom_version, BlockCipher::None, data).map_err(s)
    };
    let mut blocks = vec![
        block(Kind::TOOL, 0, "version", tool)?,
        block(Kind::NAND_RAW, NO_PARTITION, "manifest", manifest)?,
    ];
    for (name, _, data) in images {
        blocks.push(block(Kind::NAND_RAW, NO_PARTITION, &name, data)?);
    }
    let mut header = Header::t5x(&rom_version).map_err(s)?;
    header.device = Text::new(ROM_DEVICE).map_err(s)?;
    // No signature and no trailer, as in stock's files thru 96.86.
    header.signature = 0;
    Ok(Rom {
        header,
        blocks,
        trailer: Vec::new(),
    })
}

fn fits(what: &str, len: usize, max: usize) -> Res<()> {
    if len > max {
        return Err(format!("{what} is {len} bytes; the limit is {max}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(board: &str, zimage: usize, rootfs: usize) -> Res<Rom> {
        sample_with(board, zimage, rootfs, loader(1000), vec![9; 2000])
    }

    fn sample_with(
        board: &str,
        zimage: usize,
        rootfs: usize,
        loader: Vec<u8>,
        migrate: Vec<u8>,
    ) -> Res<Rom> {
        let mut dtb = DTB_MAGIC.to_vec();
        dtb.resize(100, 0);
        rom(
            &"3.5.0".parse().unwrap(),
            b"\x7fELF".to_vec(),
            Carried { loader, migrate },
            vec![3; 101],
            vec![1; zimage],
            vec![("t57w", dtb.clone()), (board, dtb)],
            vec![2; rootfs],
        )
    }

    /// The loader's image, with a body of `len` bytes.
    fn loader(len: usize) -> Vec<u8> {
        let body: Vec<u8> = (0..len).map(|i| i as u8).collect();
        [loader::Header::build(&body).as_slice(), body.as_slice()].concat()
    }

    #[test]
    fn block_order() {
        let file = sample("t54w", 1000, 5000).unwrap().encode().unwrap();
        let rom = Rom::parse(&file).unwrap();
        assert_eq!(rom.block("stub").unwrap().data.len(), 104);
        let blocks: Vec<_> = rom
            .blocks
            .iter()
            .map(|b| (b.header.name.to_string(), b.header.kind))
            .collect();
        assert_eq!(
            blocks,
            [
                ("version", Kind::TOOL),
                ("manifest", Kind::NAND_RAW),
                ("t5x-boot0.img", Kind::NAND_RAW),
                ("odp-t5x-migrate", Kind::NAND_RAW),
                ("stub", Kind::NAND_RAW),
                ("kernel", Kind::NAND_RAW),
                ("dtb-t57w", Kind::NAND_RAW),
                ("dtb-t54w", Kind::NAND_RAW),
                ("rootfs", Kind::NAND_RAW),
            ]
            .map(|(name, kind)| (name.to_owned(), kind))
        );
    }

    fn without_the_loader(bad: Vec<u8>) {
        assert!(
            sample_with("t54w", 1000, 1000, bad, vec![9; 2000])
                .err()
                .is_some_and(|e| e.contains("loader"))
        );
    }

    #[test]
    fn refusals() {
        // Stock's own image, a damaged body, a cut image, and two blocks.
        without_the_loader({
            let mut stock = loader(1000);
            stock[8..12].fill(0);
            stock
        });
        without_the_loader({
            let mut damaged = loader(1000);
            damaged[0x810] ^= 1;
            damaged
        });
        without_the_loader(loader(1000)[..0x810].to_vec());
        without_the_loader(loader(BLOCK));
        for (board, zimage, rootfs, why) in [
            ("t54g", 1000, 1000, "is not one of"),
            ("t54w", 1001, 1000, "not a multiple of 8"),
            ("t54w", UIMAGE_MAX, 1000, "the uImage of t57w is"),
            ("t54w", 1000, ROOTFS_MAX + 1, "the root file system is"),
        ] {
            let e = sample(board, zimage, rootfs).unwrap_err();
            assert!(e.contains(why), "{e}");
        }
    }
}
