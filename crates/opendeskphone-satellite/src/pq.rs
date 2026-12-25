//! The post-quantum algorithms that `rustls-rustcrypto` does not have: the
//! X25519MLKEM768 key exchange and ML-DSA-65 signatures.

use std::sync::Arc;

use ml_dsa::signature::{SignatureEncoding, Signer as _, Verifier as _};
use ml_dsa::{MlDsa65, SigningKey, VerifyingKey};
use ml_kem::kem::{Decapsulate, Encapsulate, KeyExport, TryKeyInit};
use ml_kem::ml_kem_768::{Ciphertext, DecapsulationKey, EncapsulationKey};
use rustls::crypto::{
    ActiveKeyExchange, CompletedKeyExchange, CryptoProvider, SharedSecret, SupportedKxGroup,
    WebPkiSupportedAlgorithms,
};
use rustls::pki_types::{
    AlgorithmIdentifier, InvalidSignature, SignatureVerificationAlgorithm, alg_id,
};
use rustls::sign::{Signer, SigningKey as RustlsSigningKey};
use rustls::{
    Error, NamedGroup, PeerMisbehaved, ProtocolVersion, SignatureAlgorithm, SignatureScheme,
};

/// The size of an ML-KEM-768 encapsulation key.
const EK: usize = 1184;
/// The size of an ML-KEM-768 ciphertext.
const CT: usize = 1088;

const BAD_SHARE: Error = Error::PeerMisbehaved(PeerMisbehaved::InvalidKeyShare);

/// The usual provider, which prefers X25519MLKEM768: for a TLS peer that
/// may not have post-quantum algorithms, e.g., a web server.
pub fn preferred() -> CryptoProvider {
    let mut provider = rustls_rustcrypto::provider();
    provider.kx_groups.insert(0, &X25519MlKem768);
    provider
}

/// A provider with only post-quantum key exchange and signatures.
pub(crate) fn only() -> CryptoProvider {
    let mut provider = rustls_rustcrypto::provider();
    provider.kx_groups = vec![&X25519MlKem768];
    provider.signature_verification_algorithms = ALGORITHMS;
    provider
}

const ALGORITHMS: WebPkiSupportedAlgorithms = WebPkiSupportedAlgorithms {
    all: &[&MlDsa65Verifier],
    mapping: &[(SignatureScheme::ML_DSA_65, &[&MlDsa65Verifier])],
};

/// X25519MLKEM768 (draft-ietf-tls-ecdhe-mlkem): the ML-KEM part comes first
/// in each key share and in the secret.
#[derive(Debug)]
struct X25519MlKem768;

struct Active {
    x25519: x25519_dalek::StaticSecret,
    ml_kem: DecapsulationKey,
    share: Vec<u8>,
}

fn random<const N: usize>() -> Result<[u8; N], Error> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|_| Error::FailedToGetRandomBytes)?;
    Ok(bytes)
}

fn x25519(secret: &x25519_dalek::StaticSecret, peer: &[u8]) -> Result<[u8; 32], Error> {
    let peer: [u8; 32] = peer.try_into().map_err(|_| BAD_SHARE)?;
    let shared = secret.diffie_hellman(&peer.into());
    if !shared.was_contributory() {
        return Err(BAD_SHARE);
    }
    Ok(shared.to_bytes())
}

impl SupportedKxGroup for X25519MlKem768 {
    fn start(&self) -> Result<Box<dyn ActiveKeyExchange>, Error> {
        let x25519 = x25519_dalek::StaticSecret::from(random::<32>()?);
        let ml_kem = DecapsulationKey::from_seed(random::<64>()?.into());
        let mut share = ml_kem.encapsulation_key().to_bytes().to_vec();
        share.extend_from_slice(x25519_dalek::PublicKey::from(&x25519).as_bytes());
        Ok(Box::new(Active {
            x25519,
            ml_kem,
            share,
        }))
    }

