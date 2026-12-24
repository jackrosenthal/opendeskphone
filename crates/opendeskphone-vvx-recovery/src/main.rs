//! The Polycom VVX series' recovery system: the `/init` of the recovery
//! image, on `opendeskphone_slot_recovery`.  The devicetree of the model's
//! recovery image names the model, the hardware descriptor gives the MAC
//! address, and the beacon ends with
//! `bootblock=odp` or `bootblock=other`, by what the loader's block holds.
//! While the block holds another loader, as after the migration, or a stock
//! slot holds a stock kernel, as after a return to stock, UBI stays
//! detached until an install has written the loader and left stock.  The
//! recovery system returns the phone to stock with a file that a slot
//! staged.

use odp_vvx_boot::hwdesc::{self, Board};
use odp_vvx_boot::layout::DATA;
use odp_vvx_boot::stock::Slot;
use opendeskphone_net::{IfaceNames, MacAddr};
use opendeskphone_slot_recovery::{self as recovery, Flash, Phone, Platform, Recovery};
use opendeskphone_state::{Family, Model};
use opendeskphone_update::slots::FlashLoader;
use opendeskphone_update::vvx;

fn main() {
    let (cmdline, mut mtd) = recovery::init();
    let desc = vvx::read_hwdesc(mtd.as_mut());
    let model = std::fs::read_to_string("/proc/device-tree/compatible")
        .ok()
        .and_then(|c| c.split('\0').find_map(Model::from_compatible))
        .filter(|m| m.family() == Family::Vvx)
        .unwrap_or_else(|| recovery::halt("the devicetree names no VVX model"));
    let Some(board) = Board::named(model.name()) else {
        recovery::halt(&format!("the {model} has no VVX flash layout"))
    };
    let mut notes = Vec::new();
    if let Some(named) = desc
        .as_ref()
        .ok()
        .and_then(|d| hwdesc::board(&d.part, &d.revision))
        .filter(|b| b.name != board.name)
    {
        notes.push((
            log::Level::Warn,
            format!(
                "the hardware descriptor names the {}, but the devicetree the {model}; \
                 running as the {model}",
                named.name
            ),
        ));
    }
    let ifaces = IfaceNames::default();
    let mac = match desc {
        Ok(desc) => Some(MacAddr(desc.mac)),
        Err(e) => {
            notes.push((
                log::Level::Warn,
                format!("{e}; keeping the kernel's MAC address"),
            ));
            MacAddr::of_interface(ifaces.conduit.as_deref().unwrap_or(&ifaces.lan))
        }
    };
    let loader = vvx::flash_loader(mtd.as_mut()).map_err(|e| e.to_string());
    let stock = vvx::stock_slot(mtd.as_mut(), &board).map_err(|e| e.to_string());
    let (field, keep_ubi) = ubi_facts(&loader, &stock);
    match &stock {
        Ok(Some(slot)) => notes.push((
            log::Level::Info,
            format!(
                "stock slot {} holds a stock kernel, which vvx-boot0 boots",
                slot.number()
            ),
        )),
        Ok(None) => {}
        Err(e) => notes.push((log::Level::Warn, format!("the stock slots: {e}"))),
    }
    notes.push(match &loader {
        Ok(l) => match &l.version {
            Some(v) => (
                log::Level::Info,
                format!("the loader's block, {}, holds vvx-boot0 {v}", l.block),
            ),
            None => (
                log::Level::Warn,
                format!(
                    "the loader's block, {}, holds another loader, which the next install \
                     replaces first",
                    l.block
                ),
            ),
        },
        Err(e) => (log::Level::Error, format!("the loader's block: {e}")),
    });
    let phone = Phone {
        model,
        mac,
        ifaces,
        ubi: board.layout.ubi.name,
        data: DATA.name,
        keep_ubi,
    };
    recovery::run(phone, mtd, cmdline, Vvx { field, notes });
}

/// What the recovery logs once the logger runs, and the beacon's field.
struct Vvx {
    field: Option<String>,
    notes: Vec<(log::Level, String)>,
}

impl Platform for Vvx {
    async fn start(&self, _: Flash) -> Option<String> {
        for (level, note) in &self.notes {
            log::log!(*level, "{note}");
        }
        self.field.clone()
    }

    async fn alongside(&self, app: &Recovery) {
        app.return_staged().await
    }
}

/// The beacon's field, and why UBI stays detached, if it does: UBI waits
/// for an install to write the loader while the loader's block holds
/// another loader, and to leave stock while `stock` names a slot.
/// Attaching UBI over stock's flash would erase stock's kernel or `/ffs0`
/// in `ubi`, which stock boots until then.
fn ubi_facts(
    loader: &Result<FlashLoader, String>,
    stock: &Result<Option<Slot>, String>,
) -> (Option<String>, Option<&'static str>) {
    match loader {
        Ok(l) if l.version.is_some() => (
            Some("bootblock=odp".into()),
            matches!(stock, Ok(Some(_))).then_some("a stock slot holds a stock kernel"),
        ),
        Ok(_) => (
            Some("bootblock=other".into()),
            Some("the loader's block holds another loader"),
        ),
        Err(_) => (None, Some("the loader's block is not readable")),
    }
}

#[cfg(test)]
mod tests {
    use semver::Version;

    use super::*;

    #[test]
    fn ubi_waits_for_an_odp_loader() {
        let odp = Ok(FlashLoader {
            block: 4,
            version: Some(Version::new(3, 5, 0)),
        });
        assert_eq!(
            ubi_facts(&odp, &Ok(None)),
            (Some("bootblock=odp".into()), None)
        );
        let (field, keep) = ubi_facts(&odp, &Ok(Some(Slot::Two)));
        assert_eq!(field.as_deref(), Some("bootblock=odp"));
        assert!(keep.is_some());
        let other = Ok(FlashLoader {
            block: 4,
            version: None,
        });
        let (field, keep) = ubi_facts(&other, &Ok(None));
        assert_eq!(field.as_deref(), Some("bootblock=other"));
        assert!(keep.is_some());
        let (field, keep) = ubi_facts(&Err("read".into()), &Ok(None));
        assert_eq!(field, None);
        assert!(keep.is_some());
    }
}
