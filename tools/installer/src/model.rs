//! The models the installer knows, and the release asset each installs.

use opendeskphone_state::FirmwareVersion;

/// How an image is checked before it is sent to a device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageKind {
    /// A D-series `.eff` file.
    Eff,
    /// A Grandstream bundle, `<stem>fw.bin`, of odp-smol.
    Ht5xxBundle,
    /// An Open Desk Phone OTA package, a zip file (the Edge B and VVX models).
    Ota,
    /// A Yealink `.rom` file, one for the whole T5 series.
    Rom,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Model {
    /// As the device and the image name the model, e.g., `D60`.
    pub name: &'static str,
    /// The release asset's name; `{version}` stands for the release's
    /// version in the underscored form, e.g., `3_3_0`.
    pub asset: &'static str,
    pub image: ImageKind,
}

pub const MODELS: &[Model] = &[
    eff("D40", "{version}_D40_firmware.eff"),
    eff("D45", "{version}_D45_firmware.eff"),
    eff("D50", "{version}_D50_firmware.eff"),
    eff("D60", "{version}_D60_firmware.eff"),
    eff("D62", "{version}_D62_firmware.eff"),
    eff("D65", "{version}_D65_firmware.eff"),
    eff("D70", "{version}_D70_firmware.eff"),
    eff("D80", "{version}_D80_firmware.eff"),
    ota("B10", "{version}_B10_firmware.zip"),
    ota("B20", "{version}_B20_firmware.zip"),
    ota("B30", "{version}_B30_firmware.zip"),
    ota("VVX101", "{version}_VVX101_firmware.zip"),
    ota("VVX150", "{version}_VVX150_firmware.zip"),
    ota("VVX201", "{version}_VVX201_firmware.zip"),
    ota("VVX250", "{version}_VVX250_firmware.zip"),
    ota("VVX300", "{version}_VVX300_firmware.zip"),
    ota("VVX301", "{version}_VVX301_firmware.zip"),
    ota("VVX310", "{version}_VVX310_firmware.zip"),
    ota("VVX311", "{version}_VVX311_firmware.zip"),
    ota("VVX350", "{version}_VVX350_firmware.zip"),
    ota("VVX400", "{version}_VVX400_firmware.zip"),
    ota("VVX401", "{version}_VVX401_firmware.zip"),
    ota("VVX410", "{version}_VVX410_firmware.zip"),
    ota("VVX411", "{version}_VVX411_firmware.zip"),
    ota("VVX450", "{version}_VVX450_firmware.zip"),
    ota("VVX500", "{version}_VVX500_firmware.zip"),
    ota("VVX600", "{version}_VVX600_firmware.zip"),
    rom("T53"),
    rom("T53C"),
    rom("T53W"),
    rom("T54"),
    rom("T54W"),
    rom("T57"),
    rom("T57W"),
    ht5xx("HT502", "ht502fw.bin"),
    ht5xx("HT503", "ht503fw.bin"),
    ht5xx("GXW4004", "gxw4004fw.bin"),
    ht5xx("GXW4008", "gxw4008fw.bin"),
];

const fn eff(name: &'static str, asset: &'static str) -> Model {
    Model {
        name,
        asset,
        image: ImageKind::Eff,
    }
}

const fn ota(name: &'static str, asset: &'static str) -> Model {
    Model {
        name,
        asset,
        image: ImageKind::Ota,
    }
}

const fn rom(name: &'static str) -> Model {
    Model {
        name,
        asset: "{version}_T5X_firmware.rom",
        image: ImageKind::Rom,
    }
}

const fn ht5xx(name: &'static str, asset: &'static str) -> Model {
    Model {
        name,
        asset,
        image: ImageKind::Ht5xxBundle,
    }
}

impl Model {
    pub fn find(name: &str) -> Option<&'static Model> {
        MODELS.iter().find(|m| m.name.eq_ignore_ascii_case(name))
    }

    pub fn asset_name(&self, version: FirmwareVersion) -> String {
        self.asset.replace("{version}", &version.underscored())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asset_names() {
        let v = FirmwareVersion::new(3, 3, 0);
        assert_eq!(
            Model::find("d60").unwrap().asset_name(v),
            "3_3_0_D60_firmware.eff"
        );
        assert_eq!(Model::find("HT502").unwrap().asset_name(v), "ht502fw.bin");
        assert_eq!(
            Model::find("b30").unwrap().asset_name(v),
            "3_3_0_B30_firmware.zip"
        );
        assert_eq!(Model::find("D99"), None);
        assert_eq!(
            Model::find("T57W").unwrap().asset_name(v),
            "3_3_0_T5X_firmware.rom"
        );
        assert_eq!(
            Model::find("vvx410").unwrap().asset_name(v),
            "3_3_0_VVX410_firmware.zip"
        );
    }
}
