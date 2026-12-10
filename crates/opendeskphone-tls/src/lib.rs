//! TLS for the phones and the ATAs on rustls, with the platform's crypto
//! provider and clock: the client's certificate policy, and with features
//! the web server's self-signed certificate (`certificate`) and TLS
//! connections over any platform TCP stream (`stream`).

#![no_std]

extern crate alloc;

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::fmt;

use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{
    CryptoProvider, WebPkiSupportedAlgorithms, verify_tls12_signature, verify_tls13_signature,
};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::time_provider::TimeProvider;
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};

#[cfg(feature = "certificate")]
pub mod certificate;
#[cfg(feature = "stream")]
mod stream;

#[cfg(feature = "stream")]
pub use stream::{ServerTlsStream, Side, TlsError, TlsStream};

#[derive(Debug)]
pub enum Error {
    Tls(rustls::Error),
    /// Certificate checking is on, but no trusted root parses.
    NoRoots,
}

impl From<rustls::Error> for Error {
    fn from(e: rustls::Error) -> Self {
        Error::Tls(e)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Tls(e) => write!(f, "{e}"),
            Error::NoRoots => {
                f.write_str("certificate checking is on but no trusted roots are configured")
            }
        }
    }
}

/// How a client authenticates servers.
#[derive(Clone, Copy, Debug)]
pub enum Verify<'a> {
    /// Accepts any certificate, as for a PBX with a self-signed one.  The
    /// handshake still proves the server holds the certificate's key.
    Any,
    /// Checks the certificate against `roots` and the server's name.
    Roots {
        /// CA certificates, each DER or PEM (a PEM input may hold several).
        /// Certificates that do not parse are skipped.
        roots: &'a [&'a [u8]],
        /// Accepts a certificate that names the server only through a
        /// wildcard.  RFC 5922 (section 7.2) does not allow these for SIP.
        wildcards: bool,
    },
}

/// The client configuration for `verify`: TLS 1.2 and 1.3, no client
/// certificates.  `time` is the clock certificate checks use.
pub fn client_config(
    provider: Arc<CryptoProvider>,
    time: Arc<dyn TimeProvider>,
    verify: Verify<'_>,
) -> Result<ClientConfig, Error> {
    let builder = ClientConfig::builder_with_details(provider.clone(), time)
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])?;
    let config = match verify {
        Verify::Any => builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AnyCertificate(
                provider.signature_verification_algorithms,
            ))),
        Verify::Roots {
            roots,
            wildcards: true,
        } => builder.with_root_certificates(root_store(roots)?),
        Verify::Roots {
            roots,
            wildcards: false,
        } => {
            let usual =
                WebPkiServerVerifier::builder_with_provider(Arc::new(root_store(roots)?), provider)
                    .build()
                    .map_err(|e| Error::Tls(rustls::Error::General(alloc::format!("{e}"))))?;
            builder
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(NoWildcards(usual)))
        }
    };
    Ok(config.with_no_client_auth())
}

fn root_store(roots: &[&[u8]]) -> Result<RootCertStore, Error> {
    let mut store = RootCertStore::empty();
    for &root in roots {
        let mut pem = false;
        for cert in CertificateDer::pem_slice_iter(root) {
            pem = true;
            if let Ok(cert) = cert {
                let _ = store.add(cert);
            }
        }
        if !pem {
            let _ = store.add(CertificateDer::from(root));
        }
    }
    if store.is_empty() {
        return Err(Error::NoRoots);
    }
    Ok(store)
}

#[derive(Debug)]
struct AnyCertificate(WebPkiSupportedAlgorithms);

impl ServerCertVerifier for AnyCertificate {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, cert, dss, &self.0)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, dss, &self.0)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_schemes()
    }
}

/// The usual checks, and then stock's wildcard rule: the server's name
/// must be one of the certificate's names as written, not the match of a
/// wildcard name.  Stock's SIP stack makes the same decision after the
/// handshake: with `tls_allow_wildcard_certs` off, a certificate whose
/// name is `*.domain` is refused.
#[derive(Debug)]
struct NoWildcards(Arc<WebPkiServerVerifier>);

/// Whether `cert` names `server` without a wildcard.
fn names_exactly(cert: &CertificateDer<'_>, server: &ServerName<'_>) -> bool {
    let ServerName::DnsName(server) = server else {
        // An address is never matched by a wildcard.
        return true;
    };
    let Ok(cert) = webpki::EndEntityCert::try_from(cert) else {
        return false;
    };
    let server = server.as_ref().trim_end_matches('.');
    cert.valid_dns_names()
        .any(|name| name.trim_end_matches('.').eq_ignore_ascii_case(server))
}

impl ServerCertVerifier for NoWildcards {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let ok = self
            .0
            .verify_server_cert(end_entity, intermediates, server_name, ocsp, now)?;
        if !names_exactly(end_entity, server_name) {
            log::warn!(
                "tls: the server's certificate names it only by a wildcard, which RFC 5922 (section 7.2) does not allow and `tls_allow_wildcard_certs` is off"
            );
            return Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::NotValidForName,
            ));
        }
        Ok(ok)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_verify_schemes()
    }
}

#[cfg(all(test, feature = "certificate"))]
mod tests {
    use alloc::format;
    use alloc::string::String;
    use der::Decode;
    use der::pem::LineEnding;
    use x509_cert::ext::pkix::SubjectAltName;
    use x509_cert::ext::pkix::name::GeneralName;

    use super::*;
    use crate::certificate::{Identity, self_signed};

    fn make(key: Option<&[u8]>, byte: u8) -> Identity {
        let fill = |b: &mut [u8]| {
            b.fill(byte);
            Ok(())
        };
        self_signed(key, fill, "ht502-000B820A1B2C").unwrap()
    }

    #[test]
    fn certificate_names_the_host() {
        let cert = x509_cert::Certificate::from_der(&make(None, 1).certificate).unwrap();
        let (_, san) = cert
            .tbs_certificate()
            .get_extension::<SubjectAltName>()
            .unwrap()
            .unwrap();
        let names: Vec<String> = san
            .0
            .iter()
            .map(|n| match n {
                GeneralName::DnsName(d) => String::from(d.as_str()),
                _ => String::new(),
            })
            .collect();
        assert_eq!(names, ["ht502-000B820A1B2C"]);
    }

    #[test]
    fn certificate_keeps_a_key_that_decodes() {
        let key = make(None, 1).key;
        assert_eq!(make(Some(&key), 2).key, key);
        assert_ne!(make(Some(b"junk"), 2).key, key);
    }

    #[test]
    fn roots_der_or_pem() {
        let der = make(None, 1).certificate;
        let pem = der::pem::encode_string("CERTIFICATE", LineEnding::LF, &der).unwrap();
        let pem = format!("A bundle's comment\n{pem}");
        assert_eq!(root_store(&[&der]).unwrap().len(), 1);
        assert_eq!(root_store(&[pem.as_bytes(), b"junk"]).unwrap().len(), 1);
        assert!(matches!(root_store(&[b"junk"]), Err(Error::NoRoots)));
    }
}
