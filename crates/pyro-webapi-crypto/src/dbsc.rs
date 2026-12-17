//! Key pairs for Device Bound Session Credentials (pyro-net's `dbsc`): RS256 over this crate's
//! constant-time RSA and ES256 over p256. A key lives only in the object that signs with it:
//! there is no way to read the private half back, and it is never stored outside the session.

use super::{rsa, Hash};
use base64::Engine as _;
use pyro_net::{KeyFactory, SessionKey};
use std::sync::Arc;

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// The RSA key, parsed once at generation and zeroed when dropped.
struct Rs256 {
    key: rsa::PrivateKey,
    n: Vec<u8>,
    e: Vec<u8>,
}

impl SessionKey for Rs256 {
    fn alg(&self) -> &'static str {
        "RS256"
    }

    fn jwk(&self) -> Vec<(&'static str, String)> {
        vec![("e", b64(&self.e)), ("kty", "RSA".to_owned()), ("n", b64(&self.n))]
    }

    fn sign(&self, data: &[u8]) -> Option<Vec<u8>> {
        rsa::sign("PKCS1", Hash::Sha256, 0, &self.key, data).ok()
    }
}

struct Es256 {
    key: ring::signature::EcdsaKeyPair,
    x: Vec<u8>,
    y: Vec<u8>,
}

impl SessionKey for Es256 {
    fn alg(&self) -> &'static str {
        "ES256"
    }

    fn jwk(&self) -> Vec<(&'static str, String)> {
        vec![("crv", "P-256".to_owned()), ("kty", "EC".to_owned()), ("x", b64(&self.x)), ("y", b64(&self.y))]
    }

    fn sign(&self, data: &[u8]) -> Option<Vec<u8>> {
        self.key.sign(&ring::rand::SystemRandom::new(), data).ok().map(|s| s.as_ref().to_vec())
    }
}

/// The key maker the browser hands each context's network client.
pub struct SessionKeys;

impl KeyFactory for SessionKeys {
    fn generate(&self, alg: &str) -> Option<Arc<dyn SessionKey>> {
        match alg {
            "RS256" => {
                let key = rsa::PrivateKey::generate(2048, &[1, 0, 1]).ok()?;
                let public = key.public();
                let n = public.n_bytes();
                let e = public.e_bytes();
                Some(Arc::new(Rs256 { key, n, e }))
            }
            "ES256" => {
                use ring::signature::KeyPair;
                let rng = ring::rand::SystemRandom::new();
                let pkcs8 = ring::signature::EcdsaKeyPair::generate_pkcs8(
                    &ring::signature::ECDSA_P256_SHA256_FIXED_SIGNING,
                    &rng,
                )
                .ok()?;
                let key = ring::signature::EcdsaKeyPair::from_pkcs8(
                    &ring::signature::ECDSA_P256_SHA256_FIXED_SIGNING,
                    pkcs8.as_ref(),
                    &rng,
                )
                .ok()?;
                let pub_bytes = key.public_key().as_ref();
                if pub_bytes.len() != 65 || pub_bytes[0] != 0x04 {
                    return None;
                }
                let x = pub_bytes[1..33].to_vec();
                let y = pub_bytes[33..65].to_vec();
                Some(Arc::new(Es256 { key, x, y }))
            }
            _ => None,
        }
    }
}
