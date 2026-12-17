//! ML-KEM-512, ML-KEM-768 and ML-KEM-1024 (FIPS 203) for Web Crypto, over the RustCrypto `ml-kem`
//! crate (no unsafe code; the authors document secret-independent control flow and constant-time
//! comparison in decapsulation's implicit rejection). Byte-in, byte-out like the rest of
//! crypto_subtle: a private key's material is its 64-byte seed `d || z` (the form `raw-seed`
//! exports and the only one `pkcs8` exports), a public key's material is the encapsulation key.
//!
//! Formats follow the Modern Algorithms spec section 6: `spki` and `pkcs8` with the
//! 2.16.840.1.101.3.4.4.{1,2,3} OIDs (RFC 9935), `raw-public`, `raw-seed`, and the AKP JWK.

use super::{data_error, keccak, operation_error};
use crypto_bigint::zeroize::Zeroizing;
use ml_kem::{Decapsulate, DecapsulationKey, EncapsulationKey, KeyExport, B32};
use p256::pkcs8::der::Decode as _;
use p256::pkcs8::ObjectIdentifier;
use pyro_js::{JsError, JsResult};

/// The three parameter sets: names, OID arc, and FIPS 203 sizes.
struct Set {
    name: &'static str,
    arc: u8,
    /// Encapsulation key, ciphertext and (legacy) expanded decapsulation key byte lengths.
    public: usize,
    #[allow(dead_code)]
    ciphertext: usize,
    expanded: usize,
}

const SETS: [Set; 3] = [
    Set { name: "ML-KEM-512", arc: 1, public: 800, ciphertext: 768, expanded: 1632 },
    Set { name: "ML-KEM-768", arc: 2, public: 1184, ciphertext: 1088, expanded: 2400 },
    Set { name: "ML-KEM-1024", arc: 3, public: 1568, ciphertext: 1568, expanded: 3168 },
];

fn params(name: &str) -> JsResult<&'static Set> {
    SETS.iter().find(|s| s.name == name).ok_or_else(|| JsError::dom("NotSupportedError", format!("Unsupported algorithm '{name}'")))
}

pub(super) fn is_ml_kem(name: &str) -> bool {
    SETS.iter().any(|s| s.name == name)
}

/// Runs `$body` with `$P` bound to the `ml-kem` parameter set `$name` names (the crate's key types
/// are generic over a parameter set whose bound is not nameable from outside).
macro_rules! with_set {
    ($name:expr, $P:ident, $body:block) => {
        match $name {
            "ML-KEM-512" => {
                type $P = ml_kem::MlKem512;
                $body
            }
            "ML-KEM-768" => {
                type $P = ml_kem::MlKem768;
                $body
            }
            "ML-KEM-1024" => {
                type $P = ml_kem::MlKem1024;
                $body
            }
            other => Err(JsError::dom("NotSupportedError", format!("Unsupported algorithm '{other}'"))),
        }
    };
}

fn seed_of(bytes: &[u8]) -> JsResult<ml_kem::Seed> {
    ml_kem::Seed::try_from(bytes).map_err(|_| data_error("An ML-KEM seed must be 64 bytes"))
}

/// A fresh random seed `d || z`.
pub(super) fn random_seed() -> JsResult<Zeroizing<Vec<u8>>> {
    let mut seed = Zeroizing::new(vec![0u8; 64]);
    getrandom::fill(&mut seed).map_err(|e| operation_error(e.to_string()))?;
    Ok(seed)
}

/// ML-KEM.KeyGen_internal(d, z) (FIPS 203 6.1): the encapsulation key of a seed.
pub(super) fn public_of(name: &str, seed: &[u8]) -> JsResult<Vec<u8>> {
    with_set!(name, P, {
        let key = DecapsulationKey::<P>::from_seed(seed_of(seed)?);
        Ok(key.encapsulation_key().to_bytes().to_vec())
    })
}

/// The encapsulation key check of FIPS 203 7.2 (length, and every coefficient reduced): a DataError
/// for bytes that are not an encapsulation key of the parameter set.
pub(super) fn check_public(name: &str, public: &[u8]) -> JsResult<()> {
    if public.len() != params(name)?.public {
        return Err(data_error("Invalid ML-KEM public key length"));
    }
    with_set!(name, P, {
        let bytes = ml_kem::Key::<EncapsulationKey<P>>::try_from(public)
            .map_err(|_| data_error("Invalid ML-KEM public key length"))?;
        EncapsulationKey::<P>::new(&bytes).map(|_| ()).map_err(|_| data_error("Invalid ML-KEM public key"))
    })
}

