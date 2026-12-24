//! Firmware images: what one is, and the checks it carries.

use anyhow::{Context, anyhow, bail};
use buffa::Message;
use bytes::Bytes;
use dpma_proto::firmware::grandstream as gs;
use opendeskphone_ota::proto::Manifest;
use opendeskphone_state::FirmwareVersion;
use opendeskphone_yealink_image::Rom;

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
    /// The models it is for: one, but for a `.rom` file.
    pub models: Vec<&'static Model>,
    pub version: FirmwareVersion,
}

impl Identity {
    pub fn is_for(&self, model: &Model) -> bool {
        self.models.contains(&model)
    }

    pub fn model_names(&self) -> String {
        let names: Vec<_> = self.models.iter().map(|m| m.name).collect();
        names.join(", ")
    }
}

/// Checks a whole image: its envelope and the checksums inside, and that
/// it is Open Desk Phone for a model the installer knows.
pub fn verify(data: &[u8]) -> anyhow::Result<Identity> {
    if data.starts_with(b"PK\x03\x04") {
        return verify_ota(data);
    }
    if Rom::is_rom(data) {
        return verify_rom(data);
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
        ImageKind::Ota | ImageKind::Rom => bail!(
            "the image is for the {}, whose images have another format",
            model.name
        ),
    }
    Ok(Identity {
        models: vec![model],
        version,
    })
}

