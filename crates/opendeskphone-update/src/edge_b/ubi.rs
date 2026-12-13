//! The UBI device in `ubi`, which nothing attaches for recovery.

use odp_edge_b_boot::Slot;
use odp_edge_b_boot::layout::{DATA, ROOTFS_A, ROOTFS_B, UBI, VOLUMES, Volume};
use opendeskphone_hal::{Mtd, UbiVolumeInfo};
use opendeskphone_state::UpdatePhase;

use crate::error::Result;
use crate::flash::{self, OnBlockFailure};

pub(crate) const fn rootfs(slot: Slot) -> Volume {
    match slot {
        Slot::A => ROOTFS_A,
        Slot::B => ROOTFS_B,
    }
}

/// Attaches the UBI device and keeps it when it holds the layout's
/// volumes; otherwise formats `ubi` and creates them.  Returns whether it
/// formatted.
pub(crate) fn prepare(mtd: &mut dyn Mtd, phase: &mut dyn FnMut(UpdatePhase)) -> Result<bool> {
    match mtd
        .ubi_attach(UBI.name)
        .and_then(|()| mtd.ubi_volumes(UBI.name))
    {
        Ok(vols) if is_layout(&vols) => {
            log::info!("{}: the UBI device holds the layout's volumes", UBI.name);
            return Ok(false);
        }
        Ok(vols) => {
            let names: Vec<_> = vols.iter().map(|v| v.name.as_str()).collect();
            log::warn!(
                "{}: the UBI device's volumes ({}) are not the layout's; formatting, which \
                 erases the {} volume",
                UBI.name,
                names.join(", "),
                DATA.name
            );
        }
        Err(e) => log::warn!(
            "{}: no UBI device attaches ({e}); formatting, which erases any {} volume",
            UBI.name,
            DATA.name
        ),
    }
    mtd.ubi_detach(UBI.name)?;
    let mut part = mtd.open(UBI.name)?;
    phase(UpdatePhase::Erasing { percent: 0 });
    flash::erase_all(part.as_mut(), OnBlockFailure::MarkBad, |d, t| {
        phase(UpdatePhase::Erasing {
            percent: flash::percent(d, t),
        })
    })?;
    drop(part);
    mtd.ubi_attach(UBI.name)?;
    for v in VOLUMES {
        mtd.ubi_create_volume(UBI.name, v.id, v.name, v.bytes(), v.is_static)?;
    }
    let names: Vec<_> = VOLUMES.iter().map(|v| v.name).collect();
    log::info!("{}: formatted, with volumes {}", UBI.name, names.join(", "));
    Ok(true)
}

fn is_layout(vols: &[UbiVolumeInfo]) -> bool {
    vols.len() == VOLUMES.len()
        && VOLUMES.iter().all(|v| {
            vols.iter().any(|x| {
                x.id == v.id
                    && x.name == v.name
                    && x.is_static == v.is_static
                    && v.bytes().is_none_or(|b| x.size == b)
            })
        })
}