pub(super) enum CachedEncapsKey {
    K512(Box<EncapsulationKey<ml_kem::MlKem512>>),
    K768(Box<EncapsulationKey<ml_kem::MlKem768>>),
    K1024(Box<EncapsulationKey<ml_kem::MlKem1024>>),
}

pub(super) fn parse_encaps(name: &str, public: &[u8]) -> JsResult<CachedEncapsKey> {
    Ok(match name {
        "ML-KEM-512" => {
            let bytes = ml_kem::Key::<EncapsulationKey<ml_kem::MlKem512>>::try_from(public)
                .map_err(|_| operation_error("Invalid ML-KEM public key length"))?;
            let key = EncapsulationKey::<ml_kem::MlKem512>::new(&bytes)
                .map_err(|_| operation_error("Invalid ML-KEM public key"))?;
            CachedEncapsKey::K512(Box::new(key))
        }
        "ML-KEM-768" => {
            let bytes = ml_kem::Key::<EncapsulationKey<ml_kem::MlKem768>>::try_from(public)
                .map_err(|_| operation_error("Invalid ML-KEM public key length"))?;
            let key = EncapsulationKey::<ml_kem::MlKem768>::new(&bytes)
                .map_err(|_| operation_error("Invalid ML-KEM public key"))?;
            CachedEncapsKey::K768(Box::new(key))
        }
        "ML-KEM-1024" => {
            let bytes = ml_kem::Key::<EncapsulationKey<ml_kem::MlKem1024>>::try_from(public)
                .map_err(|_| operation_error("Invalid ML-KEM public key length"))?;
            let key = EncapsulationKey::<ml_kem::MlKem1024>::new(&bytes)
                .map_err(|_| operation_error("Invalid ML-KEM public key"))?;
            CachedEncapsKey::K1024(Box::new(key))
        }
        other => return Err(JsError::dom("NotSupportedError", format!("Unsupported algorithm '{other}'"))),
    })
}

pub(super) fn encapsulate_cached(key: &CachedEncapsKey) -> JsResult<(Zeroizing<Vec<u8>>, Vec<u8>)> {
    let mut m = Zeroizing::new([0u8; 32]);
    getrandom::fill(&mut *m).map_err(|e| operation_error(e.to_string()))?;
    let m = B32::from(*m);
    Ok(match key {
        CachedEncapsKey::K512(k) => {
            let (ct, ss) = k.encapsulate_deterministic(&m);
            (Zeroizing::new(ss.to_vec()), ct.to_vec())
        }
        CachedEncapsKey::K768(k) => {
            let (ct, ss) = k.encapsulate_deterministic(&m);
            (Zeroizing::new(ss.to_vec()), ct.to_vec())
        }
        CachedEncapsKey::K1024(k) => {
            let (ct, ss) = k.encapsulate_deterministic(&m);
            (Zeroizing::new(ss.to_vec()), ct.to_vec())
        }
    })
}

#[cfg(test)]
pub(super) fn encapsulate(name: &str, public: &[u8]) -> JsResult<(Zeroizing<Vec<u8>>, Vec<u8>)> {
    let mut m = Zeroizing::new([0u8; 32]);
    getrandom::fill(&mut *m).map_err(|e| operation_error(e.to_string()))?;
    encapsulate_with(name, public, &m)
}

#[cfg(test)]
pub(super) fn encapsulate_with(name: &str, public: &[u8], m: &[u8; 32]) -> JsResult<(Zeroizing<Vec<u8>>, Vec<u8>)> {
    with_set!(name, P, {
        let bytes = ml_kem::Key::<EncapsulationKey<P>>::try_from(public)
            .map_err(|_| operation_error("Invalid ML-KEM public key length"))?;
        let key = EncapsulationKey::<P>::new(&bytes).map_err(|_| operation_error("Invalid ML-KEM public key"))?;
        let (ciphertext, shared) = key.encapsulate_deterministic(&B32::from(*m));
        Ok((Zeroizing::new(shared.to_vec()), ciphertext.to_vec()))
    })
}

