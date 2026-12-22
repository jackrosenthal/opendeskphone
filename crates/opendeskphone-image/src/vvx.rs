//! Images for the Polycom VVX series:
//!
//! - `boot-image`: the loader's ELF as the Broadcom boot image that stock
//!   `BootL1` loads from the first good block of `loader`.
//! - `kernel-image`: a legacy uImage of a zImage with the model's DTB
//!   appended, as the loader boots from `kernel_a`, `kernel_b`, and
//!   `recovery`.
//! - `dsp-image`: a voice DSP image from a stock `.sip.ld` (see [`dsp`]).

use crate::edge_b::{uimage, write_uimage};
use crate::{Res, read, s, write};
use clap::Subcommand;
use odp_vvx_boot::bootblock::{self, BOOT_IMAGE_MAX};
use odp_vvx_boot::hwdesc::Board;
use odp_vvx_boot::ram::KERNEL_LOAD;
use opendeskphone_state::{Family, Model};
use std::path::PathBuf;

mod dsp;

#[allow(clippy::enum_variant_names)]
#[derive(Subcommand)]
pub enum VvxCmd {
    /// The loader's ELF -> the boot image for the `loader` partition
    BootImage {
        elf: PathBuf,
        #[arg(long)]
        out: PathBuf,
    },
    /// zImage + the model's DTB -> uImage for a kernel or recovery partition
    KernelImage {
        /// A VVX model, e.g., VVX400
        #[arg(long, value_parser = model)]
        model: Model,
        /// a.b.c, e.g., 3.5.0: goes into the image's name
        #[arg(long)]
        version: String,
        #[arg(long)]
        zimage: PathBuf,
        #[arg(long)]
        dtb: PathBuf,
        /// For the `recovery` partition, which takes a larger image
        #[arg(long)]
        recovery: bool,
        #[arg(long)]
        out: PathBuf,
    },
    /// A stock 5.x `.sip.ld` -> a voice DSP image of its application
    DspImage {
        sip_ld: PathBuf,
        /// Which of the application's images, counted from 0 in the order
        /// they are stored; needed where it holds more than one
        #[arg(long)]
        index: Option<usize>,
        #[arg(long)]
        out: PathBuf,
    },
}

fn models() -> impl Iterator<Item = Model> {
    Model::ALL.into_iter().filter(|m| m.family() == Family::Vvx)
}

fn model(name: &str) -> Res<Model> {
    models().find(|m| m.name() == name).ok_or_else(|| {
        let names: Vec<_> = models().map(Model::name).collect();
        format!("{name:?} is not one of {}", names.join(", "))
    })
}

pub fn run(cmd: VvxCmd) -> Res<()> {
    match cmd {
        VvxCmd::BootImage { elf, out } => {
            let image = bootblock::boot_image(&read(&elf)?)
                .map_err(|e| format!("{}: {e}", elf.display()))?;
            let id = bootblock::check_boot_image(&image)
                .map_err(s)?
                .ok_or("no loader id")?;
            write(&out, &image)?;
            println!(
                "{}: loader {id}, {} bytes ({} spare)",
                out.display(),
                image.len(),
                BOOT_IMAGE_MAX - image.len()
            );
        }
        VvxCmd::KernelImage {
            model,
            version,
            zimage,
            dtb,
            recovery,
            out,
        } => {
            let layout = Board::named(model.name())
                .ok_or_else(|| format!("{model} has no VVX flash layout"))?
                .layout;
            let max = if recovery {
                layout.recovery_image_max()
            } else {
                layout.image_max()
            };
            let image = uimage(
                model.name(),
                &version,
                &read(&zimage)?,
                &read(&dtb)?,
                KERNEL_LOAD,
                max,
            )?;
            write_uimage(&out, &image, max)?;
        }
        VvxCmd::DspImage { sip_ld, index, out } => {
            let (image, records) = dsp::image(&read(&sip_ld)?, index)
                .map_err(|e| format!("{}: {e}", sip_ld.display()))?;
            write(&out, &image)?;
            println!(
                "{}: {records} records, {:#x} bytes",
                out.display(),
                image.len()
            );
        }
    }
    Ok(())
}
