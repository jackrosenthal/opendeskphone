//! rustls configurations on odp-smol's crypto provider, random number
//! generator, and wall clock, for the connections of `opendeskphone_tls`.
//!
//! Cipher suites: TLS 1.3 AES-128-GCM and AES-256-GCM; TLS 1.2 ECDHE-RSA
//! and ECDHE-ECDSA with AES-128-GCM and AES-256-GCM.  Key exchange: X25519,
//! P-256, and P-384.  Server keys: RSA (PKCS#1 and PSS), ECDSA P-256 and
//! P-384, and Ed25519.  No client certificates.  Certificate checks need the
//! wall clock ([`crate::unix_time`]); before it is set, verified handshakes
//! fail.

use alloc::sync::Arc;
use alloc::vec;

use opendeskphone_tls::Verify;
use rustls::ClientConfig;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::UnixTime;
use rustls::time_provider::TimeProvider;

/// The client configuration for `verify`.
pub fn client_config(verify: Verify<'_>) -> Result<Arc<ClientConfig>, opendeskphone_tls::Error> {
    let suites = vec![
        rustls_rustcrypto::TLS13_AES_128_GCM_SHA256,
        rustls_rustcrypto::TLS13_AES_256_GCM_SHA384,
        rustls_rustcrypto::TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256,
        rustls_rustcrypto::TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384,
        rustls_rustcrypto::TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256,
        rustls_rustcrypto::TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384,
    ];
    opendeskphone_tls::client_config(Arc::new(provider(suites)), Arc::new(WallClock), verify)
        .map(Arc::new)
}

/// The web server's configuration: `certificate` with `key`, as
/// `opendeskphone_tls::certificate::self_signed` makes them.  The ECDSA
/// suites only: the key is P-256.
#[cfg(feature = "tls-server")]
pub fn server_config(
    certificate: &[u8],
    key: &[u8],
) -> Result<Arc<rustls::ServerConfig>, rustls::Error> {
    let suites = vec![
        rustls_rustcrypto::TLS13_AES_128_GCM_SHA256,
        rustls_rustcrypto::TLS13_AES_256_GCM_SHA384,
        rustls_rustcrypto::TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256,
        rustls_rustcrypto::TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384,
    ];
    opendeskphone_tls::certificate::server_config(
        Arc::new(provider(suites)),
        Arc::new(ServerClock),
        certificate,
        key,
    )
    .map(Arc::new)
}

/// rustls-rustcrypto's algorithms without key loading (signing code) or
/// ChaCha20-Poly1305, which cost code size and no server requires.
fn provider(cipher_suites: vec::Vec<rustls::SupportedCipherSuite>) -> CryptoProvider {
    let all = rustls_rustcrypto::provider();
    CryptoProvider {
        cipher_suites,
        kx_groups: all.kx_groups,
        signature_verification_algorithms: all.signature_verification_algorithms,
        secure_random: &Random,
        key_provider: &NoKeys,
    }
}

#[derive(Debug)]
struct Random;

impl rustls::crypto::SecureRandom for Random {
    fn fill(&self, buf: &mut [u8]) -> Result<(), rustls::crypto::GetRandomFailed> {
        crate::rng::fill(buf);
        Ok(())
    }
}

#[derive(Debug)]
struct NoKeys;

impl rustls::crypto::KeyProvider for NoKeys {
    fn load_private_key(
        &self,
        _: rustls::pki_types::PrivateKeyDer<'static>,
    ) -> Result<Arc<dyn rustls::sign::SigningKey>, rustls::Error> {
        Err(rustls::Error::General(
            "client keys are not supported".into(),
        ))
    }
}

#[derive(Debug)]
struct WallClock;

impl TimeProvider for WallClock {
    fn current_time(&self) -> Option<UnixTime> {
        crate::unix_time().map(|s| UnixTime::since_unix_epoch(core::time::Duration::from_secs(s)))
    }
}

/// The wall clock, or the certificate's start until the clock is set: a
/// server without client certificates uses the time only to age session
/// tickets, and must answer before NTP does.
#[cfg(feature = "tls-server")]
#[derive(Debug)]
struct ServerClock;

#[cfg(feature = "tls-server")]
impl TimeProvider for ServerClock {
    fn current_time(&self) -> Option<UnixTime> {
        let secs = crate::unix_time().unwrap_or(opendeskphone_tls::certificate::NOT_BEFORE);
        Some(UnixTime::since_unix_epoch(core::time::Duration::from_secs(
            secs,
        )))
    }
}
