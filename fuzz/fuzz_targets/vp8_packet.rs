//! VP8 packets through WebCodecs' decode path: the input is a sequence of packets, each a little-endian u16 length and
//! that many bytes (`seed` writes seeds in this form). The decoder gets them in order; errors are expected and
//! ignored, a panic, a crash or a sanitizer report is the finding.
#![no_main]
use libfuzzer_sys::fuzz_target;
use pyro_fuzz::run_packets;

fuzz_target!(|data: &[u8]| run_packets("vp8", data));
