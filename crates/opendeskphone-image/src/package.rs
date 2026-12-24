//! `package`: an Open Desk Phone OTA package (the `opendeskphone-ota`
//! crate) from images and their targets.

use crate::{Res, read, s};
use clap::Args;
use opendeskphone_ota::proto::{Loader, MigrationProgram, Partition, Version, Volume};
use opendeskphone_ota::{Input, Target};
use opendeskphone_state::FirmwareVersion;
use std::path::PathBuf;

#[derive(Args)]
pub struct Package {
    /// A model the package installs on, e.g., B10; repeat for each
    #[arg(long = "model", required = true)]
    models: Vec<String>,
    /// a.b.c or a_b_c, e.g., 3.4.4
    #[arg(long)]
    version: String,
    /// The oldest boot loader the images run on, a.b.c
    #[arg(long)]
    min_loader: Option<String>,
    /// An image, in installation order: its entry in the package, its
    /// target, and its file.  TARGET is partition:NAME or volume:NAME, each
    /// optionally followed by :slotted, loader, or migration-program.  A
    /// partition's image for one board variant adds @VARIANT
    #[arg(
        long = "image",
        num_args = 3,
        value_names = ["ENTRY", "TARGET", "FILE"],
        required = true
    )]
    images: Vec<String>,
    #[arg(long)]
    out: PathBuf,
}

fn target(spec: &str) -> Res<Target> {
    let err = || {
        format!(
            "bad target {spec:?} (expected partition:NAME[:slotted][@VARIANT], volume:NAME[:slotted], loader, or migration-program)"
        )
    };
    let (spec, variant) = match spec.split_once('@') {
        Some((_, "")) => return Err(err()),
        Some((spec, variant)) => (spec, variant),
        None => (spec, ""),
    };
    let parts: Vec<&str> = spec.split(':').collect();
    let (kind, name, slotted) = match parts[..] {
        ["loader"] if variant.is_empty() => return Ok(Loader::default().into()),
        ["migration-program"] if variant.is_empty() => {
            return Ok(MigrationProgram::default().into());
        }
        [kind, name] => (kind, name, false),
        [kind, name, "slotted"] => (kind, name, true),
        _ => return Err(err()),
    };
    if name.is_empty() {
        return Err(err());
    }
    let name = name.to_owned();
    match kind {
        "partition" => Ok(Partition {
            name,
            slotted,
            variant: variant.into(),
            ..Default::default()
        }
        .into()),
        "volume" if variant.is_empty() => Ok(Volume {
            name,
            slotted,
            ..Default::default()
        }
        .into()),
        _ => Err(err()),
    }
}

pub(crate) fn version(v: &FirmwareVersion) -> Version {
    Version {
        major: v.major.into(),
        minor: v.minor.into(),
        patch: v.patch.into(),
        ..Default::default()
    }
}

pub fn run(p: Package) -> Res<()> {
    let v: FirmwareVersion = p.version.parse().map_err(s)?;
    let min_loader = match &p.min_loader {
        Some(m) => Some(version(&m.parse().map_err(s)?)),
        None => None,
    };
    let mut images = Vec::new();
    for [entry, target_spec, file] in p.images.as_chunks::<3>().0 {
        images.push((entry, target(target_spec)?, read(file.as_ref())?));
    }
    let inputs: Vec<Input> = images
        .iter()
        .map(|(entry, target, data)| Input {
            entry,
            target: target.clone(),
            data,
        })
        .collect();
    let models: Vec<&str> = p.models.iter().map(String::as_str).collect();
    let io = |e: std::io::Error| format!("{}: {e}", p.out.display());
    let file = std::fs::File::create(&p.out).map_err(io)?;
    opendeskphone_ota::write(&file, &models, version(&v), min_loader, &inputs).map_err(s)?;
    let len = file.metadata().map_err(io)?.len();
    println!(
        "{}: {} {v}, {} images ({} bytes)",
        p.out.display(),
        models.join(", "),
        inputs.len(),
        len
    );
    Ok(())
}
