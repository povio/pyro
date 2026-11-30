//! Writes fuzz seeds from video files: `seed packets <out_dir> <file>...` turns each IVF, WebM, Matroska or MP4 file into
//! the packet sequence `vp8_packet` and `vp9_packet` read (u32 length, bytes; packets over 4 MiB are left out) and
//! `seed copy <out_dir> <file>...` copies whole files for `webm_demux`.
use std::fs;
use std::path::Path;

use pyro_media::video::demux;

fn ivf_frames(data: &[u8]) -> Vec<&[u8]> {
    let mut frames = Vec::new();
    let header = usize::from(u16::from_le_bytes([data[6], data[7]]));
    let mut at = header;
    while at + 12 <= data.len() {
        let size = u32::from_le_bytes(data[at..at + 4].try_into().unwrap()) as usize;
        at += 12;
        let Some(frame) = data.get(at..at + size) else { break };
        frames.push(frame);
        at += size;
    }
    frames
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (mode, out) = (args[1].as_str(), Path::new(&args[2]));
    fs::create_dir_all(out).unwrap();
    for file in &args[3..] {
        let data = fs::read(file).unwrap();
        let name = Path::new(file).file_name().unwrap().to_string_lossy().into_owned();
        if mode == "copy" {
            fs::write(out.join(&name), &data).unwrap();
            continue;
        }
        let frames: Vec<&[u8]> = if data.starts_with(b"DKIF") {
            ivf_frames(&data)
        } else {
            let Some(track) = demux::video_track(&data) else { continue };
            track.samples.iter().filter_map(|s| data.get(s.offset..s.offset + s.size)).collect()
        };
        let mut seed = Vec::new();
        for frame in frames.iter().filter(|f| f.len() <= 4 << 20) {
            seed.extend_from_slice(&(frame.len() as u32).to_le_bytes());
            seed.extend_from_slice(frame);
        }
        fs::write(out.join(&name), seed).unwrap();
    }
}
