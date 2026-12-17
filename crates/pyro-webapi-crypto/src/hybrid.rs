//! The hybrid KEMs MLKEM768-P256, MLKEM768-X25519 (X-Wing) and MLKEM1024-P384 of
//! draft-irtf-cfrg-concrete-hybrid-kems (-03 and -04 define identical labels, sizes and instances; the spec
//! WebCrypto cites is -04), built as its "CG" framework of draft-irtf-cfrg-hybrid-kems-12
//! section 5.5: ML-KEM (mlkem.rs) for the post-quantum part, an ephemeral-static ECDH or X25519
//! exchange for the traditional part, SHAKE256 expanding the 32-byte seed, and SHA3-256 as the combiner
//! `KDF(ss_PQ || ss_T || ct_T || ek_T || label)`. Only primitives already linked are used: the ml-kem
//! crate through mlkem.rs, p256/p384 for the NIST groups, x25519-dalek for Curve25519, and keccak.rs.
//!
//! A private key's material is the 32-byte seed, a public key's the concatenated encapsulation keys
//! `ek_PQ || ek_T`; the ciphertext is `ct_PQ || ct_T`.

use super::{data_error, mlkem, operation_error};
use crypto_bigint::zeroize::Zeroizing;
use pyro_js::{JsError, JsResult};

#[derive(Clone, Copy)]
enum Group {
    P256,
    P384,
    X25519,
}

struct Params {
    name: &'static str,
    /// The ML-KEM parameter set and its encapsulation key and ciphertext lengths.
    pq: &'static str,
    pq_public: usize,
    pq_ciphertext: usize,
    group: Group,
    /// `Nseed` and `Nelem` of the group.
    group_seed: usize,
    element: usize,
    label: &'static [u8],
}

const PARAMS: [Params; 3] = [
    Params {
        name: "MLKEM768-P256",
        pq: "ML-KEM-768",
        pq_public: 1184,
        pq_ciphertext: 1088,
        group: Group::P256,
        group_seed: 128,
        element: 65,
        label: b"MLKEM768-P256",
    },
    // X-Wing: the label is the six bytes `\.//^\`.
    Params {
        name: "MLKEM768-X25519",
        pq: "ML-KEM-768",
        pq_public: 1184,
        pq_ciphertext: 1088,
        group: Group::X25519,
        group_seed: 32,
        element: 32,
        label: &[0x5c, 0x2e, 0x2f, 0x2f, 0x5e, 0x5c],
    },
    Params {
        name: "MLKEM1024-P384",
        pq: "ML-KEM-1024",
        pq_public: 1568,
        pq_ciphertext: 1568,
        group: Group::P384,
        group_seed: 48,
        element: 97,
        label: b"MLKEM1024-P384",
    },
];

fn params(name: &str) -> JsResult<&'static Params> {
    PARAMS.iter().find(|p| p.name == name).ok_or_else(|| JsError::dom("NotSupportedError", format!("Unsupported algorithm '{name}'")))
}

pub(super) fn is_hybrid(name: &str) -> bool {
    PARAMS.iter().any(|p| p.name == name)
}

/// `Nseed`, the length of the private key (the seed): 32 bytes for every instance.
const SEED: usize = 32;

macro_rules! nist_group {
    ($m:ident, $c:ident, $scalar:expr, $element:expr) => {
        mod $m {
            use super::{operation_error, JsResult, Zeroizing};
            use $c::elliptic_curve::sec1::ToEncodedPoint;
            use $c::SecretKey;
            #[cfg(test)]
            use $c::PublicKey;

            /// RandomScalar(seed) (concrete-hybrid-kems 3.1.1): the first `Nscalar`-byte big-endian chunk
            /// of the seed that is a scalar in [1, order - 1] (`SecretKey` rejects zero and values >= order).
            pub(super) fn random_scalar(seed: &[u8]) -> JsResult<Zeroizing<Vec<u8>>> {
                for chunk in seed.chunks_exact($scalar) {
                    if let Ok(key) = SecretKey::from_slice(chunk) {
                        return Ok(Zeroizing::new(key.to_bytes().to_vec()));
                    }
                }
                Err(operation_error("Rejection sampling failed"))
            }

            /// The uncompressed SEC1 point `scalar * g`.
            pub(super) fn base(scalar: &[u8]) -> JsResult<Vec<u8>> {
                let key = SecretKey::from_slice(scalar).map_err(|_| operation_error("Invalid scalar"))?;
                Ok(key.public_key().to_encoded_point(false).as_bytes().to_vec())
            }

            /// ElementToSharedSecret(Exp(element, scalar)): the x coordinate of the product.
            #[cfg(test)]
            pub(super) fn exchange(scalar: &[u8], element: &[u8]) -> JsResult<Zeroizing<Vec<u8>>> {
                let key = SecretKey::from_slice(scalar).map_err(|_| operation_error("Invalid scalar"))?;
                if element.len() != $element {
                    return Err(operation_error("Invalid group element length"));
                }
                // Decoding checks the point is on the curve (and not the identity).
                let peer = PublicKey::from_sec1_bytes(element).map_err(|_| operation_error("Invalid group element"))?;
                let shared = $c::ecdh::diffie_hellman(key.to_nonzero_scalar(), peer.as_affine());
                Ok(Zeroizing::new(shared.raw_secret_bytes().to_vec()))
            }
        }
    };
}
nist_group!(p256_group, p256, 32, 65);
nist_group!(p384_group, p384, 48, 97);

