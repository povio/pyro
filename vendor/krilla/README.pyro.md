# krilla (pyro vendor)

Vendored from `krilla 0.8.2` (`crates.io`).

## Pyro changes

- `src/chunk_container.rs` (`ChunkContainer::finish`): computes the PDF trailer `/ID` and XMP `InstanceID` using `xxhash_rust::xxh3::xxh3_128(pdf.as_bytes())` instead of scalar `SipHasher13` (`stable_hash_base64`), avoiding a multi-millisecond SipHash pass over multi-megabyte image PDFs.
- `src/graphics/image.rs`:
  - Replaces `sip_hash()` in `Image::from_jpeg` and `Image::from_rgba8` with `xxhash_rust::xxh3::xxh3_64`.
  - Adds `Image::resolve(&self)` so `pyro-render` can eagerly run deferred image compression across worker threads.
  - Applies PNG row filtering (`/Predictor 15`) to `Image::from_rgba8` RGB and alpha channels and emits `/DecodeParms <</Predictor 15 ...>>` on the image and soft-mask XObjects.