pub(super) enum CachedDecapsKey {
    K512(Box<DecapsulationKey<ml_kem::MlKem512>>),
    K768(Box<DecapsulationKey<ml_kem::MlKem768>>),
    K1024(Box<DecapsulationKey<ml_kem::MlKem1024>>),
}

pub(super) fn expand_decaps(name: &str, seed: &[u8]) -> JsResult<CachedDecapsKey> {
    let s = seed_of(seed)?;
    Ok(match name {
        "ML-KEM-512" => CachedDecapsKey::K512(Box::new(DecapsulationKey::from_seed(s))),
        "ML-KEM-768" => CachedDecapsKey::K768(Box::new(DecapsulationKey::from_seed(s))),
        "ML-KEM-1024" => CachedDecapsKey::K1024(Box::new(DecapsulationKey::from_seed(s))),
        other => return Err(JsError::dom("NotSupportedError", format!("Unsupported algorithm '{other}'"))),
    })
}

pub(super) fn decapsulate_cached(key: &CachedDecapsKey, ciphertext: &[u8]) -> JsResult<Zeroizing<Vec<u8>>> {
    let err = || operation_error("Invalid ML-KEM ciphertext length");
    Ok(match key {
        CachedDecapsKey::K512(k) => {
            let ct = ml_kem::Ciphertext::<ml_kem::MlKem512>::try_from(ciphertext).map_err(|_| err())?;
            Zeroizing::new(k.decapsulate(&ct).to_vec())
        }
        CachedDecapsKey::K768(k) => {
            let ct = ml_kem::Ciphertext::<ml_kem::MlKem768>::try_from(ciphertext).map_err(|_| err())?;
            Zeroizing::new(k.decapsulate(&ct).to_vec())
        }
        CachedDecapsKey::K1024(k) => {
            let ct = ml_kem::Ciphertext::<ml_kem::MlKem1024>::try_from(ciphertext).map_err(|_| err())?;
            Zeroizing::new(k.decapsulate(&ct).to_vec())
        }
    })
}

/// ML-KEM.Decaps (FIPS 203 7.3) of the key with this seed: a ciphertext of the wrong length is an
/// OperationError (the decapsulation input check); a wrong-but-well-formed one decapsulates to the
/// implicit-rejection key, as the algorithm defines.
#[cfg(test)]
pub(super) fn decapsulate(name: &str, seed: &[u8], ciphertext: &[u8]) -> JsResult<Zeroizing<Vec<u8>>> {
    if ciphertext.len() != params(name)?.ciphertext {
        return Err(operation_error("Invalid ML-KEM ciphertext length"));
    }
    with_set!(name, P, {
        let key = DecapsulationKey::<P>::from_seed(seed_of(seed)?);
        let ciphertext = ml_kem::Ciphertext::<P>::try_from(ciphertext)
            .map_err(|_| operation_error("Invalid ML-KEM ciphertext length"))?;
        Ok(Zeroizing::new(key.decapsulate(&ciphertext).to_vec()))
    })
}

// ----- DER -----------------------------------------------------------------

fn oid(name: &str) -> JsResult<ObjectIdentifier> {
    let text = format!("2.16.840.1.101.3.4.4.{}", params(name)?.arc);
    ObjectIdentifier::new(&text).map_err(|_| data_error("Invalid algorithm identifier"))
}

/// One DER element with a definite length.
fn der(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    match content.len() {
        n if n < 0x80 => out.push(n as u8),
        n if n < 0x100 => out.extend_from_slice(&[0x81, n as u8]),
        n => out.extend_from_slice(&[0x82, (n >> 8) as u8, n as u8]),
    }
    out.extend_from_slice(content);
    out
}

/// The AlgorithmIdentifier SEQUENCE of a parameter set: its OID, no parameters.
fn algorithm_identifier(name: &str) -> JsResult<Vec<u8>> {
    Ok(der(0x30, &der(0x06, oid(name)?.as_bytes())))
}

pub(super) fn spki(name: &str, public: &[u8]) -> JsResult<Vec<u8>> {
    let mut bits = vec![0u8];
    bits.extend_from_slice(public);
    let mut body = algorithm_identifier(name)?;
    body.extend_from_slice(&der(0x03, &bits));
    Ok(der(0x30, &body))
}

