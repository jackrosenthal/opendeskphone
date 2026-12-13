//! Firmware images: what one is, and the checks it carries.

use anyhow::{Context, anyhow, bail};
use bytes::Bytes;
use dpma_proto::firmware::grandstream as gs;
use opendeskphone_state::FirmwareVersion;

use crate::model::{ImageKind, Model};

/// An image ready to send to devices of its model.
#[derive(Clone, Debug)]
pub struct Image {
    pub file_name: String,
    pub model: &'static Model,
    /// `None` for a local file whose version the installer cannot read; the
    /// device's answer to the upload says it then.
    pub version: Option<FirmwareVersion>,
    pub data: Bytes,
}

/// What an image says it is.
#[derive(Debug, PartialEq, Eq)]
pub struct Identity {
    pub model: &'static Model,
    pub version: FirmwareVersion,
}

/// Checks a whole image: its envelope and the checksums inside, and that
/// it is Open Desk Phone for a model the installer knows.
pub fn verify(data: &[u8]) -> anyhow::Result<Identity> {
    if data.starts_with(b"PK\x03\x04") {
        return verify_ota(data);
    }
    let read = dpma_proto::firmware::Image::read(data).map_err(|e| anyhow!(e))?;
    let model = Model::find(&read.model).ok_or_else(|| {
        anyhow!(
            "the image is for the {}, which the installer does not know",
            read.model
        )
    })?;
    let version: FirmwareVersion = read.version.parse().map_err(|_| {
        anyhow!(
            "the image's version {:?} is not Open Desk Phone's",
            read.version
        )
    })?;
    if !version.is_open() {
        bail!("the image is stock firmware {version}, not Open Desk Phone");
    }
    match model.image {
        ImageKind::Eff => verify_eff(data)?,
        ImageKind::Ht5xxBundle => verify_bundle(data)?,
        ImageKind::Ota => bail!(
            "the image is for the {}, whose images are OTA packages",
            model.name
        ),
    }
    Ok(Identity { model, version })
}

/// An OTA package: its model and version from its manifest, and every
/// image read through, which checks its size and SHA-256.
fn verify_ota(data: &[u8]) -> anyhow::Result<Identity> {
    use opendeskphone_ota::proto::{Image as OtaImage, Manifest};
    use opendeskphone_ota::{Error, ImageReader};

    #[derive(Default)]
    struct Check(Option<Identity>);
    impl opendeskphone_ota::Handler for Check {
        fn manifest(&mut self, manifest: &Manifest) -> Result<(), Error> {
            let model = manifest
                .models
                .iter()
                .find_map(|m| Model::find(&m.name).filter(|m| m.image == ImageKind::Ota))
                .ok_or_else(|| {
                    Error::Invalid("the package is for no model the installer knows".into())
                })?;
            let v = manifest.version.as_option().cloned().unwrap_or_default();
            let part = |n: u32| {
                u16::try_from(n).map_err(|_| Error::Invalid("version out of range".into()))
            };
            let version = FirmwareVersion::new(part(v.major)?, part(v.minor)?, part(v.patch)?);
            self.0 = Some(Identity { model, version });
            Ok(())
        }
        fn image(&mut self, _: &OtaImage, data: &mut ImageReader<'_>) -> Result<(), Error> {
            std::io::copy(data, &mut std::io::sink())?;
            Ok(())
        }
    }

    let mut check = Check::default();
    opendeskphone_ota::read(data, &mut check).map_err(|e| anyhow!("OTA package: {e}"))?;
    let identity = check.0.context("OTA package: no manifest")?;
    if !identity.version.is_open() {
        bail!(
            "the image is stock firmware {}, not Open Desk Phone",
            identity.version
        );
    }
    Ok(identity)
}

/// An image an OTA package carries for Edge B's migration from stock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the stock Poly Edge B family's install reads them"
    )
)]
pub enum Carried {
    /// The recovery system, in a firmware package.
    Recovery,
    /// edge-b-boot0, in a loader package.
    Loader,
}

/// The image `package` carries for `wanted`, checked against the
/// manifest's size and SHA-256; `None` when the package carries none.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the stock Poly Edge B family's install reads them"
    )
)]
pub fn carried(package: &[u8], wanted: Carried) -> anyhow::Result<Option<Bytes>> {
    use std::io::Read;

    use opendeskphone_ota::proto::image::Target;
    use opendeskphone_ota::proto::{Image as OtaImage, Manifest};
    use opendeskphone_ota::{Error, ImageReader};

    struct Find(Carried, Option<Vec<u8>>);
    impl opendeskphone_ota::Handler for Find {
        fn manifest(&mut self, _: &Manifest) -> Result<(), Error> {
            Ok(())
        }
        fn image(&mut self, image: &OtaImage, data: &mut ImageReader<'_>) -> Result<(), Error> {
            let found = match (&image.target, self.0) {
                (Some(Target::Partition(p)), Carried::Recovery) => {
                    p.name == odp_edge_b_boot::layout::RECOVERY.name && !p.slotted
                }
                (Some(Target::Loader(_)), Carried::Loader) => true,
                _ => false,
            };
            if found {
                let mut bytes = Vec::new();
                data.read_to_end(&mut bytes)?;
                self.1 = Some(bytes);
            }
            Ok(())
        }
    }

    let mut find = Find(wanted, None);
    opendeskphone_ota::read(package, &mut find).map_err(|e| anyhow!("OTA package: {e}"))?;
    Ok(find.1.map(Bytes::from))
}

