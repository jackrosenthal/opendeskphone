//! HTTPS: a device-generated self-signed certificate, kept in the identity
//! record, and the rustls server configuration on the RustCrypto provider.

use opendeskphone_config::ConfigStore;
use opendeskphone_tls::certificate::{Identity, stored_or_new};
use rustls::time_provider::DefaultTimeProvider;
use std::io;
use std::sync::{Arc, Mutex};

fn config(certificate: &[u8], key: &[u8]) -> Result<Arc<rustls::ServerConfig>, rustls::Error> {
    opendeskphone_tls::certificate::server_config(
        Arc::new(rustls_rustcrypto::provider()),
        Arc::new(DefaultTimeProvider),
        certificate,
        key,
    )
    .map(Arc::new)
}

/// The server configuration for the identity record's key and certificate,
/// or for new ones, which it keeps there.
pub(crate) fn server_config(
    store: &Mutex<ConfigStore>,
    hostname: &str,
) -> io::Result<Arc<rustls::ServerConfig>> {
    let lock = || store.lock().unwrap_or_else(|p| p.into_inner());
    let stored = lock().identity().map(|id| Identity {
        key: id.web_key_der,
        certificate: id.web_certificate_der,
    });
    let fill = |b: &mut [u8]| getrandom::fill(b).map_err(|e| e.to_string());
    let (made, new) = stored_or_new(stored.as_ref(), hostname, fill, |i| {
        config(&i.certificate, &i.key).ok()
    })
    .ok_or_else(|| io::Error::other("no usable HTTPS certificate"))?;
    if let Some(Identity { key, certificate }) = new {
        lock().update_identity(|id| {
            id.web_key_der = key;
            id.web_certificate_der = certificate;
            id.web_certificate_address.clear();
        });
    }
    Ok(made)
}

#[cfg(test)]
mod tests {
    use super::*;
    use opendeskphone_config::{Model, Nvdata};

    fn store() -> (tempfile::TempDir, Mutex<ConfigStore>) {
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::open(Nvdata::new(dir.path()), Model::D60).unwrap();
        (dir, Mutex::new(store))
    }

    fn stored(store: &Mutex<ConfigStore>) -> (Vec<u8>, Vec<u8>) {
        let id = store.lock().unwrap().identity().unwrap();
        (id.web_key_der, id.web_certificate_der)
    }

    #[test]
    fn generates_once_and_reuses() {
        let (_dir, store) = store();
        server_config(&store, "d60-test").unwrap();
        let first = stored(&store);
        server_config(&store, "other").unwrap();
        assert_eq!(stored(&store), first);
    }

    #[test]
    fn replaces_damaged_key() {
        let (_dir, store) = store();
        store.lock().unwrap().update_identity(|id| {
            id.web_key_der = b"junk".to_vec();
            id.web_certificate_der = b"junk".to_vec();
        });
        server_config(&store, "x").unwrap();
        let (key, certificate) = stored(&store);
        assert!(config(&certificate, &key).is_ok());
    }
}
