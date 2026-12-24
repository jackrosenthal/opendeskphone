//! Phone models and how the running one is detected.

use std::fmt;
use std::str::FromStr;

use odp_edge_b_boot::layout::{FACTORY, MFD_MODEL, MFD_MODEL_LEN};
use odp_t5x_boot::UserEnv;
use odp_vvx_boot::layout as vvx;
use opendeskphone_net::MacAddr;
use opendeskphone_update::UpdateError;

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
    Vvx101,
    Vvx150,
    Vvx201,
    Vvx250,
    Vvx300,
    Vvx301,
    Vvx310,
    Vvx311,
    Vvx350,
    Vvx400,
    Vvx401,
    Vvx410,
    Vvx411,
    Vvx450,
    Vvx500,
    Vvx600,
    T53,
    T53C,
    T53W,
    T54,
    T54W,
    T57,
    T57W,
}

/// Old family: grayscale, 16 kHz audio.  New family: color, 32 kHz audio.
/// Touch: the D80, color, 16 kHz audio, on an i.MX 6DualLite.  Edge B: the
/// Poly Edge B series, monochrome, on a DVF9918.  VVX: the Polycom VVX 101,
/// 150, 201, 250, 300 series, 350, 400 series, 450, 500, and 600, on a
/// BCM11186.  T5x: the Yealink T5 series, on an RK3308.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Family {
    Old,
    New,
    Touch,
    EdgeB,
    Vvx,
    T5x,
}

impl Model {
    pub const ALL: [Model; 34] = [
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
        Model::Vvx101,
        Model::Vvx150,
        Model::Vvx201,
        Model::Vvx250,
        Model::Vvx300,
        Model::Vvx301,
        Model::Vvx310,
        Model::Vvx311,
        Model::Vvx350,
        Model::Vvx400,
        Model::Vvx401,
        Model::Vvx410,
        Model::Vvx411,
        Model::Vvx450,
        Model::Vvx500,
        Model::Vvx600,
        Model::T53,
        Model::T53C,
        Model::T53W,
        Model::T54,
        Model::T54W,
        Model::T57,
        Model::T57W,
    ];

