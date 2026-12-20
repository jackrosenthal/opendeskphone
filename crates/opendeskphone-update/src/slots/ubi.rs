//! The UBI device in `ubi`, which nothing attaches for recovery.

use opendeskphone_hal::{Mtd, UbiVolumeInfo};
use opendeskphone_state::UpdatePhase;

use super::{UBI, Volume};
use crate::error::Result;
use crate::flash::{self, OnBlockFailure};

/// Attaches the UBI device and keeps it when it holds `volumes`, in id
/// order with the data volume last; otherwise formats `ubi` and creates
/// them.  Returns whether it formatted.
pub(crate) fn prepare(
    mtd: &mut dyn Mtd,
    volumes: &[Volume],
    phase: &mut dyn FnMut(UpdatePhase),
) -> Result<bool> {
    let data = volumes.last().expect("a data volume").name;
    match mtd.ubi_attach(UBI).and_then(|()| mtd.ubi_volumes(UBI)) {
        Ok(vols) if is_layout(volumes, &vols) => {
            log::info!("{UBI}: the UBI device holds the layout's volumes");
            return Ok(false);
        }
        Ok(vols) => {
            let names: Vec<_> = vols.iter().map(|v| v.name.as_str()).collect();
            log::warn!(
                "{UBI}: the UBI device's volumes ({}) are not the layout's; formatting, which \
                 erases the {data} volume",
                names.join(", "),
            );
        }
        Err(e) => log::warn!(
            "{UBI}: no UBI device attaches ({e}); formatting, which erases any {data} volume"
        ),
    }
    mtd.ubi_detach(UBI)?;
    let mut part = mtd.open(UBI)?;
    phase(UpdatePhase::Erasing { percent: 0 });
    flash::erase_all(part.as_mut(), OnBlockFailure::MarkBad, |d, t| {
        phase(UpdatePhase::Erasing {
            percent: flash::percent(d, t),
        })
    })?;
    drop(part);
    mtd.ubi_attach(UBI)?;
    for v in volumes {
        mtd.ubi_create_volume(UBI, v.id, v.name, v.bytes, v.is_static)?;
    }
    let names: Vec<_> = volumes.iter().map(|v| v.name).collect();
    log::info!("{UBI}: formatted, with volumes {}", names.join(", "));
    Ok(true)
}

fn is_layout(volumes: &[Volume], vols: &[UbiVolumeInfo]) -> bool {
    vols.len() == volumes.len()
        && volumes.iter().all(|v| {
            vols.iter().any(|x| {
                x.id == v.id
                    && x.name == v.name
                    && x.is_static == v.is_static
                    && v.bytes.is_none_or(|b| x.size == b)
            })
        })
}
