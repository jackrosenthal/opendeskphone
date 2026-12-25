//! What each end of a tunnel holds: a certificate with its key, and the
//! certificate of the other end.

use std::fmt;
use std::sync::Arc;

use ml_dsa::pkcs8::DecodePrivateKey;
use ml_dsa::{MlDsa65, SigningKey};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
use rustls::sign::CertifiedKey;

use crate::pq::Key;

/// A phone's credentials: PEM text with the phone's certificate, the
/// certificate's PKCS #8 key, and Open DPMA's certificate, in any order but
/// for the two certificates.
#[derive(Clone)]
pub struct Credentials {
    pub(crate) certified: Arc<CertifiedKey>,
    pub(crate) server: CertificateDer<'static>,
}

/// Compared by the certificates, each of which belongs to one key.
impl PartialEq for Credentials {
    fn eq(&self, other: &Self) -> bool {
        self.certified.cert == other.certified.cert && self.server == other.server
    }
}

/// Never shows the key.
impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Credentials")
    }
}

impl Credentials {
    pub fn from_pem(pem: &str) -> Result<Self, String> {
        let certificates: Vec<_> = CertificateDer::pem_slice_iter(pem.as_bytes())
            .collect::<Result<_, _>>()
            .map_err(|e| format!("not PEM text: {e}"))?;
        let [phone, server]: [CertificateDer<'static>; 2] =
            certificates.try_into().map_err(|c: Vec<_>| {
                format!(
                    "{} certificate(s) instead of two, the phone's and the server's",
                    c.len()
                )
            })?;
        Ok(Credentials {
            certified: Arc::new(certified(phone, pem)?),
            server,
        })
    }
}

/// `certificate` with the PKCS #8 key in `pem`, when they belong together.
pub(crate) fn certified(
    certificate: CertificateDer<'static>,
    pem: &str,
) -> Result<CertifiedKey, String> {
    let key = PrivatePkcs8KeyDer::from_pem_slice(pem.as_bytes())
        .map_err(|_| "no private key".to_owned())?;
    let key = SigningKey::<MlDsa65>::from_pkcs8_der(key.secret_pkcs8_der())
        .map_err(|_| "the private key is not an ML-DSA-65 key".to_owned())?;
    let public = ml_dsa::VerifyingKey::encode(key.as_ref());
    let entity = rustls::server::ParsedCertificate::try_from(&certificate)
        .map_err(|e| format!("not a certificate: {e}"))?;
    if !entity
        .subject_public_key_info()
        .ends_with(public.as_slice())
    {
        return Err("the private key is not the certificate's".into());
    }
    Ok(CertifiedKey::new(
        vec![certificate],
        Arc::new(Key(Arc::new(key))),
    ))
}

#[cfg(feature = "server")]
pub use issue::Identity;

#[cfg(feature = "server")]
mod issue {
    use std::str::FromStr;
    use std::time::Duration;

    use der::asn1::UtcTime;
    use der::pem::LineEnding;
    use der::{Encode, EncodePem};
    use ml_dsa::pkcs8::EncodePrivateKey;
    use x509_cert::builder::profile::BuilderProfile;
    use x509_cert::builder::{Builder, CertificateBuilder};
    use x509_cert::certificate::TbsCertificate;
    use x509_cert::ext::pkix::BasicConstraints;
    use x509_cert::ext::{Extension, ToExtension};
    use x509_cert::name::Name;
    use x509_cert::serial_number::SerialNumber;
    use x509_cert::spki::{SubjectPublicKeyInfo, SubjectPublicKeyInfoRef};
    use x509_cert::time::{Time, Validity};

    use super::*;

    /// 2020-01-01T00:00:00Z: a certificate is valid whatever the clock of
    /// the device it is made for or by.
    const NOT_BEFORE: u64 = 1_577_836_800;
    /// 2049-12-31T23:59:59Z, the last date UTCTime holds.
    const NOT_AFTER: u64 = 2_524_607_999;

