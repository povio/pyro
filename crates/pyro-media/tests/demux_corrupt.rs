//! Corrupt container files the demuxer must get through quickly and without reading outside the file
//! (both found by fuzzing the demuxer). The fixtures are the inputs as found.
use pyro_media::video::demux;

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

/// Every sample the demuxer lists lies inside the file.
fn samples_lie_inside(data: &[u8]) -> bool {
    demux::video_track(data).is_none_or(|t| t.samples.iter().all(|s| s.offset.checked_add(s.size).is_some_and(|end| end <= data.len())))
}

#[test]
fn a_block_header_that_runs_past_its_element_is_not_a_block() {
    // A Matroska SimpleBlock whose track number, timestamp and flags need more bytes than its element has: the
    // sample size was computed before the check that guards it (a panic with overflow checks on, as in tests).
    assert!(samples_lie_inside(&fixture("corrupt-matroska-block.bin")));
}

#[test]
fn a_composition_offset_run_longer_than_the_samples_ends_at_the_last_sample() {
    // An MP4 `ctts` entry that claims a run of billions of samples for a track of a few: the run was walked one
    // sample at a time. The track lists the samples it has.
    assert!(samples_lie_inside(&fixture("corrupt-mp4-ctts-run.bin")));
}
