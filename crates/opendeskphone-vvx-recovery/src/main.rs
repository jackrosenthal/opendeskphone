//! The Polycom VVX series' recovery system: the `/init` of the recovery
//! image, on `opendeskphone_slot_recovery`.  The devicetree of the model's
//! recovery image names the model, the hardware descriptor gives the MAC
//! address, and the beacon ends with
//! `bootblock=odp` or `bootblock=other`, by what the loader's block holds.
//! While the block holds another loader, as after the migration, UBI stays
//! detached until an install has written the loader.

use odp_vvx_boot::hwdesc::{self, Board};
use odp_vvx_boot::layout::DATA;
use opendeskphone_net::{IfaceNames, MacAddr};
use opendeskphone_slot_recovery::{self as recovery, Flash, Phone, Platform};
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
    let mac = desc.map(|d| MacAddr(d.mac)).or_else(|| {
        notes.push((
            log::Level::Warn,
            "no hardware descriptor; keeping the kernel's MAC address".into(),
        ));
        MacAddr::of_interface(ifaces.conduit.as_deref().unwrap_or(&ifaces.lan))
    });
    let loader = vvx::flash_loader(mtd.as_mut()).map_err(|e| e.to_string());
    let (field, keep_ubi) = loader_facts(&loader);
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
}

/// The beacon's field, and why UBI stays detached, if it does: UBI waits
/// for an install to write the loader while the loader's block holds
/// another loader.  Attaching UBI over the migration's flash would erase
/// stock's kernel in `ubi`'s first blocks, which stock boots until then.
fn loader_facts(loader: &Result<FlashLoader, String>) -> (Option<String>, Option<&'static str>) {
    match loader {
        Ok(l) if l.version.is_some() => (Some("bootblock=odp".into()), None),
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
        assert_eq!(loader_facts(&odp), (Some("bootblock=odp".into()), None));
        let other = Ok(FlashLoader {
            block: 4,
            version: None,
        });
        let (field, keep) = loader_facts(&other);
        assert_eq!(field.as_deref(), Some("bootblock=other"));
        assert!(keep.is_some());
        let (field, keep) = loader_facts(&Err("read".into()));
        assert_eq!(field, None);
        assert!(keep.is_some());
    }
}
