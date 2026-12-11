//! Images for the Grandstream HT502, HT503, GXW4004, and GXW4008, from
//! the firmware's ELF images:
//!
//! - `bundle`: `<stem>fw.bin`, the golden image and the application for one
//!   model, which the stock firmware's updater installs over stock firmware
//!   and odp-smol installs as an update.
//! - `unpack`: decrypts a bundle or a single Grandstream update file.
//!
//! The formats and the stock installer's rules are in the
//! `opendeskphone-ht5xx-image` crate's documentation.

use crate::{Res, read, s, write};
use clap::Subcommand;
use object::{Object, ObjectSegment};
use odp_smol_image::slot::{self, Version};
use opendeskphone_ht5xx_image::build::{self, Image};
use opendeskphone_ht5xx_image::{MODELS, Model, gs, uimage};
use std::path::{Path, PathBuf};

#[derive(Subcommand)]
pub enum Ht5xxCmd {
    /// Golden and application ELFs -> <stem>fw.bin
    Bundle {
        /// HT502, HT503, GXW4004, or GXW4008
        #[arg(long, value_parser = model)]
        model: &'static Model,
        #[arg(long)]
        golden: PathBuf,
        #[arg(long)]
        app: PathBuf,
        /// a.b.c, e.g., 3.2.0
        #[arg(long)]
        version: String,
        /// Build time (seconds since 1970) for the image headers [default: 0]
        #[arg(long, env = "SOURCE_DATE_EPOCH")]
        epoch: Option<u64>,
        #[arg(long)]
        out: PathBuf,
    },
    /// Decrypt a bundle (<stem>fw.bin) or an update file (<stem>*a.bin) into a directory
    Unpack {
        file: PathBuf,
        #[arg(long)]
        out: PathBuf,
    },
}

fn model(name: &str) -> Res<&'static Model> {
    Model::from_name(name).ok_or_else(|| {
        let names: Vec<_> = MODELS.iter().map(|m| m.name).collect();
        format!("{name:?} is not one of {}", names.join(", "))
    })
}

fn version(v: &str) -> Res<u32> {
    slot::parse_version(v).ok_or_else(|| format!("{v:?} is not a version (a.b.c, each 0-255)"))
}

/// The ELF's loadable bytes as one image from its lowest address.
fn raw_image(path: &Path) -> Res<(Vec<u8>, u32, u32, u32)> {
    let data = read(path)?;
    let elf = object::File::parse(&*data).map_err(|e| format!("{}: {e}", path.display()))?;
    let segs: Vec<_> = elf.segments().collect();
    let load = segs
        .iter()
        .filter(|g| g.size() > 0)
        .map(|g| g.address())
        .min()
        .ok_or_else(|| format!("{}: no loadable segment", path.display()))?;
    let mut raw = Vec::new();
    let mut end = load;
    for g in &segs {
        let bytes = g.data().map_err(s)?;
        let at = (g.address() - load) as usize;
        if !bytes.is_empty() {
            raw.resize(raw.len().max(at + bytes.len()), 0);
            raw[at..at + bytes.len()].copy_from_slice(bytes);
        }
        end = end.max(g.address() + g.size());
    }
    Ok((raw, load as u32, elf.entry() as u32, (end - load) as u32))
}

pub fn run(cmd: Ht5xxCmd) -> Res<()> {
    match cmd {
        Ht5xxCmd::Bundle {
            model,
            golden,
            app,
            version: v,
            epoch,
            out,
        } => {
            let (golden_raw, load, entry, footprint) = raw_image(&golden)?;
            let golden_img = Image {
                raw: &golden_raw,
                load,
                entry,
                footprint,
            };
            let (app_raw, load, entry, app_footprint) = raw_image(&app)?;
            let app_img = Image {
                raw: &app_raw,
                load,
                entry,
                footprint: app_footprint,
            };
            let v = version(&v)?;
            let data =
                build::bundle(model, &golden_img, &app_img, v, epoch.unwrap_or(0)).map_err(s)?;
            write(&out, &data)?;
            let entries = gs::unpack_bundle(&data).map_err(s)?;
            let (golden, slot) = (entries[1].actual_size, entries[2].actual_size);
            println!(
                "{}: odp-smol {} for the {} (model key {:#06x})\n  golden: {} bytes compressed from {} ({} spare in core); {:#x} bytes with .bss\n  application: {} bytes compressed from {} ({} spare in a slot), load {load:#010x}, entry {entry:#010x}",
                out.display(),
                Version(v),
                model.name,
                model.key,
                golden,
                golden_raw.len(),
                build::GOLDEN_MAX - golden as usize,
                footprint,
                slot,
                app_raw.len(),
                build::SLOT_MAX - slot as usize,
            );
        }
        Ht5xxCmd::Unpack { file, out } => {
            let data = read(&file)?;
            std::fs::create_dir_all(&out).map_err(|e| format!("{}: {e}", out.display()))?;
            let files = if gs::is_bundle(&data) {
                gs::unpack_bundle(&data)
                    .map_err(s)?
                    .into_iter()
                    .map(|e| (e.name, e.data))
                    .collect()
            } else {
                let name = file.file_name().unwrap().to_string_lossy().into_owned();
                vec![(name, &data[..])]
            };
            for (name, data) in files {
                if data.is_empty() {
                    println!("{name}: empty");
                    continue;
                }
                let (h, body) = gs::decrypt_file(data).map_err(|e| format!("{name}: {e}"))?;
                let body = &body[..h.size_used as usize];
                let stem = name.strip_suffix(".bin").unwrap_or(&name);
                write(&out.join(format!("{stem}.hdr")), &h.to_bytes())?;
                write(&out.join(format!("{stem}.body")), body)?;
                print!(
                    "{name}: id {}, version {:#010x}, {} of {} bytes, {:04}-{:02}-{:02} {:02}:{:02}, model {:#06x}, mask {:#06x}",
                    h.id,
                    h.version,
                    h.size_used,
                    h.size,
                    h.year,
                    h.month,
                    h.day,
                    h.hour,
                    h.minute,
                    h.model_key,
                    h.fw_ver_mask
                );
                match uimage::parse(body) {
                    Ok((u, _)) => println!(
                        "; uImage {:?}, load {:#010x}, entry {:#010x}",
                        String::from_utf8_lossy(u.name()),
                        u.load,
                        u.entry
                    ),
                    Err(_) => println!(),
                }
            }
        }
    }
    Ok(())
}
