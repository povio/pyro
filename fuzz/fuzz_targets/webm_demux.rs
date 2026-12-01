//! The Matroska/WebM and MP4 demuxer (`video::demux`) and the media element's decode path (`Player`): the input is a
//! whole file. `video_track` lists the samples; `Player` decodes a few frames from them with libvpx (or the other
//! decoders in the build).
#![no_main]
use libfuzzer_sys::fuzz_target;
use pyro_media::video::{demux, Player};

fuzz_target!(|data: &[u8]| {
    let Some(track) = demux::video_track(data) else { return };
    // The sample table must describe bytes inside the file, or the player reads outside it.
    for s in &track.samples {
        assert!(s.offset.checked_add(s.size).is_some_and(|end| end <= data.len()), "sample outside the file");
    }
    let Some(mut player) = Player::open(bytes::Bytes::copy_from_slice(data)) else { return };
    let n = player.frame_count();
    for index in [0, n / 2, n.saturating_sub(1)] {
        let time = player.frame_time(index);
        if let Some(frame) = player.frame_at(time) {
            assert_eq!(frame.rgba.len(), frame.width as usize * frame.height as usize * 4);
        }
    }
});
