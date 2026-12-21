//! The Edge B's recovery system: the `/init` of the recovery image, on
//! `opendeskphone_slot_recovery`.  The recovery first finishes a write of
//! mtd0 that a restart cut, and the beacon ends with `block0=` and what
//! block 0 holds.

use odp_edge_b_boot::layout::{DATA, FACTORY, MFD_MODEL, MFD_MODEL_LEN, UBI};
use odp_edge_b_boot::store::Record;
use opendeskphone_hal::Mtd;
use opendeskphone_net::{MacAddr, NetConfig};
use opendeskphone_slot_recovery::{self as recovery, Flash, Phone, Platform, Recovery};
use opendeskphone_state::{Family, Model};
use opendeskphone_update::edge_b;

fn main() {
    let (cmdline, mut mtd) = recovery::init();
    let Some(model) = detect(mtd.as_mut()) else {
        recovery::halt("neither the manufacturing data nor the devicetree names an Edge B model");
    };
    let mut ports = NetConfig::new(model.name(), "", None);
    ports.set_edge_b_ports(model);
    let ifaces = ports.ifaces;
    let mac = MacAddr::of_interface(ifaces.conduit.as_deref().unwrap_or(&ifaces.lan));
    let phone = Phone {
        model,
        mac,
        ifaces,
        ubi: UBI.name,
        data: DATA.name,
        keep_ubi: None,
    };
    recovery::run(phone, mtd, cmdline, EdgeB);
}

/// The model the manufacturing data names, or else the one the devicetree
/// names.
fn detect(mtd: &mut dyn Mtd) -> Option<Model> {
    let mut field = [0; MFD_MODEL_LEN];
    let mfd = mtd
        .open(FACTORY.name)
        .and_then(|mut p| p.read(MFD_MODEL.into(), &mut field))
        .ok()
        .and_then(|()| Model::from_edge_b_mfd(&field));
    let model = mfd.or_else(|| {
        std::fs::read_to_string("/proc/device-tree/compatible")
            .ok()?
            .split('\0')
            .find_map(Model::from_compatible)
    })?;
    (model.family() == Family::EdgeB).then_some(model)
}

struct EdgeB;

impl Platform for EdgeB {
    /// Finishes a write of mtd0 that a restart cut, on a blocking thread,
    /// and restarts into stock after a return to stock.  The field is what
    /// block 0 holds after.
    async fn start(&self, flash: Flash) -> Option<String> {
        let done = tokio::task::spawn_blocking(move || {
            let mut mtd = flash.lock().unwrap_or_else(|p| p.into_inner());
            let mut host = edge_b::ProcessHost::new(|| {});
            match edge_b::repair_mtd0(mtd.as_mut(), &mut host) {
                Ok(edge_b::Repaired::Done(r @ Record::Return { .. })) => {
                    log::info!(
                        "finished {r:?} in mtd0, which a restart cut; restarting into stock"
                    );
                    recovery::restart()
                }
                Ok(edge_b::Repaired::Done(r)) => {
                    log::info!("finished {r:?} in mtd0, which a restart cut")
                }
                Ok(_) => {}
                Err(e) => log::error!("finishing a cut write of mtd0: {e}"),
            }
            edge_b::block0(mtd.as_mut())
                .inspect_err(|e| log::error!("block 0: {e}"))
                .ok()
        })
        .await;
        let block0 = done.unwrap_or_else(|e| {
            log::error!("the repair of mtd0 failed: {e}");
            None
        });
        block0.map(|b| format!("block0={}", b.as_str()))
    }

    async fn alongside(&self, app: &Recovery) {
        app.return_staged().await
    }
}
