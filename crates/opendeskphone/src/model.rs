//! Phone models and how the running one is detected.

use std::fmt;
use std::str::FromStr;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Model {
    D40,
    D45,
    D50,
    D60,
    D62,
    D65,
    D70,
    D80,
    B10,
    B20,
    B30,
}

/// Old family: grayscale, 16 kHz audio.  New family: color, 32 kHz audio.
/// Touch: the D80, color, 16 kHz audio, on an i.MX 6DualLite.  Edge B: the
/// Poly Edge B series, monochrome, on a DVF9918.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Family {
    Old,
    New,
    Touch,
    EdgeB,
}

impl Model {
    pub const ALL: [Model; 11] = [
        Model::D40,
        Model::D45,
        Model::D50,
        Model::D60,
        Model::D62,
        Model::D65,
        Model::D70,
        Model::D80,
        Model::B10,
        Model::B20,
        Model::B30,
    ];

    pub fn family(self) -> Family {
        match self {
            Model::D40 | Model::D45 | Model::D50 | Model::D70 => Family::Old,
            Model::D60 | Model::D62 | Model::D65 => Family::New,
            Model::D80 => Family::Touch,
            Model::B10 | Model::B20 | Model::B30 => Family::EdgeB,
        }
    }

    /// Upper-case name as it appears in `digium_board=` and the User-Agent.
    pub fn name(self) -> &'static str {
        match self {
            Model::D40 => "D40",
            Model::D45 => "D45",
            Model::D50 => "D50",
            Model::D60 => "D60",
            Model::D62 => "D62",
            Model::D65 => "D65",
            Model::D70 => "D70",
            Model::D80 => "D80",
            Model::B10 => "B10",
            Model::B20 => "B20",
            Model::B30 => "B30",
        }
    }
}

impl fmt::Display for Model {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for Model {
    type Err = ();
    fn from_str(s: &str) -> Result<Self, ()> {
        Model::ALL
            .iter()
            .copied()
            .find(|m| m.name().eq_ignore_ascii_case(s.trim()))
            .ok_or(())
    }
}

impl From<Model> for opendeskphone_state::Model {
    fn from(model: Model) -> Self {
        use opendeskphone_state::Model as S;
        match model {
            Model::D40 => S::D40,
            Model::D45 => S::D45,
            Model::D50 => S::D50,
            Model::D60 => S::D60,
            Model::D62 => S::D62,
            Model::D65 => S::D65,
            Model::D70 => S::D70,
            Model::D80 => S::D80,
            Model::B10 => S::B10,
            Model::B20 => S::B20,
            Model::B30 => S::B30,
        }
    }
}

/// `digium_board=` value from a kernel command line.
pub fn model_from_cmdline(cmdline: &str) -> Option<Model> {
    cmdline
        .split_ascii_whitespace()
        .find_map(|w| w.strip_prefix("digium_board="))
        .and_then(|v| v.parse().ok())
}

/// Model from a devicetree `compatible` property (NUL-separated strings such
/// as `digium,d60` or `poly,edge-b10`).
pub fn model_from_compatible(compatible: &[u8]) -> Option<Model> {
    compatible
        .split(|b| *b == 0)
        .filter_map(|s| std::str::from_utf8(s).ok())
        .find_map(|s| {
            s.strip_prefix("digium,")
                .or_else(|| s.strip_prefix("poly,edge-"))
        })
        .and_then(|v| v.parse().ok())
}

/// Where an Edge B's model string is in its `factory` partition.
const EDGE_B_MFD_MODEL: u64 = 0x64;

/// Model from the bytes at [`EDGE_B_MFD_MODEL`] of an Edge B's `factory`
/// partition: a model string such as `MJ1P`, ended by a NUL.
pub fn model_from_edge_b_mfd(field: &[u8]) -> Option<Model> {
    let end = field
        .iter()
        .position(|b| !b.is_ascii_alphanumeric())
        .unwrap_or(field.len());
    let name = std::str::from_utf8(&field[..end]).ok()?;
    opendeskphone_state::Model::from_edge_b_mfd(name)?
        .name()
        .parse()
        .ok()
}

/// The bytes at [`EDGE_B_MFD_MODEL`] of the `factory` partition, on a phone
/// that has one.
fn read_edge_b_mfd() -> Option<[u8; 16]> {
    use std::os::unix::fs::FileExt;
    let proc_mtd = std::fs::read_to_string("/proc/mtd").ok()?;
    let index = opendeskphone_ctrl::boot::mtd_index(&proc_mtd, "factory")?;
    let mut field = [0; 16];
    std::fs::File::open(format!("/dev/mtd{index}"))
        .and_then(|f| f.read_exact_at(&mut field, EDGE_B_MFD_MODEL))
        .ok()?;
    Some(field)
}

/// Result of model detection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Detected {
    pub model: Model,
    /// False when the command line and the devicetree disagree or one of
    /// them gave no answer.
    pub cross_checked: bool,
}