fn verify_eff(data: &[u8]) -> anyhow::Result<()> {
    let (header, payload) = eff::envelope::unpack(data).context("EFF envelope")?;
    // A D80's payload is an Android OTA package, which the phone's
    // recovery checks.
    if !eff::envelope::is_d80(&header.model) {
        eff::ota::Ota::parse(&payload).context("OTA container")?;
    }
    Ok(())
}

fn verify_bundle(data: &[u8]) -> anyhow::Result<()> {
    let entries = gs::unpack_bundle(data).map_err(|e| anyhow!("bundle: {e}"))?;
    let end = gs::BUNDLE_HEADER_LEN + entries.iter().map(|e| e.data.len()).sum::<usize>();
    if end != data.len() {
        bail!(
            "bundle: the table accounts for {end} bytes of {}",
            data.len()
        );
    }
    for e in entries.iter().filter(|e| !e.data.is_empty()) {
        gs::decrypt_file(e.data).map_err(|err| anyhow!("bundle file {}: {err}", e.name))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifies_an_eff() {
        let ota = eff::ota::pack(b"kernel", b"rootfs", "date", "name").unwrap();
        let header = eff::EffHeader::new("D60", "3_3_0").unwrap();
        let image = eff::envelope::pack(&header, &ota, [7; 8]).unwrap();
        assert_eq!(
            verify(&image).unwrap(),
            Identity {
                model: Model::find("D60").unwrap(),
                version: FirmwareVersion::new(3, 3, 0)
            }
        );

        let mut corrupt = image.clone();
        let n = corrupt.len();
        corrupt[n - 40] ^= 1;
        assert!(verify(&corrupt).is_err());
        assert!(verify(&image[..n - 16]).is_err());
    }

    fn ota_package(models: &[&str], kernel: &[u8]) -> Vec<u8> {
        use opendeskphone_ota::proto::{Partition, Version};
        let mut out = std::io::Cursor::new(Vec::new());
        let version = Version {
            major: 3,
            minor: 4,
            patch: 0,
            ..Default::default()
        };
        let target = Partition {
            name: "kernel".into(),
            slotted: true,
            ..Default::default()
        };
        let images = [opendeskphone_ota::Input {
            entry: "kernel.uimage",
            target: target.into(),
            data: kernel,
        }];
        opendeskphone_ota::write(&mut out, models, version, None, &images).unwrap();
        out.into_inner()
    }

    #[test]
    fn verifies_an_ota_package() {
        let package = ota_package(&["X1", "B20"], &[5; 4096]);
        assert_eq!(
            verify(&package).unwrap(),
            Identity {
                model: Model::find("B20").unwrap(),
                version: FirmwareVersion::new(3, 4, 0)
            }
        );
        assert!(verify(&ota_package(&["D60"], &[5; 4096])).is_err());
        // The image's bytes cut short.
        assert!(verify(&package[..package.len() / 2]).is_err());
    }

    #[test]
    fn refuses_stock_firmware() {
        let ota = eff::ota::pack(b"kernel", b"rootfs", "date", "name").unwrap();
        let header = eff::EffHeader::new("D60", "2_9_28").unwrap();
        let image = eff::envelope::pack(&header, &ota, [7; 8]).unwrap();
        assert!(verify(&image).is_err());
    }

    #[test]
    fn reads_what_a_package_carries_for_the_migration() {
        use opendeskphone_ota::proto::{Loader, Partition, Version};
        let package = |images: &[opendeskphone_ota::Input<'_>]| {
            let mut out = std::io::Cursor::new(Vec::new());
            let version = Version {
                major: 3,
                minor: 4,
                ..Default::default()
            };
            opendeskphone_ota::write(&mut out, &["B10"], version, None, images).unwrap();
            out.into_inner()
        };
        let partition = |name: &str, slotted| {
            Partition {
                name: name.into(),
                slotted,
                ..Default::default()
            }
            .into()
        };
        let firmware = package(&[
            opendeskphone_ota::Input {
                entry: "kernel.uimage",
                target: partition("kernel", true),
                data: b"kernel",
            },
            opendeskphone_ota::Input {
                entry: "recovery.uimage",
                target: partition("recovery", false),
                data: b"recovery",
            },
        ]);
        let recovery = carried(&firmware, Carried::Recovery).unwrap();
        assert_eq!(recovery.as_deref(), Some(&b"recovery"[..]));
        assert_eq!(carried(&firmware, Carried::Loader).unwrap(), None);

        let loader = package(&[opendeskphone_ota::Input {
            entry: "loader.bin",
            target: Loader::default().into(),
            data: b"loader",
        }]);
        let carried_loader = carried(&loader, Carried::Loader).unwrap();
        assert_eq!(carried_loader.as_deref(), Some(&b"loader"[..]));
        assert_eq!(carried(&loader, Carried::Recovery).unwrap(), None);
    }
}
