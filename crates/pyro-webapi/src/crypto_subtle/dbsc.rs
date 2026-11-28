//! Key pairs for Device Bound Session Credentials (pyro-net's `dbsc`): RS256 over this crate's
//! constant-time RSA and ES256 over p256. A key lives only in the object that signs with it:
//! there is no way to read the private half back, and it is never stored outside the session.

use super::{p256_ops, rsa, Hash};
use base64::Engine as _;
use crypto_bigint::zeroize::Zeroize;
use pyro_net::{KeyFactory, SessionKey};
use std::sync::Arc;

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// The RSA key as PKCS #8 (the form every operation here parses and checks again), zeroed when dropped.
struct Rs256 {
    private: Vec<u8>,
    n: Vec<u8>,
    e: Vec<u8>,
}

impl Drop for Rs256 {
    fn drop(&mut self) {
        self.private.zeroize();
    }
}

impl SessionKey for Rs256 {
    fn alg(&self) -> &'static str {
        "RS256"
    }

    fn jwk(&self) -> Vec<(&'static str, String)> {
        vec![("e", b64(&self.e)), ("kty", "RSA".to_owned()), ("n", b64(&self.n))]
    }

    fn sign(&self, data: &[u8]) -> Option<Vec<u8>> {
        let key = rsa::PrivateKey::from_pkcs8(&self.private).ok()?;
        rsa::sign("PKCS1", Hash::Sha256, 0, &key, data).ok()
    }
}

struct Es256 {
    /// PKCS #8, as the other P-256 operations here take it.
    private: Vec<u8>,
    x: Vec<u8>,
    y: Vec<u8>,
}

impl Drop for Es256 {
    fn drop(&mut self) {
        self.private.zeroize();
    }
}

impl SessionKey for Es256 {
    fn alg(&self) -> &'static str {
        "ES256"
    }

    fn jwk(&self) -> Vec<(&'static str, String)> {
        vec![("crv", "P-256".to_owned()), ("kty", "EC".to_owned()), ("x", b64(&self.x)), ("y", b64(&self.y))]
    }

    fn sign(&self, data: &[u8]) -> Option<Vec<u8>> {
        // JWS ES256 is r || s, 64 bytes: what the ECDSA signature type serializes to.
        p256_ops::sign(&self.private, &super::ecdsa_prehash("P-256", Hash::Sha256, data)).ok()
    }
}

/// The key maker the browser hands each context's network client.
pub(crate) struct SessionKeys;

impl KeyFactory for SessionKeys {
    fn generate(&self, alg: &str) -> Option<Arc<dyn SessionKey>> {
        match alg {
            "RS256" => {
                let key = rsa::PrivateKey::generate(2048, &[1, 0, 1]).ok()?;
                let public = key.public();
                Some(Arc::new(Rs256 { private: key.to_pkcs8().ok()?, n: public.n_bytes(), e: public.e_bytes() }))
            }
            "ES256" => {
                let (private, public) = p256_ops::generate().ok()?;
                let (x, y) = p256_ops::jwk_public(&public).ok()?;
                Some(Arc::new(Es256 { private, x, y }))
            }
            _ => None,
        }
    }
}