impl Group {
    /// RandomScalar(seed): the private scalar (NIST: big-endian, Curve25519: the seed itself).
    fn random_scalar(self, seed: &[u8]) -> JsResult<Zeroizing<Vec<u8>>> {
        match self {
            Group::P256 => p256_group::random_scalar(seed),
            Group::P384 => p384_group::random_scalar(seed),
            Group::X25519 => Ok(Zeroizing::new(seed.to_vec())),
        }
    }

    /// Exp(g, scalar): the group element of a private scalar.
    fn base(self, scalar: &[u8]) -> JsResult<Vec<u8>> {
        match self {
            Group::P256 => p256_group::base(scalar),
            Group::P384 => p384_group::base(scalar),
            Group::X25519 => {
                let bytes: [u8; 32] = scalar.try_into().map_err(|_| operation_error("Invalid scalar"))?;
                let secret = x25519_dalek::StaticSecret::from(bytes);
                Ok(x25519_dalek::PublicKey::from(&secret).to_bytes().to_vec())
            }
        }
    }

    /// ElementToSharedSecret(Exp(element, scalar)).
    #[cfg(test)]
    fn exchange(self, scalar: &[u8], element: &[u8]) -> JsResult<Zeroizing<Vec<u8>>> {
        match self {
            Group::P256 => p256_group::exchange(scalar, element),
            Group::P384 => p384_group::exchange(scalar, element),
            Group::X25519 => {
                let bytes: [u8; 32] = scalar.try_into().map_err(|_| operation_error("Invalid scalar"))?;
                let peer: [u8; 32] = element.try_into().map_err(|_| operation_error("Invalid group element length"))?;
                let secret = x25519_dalek::StaticSecret::from(bytes);
                Ok(Zeroizing::new(secret.diffie_hellman(&x25519_dalek::PublicKey::from(peer)).to_bytes().to_vec()))
            }
        }
    }
}

/// expandDecapsKeyG(seed) for decapsulation: `(seed_PQ, dk_T, ek_T)` without computing `ek_PQ`.
fn expand_for_decaps(p: &Params, seed: &[u8]) -> JsResult<(Zeroizing<Vec<u8>>, Zeroizing<Vec<u8>>, Vec<u8>)> {
    if seed.len() != SEED {
        return Err(operation_error("A hybrid KEM seed must be 32 bytes"));
    }
    let full = Zeroizing::new(mlkem::shake256(seed, 64 + p.group_seed)?);
    let (seed_pq, seed_t) = full.split_at(64);
    let seed_pq = Zeroizing::new(seed_pq.to_vec());
    let dk_t = p.group.random_scalar(seed_t)?;
    let ek_t = p.group.base(&dk_t)?;
    Ok((seed_pq, dk_t, ek_t))
}

/// expandDecapsKeyG(seed) (hybrid-kems-12 5.1.1): `(seed_PQ, dk_T, ek_PQ, ek_T)` with
/// `PRG(seed) = SHAKE256(seed, 64 + Nseed_T)` split into the ML-KEM seed `d || z` and the group's seed.
fn expand(p: &Params, seed: &[u8]) -> JsResult<(Zeroizing<Vec<u8>>, Zeroizing<Vec<u8>>, Vec<u8>, Vec<u8>)> {
    let (seed_pq, dk_t, ek_t) = expand_for_decaps(p, seed)?;
    let ek_pq = mlkem::public_of(p.pq, &seed_pq)?;
    Ok((seed_pq, dk_t, ek_pq, ek_t))
}

