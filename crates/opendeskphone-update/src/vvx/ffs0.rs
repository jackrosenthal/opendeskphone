//! Stock's `/ffs0`: UBIFS of format version 4, without compression, on
//! volume `UserFiles` of the UBI device in stock's `ubi-nand`, with each
//! block's VID header at 2048.  A `UserFiles` that mounts keeps stock's
//! settings, and only the application changes; otherwise the range is
//! erased and formatted.  The application is the `Application` element's
//! xz tar in `.phone.d`, the element's first 0x920 bytes in `phone.app`,
//! and `phone.id2` and `phone.id3`, which tell stock the application is in
//! place.

use std::fs;
use std::io;
use std::path::Path;

use crc::{CRC_32_ISO_HDLC, Crc};
use odp_vvx_boot::layout::BLOCK;
use opendeskphone_hal::Mtd;
use opendeskphone_state::UpdatePhase;

use super::chip::Chip;
use super::restore::Phoned;
use crate::error::{Result, UpdateError};
use crate::slots::UBI;

/// Stock's `ubi-nand`, as a partition of ODP's `ubi` while written.
const PART: &str = "ffs0";
const VOLUME: &str = "UserFiles";
const VID_HDR_OFFSET: u32 = 2048;
const UBIFS_OPTIONS: &str = "compr=none";
const UBIFS_VERSION: u32 = 4;
const APP_DIR: &str = ".phone.d";
/// The files of the application, which stock removes before a write.
const APP_FILES: [&str; 4] = ["phone.app", "phone.id", "phone.id2", "phone.id3"];
/// `phone.app`'s bytes of the element.
const APP_HEAD: usize = 0x920;
/// `phone.id2`'s bytes of the file.
const ID2_LEN: usize = 0x200;

/// zlib's `crc32(0xffffffff, ...)`.
const ID2_CRC: Crc<u32> = Crc::<u32>::new(&crc::Algorithm {
    init: 0,
    ..CRC_32_ISO_HDLC
});

/// The value of `phone.id2` for `file`.
pub(crate) fn id2(file: &[u8]) -> u32 {
    match ID2_CRC.checksum(&file[..file.len().min(ID2_LEN)]) {
        0xffff_ffff => 0,
        c => c,
    }
}

/// Writes `/ffs0` with `app`, the `Application` element of `file`, or
/// without an application, mounting `UserFiles` at `dir`.  ODP's UBI is
/// detached.
pub(crate) fn write(
    mtd: &mut dyn Mtd,
    p: &Phoned,
    dir: &Path,
    file: &[u8],
    app: Option<&[u8]>,
    phase: &mut dyn FnMut(UpdatePhase),
) -> Result<()> {
    let range = p.stock.ubi();
    let offset = u64::from(range.offset - p.flash.ubi.offset);
    mtd.add_partition(UBI, PART, offset, u64::from(range.size))?;
    let r = (|| {
        fs::create_dir_all(dir).map_err(at(dir))?;
        if keeps(mtd, dir) {
            log::info!("/ffs0: {VOLUME} mounts; replacing the application");
        } else {
            log::info!("/ffs0: {VOLUME} does not mount; formatting");
            let _ = mtd.ubi_detach(PART);
            let mut chip = Chip::open(mtd, p.flash)?;
            let first = range.offset / BLOCK;
            let blocks = chip.good(first..first + range.size / BLOCK)?;
            phase(UpdatePhase::Erasing { percent: 0 });
            for (i, &b) in blocks.iter().enumerate() {
                chip.erase(b)?;
                phase(UpdatePhase::Erasing {
                    percent: crate::flash::percent(i as u64 + 1, blocks.len() as u64),
                });
            }
            drop(chip);
            mtd.ubi_attach_with(PART, VID_HDR_OFFSET)?;
            mtd.ubi_create_volume(PART, 0, VOLUME, None, false)?;
            mtd.ubifs_mount(VOLUME, dir, UBIFS_OPTIONS, Some(UBIFS_VERSION))?;
        }
        phase(UpdatePhase::WritingRootfs { percent: 0 });
        let written = application(dir, file, app);
        let unmounted = mtd.ubifs_unmount(dir);
        cleaned_up(written, unmounted)
    })();
    let cleanup = mtd
        .ubi_detach(PART)
        .and_then(|()| mtd.delete_partition(UBI, PART));
    cleaned_up(r, cleanup)
}

/// Whether `UserFiles` attaches and mounts at `dir`.
fn keeps(mtd: &mut dyn Mtd, dir: &Path) -> bool {
    mtd.ubi_attach_with(PART, VID_HDR_OFFSET).is_ok()
        && mtd
            .ubi_volumes(PART)
            .is_ok_and(|v| v.iter().any(|v| v.name == VOLUME))
        && mtd
            .ubifs_mount(VOLUME, dir, UBIFS_OPTIONS, Some(UBIFS_VERSION))
            .is_ok()
}

/// Replaces the application in the mounted `/ffs0` at `dir`.
fn application(dir: &Path, file: &[u8], app: Option<&[u8]>) -> Result<()> {
    let phone = dir.join(APP_DIR);
    match fs::remove_dir_all(&phone) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(at(&phone)(e)),
        _ => {}
    }
    for name in APP_FILES {
        let path = dir.join(name);
        match fs::remove_file(&path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(at(&path)(e)),
            _ => {}
        }
    }
    let Some(app) = app else {
        return Ok(());
    };
    let e = odp_vvx_boot::stock::Element::parse(app).expect("checked");
    fs::create_dir(&phone).map_err(at(&phone))?;
    set_mode(&phone)?;
    let xz = lzma_rust2::XzReader::new(e.payload().unwrap_or_default(), true);
    let mut tar = tar::Archive::new(xz);
    tar.set_preserve_permissions(true);
    tar.set_preserve_ownerships(false);
    tar.unpack(&phone)
        .map_err(|e| UpdateError::Image(format!("the Application's tar file: {e}")))?;
    let files: [(&str, &[u8]); 3] = [
        ("phone.app", &app[..app.len().min(APP_HEAD)]),
        ("phone.id2", &id2(file).to_le_bytes()),
        ("phone.id3", &u32::MAX.to_le_bytes()),
    ];
    for (name, data) in files {
        let path = dir.join(name);
        fs::write(&path, data).map_err(at(&path))?;
    }
    Ok(())
}

#[cfg(unix)]
fn set_mode(dir: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).map_err(at(dir))
}

/// An I/O error at `path`.
fn at(path: &Path) -> impl Fn(io::Error) -> UpdateError + '_ {
    move |e| UpdateError::Io(io::Error::new(e.kind(), format!("{}: {e}", path.display())))
}

/// `r`, or the failure of `cleanup`, which followed `r`, when `r` is a
/// success.
fn cleaned_up<T>(r: Result<T>, cleanup: opendeskphone_hal::Result<()>) -> Result<T> {
    match (r, cleanup) {
        (r, Ok(())) => r,
        (Ok(_), Err(e)) => Err(e.into()),
        (Err(e), Err(c)) => {
            log::warn!("/ffs0: cleaning up after {e}: {c}");
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn id2_is_zlibs_crc32_of_the_first_512_bytes() {
        let file: Vec<u8> = (0..0x300u32).map(|i| (i % 251) as u8).collect();
        assert_eq!(super::id2(&file), 0x307c_a8a7);
    }
}
