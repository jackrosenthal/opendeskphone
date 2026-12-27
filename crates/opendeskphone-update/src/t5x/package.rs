//! Open Desk Phone's `.rom`: the block `manifest`, then the blocks that the
//! manifest names, and a `version` block, the program that stock runs, at
//! any place.  Stock 96.86 streams only a file that starts with `version`.
//!
//! The manifest also names two blocks that only `odp-installer`'s migration
//! from stock 96.86.0.20 and later takes from the file: the boot loader,
//! which goes in front of stock's U-Boot, and the migration program.  An
//! installation checks both against the manifest and writes neither.

use std::io::Read;

use odp_t5x_boot::rootfs::KERNEL_MAX;
use odp_t5x_boot::uimage;
use opendeskphone_hal::Mtd;
use opendeskphone_ota::Target;
use opendeskphone_ota::proto::{Image, Manifest};
use opendeskphone_state::UpdatePhase;
use opendeskphone_yealink_image::reader::{Decoded, RomReader};
use opendeskphone_yealink_image::{BlockHeader, Kind};
use sha2::{Digest, Sha256};

use super::bank::{self, UIMAGE, Writer};
use super::image_error;
use crate::error::{Result, UpdateError};
use crate::slots::{PackageInfo, SlotImage, Written};

const MANIFEST: &str = "manifest";
/// More than a manifest needs, and little enough to hold.
const MANIFEST_MAX: u32 = 64 * 1024;
const ZIMAGE_MAGIC: [u8; 4] = 0x016f_2818u32.to_le_bytes();
const ZIMAGE_MAGIC_AT: usize = 0x24;

fn bad(what: impl Into<String>) -> UpdateError {
    UpdateError::Image(what.into())
}

pub(super) fn decode(data: &[u8]) -> Result<Manifest> {
    opendeskphone_ota::decode_manifest(data).map_err(|e| bad(e.to_string()))
}

/// What an image of the manifest is for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Role<'a> {
    Kernel,
    Stub,
    /// The device tree of a board.
    Tree(&'a str),
    Root,
    /// The loader for the place of stock's U-Boot, which the migration
    /// writes.
    Loader,
    /// The migration program, which the installer runs.
    Migration,
}

fn role(image: &Image) -> Result<Role<'_>> {
    match &image.target {
        Some(Target::KernelPart(k)) if k.stub => Ok(Role::Stub),
        Some(Target::KernelPart(k)) if k.board.is_empty() => Ok(Role::Kernel),
        Some(Target::KernelPart(k)) => Ok(Role::Tree(&k.board)),
        Some(Target::Volume(v)) if v.name == bank::ROOT => Ok(Role::Root),
        Some(Target::Loader(_)) => Ok(Role::Loader),
        Some(Target::MigrationProgram(_)) => Ok(Role::Migration),
        _ => Err(bad(format!("{}: not for a T5x phone", image.entry))),
    }
}

fn find<'a>(manifest: &'a Manifest, want: Role<'_>) -> Option<&'a Image> {
    let is = |i: &&Image| role(i).is_ok_and(|r| r == want);
    manifest.images.iter().find(is)
}

pub(super) fn slot_image(manifest: &Manifest) -> Result<SlotImage> {
    let part = |role, what| {
        let image = find(manifest, role).ok_or_else(|| bad(format!("no {what}")))?;
        let sha = image.sha256[..].try_into().expect("a checked manifest");
        Ok::<_, UpdateError>((image.size, sha))
    };
    let (kernel_size, kernel_sha256) = part(Role::Kernel, "kernel")?;
    let (rootfs_size, rootfs_sha256) = part(Role::Root, "root file system")?;
    Ok(SlotImage {
        kernel_size,
        kernel_sha256,
        rootfs_size,
        rootfs_sha256,
    })
}

pub(super) fn version(manifest: &Manifest) -> String {
    let v = &manifest.version;
    format!("{}.{}.{}", v.major, v.minor, v.patch)
}

pub(super) fn info(manifest: &Manifest) -> Result<PackageInfo> {
    Ok(PackageInfo {
        models: manifest.models.iter().map(|m| m.name.clone()).collect(),
        version: version(manifest),
        image: slot_image(manifest)?,
    })
}

/// Reads the manifest, the first block of `rom` but for the program that
/// stock runs; returns the manifest and its bytes.
pub(super) fn manifest<R: Read>(rom: &mut RomReader<R>) -> Result<(Manifest, Vec<u8>)> {
    let mut block = rom.next_block().map_err(image_error)?;
    if block.as_ref().is_some_and(|b| b.kind == Kind::TOOL) {
        block = rom.next_block().map_err(image_error)?;
    }
    let block = block
        .filter(|b| b.name.is(MANIFEST) && b.length <= MANIFEST_MAX)
        .ok_or_else(|| bad("the file does not start with the manifest"))?;
    let mut data = Vec::new();
    Decoded::new(&mut *rom, &block)
        .map_err(image_error)?
        .read_to_end(&mut data)?;
    Ok((decode(&data)?, data))
}