/// PrivateKeyInfo with the seed-only `ML-KEM-*-PrivateKey` (`[0] IMPLICIT OCTET STRING`, RFC 9935).
pub(super) fn pkcs8(name: &str, seed: &[u8]) -> JsResult<Zeroizing<Vec<u8>>> {
    let mut body = der(0x02, &[0]);
    body.extend_from_slice(&algorithm_identifier(name)?);
    body.extend_from_slice(&der(0x04, &der(0x80, seed)));
    Ok(Zeroizing::new(der(0x30, &body)))
}

/// One DER element at the front of `input`: `(tag, content, rest)`. Definite lengths of up to two
/// bytes in their shortest form only (DER); anything else is a parse failure.
fn element(input: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = input.split_first()?;
    let (&first, rest) = rest.split_first()?;
    let (length, rest) = match first {
        0..=0x7f => (first as usize, rest),
        0x81 => {
            let (&n, rest) = rest.split_first()?;
            if n < 0x80 {
                return None;
            }
            (n as usize, rest)
        }
        0x82 => {
            let [a, b, rest @ ..] = rest else { return None };
            let n = u16::from_be_bytes([*a, *b]) as usize;
            if n < 0x100 {
                return None;
            }
            (n, rest)
        }
        _ => return None,
    };
    (rest.len() >= length).then(|| (tag, &rest[..length], &rest[length..]))
}

pub(super) fn import_spki(name: &str, der: &[u8]) -> JsResult<Vec<u8>> {
    let info =
        p256::pkcs8::spki::SubjectPublicKeyInfoRef::from_der(der).map_err(|_| data_error("Invalid SPKI key data"))?;
    if info.algorithm.oid != oid(name)? || info.algorithm.parameters.is_some() {
        return Err(data_error(format!("The key is not an {name} key")));
    }
    let key = info.subject_public_key.as_bytes().ok_or_else(|| data_error("Invalid SPKI key data"))?;
    check_public(name, key)?;
    Ok(key.to_vec())
}

/// `ML-KEM-*-PrivateKey ::= CHOICE { seed [0] OCTET STRING (SIZE (64)), expandedKey OCTET STRING,
/// both SEQUENCE { seed, expandedKey } }`. Only the seed forms import: an expandedKey alone is a
/// NotSupportedError (the spec's choice; a decapsulation key without its seed could not export as
/// `raw-seed`), `both` is accepted once its expanded key is the one the seed expands to.
pub(super) fn import_pkcs8(name: &str, der_bytes: &[u8]) -> JsResult<Zeroizing<Vec<u8>>> {
    let info = p256::pkcs8::PrivateKeyInfo::from_der(der_bytes).map_err(|_| data_error("Invalid PKCS #8 key data"))?;
    if info.algorithm.oid != oid(name)? || info.algorithm.parameters.is_some() {
        return Err(data_error(format!("The key is not an {name} key")));
    }
    let bad = || data_error("Invalid ML-KEM private key");
    let expanded = params(name)?.expanded;
    let (tag, body, rest) = element(info.private_key).ok_or_else(bad)?;
    if !rest.is_empty() {
        return Err(bad());
    }
    match tag {
        0x80 if body.len() == 64 => Ok(Zeroizing::new(body.to_vec())),
        0x04 if body.len() == expanded => {
            Err(JsError::dom("NotSupportedError", "ML-KEM private keys in the expandedKey format are not supported"))
        }
        0x30 => {
            let (seed_tag, seed, rest) = element(body).ok_or_else(bad)?;
            let (key_tag, key, rest) = element(rest).ok_or_else(bad)?;
            if seed_tag != 0x04 || seed.len() != 64 || key_tag != 0x04 || key.len() != expanded || !rest.is_empty() {
                return Err(bad());
            }
            if !expanded_matches(name, seed, key)? {
                return Err(data_error("The ML-KEM seed does not correspond to the expanded key"));
            }
            Ok(Zeroizing::new(seed.to_vec()))
        }
        _ => Err(bad()),
    }
}

/// Whether `expanded` is the FIPS 203 decapsulation key `seed` expands to (every byte compared).
#[allow(deprecated)] // the expanded encoding is read only to validate the `both` form
fn expanded_matches(name: &str, seed: &[u8], expanded: &[u8]) -> JsResult<bool> {
    use ml_kem::ExpandedKeyEncoding;
    with_set!(name, P, {
        let key = DecapsulationKey::<P>::from_seed(seed_of(seed)?);
        let derived = Zeroizing::new(key.to_expanded_bytes().to_vec());
        Ok(derived.len() == expanded.len() && derived.iter().zip(expanded).fold(0u8, |all, (a, b)| all | (a ^ b)) == 0)
    })
}

