use super::*;
use std::hint::black_box;
use std::time::Instant;

fn bench_us(name: &str, warmup: usize, iters: usize, mut f: impl FnMut()) {
    for _ in 0..warmup {
        f();
    }
    let start = Instant::now();
    for _ in 0..iters {
        f();
    }
    let elapsed = start.elapsed();
    let us = elapsed.as_secs_f64() * 1e6 / (iters as f64);
    println!("{name:<42} {us:>10.2} us/op  ({iters} iters)");
}

fn bench_throughput(name: &str, bytes: usize, warmup: usize, iters: usize, mut f: impl FnMut()) {
    for _ in 0..warmup {
        f();
    }
    let start = Instant::now();
    for _ in 0..iters {
        f();
    }
    let elapsed = start.elapsed();
    let secs = elapsed.as_secs_f64();
    let us = secs * 1e6 / (iters as f64);
    let mb_s = ((bytes as f64) * (iters as f64)) / (secs * 1e6);
    println!("{name:<42} {us:>10.2} us/op  {mb_s:>8.1} MB/s");
}

#[test]
#[ignore]
fn bench_all() {
    println!("=== pyro-webapi-crypto release benchmarks ===");
    let buf64k = vec![0xA5u8; 64 * 1024];
    let buf256k = vec![0x5Au8; 256 * 1024];
    let msg64 = [0x33u8; 64];
    let aad = [0x11u8; 32];

    // 1. AES & GHASH
    {
        let key16 = [0x42u8; 16];
        let key24 = [0x42u8; 24];
        let iv16 = [0x01u8; 16];
        let iv12 = [0x01u8; 12];
        let aes128 = Aes::new(&key16).unwrap();
        let aes192 = Aes::new(&key24).unwrap();
        let cbc_ct = aes_cbc_with(&aes128, true, &iv16, &buf64k).unwrap();
        let ocb_ct = ocb::ocb(&aes128, true, &iv12, &aad, &buf64k, 16).unwrap();

        bench_throughput("1. aes128_cbc_encrypt (64K)", buf64k.len(), 20, 400, || {
            black_box(aes_cbc_with(&aes128, true, &iv16, black_box(&buf64k)).unwrap());
        });
        bench_throughput("1. aes128_cbc_decrypt (64K)", cbc_ct.len(), 20, 400, || {
            black_box(aes_cbc_with(&aes128, false, &iv16, black_box(&cbc_ct)).unwrap());
        });
        bench_throughput("1. aes128_ctr (64K)", buf64k.len(), 20, 400, || {
            black_box(aes_ctr_with(&aes128, &iv16, 64, black_box(&buf64k)).unwrap());
        });
        bench_throughput("1. aes128_ocb_encrypt (64K)", buf64k.len(), 20, 400, || {
            black_box(ocb::ocb(&aes128, true, &iv12, &aad, black_box(&buf64k), 16).unwrap());
        });
        bench_throughput("1. aes128_ocb_decrypt (64K)", ocb_ct.len(), 20, 400, || {
            black_box(ocb::ocb(&aes128, false, &iv12, &aad, black_box(&ocb_ct), 16).unwrap());
        });
        bench_throughput("1. aes192_gcm_encrypt (64K)", buf64k.len(), 20, 400, || {
            black_box(aes_gcm_fallback(&aes192, true, &iv12, black_box(&buf64k), &aad, 16).unwrap());
        });
        bench_throughput("1. aes128_gcm_iv16_encrypt (64K)", buf64k.len(), 20, 400, || {
            black_box(aes_gcm_fallback(&aes128, true, &iv16, black_box(&buf64k), &aad, 16).unwrap());
        });
    }

    // 2. SHA-1/SHA-2, HMAC, HKDF
    {
        let hkey = [0x77u8; 32];
        let hkey_mat = KeyMaterial::new(hkey.to_vec());
        bench_throughput("2. sha1_digest (64K)", buf64k.len(), 20, 400, || {
            black_box(Hash::Sha1.digest(black_box(&buf64k)));
        });
        bench_throughput("2. sha256_digest (64K)", buf64k.len(), 20, 400, || {
            black_box(Hash::Sha256.digest(black_box(&buf64k)));
        });
        bench_throughput("2. sha512_digest (64K)", buf64k.len(), 20, 400, || {
            black_box(Hash::Sha512.digest(black_box(&buf64k)));
        });
        bench_throughput("2. hmac_sha256_sign (64K)", buf64k.len(), 20, 400, || {
            black_box(hmac_with_material(Hash::Sha256, &hkey_mat, black_box(&buf64k)));
        });
        bench_us("2. hmac_sha256_sign (64B, cached key)", 200, 10000, || {
            black_box(hmac_with_material(Hash::Sha256, &hkey_mat, black_box(&msg64)));
        });
        bench_us("2. hkdf_sha256 (32B)", 100, 5000, || {
            black_box(hkdf(Hash::Sha256, &hkey, &aad, b"info", 32).unwrap());
        });
    }

    // 3. ECDSA P-256 & P-384
    {
        let (p256_priv, p256_pub) = generate_ec_fast("P-256").unwrap();
        let p256_sk = KeyMaterial::new(p256_priv);
        let p256_pk = KeyMaterial::new(p256_pub);
        let p256_sig = ecdsa_sign_material("P-256", Hash::Sha256, &p256_sk, &msg64).unwrap();
        assert!(ecdsa_verify_material("P-256", Hash::Sha256, &p256_pk, &p256_sig, &msg64).unwrap());

        bench_us("3. ecdsa_p256_keygen", 5, 100, || {
            black_box(generate_ec_fast("P-256").unwrap());
        });
        bench_us("3. ecdsa_p256_sha256_sign", 10, 500, || {
            black_box(ecdsa_sign_material("P-256", Hash::Sha256, &p256_sk, black_box(&msg64)).unwrap());
        });
        bench_us("3. ecdsa_p256_sha256_verify", 10, 500, || {
            black_box(ecdsa_verify_material("P-256", Hash::Sha256, &p256_pk, &p256_sig, black_box(&msg64)).unwrap());
        });

        let (p384_priv, p384_pub) = p384_ops::generate().unwrap();
        let p384_sk = KeyMaterial::new(p384_priv);
        let p384_pk = KeyMaterial::new(p384_pub);
        let p384_sig = ecdsa_sign_material("P-384", Hash::Sha384, &p384_sk, &msg64).unwrap();
        assert!(ecdsa_verify_material("P-384", Hash::Sha384, &p384_pk, &p384_sig, &msg64).unwrap());

        bench_us("3. ecdsa_p384_sha384_sign", 5, 200, || {
            black_box(ecdsa_sign_material("P-384", Hash::Sha384, &p384_sk, black_box(&msg64)).unwrap());
        });
        bench_us("3. ecdsa_p384_sha384_verify", 5, 200, || {
            black_box(ecdsa_verify_material("P-384", Hash::Sha384, &p384_pk, &p384_sig, black_box(&msg64)).unwrap());
        });
    }

    // 4. Keccak & ML-DSA
    {
        bench_throughput("4. sha3_256 (64K)", buf64k.len(), 10, 200, || {
            black_box(keccak::compute("SHA3-256", black_box(&buf64k), 0, &[], &[], 0).unwrap());
        });
        bench_throughput("4. turboshake128 (64K)", buf64k.len(), 10, 200, || {
            black_box(keccak::compute("TurboSHAKE128", black_box(&buf64k), 32, &[], &[], 0x1f).unwrap());
        });
        bench_throughput("4. kt128 (256K)", buf256k.len(), 10, 100, || {
            black_box(keccak::compute("KT128", black_box(&buf256k), 32, &[], &[], 0).unwrap());
        });

        let seed = [0x12u8; 32];
        let ek = mldsa::expand_key("ML-DSA-65", &seed).unwrap();
        let pk_bytes = mldsa::public_of("ML-DSA-65", &seed).unwrap();
        let epk = mldsa::expand_public("ML-DSA-65", &pk_bytes).unwrap();
        let sig = mldsa::sign_expanded("ML-DSA-65", &ek, &msg64, b"").unwrap();
        assert!(mldsa::verify_expanded("ML-DSA-65", &epk, &sig, &msg64, b"").unwrap());

        bench_us("4. mldsa65_expand_key", 5, 100, || {
            black_box(mldsa::expand_key("ML-DSA-65", black_box(&seed)).unwrap());
        });
        bench_us("4. mldsa65_sign_expanded", 5, 100, || {
            black_box(mldsa::sign_expanded("ML-DSA-65", &ek, black_box(&msg64), b"").unwrap());
        });
        bench_us("4. mldsa65_verify_expanded", 5, 200, || {
            black_box(mldsa::verify_expanded("ML-DSA-65", &epk, &sig, black_box(&msg64), b"").unwrap());
        });
    }

    // 5. RSA KeyGen & OAEP / Fallback Private Op
    {
        let key2048 = RsaPrivateKey::generate(2048, &[1, 0, 1]).unwrap();
        let ct = rsa::oaep_encrypt(Hash::Sha256, b"", key2048.public(), b"hello world").unwrap();
        assert_eq!(rsa::oaep_decrypt(Hash::Sha256, b"", &key2048, &ct).unwrap(), b"hello world");

        bench_us("5. rsa2048_generate", 1, 5, || {
            black_box(RsaPrivateKey::generate(2048, &[1, 0, 1]).unwrap());
        });
        bench_us("5. rsa2048_oaep_decrypt", 3, 50, || {
            black_box(rsa::oaep_decrypt(Hash::Sha256, b"", &key2048, black_box(&ct)).unwrap());
        });
        bench_us("5. rsa2048_pss_salt0_sign", 3, 50, || {
            black_box(rsa::sign("PSS", Hash::Sha256, 0, &key2048, black_box(&msg64)).unwrap());
        });
    }

    // 6. Curve448 / Ed448 / X448
    {
        let x_priv = [0x44u8; 56];
        let x_pub = curve448::x448_public_of(&x_priv).unwrap();
        let ed_seed = [0x55u8; 57];
        let ed_sk = curve448::ed448_expand_signing(&ed_seed).unwrap();
        let ed_pub = curve448::ed448_public_of(&ed_seed).unwrap();
        let ed_vk = curve448::ed448_parse_verifying(&ed_pub).unwrap();
        let ed_sig = curve448::ed448_sign_cached(&ed_sk, &msg64, b"").unwrap();
        assert!(curve448::ed448_verify_cached(&ed_vk, &ed_sig, &msg64, b"").unwrap());

        bench_us("6. x448_public_of", 5, 200, || {
            black_box(curve448::x448_public_of(black_box(&x_priv)).unwrap());
        });
        bench_us("6. x448_derive", 5, 200, || {
            black_box(curve448::x448_derive(black_box(&x_priv), black_box(&x_pub)).unwrap());
        });
        bench_us("6. ed448_public_of", 5, 200, || {
            black_box(curve448::ed448_public_of(black_box(&ed_seed)).unwrap());
        });
        bench_us("6. ed448_sign_cached", 5, 200, || {
            black_box(curve448::ed448_sign_cached(&ed_sk, black_box(&msg64), b"").unwrap());
        });
        bench_us("6. ed448_verify_cached", 5, 200, || {
            black_box(curve448::ed448_verify_cached(&ed_vk, &ed_sig, black_box(&msg64), b"").unwrap());
        });
    }

    // 7. ML-KEM encaps & Argon2id
    {
        let mlkem_seed = mlkem::random_seed().unwrap();
        let mlkem_pk = KeyMaterial::new(mlkem::public_of("ML-KEM-768", &mlkem_seed).unwrap());
        bench_us("7. mlkem768_encapsulate (cached key)", 20, 1000, || {
            black_box(kem_encapsulate_material("ML-KEM-768", &mlkem_pk).unwrap());
        });
        bench_us("7. argon2id (p=4, m=4096K, t=2)", 2, 10, || {
            black_box(argon2::derive("Argon2id", b"password", b"somesalt12345678", 4, 4096, 2, 0x13, b"", b"", 32).unwrap());
        });
    }
}
