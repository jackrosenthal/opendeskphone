//! The phone's settings, from the data volume, read-only: the admin
//! password the web login checks, and the web server's certificate.

use std::ffi::CStr;

use opendeskphone_config::nvstore::{self, ConfigStore};
use opendeskphone_config::{Nvdata, model};
use opendeskphone_hal::Mtd;
use opendeskphone_state::Model;
use rustix::mount::{MountFlags, UnmountFlags, mount, unmount};

const MOUNT: &str = "/nvdata";

/// Where the settings are.
#[derive(Clone, Copy)]
pub struct Volumes {
    /// The UBI partition.
    pub ubi: &'static str,
    /// The settings' volume, on `ubi0`.
    pub data: &'static str,
    /// Why UBI stays detached, if it does.
    pub keep: Option<&'static str>,
}

/// The settings in the data volume, or the defaults when UBI or the volume
/// is missing or does not mount, or UBI stays detached.  UBI stays
/// attached.
pub fn settings(mtd: &mut dyn Mtd, volumes: &Volumes, model: Model) -> ConfigStore {
    let records = match volumes.keep {
        Some(why) => Err(why.to_string()),
        None => read(mtd, volumes),
    };
    let records = records.unwrap_or_else(|e| {
        log::warn!("settings: {e}; using the defaults");
        Vec::new()
    });
    ConfigStore::open(records, model::defaults(model))
}

fn read(mtd: &mut dyn Mtd, volumes: &Volumes) -> Result<Vec<(nvstore::Kind, Vec<u8>)>, String> {
    let (ubi, data) = (volumes.ubi, volumes.data);
    mtd.ubi_attach(ubi).map_err(|e| e.to_string())?;
    let vols = mtd.ubi_volumes(ubi).map_err(|e| e.to_string())?;
    if !vols.iter().any(|v| v.name == data) {
        return Err(format!("{ubi} has no volume {data}"));
    }
    let source = format!("ubi0:{data}");
    mount(
        source.as_str(),
        MOUNT,
        "ubifs",
        MountFlags::RDONLY,
        None::<&CStr>,
    )
    .map_err(|e| format!("mount {source}: {e}"))?;
    let records = nvstore::read_records(&Nvdata::new(MOUNT));
    if let Err(e) = unmount(MOUNT, UnmountFlags::empty()) {
        log::warn!("unmount {MOUNT}: {e}");
    }
    records.map_err(|e| format!("reading {source}: {e}"))
}

/// Empties the data volume, which UBIFS formats at its next mount.
pub fn erase(mtd: &mut dyn Mtd, volumes: &Volumes) -> Result<(), String> {
    mtd.ubi_attach(volumes.ubi).map_err(|e| e.to_string())?;
    let mut vol = mtd.ubi_volume(volumes.data).map_err(|e| e.to_string())?;
    vol.start_update(0).map_err(|e| e.to_string())
}
