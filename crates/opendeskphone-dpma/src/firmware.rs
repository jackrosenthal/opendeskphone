//! Provisioned firmware: deciding whether the server's configuration asks
//! for a different firmware image than the one running, and fetching and
//! installing it.
//!
//! Stock (`bootconfig/firmwareCheck.js`, `curl_update_firmware`) takes the
//! first `<firmware model version url>` of `<firmwares>` for its model,
//! compares the **version string** with its own, and on any difference
//! streams the URL into the flasher and reboots; `<public_firmwares>`
//! gives fallback URLs.
//!
//! This keeps the element, the per-model selection, the URLs, the fallback
//! order, and the reboot, but compares **images, not labels**: the
//! provisioned image is the same as the running one when the kernel CRC
//! and size and the root filesystem CRC and size all match
//! ([`ImageChecksum`]).  The running side comes from the running bank's header
//! in `ctrl`; the provisioned side from the first few hundred bytes of the
//! URL (the OTA header at the start of the decrypted EFF), or from an
//! optional `checksum` attribute on the entry.  A D80 has a boot image and
//! a root file system image in their place: the running side is what its
//! recovery recorded when it installed the image, and the provisioned side
//! is in the metadata at the start of the image's package.  An Edge B,
//! VVX, or Yealink T5 slot's kernel and root file system are known by their SHA-256s: the
//! running side is read from the running slot once, and the provisioned
//! side is in the manifest at the start of the package.  An Edge B stock
//! firmware file, which returns the phone to stock, is known by its
//! header's MD5 and its size, and a Yealink T5's by the SHA-256 of its
//! header and its size.  The version string is shown and logged only.
//!
//! When a checksum cannot be obtained there is no update: it is logged and
//! looked at again at the next check.  An image that failed to install, or
//! that was installed and is still not what runs (the trial boot went
//! back), is remembered by its checksum in the provisioning record and not
//! tried again until the provisioned image changes.
//!
//! What the start of an image says, which images count as installed, and
//! how an image is written are the device's ([`FirmwareInstaller`]):
//! odp-smol reads a `<stem>fw.bin` up to its slot header, and counts every
//! installed slot.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use dpma_proto::config::Firmware;

mod runner;
pub use runner::*;

/// What identifies a firmware image: the checksums and sizes of its two
/// components.  Two images are the same exactly when all four values are
/// equal.
pub use dpma_proto::firmware::ImageChecksum;

/// One firmware entry of a configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FirmwareEntry {
    pub model: String,
    /// A label for people; it takes no part in the decision.
    pub version: String,
    pub url: String,
    /// The entry's checksum, when present and well formed.
    pub checksum: Option<ImageChecksum>,
}

/// A configuration's firmware entries: the ones to install, and the
/// public ones.
pub fn entries(firmwares: &[Firmware]) -> (Vec<FirmwareEntry>, Vec<FirmwareEntry>) {
    let entry = |f: &Firmware| FirmwareEntry {
        model: f.model.clone().unwrap_or_default(),
        version: f.version.clone().unwrap_or_default(),
        url: f.url.clone().unwrap_or_default(),
        checksum: f.checksum.as_deref().and_then(|c| c.parse().ok()),
    };
    let (public, own): (Vec<&Firmware>, Vec<&Firmware>) =
        firmwares.iter().partition(|f| f.public == Some(true));
    (
        own.into_iter().map(entry).collect(),
        public.into_iter().map(entry).collect(),
    )
}

/// The provisioned image for a model: stock's selection (the first entry
/// for the model that has a version and a URL), and the URLs of the public
/// entries for the model as fallbacks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Provisioned {
    pub version: String,
    pub checksum: Option<ImageChecksum>,
    /// The server's URL first, then the public fallbacks.
    pub urls: Vec<String>,
}

pub fn select(
    firmwares: &[FirmwareEntry],
    public: &[FirmwareEntry],
    model: &str,
) -> Option<Provisioned> {
    let f = firmwares
        .iter()
        .find(|f| f.model == model && !f.version.is_empty() && !f.url.is_empty())?;
    let mut urls = vec![f.url.clone()];
    urls.extend(
        public
            .iter()
            .filter(|p| p.model == model && !p.url.is_empty())
            .map(|p| p.url.clone()),
    );
    Some(Provisioned {
        version: f.version.clone(),
        checksum: f.checksum,
        urls,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fw(model: &str, version: &str, url: &str) -> FirmwareEntry {
        FirmwareEntry {
            model: model.into(),
            version: version.into(),
            url: url.into(),
            checksum: None,
        }
    }

    #[test]
    fn parses_entries_and_checksum() {
        let firmware =
            |model: &str, version: &str, url: &str, checksum: Option<&str>, public: bool| {
                Firmware {
                    model: Some(model.into()),
                    version: Some(version.into()),
                    url: Some(url.into()),
                    checksum: checksum.map(Into::into),
                    public: public.then_some(true),
                    ..Default::default()
                }
            };
        let (f, p) = entries(&[
            firmware(
                "D60",
                "2_9_28",
                "http://pbx/a.eff",
                Some("0a1b2c3d-1500000-ffffffff-39321600"),
                false,
            ),
            firmware("D60", "2_9_28", "http://dl/a.eff", None, true),
            firmware("D40", "2_9_26", "http://pbx/b.eff", Some("junk"), false),
        ]);
        let sum = ImageChecksum {
            kernel_crc: 0x0a1b2c3d,
            kernel_size: 1_500_000,
            rootfs_crc: 0xffff_ffff,
            rootfs_size: 39_321_600,
        };
        assert_eq!(f[0].checksum, Some(sum));
        assert_eq!(
            f[1].checksum, None,
            "a malformed checksum is as good as none"
        );
        assert_eq!(p, vec![fw("D60", "2_9_28", "http://dl/a.eff")]);
    }

    #[test]
    fn selection_follows_stock() {
        let f = [
            fw("D40", "9", "http://x/d40"),
            fw("D60", "", "http://x/noversion"),
            fw("D60", "2_9_28", "http://x/d60"),
            fw("D60", "9", "http://x/later"),
        ];
        let p = [
            fw("D60", "2_9_28", "http://pub/1"),
            fw("D40", "2_9_28", "http://pub/no"),
            fw("D60", "2_9_28", ""),
        ];
        let s = select(&f, &p, "D60").unwrap();
        assert_eq!(s.version, "2_9_28");
        assert_eq!(s.urls, ["http://x/d60", "http://pub/1"]);
        assert_eq!(select(&f, &p, "D65"), None);
        assert_eq!(select(&[fw("D60", "4", "")], &[], "D60"), None);
        // The model comparison is exact, like stock's.
        assert_eq!(select(&[fw("d60", "4", "http://x")], &[], "D60"), None);
    }

    #[test]
    fn user_agent_shape() {
        let mut p = Policy::new("D60", "3_0_0", "00:0f:d3:aa:bb:cc");
        assert_eq!(p.user_agent(), "Digium-D60/3_0_0");
        p.mac_in_user_agent = true;
        assert_eq!(p.user_agent(), "Digium-D60/3_0_0/000FD3AABBCC");
    }
}