/// Decide the model.  The unit's record (the command line, which boot2
/// sets from it, or an Edge B's manufacturing data) wins; the devicetree
/// (appended to the kernel, so a property of the image) is the cross-check
/// and the fallback.
pub fn decide(cmdline: Option<Model>, devicetree: Option<Model>) -> Option<Detected> {
    match (cmdline, devicetree) {
        (Some(c), Some(d)) => Some(Detected {
            model: c,
            cross_checked: c == d,
        }),
        (Some(m), None) | (None, Some(m)) => Some(Detected {
            model: m,
            cross_checked: false,
        }),
        (None, None) => None,
    }
}

/// Detect the model of the phone this process runs on.
pub fn detect() -> Option<Detected> {
    let cmdline = std::fs::read_to_string("/proc/cmdline").ok();
    let compat = std::fs::read("/proc/device-tree/compatible").ok();
    let record = cmdline
        .as_deref()
        .and_then(model_from_cmdline)
        .or_else(|| read_edge_b_mfd().and_then(|f| model_from_edge_b_mfd(&f)));
    decide(record, compat.as_deref().and_then(model_from_compatible))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cmdline() {
        let c = "console=ttyAMA0,115200n8 vmalloc=256m  digium_board=D60 digium_boot_rev=3 root=/dev/mtdblock7";
        assert_eq!(model_from_cmdline(c), Some(Model::D60));
        assert_eq!(model_from_cmdline("root=/dev/mtdblock7"), None);
    }

    #[test]
    fn compatible() {
        let c = b"digium,d70\0brcm,bcm11109\0brcm,bcm11107\0";
        assert_eq!(model_from_compatible(c), Some(Model::D70));
        assert_eq!(model_from_compatible(b"brcm,bcm11107\0"), None);
        let c = b"poly,edge-b20\0dspg,dvf9918\0dspg,dvf99\0";
        assert_eq!(model_from_compatible(c), Some(Model::B20));
    }

    #[test]
    fn edge_b_mfd() {
        assert_eq!(model_from_edge_b_mfd(b"MJ1P\0\xff\xff"), Some(Model::B20));
        assert_eq!(model_from_edge_b_mfd(b"MJ2G"), Some(Model::B30));
        assert_eq!(model_from_edge_b_mfd(b"\xff\xff\xff\xff"), None);
    }

    #[test]
    fn decision() {
        assert_eq!(
            decide(Some(Model::D60), Some(Model::D60)),
            Some(Detected {
                model: Model::D60,
                cross_checked: true
            })
        );
        let d = decide(Some(Model::D60), Some(Model::D62)).unwrap();
        assert_eq!((d.model, d.cross_checked), (Model::D60, false));
        assert_eq!(decide(None, None), None);
        assert_eq!(Model::D40.family(), Family::Old);
        assert_eq!(Model::D65.family(), Family::New);
    }

    #[test]
    fn the_state_crate_names_every_model_alike() {
        for model in Model::ALL {
            assert_eq!(opendeskphone_state::Model::from(model).name(), model.name());
        }
    }
}
