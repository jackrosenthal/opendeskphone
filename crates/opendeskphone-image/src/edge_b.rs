//! Images for the Poly Edge B10, B20, and B30:
//!
//! - `kernel-image`: a legacy uImage of a zImage with the model's DTB
//!   appended, as the loader boots from `kernel_a`, `kernel_b`, and
//!   `recovery`.
//! - `recovery-image`: the recovery program's ELF as such a uImage, for each
//!   half of `recovery`.
//! - `loader`: the loader's ELF as the image the stock preloader copies
//!   from a loader copy's block.

use crate::kernel::{DTB_MAGIC, ZIMAGE_MAGIC};
use crate::{Res, raw_image, read, s, write};
use clap::Subcommand;
use odp_boot0::uimage::{self, HEADER_LEN, Header, NAME_LEN};
use odp_edge_b_boot::image::KERNEL_RAM;
use odp_edge_b_boot::layout::{IMAGE_MAX, RECOVERY};
use opendeskphone_state::FirmwareVersion;
use std::path::{Path, PathBuf};

const MODELS: [&str; 3] = ["B10", "B20", "B30"];

#[derive(Subcommand)]
pub enum EdgeBCmd {
    /// zImage + the model's DTB -> uImage for a kernel or recovery partition
    KernelImage {
        /// B10, B20, or B30
        #[arg(long, value_parser = model)]
        model: &'static str,
        /// a.b.c, e.g., 3.5.0: goes into the image's name
        #[arg(long)]
        version: String,
        #[arg(long)]
        zimage: PathBuf,
        #[arg(long)]
        dtb: PathBuf,
        #[arg(long)]
        out: PathBuf,
    },
    /// The recovery program's ELF -> uImage for each half of `recovery`
    RecoveryImage {
        elf: PathBuf,
        /// a.b.c, e.g., 3.5.0: goes into the image's name
        #[arg(long)]
        version: String,
        #[arg(long)]
        out: PathBuf,
    },
    /// The loader's ELF -> its image for a loader copy's block
    Loader {
        elf: PathBuf,
        #[arg(long)]
        out: PathBuf,
    },
}

fn model(name: &str) -> Res<&'static str> {
    MODELS
        .into_iter()
        .find(|m| *m == name)
        .ok_or_else(|| format!("{name:?} is not one of {}", MODELS.join(", ")))
}

fn kernel_image(model: &str, version: &str, zimage: &[u8], dtb: &[u8]) -> Res<Vec<u8>> {
    uimage(
        model,
        version,
        zimage,
        dtb,
        KERNEL_RAM.start + HEADER_LEN as u32,
        IMAGE_MAX,
    )
}

/// A legacy uImage of `zimage` with `dtb` appended, named `ODP a.b.c
/// MODEL`, loaded and entered at `load`, at most `max` bytes long.
pub fn uimage(
    model: &str,
    version: &str,
    zimage: &[u8],
    dtb: &[u8],
    load: u32,
    max: u32,
) -> Res<Vec<u8>> {
    if zimage.get(0x24..0x28) != Some(&ZIMAGE_MAGIC.to_le_bytes()) {
        return Err("--zimage is not a zImage".into());
    }
    if dtb.get(..4) != Some(&DTB_MAGIC) {
        return Err("--dtb is not a devicetree blob".into());
    }
    wrap(&[zimage, dtb].concat(), version, model, load, max)
}

