# libvpx (vendored)

The VP8 and VP9 video decoder of WebCodecs `VideoDecoder` and `<video>` (crates/pyro-media/src/video/vpx.rs), built by
crates/pyro-vpx-sys. Chosen over the young pure-Rust decoders by the project owner: libvpx is the reference decoder, in
every browser, and continuously fuzzed upstream (OSS-Fuzz); see docs/webapi/MEDIA.md.

| | |
|---|---|
| Upstream | https://chromium.googlesource.com/webm/libvpx |
| Release | **v1.17.0** ("Yellowbilled Duck", 2026-08-07; CHANGELOG updated 2026-08-20), the newest release when this was vendored |
| Tag | `v1.17.0` (annotated tag object `82615ff0733cd4063838c352bc2e2ab225f37ade`) |
| Commit | `6df3ec34557879fff673706f4a1d9fbd0f3a6f0e` (`git rev-parse v1.17.0^{commit}`) |
| Licence | BSD-3-Clause (`LICENSE`) and the WebM patent grant (`PATENTS`) |
| Our diff | **none**. The files are the tag's, byte for byte, minus the paths `scripts/vendor/libvpx.sh` leaves out (tests and their data, third-party code only tests and tools use, examples, command line tools, documentation sources: not used by `--disable-examples --disable-tools --disable-unit-tests --disable-docs --disable-webm-io`). `scripts/vendor/libvpx.sh check` re-fetches the tag, verifies the commit and fails on any difference. `PIN` (tag and commit) is ours. |

## Security status of the pin

The 2026 CVEs named in the decision:

* **CVE-2026-1861** (Chrome 144, heap buffer overflow in libvpx) and **CVE-2026-2447** (Firefox 147.0.4, "same issue as CVE-2026-1861"
  per the Debian tracker) are the oss-fuzz issue 476466137: `write_superframe_index()` in `vp9/vp9_cx_iface.c`, the VP9 **encoder**.
  The fix is commit `d5f35ac8d93cba7f7a3f7ddb8f9dc8bd28f785e1` (2026-01-21, "write_superframe_index: return 0 if buffer is full").
  It is **in v1.17.0 (`v1.17.0-rc1~122`) and not in v1.16.0**. The decoder library built here does not contain that file (the encoders are
  configured out), so neither CVE affects this build even without the fix; v1.17.0 has it anyway.
* v1.17.0 also contains the decoder fixes of 2026 (CHANGELOG 1.17.0): VP9 out-of-bounds write in decode coeffs (`d9a548c01f`),
  row-mt allocation promoted to `size_t` (`47ac1ec7f3`), VP9 crash with an invalid reference frame index (`db2e248527`), VP8 partition 0
  size validation (`ad17f6195c`, `66cbb01347`), VP8 flush crash (`5f596ad880`), VP8 inter frame accepted on a resolution change before a
  key frame (`225a04c270`) and the post-processing overflows (`929869588a`, `e065a2271f`; post-processing is configured out here).
* CVE-2025-5283 (use after free, Chrome 137) is fixed in v1.15.2 (CHANGELOG: "This release fixes CVE-2025-5283"), so also in v1.17.0.
* CVE-2024-5197 (integer overflows in `vpx_img_alloc`/`vpx_img_wrap`) is fixed in v1.14.1. This build never calls those two.

## How it is built (crates/pyro-vpx-sys/build.rs)

Out of tree in `OUT_DIR`, with libvpx's own `configure` and `make` (needs `sh`, `make`, `perl` for `build/make/rtcd.pl`, a C compiler, and
NASM or YASM on x86 and x86_64). Exact `configure` arguments:

```
--target=<arm64-darwin23-gcc | x86_64-darwin23-gcc | arm64-linux-gcc | x86_64-linux-gcc | generic-gnu>
--disable-vp8-encoder --disable-vp9-encoder --disable-examples --disable-tools --disable-unit-tests --disable-webm-io
--disable-docs --enable-vp9-highbitdepth --enable-runtime-cpu-detect --size-limit=8192x8192
--disable-multithread --disable-postproc --disable-vp9-postproc --disable-libyuv
--disable-install-bins --disable-install-docs --disable-install-srcs --enable-static --disable-shared --enable-pic
[x86/x86_64 with an assembler:  --as=nasm | --as=yasm]
[x86/x86_64 without one:        --disable-x86-asm --disable-mmx --as=nasm   (plain C, no SIMD; the build says so with a cargo warning)]
[cross builds:                  --extra-cflags="--target=... -mmacosx-version-min=..." from the `cc` crate]
CC = the compiler `cc` picks for the target
```

`--size-limit=8192x8192`: libvpx itself refuses wider or taller frames (`DECODE_WIDTH_LIMIT`), behind our own check in pyro-media, which
is 8192 per side and the existing area caps. Multithreading is compiled out (the decoder is single-threaded, and the library creates no
threads). Post-processing and error concealment are off. The VP9 decoder gets its frame buffers from pyro-media through
`vpx_codec_set_frame_buffer_functions`.

## Advisories for vendored C

`cargo deny` / `cargo audit` read RustSec for Rust crates; they cannot see C sources under `vendor/`. The watch is
`scripts/vendor/libvpx.sh latest`, which compares the pin with upstream's newest release tag (exit 1 when upstream has a newer
one), plus upstream's CHANGELOG, the NVD entries for `libvpx` and Chrome's/Firefox's release notes (the same people fix both). Run it
before each release (a scheduled workflow for it is a follow-up; this change adds none).

## Updating

`scripts/vendor/libvpx.sh fetch vX.Y.Z <commit of the tag>`, update this file and `PIN`, `scripts/vendor/libvpx.sh check`,
`cargo test -p pyro-vpx-sys -p pyro-media`, and run the fuzz targets (`fuzz/README.md`) before merging.