    pub fn family(self) -> Family {
        match self {
            Model::D40 | Model::D45 | Model::D50 | Model::D70 => Family::Old,
            Model::D60 | Model::D62 | Model::D65 => Family::New,
            Model::D80 => Family::Touch,
            Model::B10 | Model::B20 | Model::B30 => Family::EdgeB,
            Model::Vvx101
            | Model::Vvx150
            | Model::Vvx201
            | Model::Vvx250
            | Model::Vvx300
            | Model::Vvx301
            | Model::Vvx310
            | Model::Vvx311
            | Model::Vvx350
            | Model::Vvx400
            | Model::Vvx401
            | Model::Vvx410
            | Model::Vvx411
            | Model::Vvx450
            | Model::Vvx500
            | Model::Vvx600 => Family::Vvx,
            Model::T53
            | Model::T53C
            | Model::T53W
            | Model::T54
            | Model::T54W
            | Model::T57
            | Model::T57W => Family::T5x,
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
            Model::Vvx101 => "VVX101",
            Model::Vvx150 => "VVX150",
            Model::Vvx201 => "VVX201",
            Model::Vvx250 => "VVX250",
            Model::Vvx300 => "VVX300",
            Model::Vvx301 => "VVX301",
            Model::Vvx310 => "VVX310",
            Model::Vvx311 => "VVX311",
            Model::Vvx350 => "VVX350",
            Model::Vvx400 => "VVX400",
            Model::Vvx401 => "VVX401",
            Model::Vvx410 => "VVX410",
            Model::Vvx411 => "VVX411",
            Model::Vvx450 => "VVX450",
            Model::Vvx500 => "VVX500",
            Model::Vvx600 => "VVX600",
            Model::T53 => "T53",
            Model::T53C => "T53C",
            Model::T53W => "T53W",
            Model::T54 => "T54",
            Model::T54W => "T54W",
            Model::T57 => "T57",
            Model::T57W => "T57W",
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
            Model::Vvx101 => S::Vvx101,
            Model::Vvx150 => S::Vvx150,
            Model::Vvx201 => S::Vvx201,
            Model::Vvx250 => S::Vvx250,
            Model::Vvx300 => S::Vvx300,
            Model::Vvx301 => S::Vvx301,
            Model::Vvx310 => S::Vvx310,
            Model::Vvx311 => S::Vvx311,
            Model::Vvx350 => S::Vvx350,
            Model::Vvx400 => S::Vvx400,
            Model::Vvx401 => S::Vvx401,
            Model::Vvx410 => S::Vvx410,
            Model::Vvx411 => S::Vvx411,
            Model::Vvx450 => S::Vvx450,
            Model::Vvx500 => S::Vvx500,
            Model::Vvx600 => S::Vvx600,
            Model::T53 => S::T53,
            Model::T53C => S::T53C,
            Model::T53W => S::T53W,
            Model::T54 => S::T54,
            Model::T54W => S::T54W,
            Model::T57 => S::T57,
            Model::T57W => S::T57W,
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
/// as `digium,d60`, `poly,edge-b10`, `poly,vvx400`, or `yealink,t54w`).
pub fn model_from_compatible(compatible: &[u8]) -> Option<Model> {
    compatible
        .split(|b| *b == 0)
        .filter_map(|s| std::str::from_utf8(s).ok())
        .find_map(|s| {
            s.strip_prefix("digium,")
                .or_else(|| s.strip_prefix("poly,edge-"))
                .or_else(|| s.strip_prefix("poly,").filter(|t| t.starts_with("vvx")))
                .or_else(|| s.strip_prefix("yealink,"))
        })
        .and_then(|v| v.parse().ok())
}

/// The manufacturing data model field of the `factory` partition, on a
/// phone that has one.
fn read_edge_b_mfd() -> Option<[u8; MFD_MODEL_LEN]> {
    use std::os::unix::fs::FileExt;
    let proc_mtd = std::fs::read_to_string("/proc/mtd").ok()?;
    let index = opendeskphone_ctrl::boot::mtd_index(&proc_mtd, FACTORY.name)?;
    let mut field = [0; MFD_MODEL_LEN];
    std::fs::File::open(format!("/dev/mtd{index}"))
        .and_then(|f| f.read_exact_at(&mut field, MFD_MODEL.into()))
        .ok()?;
    Some(field)
}

/// Detect the model of the phone this process runs on.  The unit's record
/// (the command line, which boot2 sets from the record, or an Edge B's
/// manufacturing data) decides, and the devicetree, which is appended to
/// the kernel, is the fallback.  A VVX's firmware is built for one model,
/// so there the devicetree decides.
pub fn detect() -> Option<Model> {
    let cmdline = std::fs::read_to_string("/proc/cmdline").ok();
    let compat = std::fs::read("/proc/device-tree/compatible").ok();
    let devicetree = compat.as_deref().and_then(model_from_compatible);
    let proc_mtd = std::fs::read_to_string("/proc/mtd").unwrap_or_default();
    // Only the VVX's layout has `bootl1`; the Edge B's `factory` partition
    // holds its manufacturing data instead of `hwDesc`.
    if opendeskphone_ctrl::boot::mtd_index(&proc_mtd, vvx::BOOTL1.name).is_some() {
        return devicetree;
    }
    cmdline
        .as_deref()
        .and_then(model_from_cmdline)
        .or_else(|| {
            read_edge_b_mfd()
                .and_then(|f| opendeskphone_state::Model::from_edge_b_mfd(&f))
                .and_then(|m| m.name().parse().ok())
        })
        .or(devicetree)
}

/// The running VVX's MAC address, from its hardware descriptor.
pub fn vvx_mac() -> Result<MacAddr, UpdateError> {
    let mut mtd = opendeskphone_hal::phone::PhoneMtd::open()?;
    Ok(MacAddr(
        opendeskphone_update::vvx::read_hwdesc(&mut mtd)?.mac,
    ))
}

/// The running T5x's [`factory_settings`].
///
/// [`factory_settings`]: opendeskphone_update::t5x::factory_settings
fn t5x_env() -> Result<UserEnv, UpdateError> {
    let mut mtd = opendeskphone_hal::phone::PhoneMtd::open()?;
    opendeskphone_update::t5x::factory_settings(&mut mtd)
}

/// The running T5x's Ethernet address.
pub fn t5x_mac() -> Result<MacAddr, UpdateError> {
    let env = t5x_env()?;
    let address = env.get("ethaddr").and_then(MacAddr::parse);
    address.ok_or_else(|| UpdateError::Layout("env has no Ethernet address".into()))
}

/// The running T5x's Bluetooth address.
pub fn t5x_bluetooth_address() -> Result<MacAddr, UpdateError> {
    let env = t5x_env()?;
    bluetooth_address(|name| env.get(name))
        .ok_or_else(|| UpdateError::Layout("env has no Bluetooth address".into()))
}

/// `eth1addr`, or the address after the Ethernet address where the factory
/// left a placeholder that phones share.
fn bluetooth_address<'a>(env: impl Fn(&str) -> Option<&'a str>) -> Option<MacAddr> {
    const PLACEHOLDERS: [MacAddr; 2] = [
        MacAddr([0x00, 0x15, 0x65, 0, 0, 0]),
        MacAddr([0x00, 0x15, 0x65, 0, 0, 1]),
    ];
    let address = |name| env(name).and_then(MacAddr::parse);
    address("eth1addr")
        .filter(|a| !PLACEHOLDERS.contains(a))
        .or_else(|| address("ethaddr").map(next_address))
}

fn next_address(MacAddr(mut bytes): MacAddr) -> MacAddr {
    for byte in bytes.iter_mut().rev() {
        *byte = byte.wrapping_add(1);
        if *byte != 0 {
            break;
        }
    }
    MacAddr(bytes)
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
    fn t5x_bluetooth_address_sources() {
        let address = |eth1addr| {
            let env = |name: &str| match name {
                "ethaddr" => Some("00:11:22:33:ff:ff"),
                _ => eth1addr,
            };
            bluetooth_address(env).unwrap().to_string()
        };
        assert_eq!(address(Some("00:11:22:33:44:55")), "00:11:22:33:44:55");
        assert_eq!(address(Some("00:15:65:00:00:01")), "00:11:22:34:00:00");
        assert_eq!(address(None), "00:11:22:34:00:00");
    }

    #[test]
    fn compatible() {
        let c = b"digium,d70\0brcm,bcm11109\0brcm,bcm11107\0";
        assert_eq!(model_from_compatible(c), Some(Model::D70));
        assert_eq!(model_from_compatible(b"brcm,bcm11107\0"), None);
        let c = b"poly,edge-b20\0dspg,dvf9918\0dspg,dvf99\0";
        assert_eq!(model_from_compatible(c), Some(Model::B20));
        let c = b"yealink,t54w\0rockchip,rk3308\0";
        assert_eq!(model_from_compatible(c), Some(Model::T54W));
    }

    #[test]
    fn families() {
        assert_eq!(Model::D40.family(), Family::Old);
        assert_eq!(Model::D65.family(), Family::New);
    }

    #[test]
    fn vvx_compatible() {
        let c = b"poly,vvx400\0brcm,bcm11186\0brcm,bcm11107\0";
        assert_eq!(model_from_compatible(c), Some(Model::Vvx400));
        assert_eq!(model_from_compatible(b"poly,vvx-phone-audio\0"), None);
    }

    #[test]
    fn the_state_crate_names_every_model_alike() {
        for model in Model::ALL {
            assert_eq!(opendeskphone_state::Model::from(model).name(), model.name());
        }
    }
}
