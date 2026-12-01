//! VP9 packets (superframes, hidden frames, show-existing frames, size changes) through WebCodecs' decode path; the
//! input is the same packet sequence as `vp8_packet`.
#![no_main]
use libfuzzer_sys::fuzz_target;
use pyro_fuzz::run_packets;

fuzz_target!(|data: &[u8]| run_packets("vp09.00.10.08", data));
