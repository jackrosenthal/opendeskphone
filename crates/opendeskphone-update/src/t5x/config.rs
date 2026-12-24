//! Stock's settings partition, `cfg`, whose UBI volume `config` Open Desk
//! Phone shares.

use opendeskphone_hal::Mtd;

use super::bank::TempDir;
use crate::error::Result;
use crate::flash::{self, OnBlockFailure};

const PARTITION: &str = "cfg";
const VOLUME: &str = "config";
/// The newest format that stock's kernel writes to.
const UBIFS_VERSION: u32 = 4;
/// The compression that stock's kernel reads.
const UBIFS_OPTIONS: &str = "compr=lzo";

/// Erases `cfg`, with all of stock's settings and certificates, and makes an
/// empty volume `config` that stock mounts too.  The volume must not be
/// mounted.
pub fn format_config(mtd: &mut dyn Mtd) -> Result<()> {
    mtd.ubi_detach(PARTITION)?;
    let mut part = mtd.open(PARTITION)?;
    flash::erase_all(part.as_mut(), OnBlockFailure::MarkBad, |_, _| {})?;
    drop(part);
    mtd.ubi_attach(PARTITION)?;
    mtd.ubi_create_volume(PARTITION, 0, VOLUME, None, false)?;
    let dir = TempDir::new()?;
    mtd.ubifs_mount_on(
        PARTITION,
        VOLUME,
        dir.path(),
        UBIFS_OPTIONS,
        false,
        Some(UBIFS_VERSION),
    )?;
    mtd.ubifs_unmount(dir.path())?;
    log::warn!("{PARTITION}: formatted, without stock's settings and certificates");
    Ok(())
}