/// An OTA package: its model and version from its manifest, and every
/// image read through, which checks its size and SHA-256.
fn verify_ota(data: &[u8]) -> anyhow::Result<Identity> {
    use opendeskphone_ota::proto::Image as OtaImage;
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
            let version = manifest_version(manifest)
                .ok_or_else(|| Error::Invalid("version out of range".into()))?;
            self.0 = Some(Identity {
                models: vec![model],
                version,
            });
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

/// A Yealink `.rom` file: its models and version from its manifest, and the
/// checksum of every block.
fn verify_rom(data: &[u8]) -> anyhow::Result<Identity> {
    let rom = Rom::parse(data).map_err(|e| anyhow!(".rom file: {e}"))?;
    let manifest = rom
        .block("manifest")
        .context("the .rom file is not Open Desk Phone's")?;
    let manifest =
        Manifest::decode_from_slice(&manifest.data).map_err(|e| anyhow!("manifest: {e}"))?;
    let models: Vec<_> = manifest
        .models
        .iter()
        .filter_map(|m| Model::find(&m.name).filter(|m| m.image == ImageKind::Rom))
        .collect();
    if models.is_empty() {
        bail!("the .rom file is for no model the installer knows");
    }
    let version = manifest_version(&manifest).context("the .rom file's version is out of range")?;
    Ok(Identity { models, version })
}

fn manifest_version(manifest: &Manifest) -> Option<FirmwareVersion> {
    let v = manifest.version.as_option().cloned().unwrap_or_default();
    let part = |n| u16::try_from(n).ok();
    Some(FirmwareVersion::new(
        part(v.major)?,
        part(v.minor)?,
        part(v.patch)?,
    ))
}

/// The images an Edge B firmware package carries for the migration from
/// stock, each checked against the manifest's size and SHA-256.
#[derive(Debug, Default)]
pub struct Carried {
    pub program: Option<Bytes>,
    /// edge-b-boot0.
    pub loader: Option<Bytes>,
    pub recovery: Option<Bytes>,
}

impl opendeskphone_ota::Handler for Carried {
    fn manifest(
        &mut self,
        _: &opendeskphone_ota::proto::Manifest,
    ) -> Result<(), opendeskphone_ota::Error> {
        Ok(())
    }

    fn image(
        &mut self,
        image: &opendeskphone_ota::proto::Image,
        data: &mut opendeskphone_ota::ImageReader<'_>,
    ) -> Result<(), opendeskphone_ota::Error> {
        use opendeskphone_ota::proto::image::Target;
        use std::io::Read;
        let slot = match &image.target {
            Some(Target::MigrationProgram(_)) => &mut self.program,
            Some(Target::Loader(_)) => &mut self.loader,
            Some(Target::Partition(p))
                if p.name == odp_edge_b_boot::layout::RECOVERY.name && !p.slotted =>
            {
                &mut self.recovery
            }
            _ => return Ok(()),
        };
        let mut bytes = Vec::new();
        data.read_to_end(&mut bytes)?;
        *slot = Some(bytes.into());
        Ok(())
    }
}

/// What `package` carries for the migration from stock.
pub fn carried(package: &[u8]) -> anyhow::Result<Carried> {
    let mut carried = Carried::default();
    opendeskphone_ota::read(package, &mut carried).map_err(|e| anyhow!("OTA package: {e}"))?;
    Ok(carried)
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
pub(crate) mod tests {
    use super::*;

    /// A `.rom` file for `models`.
    pub(crate) fn rom(models: &[&str], version: FirmwareVersion, rootfs: Vec<u8>) -> Vec<u8> {
        use opendeskphone_ota::proto::{Version, Volume};
        use opendeskphone_yealink_image::{Block, BlockCipher, Header, Kind};
        let version = Version {
            major: version.major.into(),
            minor: version.minor.into(),
            patch: version.patch.into(),
            ..Default::default()
        };
        let input = opendeskphone_ota::Input {
            entry: "rootfs",
            target: Volume::default().into(),
            data: &rootfs,
        };
        let manifest = opendeskphone_ota::manifest(models, version, None, &[input]).unwrap();
        let block = |kind, name, data| {
            Block::new(kind, 0, name, "3.5.0.0", BlockCipher::None, data).unwrap()
        };
        Rom {
            header: Header::t5x("3.5.0.0").unwrap(),
            blocks: vec![
                block(Kind::TOOL, "version", b"tool".to_vec()),
                block(Kind::NAND_RAW, "manifest", manifest),
                block(Kind::NAND_RAW, "rootfs", rootfs),
            ],
            trailer: Vec::new(),
        }
        .encode()
        .unwrap()
    }

    #[test]
    fn verifies_a_rom() {
        let version = FirmwareVersion::new(3, 5, 0);
        let file = rom(&["T54W", "X1", "T57W"], version, vec![5; 4096]);
        let id = verify(&file).unwrap();
        assert_eq!(
            (id.model_names().as_str(), id.version),
            ("T54W, T57W", version)
        );

        let mut corrupt = file.clone();
        *corrupt.last_mut().unwrap() ^= 1;
        assert!(verify(&corrupt).is_err());
        assert!(verify(&file[..file.len() / 2]).is_err());

        let mut stock = Rom::parse(&file).unwrap();
        stock.blocks.remove(1);
        assert!(verify(&stock.encode().unwrap()).is_err());
    }

    #[test]
    fn verifies_an_eff() {
        let ota = eff::ota::pack(b"kernel", b"rootfs", "date", "name").unwrap();
        let header = eff::EffHeader::new("D60", "3_3_0").unwrap();
        let image = eff::envelope::pack(&header, &ota, [7; 8]).unwrap();
        assert_eq!(
            verify(&image).unwrap(),
            Identity {
                models: vec![Model::find("D60").unwrap()],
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
                models: vec![Model::find("B20").unwrap()],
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
    fn reads_what_a_firmware_package_carries_for_the_migration() {
        use opendeskphone_ota::Input;
        use opendeskphone_ota::proto::{Loader, MigrationProgram, Partition, Version};
        let package = |images: &[Input<'_>]| {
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
        let kernel = || Input {
            entry: "kernel.uimage",
            target: partition("kernel", true),
            data: b"kernel",
        };
        let firmware = package(&[
            kernel(),
            Input {
                entry: "recovery.uimage",
                target: partition("recovery", false),
                data: b"recovery",
            },
            Input {
                entry: "edge-b-boot0.bin",
                target: Loader::default().into(),
                data: b"loader",
            },
            Input {
                entry: "odp-edge-b-migrate",
                target: MigrationProgram::default().into(),
                data: b"program",
            },
        ]);
        let c = carried(&firmware).unwrap();
        assert_eq!(c.program.as_deref(), Some(&b"program"[..]));
        assert_eq!(c.loader.as_deref(), Some(&b"loader"[..]));
        assert_eq!(c.recovery.as_deref(), Some(&b"recovery"[..]));

        let c = carried(&package(&[kernel()])).unwrap();
        assert_eq!((c.program, c.loader, c.recovery), (None, None, None));
    }
}