    fn start_and_complete(&self, client: &[u8]) -> Result<CompletedKeyExchange, Error> {
        let (ek, classical) = client.split_at_checked(EK).ok_or(BAD_SHARE)?;
        let ek = EncapsulationKey::new_from_slice(ek).map_err(|_| BAD_SHARE)?;
        let secret = x25519_dalek::StaticSecret::from(random::<32>()?);
        let classical = x25519(&secret, classical)?;
        let (ciphertext, shared) = ek.encapsulate();
        Ok(CompletedKeyExchange {
            group: self.name(),
            pub_key: [
                ciphertext.as_slice(),
                x25519_dalek::PublicKey::from(&secret).as_bytes(),
            ]
            .concat(),
            secret: [shared.as_slice(), &classical].concat().into(),
        })
    }

    fn name(&self) -> NamedGroup {
        NamedGroup::X25519MLKEM768
    }

    fn ffdhe_group(&self) -> Option<rustls::ffdhe_groups::FfdheGroup<'static>> {
        None
    }

    fn usable_for_version(&self, version: ProtocolVersion) -> bool {
        version == ProtocolVersion::TLSv1_3
    }
}

impl ActiveKeyExchange for Active {
    fn complete(self: Box<Self>, server: &[u8]) -> Result<SharedSecret, Error> {
        let (ciphertext, classical) = server.split_at_checked(CT).ok_or(BAD_SHARE)?;
        let ciphertext = Ciphertext::try_from(ciphertext).map_err(|_| BAD_SHARE)?;
        let classical = x25519(&self.x25519, classical)?;
        let shared = self.ml_kem.decapsulate(&ciphertext);
        Ok([shared.as_slice(), &classical].concat().into())
    }

    fn hybrid_component(&self) -> Option<(NamedGroup, &[u8])> {
        Some((NamedGroup::X25519, &self.share[EK..]))
    }

    fn complete_hybrid_component(self: Box<Self>, server: &[u8]) -> Result<SharedSecret, Error> {
        Ok(x25519(&self.x25519, server)?.as_slice().into())
    }

    fn pub_key(&self) -> &[u8] {
        &self.share
    }

    fn ffdhe_group(&self) -> Option<rustls::ffdhe_groups::FfdheGroup<'static>> {
        None
    }

    fn group(&self) -> NamedGroup {
        NamedGroup::X25519MLKEM768
    }
}

#[derive(Debug)]
struct MlDsa65Verifier;

impl SignatureVerificationAlgorithm for MlDsa65Verifier {
    fn verify_signature(
        &self,
        public_key: &[u8],
        message: &[u8],
        signature: &[u8],
    ) -> Result<(), InvalidSignature> {
        let key = public_key.try_into().map_err(|_| InvalidSignature)?;
        let signature = ml_dsa::Signature::try_from(signature).map_err(|_| InvalidSignature)?;
        VerifyingKey::<MlDsa65>::decode(&key)
            .verify(message, &signature)
            .map_err(|_| InvalidSignature)
    }

    fn public_key_alg_id(&self) -> AlgorithmIdentifier {
        alg_id::ML_DSA_65
    }

    fn signature_alg_id(&self) -> AlgorithmIdentifier {
        alg_id::ML_DSA_65
    }
}

/// An ML-DSA-65 key that signs handshakes.
#[derive(Debug, Clone)]
pub(crate) struct Key(pub Arc<SigningKey<MlDsa65>>);

impl RustlsSigningKey for Key {
    fn choose_scheme(&self, offered: &[SignatureScheme]) -> Option<Box<dyn Signer>> {
        offered
            .contains(&SignatureScheme::ML_DSA_65)
            .then(|| Box::new(self.clone()) as Box<dyn Signer>)
    }

    fn algorithm(&self) -> SignatureAlgorithm {
        // TLS 1.2's name for a key's kind, which has none for ML-DSA.
        SignatureAlgorithm::Unknown(9)
    }
}

impl Signer for Key {
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, Error> {
        let signature = self
            .0
            .try_sign(message)
            .map_err(|e| Error::General(e.to_string()))?;
        Ok(signature.to_vec())
    }

    fn scheme(&self) -> SignatureScheme {
        SignatureScheme::ML_DSA_65
    }
}
