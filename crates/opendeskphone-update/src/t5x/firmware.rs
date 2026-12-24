//! The firmware files of the T5x's radios that only the stock root file
//! system has.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;

use log::{info, warn};

/// Where stock keeps the files, under the root file system.
const STOCK_DIR: &str = "phone/boot/firmware";

enum Source {
    File(&'static str),
    /// The QCA9377's files on USB, for [`ath10k_usb`].
    Ath10kUsb {
        otp: &'static str,
        firmware: &'static str,
    },
}

/// What Linux's drivers ask for, and what stock has.  The radio of most
/// phones comes first, for when the space runs out.
const FILES: &[(&str, Source)] = &[
    // QCA9377 on SDIO
    (
        "ath10k/QCA9377/hw1.0/board.bin",
        Source::File("bdwlan30.bin"),
    ),
    (
        "qca/rampatch_00230302.bin",
        Source::File("qca/rampatch_tlv_tf_1.1.tlv"),
    ),
    (
        "qca/nvm_00230302.bin",
        Source::File("qca/nvm_tlv_tf_1.1_master.bin"),
    ),
    // BCM43013
    (
        "brcm/brcmfmac43012-sdio.bin",
        Source::File("fw_bcm43013c1_ag.bin"),
    ),
    (
        "brcm/brcmfmac43012-sdio.txt",
        Source::File("nvram_ap6203bm.txt"),
    ),
    (
        "brcm/brcmfmac43012-sdio.clm_blob",
        Source::File("clm_bcm43013c1_ag.blob"),
    ),
    ("brcm/BCM.hcd", Source::File("bcm/BCM43013A0.hcd")),
    // RTL8821CS
    (
        "rtl_bt/rtl8821cs_config.bin",
        Source::File("rtl/rtl8821cs_config"),
    ),
    // QCA9377 on USB (WF50)
    (
        "ath10k/QCA9377/hw1.1/board.bin",
        Source::File("fakeboar.bin"),
    ),
    (
        "ath10k/QCA9377/hw1.1/firmware-usb-5.bin",
        Source::Ath10kUsb {
            otp: "otp.bin",
            firmware: "athwlan.bin",
        },
    ),
];

/// Copies the files from the stock root file system at `root` to `dest`,
/// under the names that Linux's drivers ask for.  Older stock releases lack
/// some of the files, which is logged.  An error is about writing.
pub fn copy_from_stock(root: &Path, dest: &Path) -> io::Result<()> {
    let stock = root.join(STOCK_DIR);
    let read = |name: &str| {
        fs::read(stock.join(name)).inspect_err(|e| warn!("firmware {STOCK_DIR}/{name}: {e}"))
    };
    for (name, source) in FILES {
        let data = match source {
            Source::File(name) => read(name),
            Source::Ath10kUsb { otp, firmware } => {
                read(otp).and_then(|otp| read(firmware).map(|firmware| ath10k_usb(&otp, &firmware)))
            }
        };
        if let Ok(data) = data {
            write(&dest.join(name), &data)?;
            info!("firmware {name}: {} bytes from stock", data.len());
        }
    }
    Ok(())
}

/// Leaves no partial file, which would hide the one in `/lib/firmware`.
fn write(path: &Path, data: &[u8]) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let part = path.with_added_extension("part");
    File::create(&part)
        .and_then(|mut f| f.write_all(data).and_then(|()| f.sync_all()))
        .and_then(|()| fs::rename(&part, path))
        .inspect_err(|_| {
            let _ = fs::remove_file(&part);
        })
}

/// Packs the QCA9377's files for USB into the container that `ath10k_usb`
/// loads (`ath10k_core_fetch_firmware_api_n` in the kernel).
fn ath10k_usb(otp: &[u8], firmware: &[u8]) -> Vec<u8> {
    /// `ATH10K_FW_FEATURE_IGNORE_OTP_RESULT`
    const FEATURES: [u8; 1] = [1 << 7];
    /// `ATH10K_FW_WMI_OP_VERSION_TLV`
    const WMI_OP_TLV: u32 = 4;
    /// `ATH10K_FW_HTT_OP_VERSION_TLV`
    const HTT_OP_TLV: u32 = 3;
    let mut out = b"QCA-ATH10K\0\0".to_vec();
    for (id, data) in [
        (2u32, &FEATURES[..]),
        (5, &WMI_OP_TLV.to_le_bytes()),
        (6, &HTT_OP_TLV.to_le_bytes()),
        (4, otp),
        (3, firmware),
    ] {
        out.extend(id.to_le_bytes());
        out.extend((data.len() as u32).to_le_bytes());
        out.extend(data);
        out.resize(out.len().next_multiple_of(4), 0);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packs_ath10k_usb() {
        let words = |w: &[u32]| w.iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<_>>();
        let expected = [
            b"QCA-ATH10K\0\0".to_vec(),
            words(&[2, 1, 0x80, 5, 4, 4, 6, 4, 3, 4, 5]),
            b"otp..\0\0\0".to_vec(),
            words(&[3, 4]),
            b"wlan".to_vec(),
        ]
        .concat();
        assert_eq!(ath10k_usb(b"otp..", b"wlan"), expected);
    }

    #[test]
    fn copies_what_stock_has() {
        let (root, dest) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let stock = root.path().join(STOCK_DIR);
        fs::create_dir_all(stock.join("bcm")).unwrap();
        for name in ["otp.bin", "bcm/BCM43013A0.hcd"] {
            fs::write(stock.join(name), name).unwrap();
        }
        copy_from_stock(root.path(), dest.path()).unwrap();
        let read = |name: &str| fs::read(dest.path().join(name)).ok();
        assert_eq!(
            read("brcm/BCM.hcd").as_deref(),
            Some(&b"bcm/BCM43013A0.hcd"[..])
        );
        // `athwlan.bin` is missing.
        assert_eq!(read("ath10k/QCA9377/hw1.1/firmware-usb-5.bin"), None);
    }
}
