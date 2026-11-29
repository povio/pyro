# r9/held/crypto-448 — WebCrypto Ed448 and X448 (plus the first ML-KEM/hybrid version)

Branch of the round 9 `crypto` lane as it stood before the split: 4 commits on integration tip 84d5ec377 (574c046a1 Ed448 + X448, 22bc37617 ML-KEM, bbd233e07 hybrid KEMs, 8b2f455f8 tests). ML-KEM and the hybrid KEMs LANDED in round 9 from a separate branch without Ed448/X448; only the first commit is the held work.

Measured by the lane: 26 of 26 Ed448/X448 target pages (WebCryptoAPI secure-curves *448*), WebCryptoAPI 268 → 313 fully passing with all three families, 0 subtests lost. Chrome ships neither Ed448 nor X448 (its WPT results fail these pages).

Security review verdict for 574c046a1: HOLD.
- `ed448-goldilocks` =0.14.0-pre.15 and `x448` =0.14.0-pre.12 are pre-release pins; both crates state they are not audited.
- The Ed448 signing path has variable-time modular reductions on secret-derived values (sign/expanded.rs:60,126,143: rem_vartime of the clamped scalar, rem_wide_vartime of the nonce and of k*scalar). X448 uses a Montgomery ladder with conditional swaps (fine).
- They pull the RustCrypto 0.14 trait generation next to the existing 0.13 one: 13 duplicated crates (elliptic-curve, ff, group, sec1, der, spki, pkcs8, signature, digest, crypto-common, block-buffer, const-oid, cpufeatures).
- Use of the primitives was reviewed and found correct: lengths, JWK consistency, X448 all-zero secret → OperationError on both derive paths, Ed448 context ≤ 255 bytes, no panics reachable from script.
To land later: wait for stable 0.14 releases (or an audited alternative), re-check the variable-time reductions, and decide whether a feature Chrome does not ship is wanted (the round's rule is follow Chrome).
