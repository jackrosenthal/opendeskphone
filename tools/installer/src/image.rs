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
    }
    Ok(Identity { model, version })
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

    #[test]
    fn refuses_stock_firmware() {
        let ota = eff::ota::pack(b"kernel", b"rootfs", "date", "name").unwrap();
        let header = eff::EffHeader::new("D60", "2_9_28").unwrap();
        let image = eff::envelope::pack(&header, &ota, [7; 8]).unwrap();
        assert!(verify(&image).is_err());
    }
}