/// A legacy uImage of `data`, named `ODP a.b.c WHAT`, loaded and entered at
/// `load`, at most `max` bytes long.
pub fn wrap(data: &[u8], version: &str, what: &str, load: u32, max: u32) -> Res<Vec<u8>> {
    let v: FirmwareVersion = version.parse().map_err(s)?;
    let len = HEADER_LEN + data.len();
    if len > max as usize {
        return Err(format!("the image is {len} bytes; a partition takes {max}"));
    }
    let label = format!("ODP {}.{}.{} {what}", v.major, v.minor, v.patch);
    let mut name = [0; NAME_LEN];
    name[..label.len()].copy_from_slice(label.as_bytes());
    let h = Header {
        time: 0,
        size: data.len() as u32,
        load,
        entry: load,
        data_crc: uimage::data_crc(data),
        os: uimage::OS_LINUX,
        arch: uimage::ARCH_ARM,
        kind: uimage::TYPE_KERNEL,
        comp: uimage::COMP_NONE,
        name,
    };
    Ok([&h.to_bytes()[..], data].concat())
}

/// Writes a uImage from [`uimage`] to `out` and reports it.
pub fn write_uimage(out: &Path, image: &[u8], max: u32) -> Res<()> {
    write(out, image)?;
    let (h, _) = uimage::parse(image).map_err(s)?;
    println!(
        "{}: {:?}, {} bytes, load and entry {:#010x} ({} spare)",
        out.display(),
        String::from_utf8_lossy(h.name()),
        image.len(),
        h.entry,
        max as usize - image.len()
    );
    Ok(())
}

/// An ELF's bytes in memory, their address, and the size with `.bss`.
/// The entry must be the first byte.
fn program(elf: &Path) -> Res<(Vec<u8>, u32, u32)> {
    let (raw, load, entry, footprint) = raw_image(elf)?;
    if entry != load {
        return Err(format!(
            "{}: the entry {entry:#010x} is not the first byte, {load:#010x}",
            elf.display()
        ));
    }
    Ok((raw, load, footprint))
}

pub fn run(cmd: EdgeBCmd) -> Res<()> {
    match cmd {
        EdgeBCmd::KernelImage {
            model,
            version,
            zimage,
            dtb,
            out,
        } => {
            let image = kernel_image(model, &version, &read(&zimage)?, &read(&dtb)?)?;
            write_uimage(&out, &image, IMAGE_MAX)?;
        }
        EdgeBCmd::RecoveryImage { elf, version, out } => {
            let (raw, load, _) = program(&elf)?;
            let max = RECOVERY.second_half().size;
            let image = wrap(&raw, &version, "recovery", load, max)?;
            write_uimage(&out, &image, max)?;
        }
        EdgeBCmd::Loader { elf, out } => {
            let (raw, load, footprint) = program(&elf)?;
            write(&out, &raw)?;
            println!(
                "{}: {} bytes at {load:#010x}; {footprint:#x} bytes with .bss",
                out.display(),
                raw.len()
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zimage(len: usize) -> Vec<u8> {
        let mut z = vec![0; len];
        z[0x24..0x28].copy_from_slice(&ZIMAGE_MAGIC.to_le_bytes());
        z
    }

    #[test]
    fn kernel_image_boots_from_kernel_ram() {
        let dtb = [&DTB_MAGIC[..], &[1; 60]].concat();
        let image = kernel_image("B20", "3.4.0", &zimage(1000), &dtb).unwrap();
        let (h, data) = uimage::parse(&image).unwrap();
        assert_eq!(h.name(), b"ODP 3.4.0 B20");
        assert_eq!((h.load, h.entry), (0xcc00_0040, 0xcc00_0040));
        assert_eq!(data, [zimage(1000), dtb].concat());
        assert_eq!(
            odp_edge_b_boot::image::kind(&h),
            Some(odp_edge_b_boot::image::Kind::Kernel)
        );
    }

    #[test]
    fn kernel_image_too_big() {
        let big = zimage(IMAGE_MAX as usize - HEADER_LEN - 3);
        assert!(kernel_image("B10", "3.4.0", &big, &DTB_MAGIC).is_err());
        let fits = zimage(IMAGE_MAX as usize - HEADER_LEN - 4);
        assert!(kernel_image("B10", "3.4.0", &fits, &DTB_MAGIC).is_ok());
    }
}
