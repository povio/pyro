# Fuzz targets for the video decoders

`cargo-fuzz` targets for the code that reads untrusted video: libvpx (VP8 and VP9) through `pyro-media`'s packet decoder
(WebCodecs `VideoDecoder`), and the WebM/MP4 demuxer plus the media element's `Player`. This crate is its own Cargo
workspace: nothing in it is built by `cargo build` at the repository root or linked into the pyro binary.

| Target | Input | What it exercises |
| --- | --- | --- |
| `vp8_packet` | packets: u16 LE length + bytes, repeated | `PacketConfig::parse("vp8")`, `is_key`, `PacketDecoder::decode` and `flush` with libvpx's VP8 decoder |
| `vp9_packet` | the same | `vp09.00.10.08`: superframes, hidden and show-existing frames, intra-only frames, size changes, our frame-buffer pool |
| `webm_demux` | a whole file | `video::demux::video_track` (Matroska and MP4) and `Player::open` / `frame_at` |

## Running

Needs a nightly toolchain and `cargo install cargo-fuzz`. From this directory, with libvpx built with AddressSanitizer
and coverage (the C code is where the memory errors would be):

```sh
export PYRO_VPX_CFLAGS="-fsanitize=address,fuzzer-no-link -fno-omit-frame-pointer -g"
cargo +nightly fuzz run vp9_packet -- -max_total_time=1800 -rss_limit_mb=4096
```

`PYRO_VPX_CFLAGS` is read by `crates/pyro-vpx-sys/build.rs` (extra C flags for libvpx; unset in every other build).
Without it only the Rust code is instrumented. Run at low priority on a shared machine: `nice -n 19 cargo ...`.

### Seeds

```sh
cargo run --release --bin seed -- packets corpus/vp8_packet ../crates/pyro-media/tests/fixtures/vpx/vp80-00-comprehensive-001.ivf ../crates/pyro-media/tests/fixtures/vpx/vp8.webm
cargo run --release --bin seed -- packets corpus/vp9_packet ../crates/pyro-media/tests/fixtures/vpx/vp9*.webm ../crates/pyro-media/tests/fixtures/vpx/vp9.mp4 ../crates/pyro-media/tests/fixtures/vpx/*.ivf
cargo run --release --bin seed -- copy corpus/webm_demux ../crates/pyro-media/tests/fixtures/vpx/*.webm ../crates/pyro-media/tests/fixtures/vpx/*.mp4 ../crates/pyro-media/tests/fixtures/*.webm ../crates/pyro-media/tests/fixtures/*.mp4
```

`fixtures/vpx` holds libvpx's own test vectors and the WPT clips (`fixtures/vpx/README.md`); more vectors are listed in libvpx's
`test/test_vectors.cc` and downloadable from `https://storage.googleapis.com/downloads.webmproject.org/test_data/libvpx/`.

A crash is saved in `artifacts/<target>/`; reproduce with `cargo +nightly fuzz run <target> artifacts/<target>/crash-...`.