/// C2PRICombiner(ss_PQ, ss_T, ct_T, ek_T, label) = SHA3-256(ss_PQ || ss_T || ct_T || ek_T || label).
fn combine(p: &Params, ss_pq: &[u8], ss_t: &[u8], ct_t: &[u8], ek_t: &[u8]) -> JsResult<Zeroizing<Vec<u8>>> {
    let mut input = Zeroizing::new(Vec::with_capacity(ss_pq.len() + ss_t.len() + ct_t.len() + ek_t.len() + p.label.len()));
    for part in [ss_pq, ss_t, ct_t, ek_t, p.label] {
        input.extend_from_slice(part);
    }
    Ok(Zeroizing::new(mlkem::sha3_256(&input)?))
}

/// The encapsulation key of a seed (DeriveKeyPair, hybrid-kems-12 5.5).
pub(super) fn public_of(name: &str, seed: &[u8]) -> JsResult<Vec<u8>> {
    let p = params(name)?;
    let (_, _, mut public, ek_t) = expand(p, seed)?;
    public.extend_from_slice(&ek_t);
    Ok(public)
}

/// Only the length `Nek`, as the spec's import steps say; a malformed component fails in Encaps.
pub(super) fn check_public(name: &str, public: &[u8]) -> JsResult<()> {
    let p = params(name)?;
    if public.len() != p.pq_public + p.element {
        return Err(data_error("Invalid hybrid KEM public key length"));
    }
    Ok(())
}

pub(super) fn import_seed(bytes: &[u8]) -> JsResult<Zeroizing<Vec<u8>>> {
    if bytes.len() != SEED {
        return Err(data_error("A hybrid KEM seed must be 32 bytes"));
    }
    Ok(Zeroizing::new(bytes.to_vec()))
}

pub(super) fn random_seed() -> JsResult<Zeroizing<Vec<u8>>> {
    let mut seed = Zeroizing::new(vec![0u8; SEED]);
    getrandom::fill(&mut seed).map_err(|e| operation_error(e.to_string()))?;
    Ok(seed)
}

pub(super) enum CachedGroupSecret {
    P256(p256::SecretKey),
    P384(p384::SecretKey),
    X25519(x25519_dalek::StaticSecret),
}

impl CachedGroupSecret {
    fn from_bytes(group: Group, scalar: &[u8]) -> JsResult<Self> {
        Ok(match group {
            Group::P256 => Self::P256(p256::SecretKey::from_slice(scalar).map_err(|_| operation_error("Invalid scalar"))?),
            Group::P384 => Self::P384(p384::SecretKey::from_slice(scalar).map_err(|_| operation_error("Invalid scalar"))?),
            Group::X25519 => {
                let bytes: [u8; 32] = scalar.try_into().map_err(|_| operation_error("Invalid scalar"))?;
                Self::X25519(x25519_dalek::StaticSecret::from(bytes))
            }
        })
    }

    fn exchange(&self, element: &[u8]) -> JsResult<Zeroizing<Vec<u8>>> {
        match self {
            Self::P256(key) => {
                if element.len() != 65 {
                    return Err(operation_error("Invalid group element length"));
                }
                let peer = p256::PublicKey::from_sec1_bytes(element).map_err(|_| operation_error("Invalid group element"))?;
                let shared = p256::ecdh::diffie_hellman(key.to_nonzero_scalar(), peer.as_affine());
                Ok(Zeroizing::new(shared.raw_secret_bytes().to_vec()))
            }
            Self::P384(key) => {
                if element.len() != 97 {
                    return Err(operation_error("Invalid group element length"));
                }
                let peer = p384::PublicKey::from_sec1_bytes(element).map_err(|_| operation_error("Invalid group element"))?;
                let shared = p384::ecdh::diffie_hellman(key.to_nonzero_scalar(), peer.as_affine());
                Ok(Zeroizing::new(shared.raw_secret_bytes().to_vec()))
            }
            Self::X25519(secret) => {
                let peer: [u8; 32] = element.try_into().map_err(|_| operation_error("Invalid group element length"))?;
                Ok(Zeroizing::new(secret.diffie_hellman(&x25519_dalek::PublicKey::from(peer)).to_bytes().to_vec()))
            }
        }
    }
}

pub(super) enum CachedGroupPublic {
    P256,
    P384,
    X25519(x25519_dalek::PublicKey),
}

