//! The web server's identity: a self-signed P-256 certificate, and the
//! server configuration that presents it.

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt::Display;
use core::str::FromStr;
use core::time::Duration;

use der::Encode;
use der::asn1::{Ia5String, UtcTime};
use p256::ecdsa::{DerSignature, SigningKey};
use p256::pkcs8::{DecodePrivateKey, EncodePrivateKey};
use rustls::ServerConfig;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::sign::{CertifiedKey, SingleCertAndKey};
use rustls::time_provider::TimeProvider;
use rustls_rustcrypto::sign::ecdsa::EcdsaSigningKeyP256;
use x509_cert::builder::profile::BuilderProfile;
use x509_cert::builder::{Builder, CertificateBuilder};
use x509_cert::certificate::TbsCertificate;
use x509_cert::ext::pkix::name::GeneralName;
use x509_cert::ext::pkix::{
    BasicConstraints, ExtendedKeyUsage, KeyUsage, KeyUsages, SubjectAltName,
};
use x509_cert::ext::{Extension, ToExtension};
use x509_cert::name::Name;
use x509_cert::serial_number::SerialNumber;
use x509_cert::spki::{SubjectPublicKeyInfo, SubjectPublicKeyInfoRef};
use x509_cert::time::{Time, Validity};

/// The start of the certificate's validity, 2020-01-01T00:00:00Z.  A
/// device may have no clock when it makes the certificate, so the validity
/// does not depend on "now".
pub const NOT_BEFORE: u64 = 1_577_836_800;
/// The last date UTCTime holds, 2049-12-31T23:59:59Z.
const NOT_AFTER: u64 = 2_524_607_999;

/// A PKCS #8 P-256 key and its self-signed certificate, both DER.
pub struct Identity {
    pub key: Vec<u8>,
    pub certificate: Vec<u8>,
}

/// Makes a certificate naming `hostname`, with `key` or, without one that
/// decodes, a new key.  `fill_random` fills a buffer with secure random
/// bytes.
pub(crate) fn self_signed(
    key: Option<&[u8]>,
    mut fill_random: impl FnMut(&mut [u8]) -> Result<(), String>,
    hostname: &str,
) -> Result<Identity, String> {
    let key = match key.and_then(|k| SigningKey::from_pkcs8_der(k).ok()) {
        Some(k) => k,
        None => new_key(&mut fill_random)?,
    };
    let cn: String = hostname
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_'))
        .take(60)
        .collect();
    let cn = if cn.is_empty() {
        String::from("opendeskphone")
    } else {
        cn
    };
    let alt_names = vec![GeneralName::DnsName(Ia5String::new(&cn).map_err(err)?)];
    let profile = Leaf {
        subject: Name::from_str(&format!("CN={cn},O=Open Desk Phone")).map_err(err)?,
        alt_names,
    };
    let mut serial = [0u8; 16];
    fill_random(&mut serial)?;
    serial[0] = serial[0] & 0x7f | 0x01;
    let time = |secs| {
        UtcTime::from_unix_duration(Duration::from_secs(secs))
            .map(Time::UtcTime)
            .map_err(err)
    };
    let validity = Validity::new(time(NOT_BEFORE)?, time(NOT_AFTER)?);
    let spki = SubjectPublicKeyInfo::from_key(key.verifying_key()).map_err(err)?;
    let builder = CertificateBuilder::new(
        profile,
        SerialNumber::new(&serial).map_err(err)?,
        validity,
        spki,
    )
    .map_err(err)?;
    let certificate = builder
        .build::<_, DerSignature>(&key)
        .map_err(err)?
        .to_der()
        .map_err(err)?;
    let key = key.to_pkcs8_der().map_err(err)?.as_bytes().to_vec();
    Ok(Identity { key, certificate })
}

/// What `config` makes of `stored`'s key and certificate, or, when it
/// makes nothing of them, of a new certificate naming `hostname`, which is
/// returned beside it for keeping.  A stored key that decodes is kept.
/// `None`, logged, when neither makes anything.
pub fn stored_or_new<T>(
    stored: Option<&Identity>,
    hostname: &str,
    fill_random: impl FnMut(&mut [u8]) -> Result<(), String>,
    config: impl Fn(&Identity) -> Option<T>,
) -> Option<(T, Option<Identity>)> {
    let stored = stored.filter(|i| !i.key.is_empty());
    if let Some(made) = stored.and_then(&config) {
        return Some((made, None));
    }
    if stored.is_some() {
        log::warn!("the stored HTTPS certificate is unusable; making a new one");
    }
    let new = match self_signed(stored.map(|i| i.key.as_slice()), fill_random, hostname) {
        Ok(new) => new,
        Err(e) => {
            log::error!("making an HTTPS certificate: {e}");
            return None;
        }
    };
    let Some(made) = config(&new) else {
        log::error!("the new HTTPS certificate is unusable");
        return None;
    };
    log::info!("made an HTTPS certificate for {hostname}");
    Some((made, Some(new)))
}

/// The configuration of an HTTP/1.1 server presenting `certificate` with
/// `key`, a PKCS #8 P-256 key: TLS 1.2 and 1.3, no client certificates.
pub fn server_config(
    provider: Arc<CryptoProvider>,
    time: Arc<dyn TimeProvider>,
    certificate: &[u8],
    key: &[u8],
) -> Result<ServerConfig, rustls::Error> {
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.to_vec()));
    let signer = EcdsaSigningKeyP256::try_from(&key)?;
    let certified = CertifiedKey::new(
        vec![CertificateDer::from(certificate.to_vec())],
        Arc::new(signer),
    );
    let mut config = ServerConfig::builder_with_details(provider, time)
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])?
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(SingleCertAndKey::from(certified)));
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(config)
}

fn err(e: impl Display) -> String {
    format!("{e}")
}

fn new_key(
    fill_random: &mut impl FnMut(&mut [u8]) -> Result<(), String>,
) -> Result<SigningKey, String> {
    // Draw scalars until one is in range (all but a 2^-32 sliver are).
    for _ in 0..8 {
        let mut scalar = [0u8; 32];
        fill_random(&mut scalar)?;
        if let Ok(k) = SigningKey::from_slice(&scalar) {
            return Ok(k);
        }
    }
    Err(String::from("could not generate a key"))
}

/// A self-signed leaf for a TLS server.
struct Leaf {
    subject: Name,
    alt_names: Vec<GeneralName>,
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
        _spk: SubjectPublicKeyInfoRef<'_>,
        _issuer_spk: SubjectPublicKeyInfoRef<'_>,
        tbs: &TbsCertificate,
    ) -> x509_cert::builder::Result<Vec<Extension>> {
        let subject = tbs.subject();
        let mut extensions = Vec::new();
        let basic = BasicConstraints {
            ca: false,
            path_len_constraint: None,
        };
        extensions.push(basic.to_extension(subject, &extensions)?);
        extensions
            .push(KeyUsage(KeyUsages::DigitalSignature.into()).to_extension(subject, &extensions)?);
        extensions.push(
            ExtendedKeyUsage(vec![const_oid::db::rfc5280::ID_KP_SERVER_AUTH])
                .to_extension(subject, &extensions)?,
        );
        extensions.push(SubjectAltName(self.alt_names.clone()).to_extension(subject, &extensions)?);
        Ok(extensions)
    }
}
