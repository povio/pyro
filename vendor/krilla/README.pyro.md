# krilla (pyro vendor)

Vendored from `krilla 0.8.2` (`crates.io`).

## Pyro changes

- `src/chunk_container.rs` (`ChunkContainer::finish`): computes the PDF trailer `/ID` and XMP `InstanceID` using `xxhash_rust::xxh3::xxh3_128(pdf.as_bytes())` instead of scalar `SipHasher13` (`stable_hash_base64`), avoiding a multi-millisecond SipHash pass over multi-megabyte image PDFs.