    /// A certificate with its key, as Open DPMA keeps one for itself and
    /// one for each satellite phone.
    #[derive(Clone)]
    pub struct Identity {
        pem: String,
        pub(crate) certified: Arc<CertifiedKey>,
    }

    struct SelfSigned(Name);

    impl BuilderProfile for SelfSigned {
        fn get_issuer(&self, subject: &Name) -> Name {
            subject.clone()
        }

        fn get_subject(&self) -> Name {
            self.0.clone()
        }

        fn build_extensions(
            &self,
            _: SubjectPublicKeyInfoRef<'_>,
            _: SubjectPublicKeyInfoRef<'_>,
            tbs: &TbsCertificate,
        ) -> x509_cert::builder::Result<Vec<Extension>> {
            // rustls takes only version 3 certificates, which are those
            // with an extension.
            let leaf = BasicConstraints {
                ca: false,
                path_len_constraint: None,
            };
            Ok(vec![leaf.to_extension(tbs.subject(), &[])?])
        }
    }

    impl Identity {
        /// A new key and its self-signed certificate.  `name` is for people
        /// who look at the certificate.
        pub fn generate(name: &str) -> Result<Self, String> {
            fn err(e: impl fmt::Display) -> String {
                e.to_string()
            }
            let mut seed = [0; 32];
            getrandom::fill(&mut seed).map_err(err)?;
            let mut serial = [0; 16];
            getrandom::fill(&mut serial).map_err(err)?;
            serial[0] = serial[0] & 0x7f | 1;
            let name: String = name
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || "-._ ".contains(*c))
                .take(60)
                .collect();
            let name = match name.trim() {
                "" => "phone",
                name => name,
            };
            let time = |secs| {
                UtcTime::from_unix_duration(Duration::from_secs(secs))
                    .map(Time::UtcTime)
                    .map_err(err)
            };
            let key = SigningKey::<MlDsa65>::from_seed(&seed.into());
            let certificate = CertificateBuilder::new(
                SelfSigned(Name::from_str(&format!("CN={name},O=Open DPMA")).map_err(err)?),
                SerialNumber::new(&serial).map_err(err)?,
                Validity::new(time(NOT_BEFORE)?, time(NOT_AFTER)?),
                SubjectPublicKeyInfo::from_key(AsRef::<ml_dsa::VerifyingKey<_>>::as_ref(&key))
                    .map_err(err)?,
            )
            .and_then(|b| b.build::<_, ml_dsa::Signature<MlDsa65>>(&key))
            .map_err(err)?;
            let pem = format!(
                "{}{}",
                certificate.to_pem(LineEnding::LF).map_err(err)?,
                key.to_pkcs8_pem(LineEnding::LF).map_err(err)?.as_str(),
            );
            let certificate = CertificateDer::from(certificate.to_der().map_err(err)?);
            let certified = Arc::new(certified(certificate, &pem)?);
            Ok(Identity { pem, certified })
        }

        /// What [`Identity::to_pem`] wrote.
        pub fn from_pem(pem: &str) -> Result<Self, String> {
            let certificate = CertificateDer::from_pem_slice(pem.as_bytes())
                .map_err(|_| "no certificate".to_owned())?;
            Ok(Identity {
                pem: pem.to_owned(),
                certified: Arc::new(certified(certificate, pem)?),
            })
        }

        /// The certificate and the key.
        pub fn to_pem(&self) -> &str {
            &self.pem
        }

        /// The certificate, DER.
        pub fn certificate(&self) -> &[u8] {
            &self.certified.cert[0]
        }

        /// The PEM text of this phone's [`Credentials`] for `server`.
        pub fn credentials_pem(&self, server: &Identity) -> String {
            let end = "-----END CERTIFICATE-----\n";
            let certificate = server
                .pem
                .find(end)
                .map_or("", |at| &server.pem[..at + end.len()]);
            format!("{}{certificate}", self.pem)
        }
    }
}