/// The seed of a `raw-seed` import.
pub(super) fn import_seed(bytes: &[u8]) -> JsResult<Zeroizing<Vec<u8>>> {
    if bytes.len() != 64 {
        return Err(data_error("An ML-KEM seed must be 64 bytes"));
    }
    Ok(Zeroizing::new(bytes.to_vec()))
}

/// SHA3-256 and SHAKE256 of the sibling keccak.rs: the hybrid KEMs' KDF and PRG.
/// A failure or a wrong output length is an OperationError, never an empty or short digest.
pub(super) fn sha3_256(data: &[u8]) -> JsResult<Vec<u8>> {
    keccak::compute("SHA3-256", data, 0, b"", b"", 0)
        .filter(|out| out.len() == 32)
        .ok_or_else(|| operation_error("SHA3-256 failed"))
}

pub(super) fn shake256(data: &[u8], length: usize) -> JsResult<Vec<u8>> {
    keccak::compute("cSHAKE256", data, length, b"", b"", 0)
        .filter(|out| out.len() == length)
        .ok_or_else(|| operation_error("SHAKE256 failed"))
}

#[cfg(test)]
#[allow(deprecated)]
mod tests {
    use super::*;

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap()).collect()
    }

    #[test]
    fn round_trips_in_every_set() {
        for set in &SETS {
            let seed = random_seed().unwrap();
            let public = public_of(set.name, &seed).unwrap();
            assert_eq!(public.len(), set.public);
            check_public(set.name, &public).unwrap();
            let (shared, ciphertext) = encapsulate(set.name, &public).unwrap();
            assert_eq!(ciphertext.len(), set.ciphertext);
            assert_eq!(*decapsulate(set.name, &seed, &ciphertext).unwrap(), *shared);
            // A modified ciphertext decapsulates to a different key (implicit rejection), a short one fails.
            let mut other = ciphertext.clone();
            other[0] ^= 1;
            assert_ne!(*decapsulate(set.name, &seed, &other).unwrap(), *shared);
            assert!(decapsulate(set.name, &seed, &ciphertext[1..]).is_err());
        }
    }

    #[test]
    fn der_round_trips_and_rejects_other_forms() {
        for set in &SETS {
            let seed = vec![7u8; 64];
            let public = public_of(set.name, &seed).unwrap();
            assert_eq!(import_spki(set.name, &spki(set.name, &public).unwrap()).unwrap(), public);
            assert_eq!(*import_pkcs8(set.name, &pkcs8(set.name, &seed).unwrap()).unwrap(), seed);
            // The OID names the parameter set.
            let other = SETS.iter().find(|s| s.name != set.name).unwrap().name;
            assert!(import_spki(other, &spki(set.name, &public).unwrap()).is_err());
            assert!(import_pkcs8(other, &pkcs8(set.name, &seed).unwrap()).is_err());
            // A public key that is not an encapsulation key (a coefficient above q) fails the check.
            let mut bad = public.clone();
            bad[0] = 0xff;
            bad[1] |= 0x0f;
            assert!(check_public(set.name, &bad).is_err());
            assert!(check_public(set.name, &public[1..]).is_err());
            // `both` imports when the expanded key is the seed's and fails when it is not;
            // expandedKey alone is not supported.
            use ml_kem::ExpandedKeyEncoding as _;
            #[allow(deprecated)]
            let expanded = with_set!(set.name, P, {
                Ok::<Vec<u8>, JsError>(DecapsulationKey::<P>::from_seed(seed_of(&seed).unwrap()).to_expanded_bytes().to_vec())
            })
            .unwrap();
            let mut both = der(0x04, &seed);
            both.extend_from_slice(&der(0x04, &expanded));
            let both_der = |body: &[u8]| {
                let mut info = der(0x02, &[0]);
                info.extend_from_slice(&algorithm_identifier(set.name).unwrap());
                info.extend_from_slice(&der(0x04, &der(0x30, body)));
                der(0x30, &info)
            };
            assert_eq!(*import_pkcs8(set.name, &both_der(&both)).unwrap(), seed);
            let mut wrong = both.clone();
            *wrong.last_mut().unwrap() ^= 1;
            assert!(import_pkcs8(set.name, &both_der(&wrong)).is_err());
            let mut only = der(0x02, &[0]);
            only.extend_from_slice(&algorithm_identifier(set.name).unwrap());
            only.extend_from_slice(&der(0x04, &der(0x04, &expanded)));
            assert!(import_pkcs8(set.name, &der(0x30, &only)).is_err());
        }
    }

    /// Malformed PKCS #8: truncated, a length that overruns, trailing bytes, a non-shortest length, and
    /// a private key that is none of the three CHOICE forms. Each is a DataError, never a panic.
    #[test]
    fn malformed_pkcs8_is_rejected() {
        let name = "ML-KEM-768";
        let seed = vec![5u8; 64];
        let good = pkcs8(name, &seed).unwrap().to_vec();
        assert!(import_pkcs8(name, &good).is_ok());
        for cut in [0, 1, 2, 10, 20, good.len() - 1] {
            assert!(import_pkcs8(name, &good[..cut]).is_err(), "truncated at {cut}");
        }
        // Trailing bytes after the PrivateKeyInfo.
        let mut trailing = good.clone();
        trailing.push(0);
        assert!(import_pkcs8(name, &trailing).is_err());
        // The outer length claims more than is there.
        let mut oversize = good.clone();
        oversize[1] = 0x81;
        oversize.insert(2, 0xff);
        assert!(import_pkcs8(name, &oversize).is_err());
        // The seed's [0] element with a non-shortest (long form) length, a wrong seed length, trailing bytes in
        // the private key field, and an unknown CHOICE tag.
        let info = |private: &[u8]| {
            let mut body = der(0x02, &[0]);
            body.extend_from_slice(&algorithm_identifier(name).unwrap());
            body.extend_from_slice(&der(0x04, private));
            der(0x30, &body)
        };
        let mut long_form = vec![0x80, 0x81, 64];
        long_form.extend_from_slice(&seed);
        assert!(import_pkcs8(name, &info(&long_form)).is_err());
        assert!(import_pkcs8(name, &info(&der(0x80, &seed[..63]))).is_err());
        let mut extra = der(0x80, &seed);
        extra.push(0);
        assert!(import_pkcs8(name, &info(&extra)).is_err());
        assert!(import_pkcs8(name, &info(&der(0x81, &seed))).is_err());
        // The same element, correct, imports.
        assert!(import_pkcs8(name, &info(&der(0x80, &seed))).is_ok());
    }

    /// A ciphertext of the right length that was not made for the key decapsulates to the implicit-rejection
    /// key (FIPS 203 Algorithm 18): a different key, the same every time, and no error.
    #[test]
    fn a_wrong_ciphertext_decapsulates_to_the_implicit_rejection_key() {
        for set in &SETS {
            let seed = random_seed().unwrap();
            let public = public_of(set.name, &seed).unwrap();
            let (shared, mut ciphertext) = encapsulate(set.name, &public).unwrap();
            ciphertext[3] ^= 0x40;
            let first = decapsulate(set.name, &seed, &ciphertext).unwrap();
            assert_ne!(*first, *shared);
            assert_eq!(*first, *decapsulate(set.name, &seed, &ciphertext).unwrap());
        }
    }

    /// FIPS 203 known answers from NIST ACVP (ML-KEM keyGen and encapDecap, revision FIPS203, the first
    /// test of each parameter set): the key and expanded decapsulation key a seed generates, and the
    /// ciphertext and shared key of a given message `m`.
    #[test]
    fn matches_nist_acvp_vectors() {
        for (name, d, z, ek, dk) in super::super::mlkem_vectors::KEYGEN {
            let seed = [hex(d), hex(z)].concat();
            assert_eq!(public_of(name, &seed).unwrap(), hex(ek), "{name} key generation");
            assert!(expanded_matches(name, &seed, &hex(dk)).unwrap(), "{name} expanded decapsulation key");
            // A seed of another key does not match this expanded key.
            assert!(!expanded_matches(name, &[0u8; 64], &hex(dk)).unwrap());
        }
        for (name, ek, m, c, k) in super::super::mlkem_vectors::ENCAPS {
            let m: [u8; 32] = hex(m).try_into().unwrap();
            let (shared, ciphertext) = encapsulate_with(name, &hex(ek), &m).unwrap();
            assert_eq!(ciphertext, hex(c), "{name} ciphertext");
            assert_eq!(*shared, hex(k), "{name} shared key");
        }
    }
}
