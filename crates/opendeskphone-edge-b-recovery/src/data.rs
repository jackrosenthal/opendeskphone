//! The phone's settings, from the `data` volume, read-only: the admin
//! password the web login checks, and the web server's certificate.

use std::ffi::CStr;

use odp_edge_b_boot::layout::{DATA, UBI};
use opendeskphone_config::nvstore::{self, ConfigStore};
use opendeskphone_config::{Nvdata, model};
use opendeskphone_hal::Mtd;
use opendeskphone_state::Model;
use rustix::mount::{MountFlags, UnmountFlags, mount, unmount};

const MOUNT: &str = "/nvdata";
const SOURCE: &str = "ubi0:data";

/// The settings in `data`, or the defaults when UBI or the volume is
/// missing or does not mount, or in a dry run, which leaves UBI alone.
/// UBI stays attached.
pub fn settings(mtd: &mut dyn Mtd, model: Model, dry_run: bool) -> ConfigStore {
    let records = match if dry_run {
        Err("a dry run".into())
    } else {
        read(mtd)
    } {
        Ok(records) => records,
        Err(e) => {
            log::warn!("settings: {e}; using the defaults");
            Vec::new()
        }
    };
    ConfigStore::open(records, model::defaults(model))
}

fn read(mtd: &mut dyn Mtd) -> Result<Vec<(nvstore::Kind, Vec<u8>)>, String> {
    mtd.ubi_attach(UBI.name).map_err(|e| e.to_string())?;
    let vols = mtd.ubi_volumes(UBI.name).map_err(|e| e.to_string())?;
    if !vols.iter().any(|v| v.name == DATA.name) {
        return Err(format!("{} has no volume {}", UBI.name, DATA.name));
    }
    mount(SOURCE, MOUNT, "ubifs", MountFlags::RDONLY, None::<&CStr>)
        .map_err(|e| format!("mount {SOURCE}: {e}"))?;
    let records = nvstore::read_records(&Nvdata::new(MOUNT));
    if let Err(e) = unmount(MOUNT, UnmountFlags::empty()) {
        log::warn!("unmount {MOUNT}: {e}");
    }
    records.map_err(|e| format!("reading {SOURCE}: {e}"))
}

/// Empties the `data` volume, which UBIFS formats at its next mount.
pub fn erase(mtd: &mut dyn Mtd) -> Result<(), String> {
    mtd.ubi_attach(UBI.name).map_err(|e| e.to_string())?;
    let mut vol = mtd.ubi_volume(DATA.name).map_err(|e| e.to_string())?;
    vol.start_update(0).map_err(|e| e.to_string())
}
