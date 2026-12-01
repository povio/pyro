# Fuzz targets for the video decoders

`cargo-fuzz` targets for the code that reads untrusted video: libvpx (VP8 and VP9) through `pyro-media`'s packet decoder
(WebCodecs `VideoDecoder`), and the WebM/MP4 demuxer plus the media element's `Player`. This crate is its own Cargo
workspace: nothing in it is built by `cargo build` at the repository root or linked into the pyro binary.

| Target | Input | What it exercises |
| --- | --- | --- |
| `vp8_packet` | packets: u32 LE length + bytes, repeated (at most 64 packets of 4 MiB) | `PacketConfig::parse("vp8")`, `is_key`, `PacketDecoder::decode` and `flush` with libvpx's VP8 decoder |
| `vp9_packet` | the same | `vp09.00.10.08`: superframes, hidden and show-existing frames, intra-only frames, size changes, our frame-buffer pool |
| `webm_demux` | a whole file | `video::demux::video_track` (Matroska and MP4) and `Player::open` / `frame_at` |

## Running

Needs a nightly toolchain (`rustup toolchain install nightly --profile minimal`) and `cargo install cargo-fuzz --locked`. From
this directory, with libvpx built with AddressSanitizer and coverage (the C code is where the memory errors would be):

```sh
# macOS: Apple's clang instruments libvpx; its AddressSanitizer runtime is linked by hand because Rust's own does not
# provide the symbols Apple's instrumentation calls. On Linux with clang, `-fsanitize=address` as the link argument is enough.
ASAN=$(clang --print-resource-dir)/lib/darwin/libclang_rt.asan_osx_dynamic.dylib
export RUSTFLAGS="-C link-arg=$ASAN -C link-arg=-Wl,-rpath,$(dirname $ASAN)"
export PYRO_VPX_CFLAGS="-fsanitize=address -fsanitize-coverage=inline-8bit-counters,pc-table,trace-cmp -fno-omit-frame-pointer -g"
# detect_leaks=0: libFuzzer reports leaks of its own. quarantine_size_mb=0 and max_malloc_fill_size=0: freed memory is reused and new
# blocks are not pre-filled, so that a read of memory nobody wrote shows up as different output (see below).
export ASAN_OPTIONS=detect_leaks=0:quarantine_size_mb=0:max_malloc_fill_size=0
# -max_len: libFuzzer's default is 4096 bytes, too small for a frame of real size.
nice -n 19 cargo +nightly fuzz run --sanitizer none vp9_packet -- -max_len=2097152 -max_total_time=1800 -rss_limit_mb=4096
```

`--sanitizer none`: cargo-fuzz's own Rust AddressSanitizer is off (the Rust side is safe code around the C library; the
instrumented library catches the memory errors, and the Rust allocator is the system malloc that the runtime watches).
`PYRO_VPX_CFLAGS` is read by `crates/pyro-vpx-sys/build.rs` (extra C flags for libvpx alone; unset in every other build).
Run at low priority on a shared machine.

### Seeds

```sh
cargo run --release --bin seed -- packets corpus/vp8_packet ../crates/pyro-media/tests/fixtures/vpx/vp80-00-comprehensive-001.ivf ../crates/pyro-media/tests/fixtures/vpx/vp8.webm
cargo run --release --bin seed -- packets corpus/vp9_packet ../crates/pyro-media/tests/fixtures/vpx/vp9*.webm ../crates/pyro-media/tests/fixtures/vpx/vp9.mp4 ../crates/pyro-media/tests/fixtures/vpx/*.ivf
cargo run --release --bin seed -- copy corpus/webm_demux ../crates/pyro-media/tests/fixtures/vpx/*.webm ../crates/pyro-media/tests/fixtures/vpx/*.mp4 ../crates/pyro-media/tests/fixtures/*.webm ../crates/pyro-media/tests/fixtures/*.mp4
```

`fixtures/vpx` holds libvpx's own test vectors and the WPT clips (`fixtures/vpx/README.md`); more vectors are listed in libvpx's
`test/test_vectors.cc` and downloadable from `https://storage.googleapis.com/downloads.webmproject.org/test_data/libvpx/`.

A crash is saved in `artifacts/<target>/`; reproduce with `cargo +nightly fuzz run <target> artifacts/<target>/crash-...`.

### What the packet targets assert

Each input is decoded twice with other allocations made in between (`scribble` in `src/lib.rs`), and the two results must be
equal: a decoder's output may depend on nothing but its input.