impl CachedGroupPublic {
    fn from_bytes(group: Group, element: &[u8]) -> JsResult<Self> {
        Ok(match group {
            Group::P256 => {
                if element.len() != 65 {
                    return Err(operation_error("Invalid group element length"));
                }
                // Validate point is on curve (and not identity) once at cache init.
                let _ = p256::PublicKey::from_sec1_bytes(element).map_err(|_| operation_error("Invalid group element"))?;
                Self::P256
            }
            Group::P384 => {
                if element.len() != 97 {
                    return Err(operation_error("Invalid group element length"));
                }
                let _ = p384::PublicKey::from_sec1_bytes(element).map_err(|_| operation_error("Invalid group element"))?;
                Self::P384
            }
            Group::X25519 => {
                let bytes: [u8; 32] = element.try_into().map_err(|_| operation_error("Invalid group element length"))?;
                Self::X25519(x25519_dalek::PublicKey::from(bytes))
            }
        })
    }

    fn ephemeral_exchange(&self, ek_t: &[u8]) -> JsResult<(Vec<u8>, Zeroizing<Vec<u8>>)> {
        match self {
            Self::P256 | Self::P384 => {
                // Use BoringSSL/ring assembly (`ecp_nistz256` / `p384`) for ephemeral ECDH in Encaps:
                // uniform ephemeral scalar in `[1, n-1]` has identical distribution to rejection sampling.
                let alg = match self {
                    Self::P256 => &ring::agreement::ECDH_P256,
                    Self::P384 => &ring::agreement::ECDH_P384,
                    Self::X25519(_) => unreachable!(),
                };
                let rng = ring::rand::SystemRandom::new();
                let sk = ring::agreement::EphemeralPrivateKey::generate(alg, &rng)
                    .map_err(|_| operation_error("Ephemeral key generation failed"))?;
                let ct_t = sk
                    .compute_public_key()
                    .map_err(|_| operation_error("Public key computation failed"))?
                    .as_ref()
                    .to_vec();
                let peer = ring::agreement::UnparsedPublicKey::new(alg, ek_t);
                let ss_t = ring::agreement::agree_ephemeral(sk, &peer, |shared| Zeroizing::new(shared.to_vec()))
                    .map_err(|_| operation_error("Invalid group element"))?;
                Ok((ct_t, ss_t))
            }
            Self::X25519(peer) => {
                let mut bytes = Zeroizing::new([0u8; 32]);
                getrandom::fill(&mut *bytes).map_err(|e| operation_error(e.to_string()))?;
                let sk = x25519_dalek::StaticSecret::from(*bytes);
                let ct_t = x25519_dalek::PublicKey::from(&sk).to_bytes().to_vec();
                let ss_t = sk.diffie_hellman(peer).to_bytes().to_vec();
                Ok((ct_t, Zeroizing::new(ss_t)))
            }
        }
    }
}

pub(super) struct CachedEncapsKey {
    p: &'static Params,
    pq: mlkem::CachedEncapsKey,
    peer_t: CachedGroupPublic,
    ek_t: Vec<u8>,
}

pub(super) fn parse_encaps(name: &str, public: &[u8]) -> JsResult<CachedEncapsKey> {
    let p = params(name)?;
    if public.len() != p.pq_public + p.element {
        return Err(operation_error("Invalid hybrid KEM public key length"));
    }
    let (ek_pq, ek_t) = public.split_at(p.pq_public);
    let pq = mlkem::parse_encaps(p.pq, ek_pq)?;
    let peer_t = CachedGroupPublic::from_bytes(p.group, ek_t)?;
    Ok(CachedEncapsKey { p, pq, peer_t, ek_t: ek_t.to_vec() })
}

pub(super) fn encapsulate_cached(key: &CachedEncapsKey) -> JsResult<(Zeroizing<Vec<u8>>, Vec<u8>)> {
    let p = key.p;
    let (ss_pq, ct_pq) = mlkem::encapsulate_cached(&key.pq)?;
    let (ct_t, ss_t) = key.peer_t.ephemeral_exchange(&key.ek_t)?;
    let shared = combine(p, &ss_pq, &ss_t, &ct_t, &key.ek_t)?;
    let mut ciphertext = ct_pq;
    ciphertext.extend_from_slice(&ct_t);
    Ok((shared, ciphertext))
}

/// Encaps(ek) (hybrid-kems-12 5.5): `(shared key, ciphertext)`.
#[cfg(test)]
pub(super) fn encapsulate(name: &str, public: &[u8]) -> JsResult<(Zeroizing<Vec<u8>>, Vec<u8>)> {
    encapsulate_cached(&parse_encaps(name, public)?)
}

