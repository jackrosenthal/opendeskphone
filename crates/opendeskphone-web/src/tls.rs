//! HTTPS: a device-generated self-signed certificate (P-256, pure Rust)
//! and the rustls server configuration on the RustCrypto provider.

use opendeskphone_config::ConfigStore;
use p256::ecdsa::{DerSignature, SigningKey};
use p256::pkcs8::{DecodePrivateKey, EncodePrivateKey};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use std::io;
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use x509_cert::builder::profile::BuilderProfile;
use x509_cert::builder::{self, Builder, CertificateBuilder};
use x509_cert::certificate::TbsCertificate;
use x509_cert::der::Encode;
use x509_cert::der::asn1::{Ia5String, UtcTime};
use x509_cert::ext::pkix::name::GeneralName;
use x509_cert::ext::pkix::{
    AuthorityKeyIdentifier, BasicConstraints, KeyUsage, KeyUsages, SubjectAltName,
    SubjectKeyIdentifier,
};
use x509_cert::ext::{Extension, ToExtension};
use x509_cert::name::Name;
use x509_cert::serial_number::SerialNumber;
use x509_cert::spki::{SubjectPublicKeyInfoOwned, SubjectPublicKeyInfoRef};
use x509_cert::time::{Time, Validity};

// The phone has no clock until SNTP answers, so the certificate's validity
// cannot depend on "now": it runs from 2020 to the last date UTCTime holds.
const NOT_BEFORE: u64 = 1_577_836_800; // 2020-01-01T00:00:00Z
const NOT_AFTER: u64 = 2_524_607_999; // 2049-12-31T23:59:59Z

fn err(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}

fn new_key() -> io::Result<SigningKey> {
    // Draw scalars until one is in range (all but a 2^-32 sliver are).
    for _ in 0..8 {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).map_err(err)?;
        if let Ok(k) = SigningKey::from_slice(&bytes) {
            return Ok(k);
        }
    }
    Err(err("could not generate a key"))
}

/// The profile of the certificate: a self-signed leaf for `name`.
struct Leaf {
    subject: Name,
    name: Ia5String,
}

impl BuilderProfile for Leaf {
    fn get_issuer(&self, subject: &Name) -> Name {
        subject.clone()
    }

    fn get_subject(&self) -> Name {
        self.subject.clone()
    }

    fn build_extensions(
        &self,
        spk: SubjectPublicKeyInfoRef<'_>,
        issuer_spk: SubjectPublicKeyInfoRef<'_>,
        tbs: &TbsCertificate,
    ) -> builder::Result<Vec<Extension>> {
        let subject = tbs.subject();
        let mut extensions = Vec::new();
        extensions.push(SubjectKeyIdentifier::try_from(spk)?.to_extension(subject, &extensions)?);
        extensions.push(
            AuthorityKeyIdentifier::try_from(issuer_spk)?.to_extension(subject, &extensions)?,
        );
        let basic = BasicConstraints {
            ca: false,
            path_len_constraint: None,
        };
        extensions.push(basic.to_extension(subject, &extensions)?);
        let usage =
            KeyUsages::DigitalSignature | KeyUsages::NonRepudiation | KeyUsages::KeyAgreement;
        extensions.push(KeyUsage(usage).to_extension(subject, &extensions)?);
        let san = SubjectAltName(vec![GeneralName::DnsName(self.name.clone())]);
        extensions.push(san.to_extension(subject, &extensions)?);
        Ok(extensions)
    }
}

/// Makes a self-signed certificate for `key`.
fn self_signed(key: &SigningKey, hostname: &str) -> io::Result<Vec<u8>> {
    let cn: String = hostname
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_'))
        .take(60)
        .collect();
    let cn = if cn.is_empty() {
        "opendeskphone".to_owned()
    } else {
        cn
    };
    let subject = Name::from_str(&format!("CN={cn},O=Open Desk Phone")).map_err(err)?;
    let mut serial = [0u8; 16];
    getrandom::fill(&mut serial).map_err(err)?;
    serial[0] &= 0x7f;
    serial[0] |= 0x01;
    let time = |secs| {
        UtcTime::from_unix_duration(Duration::from_secs(secs))
            .map(Time::UtcTime)
            .map_err(err)
    };
    let validity = Validity::new(time(NOT_BEFORE)?, time(NOT_AFTER)?);
    let spki = SubjectPublicKeyInfoOwned::from_key(key.verifying_key()).map_err(err)?;
    let profile = Leaf {
        subject,
        name: Ia5String::new(&cn).map_err(err)?,
    };
    let builder = CertificateBuilder::new(
        profile,
        SerialNumber::new(&serial).map_err(err)?,
        validity,
        spki,
    )
    .map_err(err)?;
    let cert = builder.build::<_, DerSignature>(key).map_err(err)?;
    cert.to_der().map_err(err)
}

/// Loads the key and certificate from the identity record, or makes new
/// ones and keeps them there.
pub(crate) fn key_and_cert(
    store: &Mutex<ConfigStore>,
    hostname: &str,
) -> io::Result<(Vec<u8>, Vec<u8>)> {
    let lock = || store.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(id) = lock().identity()
        && !id.web_key_der.is_empty()
    {
        if SigningKey::from_pkcs8_der(&id.web_key_der).is_ok() && !id.web_certificate_der.is_empty()
        {
            return Ok((id.web_key_der, id.web_certificate_der));
        }
        log::warn!("stored HTTPS key is unreadable; generating a new one");
    }
    let key = new_key()?;
    let cert = self_signed(&key, hostname)?;
    let key_der = key.to_pkcs8_der().map_err(err)?.as_bytes().to_vec();
    lock().update_identity(|id| {
        id.web_key_der = key_der.clone();
        id.web_certificate_der = cert.clone();
        id.web_certificate_address.clear();
    });
    log::info!("generated a new HTTPS certificate");
    Ok((key_der, cert))
}

/// The rustls configuration: RustCrypto provider, TLS 1.2 and 1.3, no
/// client certificates.
pub(crate) fn server_config(
    store: &Mutex<ConfigStore>,
    hostname: &str,
) -> io::Result<Arc<rustls::ServerConfig>> {
    let (key, cert) = key_and_cert(store, hostname)?;
    let provider = Arc::new(rustls_rustcrypto::provider());
    let mut cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(err)?
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(cert)],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key)),
        )
        .map_err(err)?;
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(cfg))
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

    #[test]
    fn generates_once_and_reuses() {
        let (_dir, store) = store();
        let (k1, c1) = key_and_cert(&store, "d60-test").unwrap();
        let (k2, c2) = key_and_cert(&store, "other").unwrap();
        assert_eq!(k1, k2);
        assert_eq!(c1, c2);
        // The certificate parses and names the host.
        use x509_cert::der::Decode;
        let cert = x509_cert::Certificate::from_der(&c1).unwrap();
        assert!(
            cert.tbs_certificate()
                .subject()
                .to_string()
                .contains("d60-test")
        );
        server_config(&store, "d60-test").unwrap();
    }

    #[test]
    fn replaces_damaged_key() {
        let (_dir, store) = store();
        store.lock().unwrap().update_identity(|id| {
            id.web_key_der = b"junk".to_vec();
            id.web_certificate_der = b"junk".to_vec();
        });
        let (k, _) = key_and_cert(&store, "x").unwrap();
        assert!(SigningKey::from_pkcs8_der(&k).is_ok());
    }
}
