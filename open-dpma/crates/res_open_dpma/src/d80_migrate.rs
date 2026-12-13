//! Migrates a stock-firmware D80 to Open Desk Phone, the way
//! [`opendeskphone_recovery::migrate`] describes.
//!
//! During provisioning, Open DPMA detects the stock firmware (version <3) when it's installing Open
//! Desk Phone (version >=3).  When this is detected, Open DPMA uploads the kit to the phone, then
//! sends the phone a configuration document whose `lan_port_mode` runs the kit.  A phone whose
//! installation fails is migrated again when it next asks for its configuration.
//!
//! If `d80_stock_firmware_migration` is set to `no`, Open DPMA will never attempt this migration.

use dpma_ast::bformat;
use dpma_ast::dpma_bytes::ByteSlice;
use dpma_ast::dpma_log;
use opendeskphone_recovery::migrate::{self, Kit};
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

const MODEL: &[u8] = migrate::MODEL.as_bytes();

/// If a phone's configuration is reapplied within this window, the file
/// is not uploaded again.
const STAGE_TTL: Duration = Duration::from_secs(120);

/// A built kit, or the reason the kit could not be built.
type Built = Result<Arc<Kit>, String>;

/// A cache entry for the package file: its path, plus the modification
/// time and size it was read at.
type CachedKit = Option<(Vec<u8>, (Option<SystemTime>, u64), Built)>;

/// Cache of the last built kit.
static KIT: Mutex<CachedKit> = Mutex::new(None);

/// Returns the kit built from the firmware package's Open Desk Phone
/// image, or None if `d80_stock_firmware_migration` is disabled, there is no
/// D80 package, or its image cannot be used for migration.  Failures are
/// logged once per change of the file.
pub fn kit() -> Option<Arc<Kit>> {
    let general = crate::config::get();
    let package = crate::firmware::find(MODEL)?;
    if package.file.is_empty() {
        return None;
    }
    // Like `checksum_attr`, require a plain file name in the package
    // directory, not a URL or an absolute path.
    if package.file.starts_with(b"/") || package.file.contains_str("//") {
        return None;
    }
    let path = bformat!(
        "{}/{}",
        general.firmware_package_directory,
        crate::util::truncate(&package.file, 0x1000)
    );
    let path = crate::util::truncate(&path, 0x1000);
    let meta = match std::fs::metadata(crate::util::path(&path)) {
        Ok(m) => m,
        Err(e) => {
            dpma_log!(
                "Migration of a stock {}: {} cannot be read: {}",
                String::from_utf8_lossy(MODEL),
                String::from_utf8_lossy(&path),
                e
            );
            return None;
        }
    };
    let stamp = (meta.modified().ok(), meta.len());
    let mut g = KIT.lock().unwrap_or_else(|e| e.into_inner());
    match g.as_ref() {
        Some((p, s, built)) if *p == path && *s == stamp => built.clone().ok(),
        _ => {
            let bytes = std::fs::read(crate::util::path(&path));
            let built = match bytes {
                Ok(bytes) => Kit::build(&bytes).map(Arc::new),
                Err(e) => Err(e.to_string()),
            };
            if let Err(why) = &built {
                dpma_log!(
                    "Migration of a stock {}: no usable image in {}: {}",
                    String::from_utf8_lossy(MODEL),
                    String::from_utf8_lossy(&path),
                    why
                );
            }
            *g = Some((path, stamp, built.clone()));
            built.ok()
        }
    }
}

/// Returns a kit if the phone behind this transaction should be migrated:
/// it runs stock firmware for [`MODEL`] (its user agent names a version
/// below 3), and the firmware package contains an Open Desk Phone image
/// for it.
pub fn plan(tx: &crate::session::Transaction) -> Option<Arc<Kit>> {
    if !crate::config::get().d80_stock_firmware_migration {
        return None;
    }
    // The user agent looks like "Digium D80 1_12_13": vendor, model, then
    // version.  (`phone_model` also accepts "sangoma p" as a vendor, but
    // no Sangoma phone runs this stock firmware.)
    let (vendor, rest) = tx.user_agent.split_once_str(" ")?;
    if !vendor.eq_ignore_ascii_case(b"Digium") {
        return None;
    }
    let (model, rest) = rest.split_once_str(" ")?;
    if !model.eq_ignore_ascii_case(MODEL) {
        return None;
    }
    let version = rest.split(|&c| c == b' ').next().unwrap_or(b"");
    if !std::str::from_utf8(version.trim_ascii()).is_ok_and(migrate::is_stock_version) {
        return None;
    }
    kit()
}

/// The IP address of the phone's web server: taken from the host of the
/// response URI, or from the session's contact.  A host name is not
/// usable, since this module has no DNS resolver; a phone that is
/// reachable only by name is not migrated.
pub fn phone_ip(tx: &crate::session::Transaction) -> Option<IpAddr> {
    let contact = tx
        .session
        .as_ref()
        .map(|s| s.lock().contact.clone())
        .unwrap_or_default();
    for uri in [&tx.response_uri, &contact] {
        // The address is what follows the scheme and any user part, up to
        // the first parameter.  A response URI has no user part
        // (`pjsip:10.0.0.5:5060;transport=udp`), which `to_host_port`
        // does not split.
        let uri = dpma_proto::uri::get_in_brackets(uri);
        let (addr, _) = dpma_proto::uri::phone_utils_parse_uri(&uri);
        let (host, _) = dpma_proto::uri::split_hostport(&addr);
        let Ok(text) = std::str::from_utf8(&host) else {
            continue;
        };
        match text.trim().parse::<IpAddr>() {
            Ok(ip) => return Some(ip),
            Err(_) => continue,
        }
    }
    None
}

/// For each phone, when the kit's file was last uploaded and for which kit.
type StagedKits = Option<HashMap<Vec<u8>, (Instant, Arc<Kit>)>>;

static STAGED: Mutex<StagedKits> = Mutex::new(None);

/// Uploads the kit's file to the phone, unless it was uploaded recently
/// for the same kit.  A failed upload is not remembered, so the next
/// configuration apply tries again.
pub fn stage(mac: &[u8], ip: IpAddr, kit: &Arc<Kit>) {
    {
        let mut g = STAGED.lock().unwrap_or_else(|e| e.into_inner());
        let staged = g.get_or_insert_with(HashMap::new);
        if let Some((when, old)) = staged.get(mac) {
            if when.elapsed() < STAGE_TTL && Arc::ptr_eq(old, kit) {
                return;
            }
        }
        staged.insert(mac.to_vec(), (Instant::now(), kit.clone()));
    }
    dpma_log!(
        "Migration of {:#?}: uploading Open Desk Phone {} and its recovery to {}",
        String::from_utf8_lossy(mac),
        kit.version,
        ip
    );
    if let Err(e) = kit.upload(ip, |_, _| {}) {
        dpma_log!(
            "Migration of {:#?}: the upload failed: {}",
            String::from_utf8_lossy(mac),
            e
        );
        STAGED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
            .map(|staged| staged.remove(mac));
    }
}