pub(super) struct CachedDecapsKey {
    p: &'static Params,
    pq: mlkem::CachedDecapsKey,
    dk_t: CachedGroupSecret,
    ek_t: Vec<u8>,
}

pub(super) fn expand_decaps(name: &str, seed: &[u8]) -> JsResult<CachedDecapsKey> {
    let p = params(name)?;
    let (seed_pq, dk_t_bytes, ek_t) = expand_for_decaps(p, seed)?;
    let pq = mlkem::expand_decaps(p.pq, &seed_pq)?;
    let dk_t = CachedGroupSecret::from_bytes(p.group, &dk_t_bytes)?;
    Ok(CachedDecapsKey { p, pq, dk_t, ek_t })
}

pub(super) fn decapsulate_cached(key: &CachedDecapsKey, ciphertext: &[u8]) -> JsResult<Zeroizing<Vec<u8>>> {
    let p = key.p;
    if ciphertext.len() != p.pq_ciphertext + p.element {
        return Err(operation_error("Invalid hybrid KEM ciphertext length"));
    }
    let (ct_pq, ct_t) = ciphertext.split_at(p.pq_ciphertext);
    let ss_pq = mlkem::decapsulate_cached(&key.pq, ct_pq)?;
    let ss_t = key.dk_t.exchange(ct_t)?;
    combine(p, &ss_pq, &ss_t, ct_t, &key.ek_t)
}

/// Decaps(dk, ct) (hybrid-kems-12 5.5) of the key with this seed.
#[cfg(test)]
pub(super) fn decapsulate(name: &str, seed: &[u8], ciphertext: &[u8]) -> JsResult<Zeroizing<Vec<u8>>> {
    let p = params(name)?;
    if ciphertext.len() != p.pq_ciphertext + p.element {
        return Err(operation_error("Invalid hybrid KEM ciphertext length"));
    }
    let (ct_pq, ct_t) = ciphertext.split_at(p.pq_ciphertext);
    let (seed_pq, dk_t, ek_t) = expand_for_decaps(p, seed)?;
    let ss_pq = mlkem::decapsulate(p.pq, &seed_pq, ct_pq)?;
    let ss_t = p.group.exchange(&dk_t, ct_t)?;
    combine(p, &ss_pq, &ss_t, ct_t, &ek_t)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap()).collect()
    }

    #[test]
    fn round_trips_in_every_instance() {
        for p in &PARAMS {
            let seed = random_seed().unwrap();
            let public = public_of(p.name, &seed).unwrap();
            assert_eq!(public.len(), p.pq_public + p.element);
            let (shared, ciphertext) = encapsulate(p.name, &public).unwrap();
            assert_eq!(ciphertext.len(), p.pq_ciphertext + p.element);
            assert_eq!(shared.len(), 32);
            assert_eq!(*decapsulate(p.name, &seed, &ciphertext).unwrap(), *shared);
            // Another seed's key decapsulates to something else (implicit rejection of the PQ part).
            let other = random_seed().unwrap();
            let other_shared = decapsulate(p.name, &other, &ciphertext).map(|key| key.to_vec()).unwrap_or_default();
            assert_ne!(other_shared, shared.to_vec());
            // A group element that is not on the curve is an error (NIST curves).
            if !matches!(p.group, Group::X25519) {
                let mut bad = ciphertext.clone();
                let n = bad.len();
                bad[n - 1] ^= 1;
                assert!(decapsulate(p.name, &seed, &bad).is_err());
            }
            assert!(decapsulate(p.name, &seed, &ciphertext[1..]).is_err());
        }
    }

    /// The test vectors of the Web Platform Tests' hybrid_kem_vectors.js, which says they are from
    /// draft-irtf-cfrg-concrete-hybrid-kems-03 Appendix A (-04 keeps the same instances, labels and sizes). They
    /// check the labels (`MLKEM768-P256`, X-Wing's `\.//^\`, `MLKEM1024-P384`), the order of the combiner input
    /// `ss_PQ || ss_T || ct_T || ek_T || label` and the seed expansion: the encapsulation key a seed derives, and
    /// the shared key a known ciphertext decapsulates to.
    #[test]
    fn matches_the_draft_vectors() {
        for (name, seed, public, ciphertext, shared) in super::super::hybrid_vectors::VECTORS {
            assert_eq!(public_of(name, &hex(seed)).unwrap(), hex(public), "{name} encapsulation key");
            assert_eq!(*decapsulate(name, &hex(seed), &hex(ciphertext)).unwrap(), hex(shared), "{name} shared key");
        }
    }
}
