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
| Our diff | **`UPSTREAM.patch`: three upstream commits made after the tag, and one local change** (below). The files are otherwise the tag's, byte for byte, minus the paths `scripts/vendor/libvpx.sh` leaves out (tests and their data, third-party code only tests and tools use, examples, command line tools, documentation sources: not used by `--disable-examples --disable-tools --disable-unit-tests --disable-docs --disable-webm-io`). `scripts/vendor/libvpx.sh check` re-fetches the tag, verifies the commit, applies `UPSTREAM.patch` and fails on any difference; `scripts/vendor/regen-patch libvpx --check` (the check CI runs for every vendored tree) proves the patch is the whole diff from the upstream. `PIN` (tag and commit) is ours. |

## What this tree is: v1.17.0 plus these (UPSTREAM.patch)

| Upstream commit | Date | What it does | Why it is here |
|---|---|---|---|
| `d2413e2ca` "vp8: clamp 16x16 chroma MV instead of returning early" (bug 504638005) | 2026-08-31 | `vp8/common/reconinter.c` | Carried: a decoder fix made after the tag |
| `7e000a41a` "vp9,setup_mi: clear full mi_grid_base & prev_mi_grid_base" | 2026-11-15 | `vp9/decoder/vp9_decoder.c` clears the whole mode-info grid, not `mi_rows + 1` rows (the commit's own encoder hunk is applied too; the encoder is not built) | Stale `MODE_INFO` pointers in the grid's bottom padding after a decode at a smaller size; the decoder hunk is the one that matters here |
| `1c8f28a18` Revert "Add AVX2 for vpx_filter_block1d8_v8() function" (bug b/571157923) | 2026-11-16 | `vpx_dsp/x86/vpx_subpixel_8t_intrin_avx2.c` goes back to the SSE/generic path for that filter | The function (added in 2023 and in v1.17.0) is the 8-wide vertical 8-tap convolution of VP9 inter prediction on x86_64. Upstream reverted it for a bug whose report is not public; the revert restores the code that ran for the previous three years. Applies to x86_64 only, **compiled by cross build, not run here** |
| *local*: `vpx_scale/generic/yv12config.c` | | VP8's frame buffers are zeroed when allocated (upstream zeroes them only under MemorySanitizer) | Defence in depth: the decoder never returns memory it did not write. Once per allocation (a key frame that changes the size), not per frame. VP9's buffers are ours and zeroed (`Pool` in `vpx.rs`) |

The test files of these commits (`test/predict_test.cc`) are not in the tree.

### Every upstream commit after the tag (118 on `main`, `f4bd649025e88a464fd94a9e22958860e822363a`, 2026-11-30)

v1.17.0 is still the newest release tag; `main` has moved on and the CHANGELOG lists none of what follows. Each commit was read against the objects this build links (`ar t libvpx.a`, arm64 and x86_64): **23 touch a source file that is compiled into our library**, the other 95 touch encoder code, post-processing, multithreading, other CPUs (MIPS, PPC, LoongArch), build scripts for other compilers, tests or documentation, none of which is built here.

| Commit | Touches (built) | Judgement |
|---|---|---|
| `d2413e2ca` "vp8: clamp 16x16 chroma MV instead of returning early" (bug 504638005) | 2026-08-31 | `vp8/common/reconinter.c` | Carried: a decoder fix made after the tag |
| `7e000a41a` vp9 setup_mi | `vp9/decoder/vp9_decoder.c` | **security-relevant (hygiene): carried** |
| `1c8f28a18` revert AVX2 filter | `vpx_dsp/x86/vpx_subpixel_8t_intrin_avx2.c` | **possibly relevant, x86_64: carried** |
| `ac888d610` vp8 reject frames above the size limit early | `vp8/vp8_dx_iface.c` | relevant to libvpx's own callers; here `check_size` refuses first (`vpx.rs`), so not carried |
| `572f663c8` vp8 clear decoded_key_frame on resolution change | `vp8/vp8_dx_iface.c` | the same change as `225a04c270`, which is in the tag |
| `836a540f0` vp8 clear completed fragment input after errors | `vp8/vp8_dx_iface.c` | not relevant: fragments are not enabled (non-fragment mode overwrites the state each call) |
| `ed2a5b572` vp8 clear cached resolution on thread restart failure | `vp8/vp8_dx_iface.c` | not relevant: threads are compiled out |
| `63bcd588b` validate references in set/copy/get_reference | `vp8/vp8_dx_iface.c`, `vp9/vp9_dx_iface.c` | not relevant: those controls are never called |
| `86c2002a5` vp8 dequantize short casts | `vp8/common/dequantize.c` | narrowing made explicit to match the assembly (sanitizer noise on corrupt streams); not security |
| `37f48364a` clang-format-21 | `vp9/common/vp9_entropy.c`, `vp9/decoder/vp9_detokenize.c` | whitespace only (`git diff -w` is empty) |
| `aa334b842` AArch64 8-bit `vpx_tm_predictor_*_neon` | `vpx_dsp/arm/intrapred_neon.c` | performance of the decoder's TM predictor, same output; not security, not carried |
| `56f363c98` postproc allocation failures | `vp9/common/vp9_alloccommon.c`, `vp9/decoder/vp9_decoder.c` | the changed code is under `CONFIG_VP9_POSTPROC`/post-processing, compiled out |
| `f662898c3`, `5b75082e2`, `50ede54a5` | `vp9/vp9_iface_common.c` | `image2yuvconfig` (reference controls, encoder input), not called by a decoder that only uses `yuvconfig2image` |
| `e4fbbbf5c`, `9cc8e1c18`, `01a78fbc3`, `74bcf1124`, `ca46065bc`, `fcc9ba864`, `8771e70cb`, `427d3bfb6` | `vpx/src/vpx_image.c` | `vpx_img_flip`, `vpx_img_set_rect`, `vpx_img_alloc` and friends: compiled but not linked (nothing calls them; `nm` on the browser binary) |

Of the 95 others, those that touch headers or generated-table sources of built code: `1659f4b32` (x86 CPU detection: AVX-512 only on modern CPUs; a performance choice), `251f0168c` (Windows assembly sections), `e0e24648d` (an ELF note in x86_64 assembly: CET), `368c5f89d` (`_FORTIFY_SOURCE`: the same change as `912ff9a`, in the tag), `6f4dbb1bc` (an attribute macro for the encoder). `scripts/vendor/libvpx.sh latest` now also prints how many commits `main` has beyond the pin, so the gap is not silent.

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

x86 and x86_64 need NASM or YASM for libvpx's SIMD: a **release build fails without one** (plain C decodes about 3.3 times slower)
unless `PYRO_VPX_ALLOW_PLAIN_C=1` or `PYRO_VPX_ASM=none` says plain C is wanted; `PYRO_VPX_ASM=nasm|yasm` is strict (no fallback);
debug builds fall back with a `cargo:warning`. The build script runs `make` with no target (libvpx's dependency-tracked sub-make)
and names every vendored file in `rerun-if-changed`, so a patched source is compiled again in an existing build directory.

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
`cargo test -p pyro-vpx-sys -p pyro-media`, and run the fuzz targets (`fuzz/README.md`) before merging. When the pin moves to a tag that contains `d2413e2ca`, `7e000a41a` and `1c8f28a18`, drop them from `UPSTREAM.patch` (`scripts/vendor/libvpx.sh patch` rewrites it from the tree). Keep the local `yv12config.c` change unless upstream zeroes the buffers.