/// Reads the rest of `rom`, of which [`manifest`] read the start, and checks
/// every block against the manifest.  With `to`, writes the firmware for
/// `board` into that partition, and reads the partition back.
pub(super) fn read<R: Read>(
    mtd: &mut dyn Mtd,
    mut rom: RomReader<R>,
    (manifest, manifest_data): &(Manifest, Vec<u8>),
    board: &str,
    to: Option<&'static str>,
    phase: &mut dyn FnMut(UpdatePhase),
) -> Result<Vec<Written>> {
    for image in &manifest.images {
        // The checks of the sizes below cover the first image of a role.
        if !find(manifest, role(image)?).is_some_and(|first| std::ptr::eq(first, image)) {
            return Err(bad(format!("{}: a second image of its kind", image.entry)));
        }
    }
    let need = |role, what: &str| {
        find(manifest, role).ok_or_else(|| bad(format!("the file has no {what}")))
    };
    let root = need(Role::Root, "root file system")?;
    let kernel_size = need(Role::Kernel, "kernel")?
        .size
        .saturating_add(need(Role::Stub, "entry stub")?.size)
        .saturating_add(need(Role::Tree(board), &format!("device tree for the {board}"))?.size);
    if kernel_size > KERNEL_MAX {
        return Err(bad(format!("the kernel has {kernel_size} bytes")));
    }
    if let Some(part) = to {
        bank::check_room(mtd, part, root.size)?;
    }

    let mut parts = Parts::default();
    let mut target = to.map(|part| (mtd, part));
    let mut writer = None;
    let mut left: Vec<&Image> = manifest.images.iter().collect();
    while let Some(block) = rom.next_block().map_err(image_error)? {
        if block.kind == Kind::TOOL {
            continue;
        }
        let i = left
            .iter()
            .position(|i| block.name.is(&i.entry))
            .ok_or_else(|| {
                bad(format!(
                    "{}: a block the manifest does not name",
                    block.name
                ))
            })?;
        let image = left.swap_remove(i);
        let mut data = Checked::new(&mut rom, &block, image)?;
        match role(image)? {
            Role::Kernel => {
                parts.kernel = data.whole()?;
                let magic = parts.kernel.get(ZIMAGE_MAGIC_AT..ZIMAGE_MAGIC_AT + 4);
                if magic != Some(&ZIMAGE_MAGIC) {
                    return Err(bad("the kernel is not a zImage"));
                }
            }
            Role::Stub => parts.stub = data.whole()?,
            Role::Tree(b) if b == board => parts.tree = data.whole()?,
            Role::Tree(_) => {}
            // Checked against the manifest by `finish`, and left out.
            Role::Loader | Role::Migration => {}
            Role::Root => {
                if parts.kernel.is_empty() || parts.stub.is_empty() || parts.tree.is_empty() {
                    return Err(bad("the root file system comes before the kernel"));
                }
                if let Some((mtd, part)) = target.take() {
                    let mut w = Writer::format(mtd, part, image.size, |percent| {
                        phase(UpdatePhase::Erasing { percent })
                    })?;
                    phase(UpdatePhase::WritingKernel { percent: 0 });
                    // Freed before the root file system, for a phone that
                    // runs stock has little memory.
                    let parts = std::mem::take(&mut parts);
                    w.file(UIMAGE, |out| parts.write(out, &version(manifest)))?;
                    drop(parts);
                    w.root(&mut data, image.size, |percent| {
                        phase(UpdatePhase::WritingRootfs { percent })
                    })?;
                    writer = Some(w);
                }
            }
        }
        data.finish()?;
    }
    rom.finish().map_err(image_error)?;
    if to.is_some() {
        phase(UpdatePhase::Verifying { percent: 0 });
    }
    if let Some(image) = left.first() {
        return Err(bad(format!("the file ends before {}", image.entry)));
    }
    match writer {
        Some(mut w) => {
            w.manifest(manifest_data)?;
            w.finish()
        }
        None => Ok(Vec::new()),
    }
}

#[derive(Default)]
struct Parts {
    stub: Vec<u8>,
    kernel: Vec<u8>,
    tree: Vec<u8>,
}

impl Parts {
    fn write(&self, out: &mut dyn std::io::Write, version: &str) -> Result<()> {
        uimage::write(out, &self.stub, &self.kernel, &self.tree, version).map_err(|e| match e {
            odp_t5x_boot::Error::Io(e) => UpdateError::Io(e),
            e => bad(e.to_string()),
        })
    }
}

/// A block's data, compared with the manifest's size and SHA-256 by
/// [`Checked::finish`].
struct Checked<'a, R> {
    data: Decoded<&'a mut RomReader<R>>,
    image: &'a Image,
    len: u64,
    sha: Sha256,
}

impl<'a, R: Read> Checked<'a, R> {
    fn new(rom: &'a mut RomReader<R>, block: &BlockHeader, image: &'a Image) -> Result<Self> {
        Ok(Checked {
            data: Decoded::new(rom, block).map_err(image_error)?,
            image,
            len: 0,
            sha: Sha256::new(),
        })
    }

    /// The whole data, in a buffer of the manifest's size.
    fn whole(&mut self) -> Result<Vec<u8>> {
        let mut out = vec![0; self.image.size as usize];
        self.read_exact(&mut out)?;
        Ok(out)
    }

    fn finish(mut self) -> Result<()> {
        std::io::copy(&mut self, &mut std::io::sink())?;
        if self.len != self.image.size || self.sha.finalize()[..] != self.image.sha256[..] {
            return Err(bad(format!(
                "{} does not match the manifest",
                self.image.entry
            )));
        }
        Ok(())
    }
}

impl<R: Read> Read for Checked<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.data.read(buf)?;
        self.sha.update(&buf[..n]);
        self.len += n as u64;
        Ok(n)
    }
}
