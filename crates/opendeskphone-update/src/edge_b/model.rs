//! Which Edge B model this is, by the name packages use: `B10`, `B20`, or
//! `B30`.

use odp_edge_b_boot::layout::FACTORY;
use opendeskphone_hal::Mtd;

use crate::error::{Result, UpdateError};

/// The running devicetree's `compatible` list.
pub const COMPATIBLE: &str = "/proc/device-tree/compatible";

/// The model field of the manufacturing data at the start of `factory`.
const MFD_MODEL: u64 = 0x64;
const MFD_MODEL_LEN: usize = 16;

/// The model the manufacturing data names, or else the one `compatible`,
/// the running devicetree's NUL-separated list, names.  The manufacturing
/// data wins, so an update replaces a kernel built for another model.
pub fn model(mtd: &mut dyn Mtd, compatible: &[u8]) -> Result<&'static str> {
    let mut field = [0; MFD_MODEL_LEN];
    let mfd = mtd
        .open(FACTORY.name)
        .and_then(|mut p| p.read(MFD_MODEL, &mut field));
    if let Err(e) = &mfd {
        log::warn!(
            "{}: {e}; taking the model from the devicetree",
            FACTORY.name
        );
    }
    mfd.ok()
        .and_then(|()| from_mfd(&field))
        .or_else(|| from_compatible(compatible))
        .ok_or_else(|| {
            UpdateError::Refused(
                "neither the manufacturing data nor the devicetree names an Edge B model".into(),
            )
        })
}

fn from_mfd(field: &[u8]) -> Option<&'static str> {
    let name = field.split(|&b| b == 0).next()?;
    match name {
        b"MJ1" => Some("B10"),
        b"MJ1P" => Some("B20"),
        b"MJ1G" | b"MJ2G" => Some("B30"),
        _ => None,
    }
}

fn from_compatible(list: &[u8]) -> Option<&'static str> {
    list.split(|&b| b == 0).find_map(|c| match c {
        b"poly,edge-b10" => Some("B10"),
        b"poly,edge-b20" => Some("B20"),
        b"poly,edge-b30" => Some("B30"),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memnand::MemNand;

    fn with_mfd(model: &[u8]) -> MemNand {
        let nand = MemNand::edge_b();
        let mut mfd = vec![0xff; 0x100];
        mfd[0x64..0x74].fill(0);
        mfd[0x64..0x64 + model.len()].copy_from_slice(model);
        nand.load(FACTORY.name, &mfd);
        nand
    }

    #[test]
    fn manufacturing_data_wins() {
        let dt = b"poly,edge-b10\0dspg,dvf9918\0";
        for (mfd, want) in [
            (&b"MJ1"[..], "B10"),
            (b"MJ1P", "B20"),
            (b"MJ1G", "B30"),
            (b"MJ2G", "B30"),
        ] {
            assert_eq!(model(&mut with_mfd(mfd), dt).unwrap(), want);
        }
    }

    #[test]
    fn devicetree_when_the_manufacturing_data_names_no_model() {
        let dt = b"poly,edge-b20\0dspg,dvf9918\0";
        assert_eq!(model(&mut with_mfd(b"MJ9"), dt).unwrap(), "B20");
        assert_eq!(model(&mut MemNand::edge_b(), dt).unwrap(), "B20");
        assert!(matches!(
            model(&mut with_mfd(b"XX"), b"digium,d60\0"),
            Err(UpdateError::Refused(_))
        ));
    }
}
