//! VP8 and VP9 through libvpx: the packet API WebCodecs' `VideoDecoder` uses, the media element's `Player`, and what
//! they refuse. Fixtures: tests/fixtures/vpx (see its README). libvpx's bit-exactness on its own test vectors is
//! checked next to the decoder (src/video/vpx.rs).
#![cfg(feature = "vpx")]
use bytes::Bytes;
use pyro_media::video::{self, demux, Codec, DecodeCounters, PacketConfig, PacketDecoder, PacketFrame, PacketPixels, Player};

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!("{}/tests/fixtures/vpx/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

/// The packets of a container file with their key flags, in decode order.
fn packets(name: &str) -> (Codec, Vec<(Vec<u8>, bool)>) {
    let data = fixture(name);
    let track = demux::video_track(&data).unwrap();
    let samples = track.samples.iter().map(|s| (data[s.offset..s.offset + s.size].to_vec(), s.key)).collect();
    (track.codec, samples)
}

fn rgba(frame: &PacketFrame) -> &[u8] {
    let PacketPixels::Rgba(bytes) = &frame.pixels else { panic!("expected RGBA") };
    bytes
}

fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3))
}

/// Every picture of a stream: each packet decoded with its index as the tag, then a flush.
fn decode_all(config: &PacketConfig, packets: &[Vec<u8>]) -> Vec<PacketFrame> {
    let mut decoder = config.decoder().unwrap();
    let mut frames = Vec::new();
    for (tag, packet) in packets.iter().enumerate() {
        frames.extend(decoder.decode(packet, tag as u64).unwrap_or_else(|e| panic!("packet {tag}: {e}")));
    }
    frames.extend(decoder.flush().unwrap());
    frames
}

fn counters(decoder: &PacketDecoder) -> DecodeCounters {
    decoder.counters().unwrap()
}

struct Bits {
    bytes: Vec<u8>,
    len: usize,
}

impl Bits {
    fn new() -> Bits {
        Bits { bytes: Vec::new(), len: 0 }
    }
    fn push(&mut self, value: u32, count: usize) {
        for i in (0..count).rev() {
            if self.len % 8 == 0 {
                self.bytes.push(0);
            }
            *self.bytes.last_mut().unwrap() |= (((value >> i) & 1) as u8) << (7 - self.len % 8);
            self.len += 1;
        }
    }
}

/// Overwrites `count` bits of `data` starting at bit `at`, most significant first.
fn set_bits(data: &mut [u8], at: usize, count: usize, value: u32) {
    for i in 0..count {
        let bit = (value >> (count - 1 - i)) & 1;
        let (byte, shift) = ((at + i) / 8, 7 - (at + i) % 8);
        data[byte] = (data[byte] & !(1 << shift)) | ((bit as u8) << shift);
    }
}

/// A VP9 key frame (profile 0) whose header says `width` x `height`: the rest of the frame is the real one's.
fn vp9_key_sized(key: &[u8], width: u32, height: u32) -> Vec<u8> {
    let mut frame = key.to_vec();
    // Marker, profile, show_existing, type, show, error_res (8 bits), sync code (24), colour space (3) and range (1).
    set_bits(&mut frame, 36, 16, width - 1);
    set_bits(&mut frame, 52, 16, height - 1);
    frame
}

/// The start of a VP9 inter frame that takes its size from the explicit fields: nothing follows, libvpx would reject it,
/// and it never gets there when the size is refused.
fn vp9_inter_sized(width: u32, height: u32) -> Vec<u8> {
    let mut b = Bits::new();
    // Marker 2, profile 0, no show_existing, inter frame, shown, error resilient (no reset_frame_context).
    b.push(0b10_00_0_1_1_1, 8);
    b.push(0, 8); // refresh_frame_flags
    for _ in 0..3 {
        b.push(0, 4); // ref_frame_idx 0, sign bias 0
    }
    b.push(0, 3); // no size from a reference
    b.push(width - 1, 16);
    b.push(height - 1, 16);
    b.push(0, 32);
    b.bytes
}

const VP9: &str = "vp09.00.10.08";

// ---- the WPT clips ---------------------------------------------------------------------------------------------

#[test]
fn demuxer_labels_vp8_and_vp9() {
    let data = fixture("vp8.webm");
    let track = demux::video_track(&data).unwrap();
    assert_eq!((track.codec, track.width, track.height, track.samples.len()), (Codec::Vp8, 320, 240, 10));
    assert!(track.samples[0].key && track.samples[1..].iter().all(|s| !s.key));
    let data = fixture("vp9.mp4");
    let track = demux::video_track(&data).unwrap();
    assert_eq!((track.codec.clone(), track.width, track.height, track.samples.len()), (Codec::Vp9, 320, 240, 10));
    assert!(video::decodes(&Codec::Vp8) && video::decodes(&track.codec));
}

#[test]
fn packets_decode_to_ten_pictures_in_order() {
    for (codec, file) in [("vp8", "vp8.webm"), (VP9, "vp9.mp4")] {
        let config = PacketConfig::parse(codec, None).unwrap();
        let samples = packets(file).1;
        assert!(config.is_key(&samples[0].0), "{file}");
        assert!(samples[1..].iter().all(|(p, _)| !config.is_key(p)), "{file}");
        let frames = decode_all(&config, &samples.iter().map(|(p, _)| p.clone()).collect::<Vec<_>>());
        assert_eq!(frames.len(), 10, "{file}");
        for (i, frame) in frames.iter().enumerate() {
            assert_eq!((frame.tag, frame.width, frame.height), (i as u64, 320, 240), "{file}");
            assert_eq!(rgba(frame).len(), 320 * 240 * 4);
            // The fixtures are a moving test pattern: no frame is flat, and consecutive frames differ.
            let first = &rgba(frame)[..4];
            assert!(rgba(frame).chunks(4).any(|p| p != first), "{file} frame {i} is flat");
        }
        let hashes: Vec<u64> = frames.iter().map(|f| fnv(rgba(f))).collect();
        assert_eq!(hashes, if codec == "vp8" { VP8_FRAMES } else { VP9_FRAMES }.to_vec(), "{file}: {hashes:x?}");
    }
}

// FNV-1a of each decoded picture's RGBA. The planes are libvpx's (src/video/vpx.rs checks them against libvpx's test
// vectors); the conversion was compared with Chrome 158's canvas pixels for the same frames (within 2 levels on the
// test pattern's bars) and by eye. These pin it.
const VP8_FRAMES: [u64; 10] = [
    0x57dacf473df8e215, 0x8de0a53051e6d20e, 0x38a05d9e36bc6707, 0xff2ab9ea40005daf, 0x7b599a8fac876f10, 0x097620ed9626f2c,
    0x7bccf520194984ec, 0x1b90f9ee190e0744, 0x805e12175b3761e8, 0x896de9688b8e2fd4,
];
const VP9_FRAMES: [u64; 10] = [
    0xa01a7780a97f68a0, 0x2a640581b6a69aeb, 0x914ef21b7b80153c, 0xe73dec6f44ffe80f, 0xd59ca4bdf1cbeb38, 0x15ac15c451a15729,
    0xb1fbd8567dbd68eb, 0x4a7e70b53bc19bfe, 0xea15eff08b67a4fe, 0x3684c91bc84aec0c,
];

#[test]
fn flush_restarts_and_a_stream_cannot_start_without_a_key_frame() {
    for (codec, file) in [("vp8", "vp8.webm"), (VP9, "vp9.mp4")] {
        let config = PacketConfig::parse(codec, None).unwrap();
        let samples: Vec<Vec<u8>> = packets(file).1.into_iter().map(|(p, _)| p).collect();
        let mut decoder = config.decoder().unwrap();
        // A delta frame first is an error, and nothing reached libvpx.
        assert!(decoder.decode(&samples[1], 1).is_err(), "{file}");
        assert_eq!(counters(&decoder).packets_to_codec, 0);
        assert_eq!(counters(&decoder).refused_before_codec, 1);
        for round in 0..2 {
            for (tag, packet) in samples.iter().enumerate() {
                assert_eq!(decoder.decode(packet, tag as u64).unwrap().len(), 1, "{file} round {round}");
            }
            assert!(decoder.flush().unwrap().is_empty());
            // The flush ended the stream: the next packet has to be a key frame again.
            assert!(decoder.decode(&samples[2], 2).is_err(), "{file} after a flush");
        }
        // An error stops the stream the same way: a key frame resumes it.
        let mut decoder = config.decoder().unwrap();
        decoder.decode(&samples[0], 0).unwrap();
        // A key frame cut short: its header is fine, libvpx fails it.
        assert!(decoder.decode(&samples[0][..64], 1).is_err());
        assert!(decoder.decode(&samples[1], 1).is_err(), "{file}: a delta frame after an error");
        assert_eq!(decoder.decode(&samples[0], 2).unwrap().len(), 1, "{file}: a key frame after an error");
        assert_eq!(decoder.decode(&samples[1], 3).unwrap().len(), 1);
    }
}

#[test]
fn vp9_superframe_with_a_hidden_frame_makes_one_picture() {
    let config = PacketConfig::parse(VP9, None).unwrap();
    let key = packets("vp9.mp4").1[0].0.clone();
    let reference = decode_all(&config, std::slice::from_ref(&key));
    assert_eq!(reference.len(), 1);
    // The same key frame with show_frame cleared is a hidden frame; a frame that shows slot 0 (marker 2, profile 0,
    // show_existing_frame, slot 0) follows it in one superframe: two frames, one picture, the key frame's.
    let mut hidden = key.clone();
    assert_ne!(hidden[0] & 0x02, 0, "the clip's key frame is shown");
    hidden[0] &= !0x02;
    let show_existing = vec![0b1000_1000u8];
    let mut superframe = hidden.clone();
    superframe.extend_from_slice(&show_existing);
    let marker = 0xc0 | (1 << 3) | 1; // two frames, two-byte sizes
    superframe.push(marker);
    superframe.extend_from_slice(&(hidden.len() as u16).to_le_bytes());
    superframe.extend_from_slice(&(show_existing.len() as u16).to_le_bytes());
    superframe.push(marker);
    assert!(config.is_key(&superframe));
    let frames = decode_all(&config, &[superframe.clone()]);
    assert_eq!(frames.len(), 1);
    assert_eq!(fnv(rgba(&frames[0])), fnv(rgba(&reference[0])));
    // The hidden frame alone makes no picture; showing it afterwards, in its own packet, makes the same one.
    let mut decoder = config.decoder().unwrap();
    assert!(decoder.decode(&hidden, 0).unwrap().is_empty());
    let shown = decoder.decode(&show_existing, 1).unwrap();
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].tag, 1);
    assert_eq!(fnv(rgba(&shown[0])), fnv(rgba(&reference[0])));
    // A packet whose last frame is hidden makes none, even when an earlier frame in it was shown.
    let mut shown_then_hidden = key.clone();
    shown_then_hidden.extend_from_slice(&hidden);
    let marker = 0xc0 | (1 << 3) | 1;
    shown_then_hidden.push(marker);
    shown_then_hidden.extend_from_slice(&(key.len() as u16).to_le_bytes());
    shown_then_hidden.extend_from_slice(&(hidden.len() as u16).to_le_bytes());
    shown_then_hidden.push(marker);
    assert!(config.decoder().unwrap().decode(&shown_then_hidden, 0).unwrap().is_empty());
    // An index that does not fit the packet is an error, and so is one whose sizes run past it.
    let mut broken = superframe.clone();
    let n = broken.len();
    broken[n - 2] = 0xff;
    assert!(config.decoder().unwrap().decode(&broken, 0).is_err());
}

// ---- sizes -----------------------------------------------------------------------------------------------------

#[test]
fn frame_size_changes_within_the_cap_decode() {
    let config = PacketConfig::parse(VP9, None).unwrap();
    let small = packets("vp90-2-02-size-08x08.webm").1[0].0.clone();
    let big = packets("vp9.mp4").1[0].0.clone();
    let mut decoder = config.decoder().unwrap();
    let mut sizes = Vec::new();
    for (tag, packet) in [&small, &big, &small, &big].into_iter().enumerate() {
        for f in decoder.decode(packet, tag as u64).unwrap() {
            sizes.push((f.width, f.height));
        }
    }
    assert_eq!(sizes, [(8, 8), (320, 240), (8, 8), (320, 240)]);
}

#[test]
fn a_frame_larger_than_the_cap_never_reaches_libvpx() {
    let key = packets("vp9.mp4").1[0].0.clone();
    let vp8_key = packets("vp8.webm").1[0].0.clone();
    let vp9 = PacketConfig::parse(VP9, None).unwrap();
    let vp8 = PacketConfig::parse("vp8", None).unwrap();
    // Too wide for libvpx's own limit; too large an area (4000 x 4000 is over the WebCodecs picture cap) though each
    // side is fine; and zero-ish extremes.
    for (width, height) in [(8193, 16), (65536, 65536), (4000, 4000), (8192, 8192), (9000, 1)] {
        let mut decoder = vp9.decoder().unwrap();
        let before = {
            decoder.decode(&key, 0).unwrap();
            counters(&decoder)
        };
        // As the first packet of a stream, and mid-stream as a key frame and as an inter frame with an explicit size.
        for (what, packet) in [
            ("key frame", vp9_key_sized(&key, width, height)),
            ("inter frame", vp9_inter_sized(width, height)),
        ] {
            let mut decoder = vp9.decoder().unwrap();
            decoder.decode(&key, 0).unwrap();
            assert!(decoder.decode(&packet, 1).is_err(), "VP9 {what} {width}x{height}");
            let after = counters(&decoder);
            assert_eq!(after.packets_to_codec, before.packets_to_codec, "{what} {width}x{height} reached libvpx");
            assert_eq!(after.refused_before_codec, 1, "{what} {width}x{height}");
            // No frame buffer was asked for beyond the first frame's.
            assert_eq!(after.frame_buffers_allocated, before.frame_buffers_allocated, "{what} {width}x{height}");
            assert_eq!(after.largest_frame_buffer, before.largest_frame_buffer, "{what} {width}x{height}");
        }
        let mut fresh = vp9.decoder().unwrap();
        assert!(fresh.decode(&vp9_key_sized(&key, width, height), 0).is_err());
        assert_eq!(counters(&fresh).packets_to_codec, 0);
        assert_eq!(counters(&fresh).frame_buffers_allocated, 0);
        assert_eq!(counters(&fresh).largest_frame_buffer, 0, "a frame buffer was requested for {width}x{height}");
        // VP8: the key frame header's fourteen bits.
        let mut big = vp8_key.clone();
        big[6..8].copy_from_slice(&(width.min(16383) as u16).to_le_bytes());
        big[8..10].copy_from_slice(&(height.min(16383) as u16).to_le_bytes());
        let mut decoder = vp8.decoder().unwrap();
        assert!(decoder.decode(&big, 0).is_err(), "VP8 {width}x{height}");
        assert_eq!(counters(&decoder).packets_to_codec, 0, "VP8 {width}x{height} reached libvpx");
    }
    // A size the cap allows goes through (and fails in libvpx's decoder, as these frames are not real).
    let mut ok = vp9.decoder().unwrap();
    let _ = ok.decode(&vp9_key_sized(&key, 4096, 2304), 0);
    assert_eq!(counters(&ok).packets_to_codec, 1);
}

#[test]
fn a_stream_that_resizes_all_the_time_is_refused() {
    let config = PacketConfig::parse(VP9, None).unwrap();
    let small = packets("vp90-2-02-size-08x08.webm").1[0].0.clone();
    let big = packets("vp9.mp4").1[0].0.clone();
    let mut decoder = config.decoder().unwrap();
    let mut refused_at = None;
    for n in 0..40u64 {
        let packet = if n % 2 == 0 { &small } else { &big };
        if decoder.decode(packet, n).is_err() {
            refused_at = Some(n);
            break;
        }
    }
    // Eight changes are allowed within thirty packets; the ninth ends it, before libvpx sees the packet.
    assert_eq!(refused_at, Some(9));
    assert_eq!(counters(&decoder).packets_to_codec, 9);
    assert_eq!(counters(&decoder).refused_before_codec, 1);
    // The same stream with a steady size is fine however long it runs.
    let mut decoder = config.decoder().unwrap();
    for n in 0..100u64 {
        assert_eq!(decoder.decode(&big, n).unwrap().len(), 1);
    }
}

// ---- damaged input ---------------------------------------------------------------------------------------------

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

fn mutate(rng: &mut Rng, packet: &[u8], kind: usize) -> Vec<u8> {
    let mut p = packet.to_vec();
    match kind % 6 {
        0 => {
            for _ in 0..=rng.below(8) {
                let at = rng.below(p.len());
                p[at] ^= 1 << rng.below(8);
            }
        }
        1 => p.truncate(rng.below(p.len())),
        2 => {
            let (start, len) = (rng.below(p.len()), rng.below(64));
            let end = (start + len).min(p.len());
            p[start..end].fill(0);
        }
        3 => {
            for byte in p.iter_mut().take(24) {
                *byte = rng.next() as u8;
            }
        }
        4 => {
            let at = rng.below(p.len() + 1);
            let extra: Vec<u8> = (0..rng.below(300)).map(|_| rng.next() as u8).collect();
            p.splice(at..at, extra);
        }
        _ => {
            let (start, len) = (rng.below(p.len()), rng.below(200));
            let end = (start + len).min(p.len());
            let copy = p[start..end].to_vec();
            p.extend_from_slice(&copy);
        }
    }
    p
}

#[test]
fn damaged_and_garbage_packets_are_errors_not_crashes() {
    for (codec, file) in [("vp8", "vp8.webm"), (VP9, "vp9.mp4")] {
        let config = PacketConfig::parse(codec, None).unwrap();
        let samples: Vec<Vec<u8>> = packets(file).1.into_iter().map(|(p, _)| p).collect();
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        let mut errors = 0;
        for round in 0..50 {
            // A fresh decoder at a key frame, a mutated packet somewhere in the stream, then the rest of it.
            let mut decoder = config.decoder().unwrap();
            let victim = rng.below(samples.len());
            for (tag, packet) in samples.iter().enumerate() {
                let data = if tag == victim { mutate(&mut rng, packet, round) } else { packet.clone() };
                match decoder.decode(&data, tag as u64) {
                    Ok(frames) => {
                        for f in frames {
                            assert_eq!(rgba(&f).len(), f.width as usize * f.height as usize * 4);
                        }
                    }
                    Err(_) => errors += 1,
                }
            }
            // Whatever happened, a key frame resumes decoding.
            let again = decoder.decode(&samples[0], 100).unwrap_or_else(|e| panic!("{file} round {round}: {e}"));
            assert_eq!(again.len(), 1, "{file} round {round}");
            let _ = decoder.flush();
        }
        assert!(errors > 0, "{file}: no mutation was refused");
        // Garbage as the first packet, and between real ones.
        let mut decoder = config.decoder().unwrap();
        for tag in 0..50u64 {
            let garbage: Vec<u8> = (0..rng.below(3000)).map(|_| rng.next() as u8).collect();
            assert!(decoder.decode(&garbage, tag).map(|f| f.len()).unwrap_or(0) <= 1);
            if tag % 7 == 0 {
                decoder.decode(&samples[0], tag).unwrap();
            }
        }
        assert!(decoder.decode(&[], 0).is_err());
    }
}

// ---- codec strings ---------------------------------------------------------------------------------------------

#[test]
fn codec_strings_are_answered_as_chrome_158_does_but_for_the_profile_pairing() {
    // Each answer measured with Chrome 158's VideoDecoder.isConfigSupported.
    for codec in [
        "vp8", "vp8.0", "vp09.00.10.08", "vp09.00.41.08", "vp09.00.62.08", "vp09.0.10.08", "vp09.000.10.08", "vp09.00.10.8",
        "vp09.00.10.08.00", "vp09.00.10.08.01", "vp09.00.10.08.01.01",
        "vp09.00.10.08.01.01.01", "vp09.00.10.08.01.01.01.01", "vp09.00.10.08.01.01.01.01.00", "vp09.00.10.08.01.01.01.01.01",
        "vp09.00.10.08.01.02.02.02.00", "vp09.00.10.08.01.01.13.01.00", "vp09.00.10.08.01.01.01.05.00",
        "vp09.01.10.08", "vp09.01.10.08.03", "vp09.01.10.08.02", "vp09.02.10.10", "vp09.02.10.12", "vp09.02.10.10.01",
        "vp09.03.10.10.02", "vp09.03.10.12.03", "vp09.03.10.10",
    ] {
        assert!(PacketConfig::parse(codec, None).is_some(), "{codec}");
    }
    for codec in [
        "VP8", " vp8", "vp9", "vp9.0", "vp9.00.10.08", "vp09", "vp09.00", "vp09.00.10", "VP09.00.10.08", " vp09.00.10.08",
        "vp09.00.10.08 ", "vp09.00.10.08.04", "vp09.00.10.08.", "vp09.00.10.08.01.01.01.01.00.00", "vp09.00.10.08.01.01.01.01.02",
        "vp09.00.10.09", "vp09.00.10.0a", "vp09.00.1.08", "vp09.00.09.08", "vp09.00.00.08", "vp09.00.63.08", "vp09.00.12.08",
        "vp09.00.15.08", "vp09.00.99.08", "vp09.02.10.11", "vp09.04.10.08", "vp09.-1.10.08", "vp09.ab.10.08", "vp08.00.10.08",
        "vp8.00.10.08", "VP9",
        // Chrome says yes to these: inconsistent profile, depth and chroma (WPT's vp9-codec-string-profile-constraints
        // says no, and passed here before), then HDR and wide-gamut colour, which nothing here converts.
        "vp09.00.10.10", "vp09.00.10.12", "vp09.00.10.08.02", "vp09.00.10.08.03", "vp09.01.10.10", "vp09.01.10.10.03",
        "vp09.02.10.08", "vp09.02.10.10.02", "vp09.02.10.10.03", "vp09.03.10.08.03", "vp09.03.10.10.00",
        "vp09.00.10.08.01.01.16.09.00", "vp09.00.10.08.01.09.16.09.00", "vp09.00.10.08.01.01.01.09.00",
        "vp09.00.10.08.01.09.01.01.00",
    ] {
        assert!(PacketConfig::parse(codec, None).is_none(), "{codec}");
    }
}

// ---- the media element's player --------------------------------------------------------------------------------

/// The pixel of a frame at (x, y) as RGB.
fn pixel(rgba: &[u8], width: u32, x: u32, y: u32) -> [u8; 3] {
    let at = (y * width + x) as usize * 4;
    [rgba[at], rgba[at + 1], rgba[at + 2]]
}

fn close(got: [u8; 3], want: [u8; 3], what: &str) {
    within(got, want, 3, what);
}

fn within(got: [u8; 3], want: [u8; 3], levels: u8, what: &str) {
    assert!(got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= levels), "{what}: got {got:?}, Chrome 158 has {want:?}");
}

#[test]
fn the_player_decodes_vp8_webm_and_vp9_mp4_with_chromes_colours() {
    // Chrome 158, `<video>` drawn to a canvas, frame 0 (r10 notes: headless Chrome, drawImage, getImageData).
    let spots = [
        ((160, 120), [255, 255, 2], [255, 255, 2]),
        ((300, 200), [228, 1, 254], [227, 0, 253]),
        ((40, 200), [252, 168, 0], [253, 167, 0]),
        ((250, 40), [254, 0, 0], [254, 0, 0]),
        ((80, 60), [255, 0, 253], [255, 0, 253]),
    ];
    for (file, which) in [("vp8.webm", 0), ("vp9.mp4", 1)] {
        let mut player = Player::open(Bytes::from(fixture(file))).unwrap();
        assert_eq!((player.size(), player.frame_count()), ((320, 240), 10), "{file}");
        let frame = player.frame_at(0.).unwrap();
        for ((x, y), vp8, vp9) in spots {
            close(pixel(&frame.rgba, 320, x, y), if which == 0 { vp8 } else { vp9 }, &format!("{file} at {x},{y}"));
        }
        // Seeking backwards starts again at the key frame, and every frame is there.
        for index in [9, 3, 0, 5] {
            assert!(player.frame_at(player.frame_time(index)).is_some(), "{file} frame {index}");
        }
    }
    // Eight bars of known studio-range YUV (tests/fixtures/vpx/bars-*.webm): Chrome takes the matrix by resolution when
    // the stream says nothing, BT.601 below 720 lines and BT.709 from 720.
    let sd = [[191, 191, 191], [192, 191, 2], [0, 191, 190], [0, 190, 0], [191, 0, 191], [191, 0, 1], [0, 1, 190], [0, 0, 0]];
    let hd = [[191, 191, 191], [195, 181, 2], [0, 172, 190], [0, 161, 0], [205, 30, 191], [208, 19, 1], [0, 11, 190], [0, 0, 0]];
    for (file, width, bars) in [("bars-sd.webm", 320, sd), ("bars-hd.webm", 1280, hd)] {
        let mut player = Player::open(Bytes::from(fixture(file))).unwrap();
        let frame = player.frame_at(0.).unwrap();
        for (bar, want) in bars.into_iter().enumerate() {
            // Saturated bars: Chrome's blue channel on the HD bars is up to 10 levels below the BT.709 arithmetic
            // (bar 6: 190, the arithmetic says 200; its red channel agrees). The bars decide the matrix by resolution:
            // the SD and HD answers for the same bar differ by up to 29 levels (bar 3 green: 190 and 161).
            within(pixel(&frame.rgba, width, bar as u32 * width / 8 + width / 16, 10), want, 11, &format!("{file} bar {bar}"));
        }
    }
}

#[test]
fn webcodecs_frames_have_chromes_colours() {
    // Chrome 158, WebCodecs frame 0 of the WPT clips drawn to a canvas: BT.709 limited range, matrix only.
    for (codec, file) in [("vp8", "vp8.webm"), (VP9, "vp9.mp4")] {
        let config = PacketConfig::parse(codec, None).unwrap();
        let samples: Vec<Vec<u8>> = packets(file).1.into_iter().map(|(p, _)| p).collect();
        let frames = decode_all(&config, &samples);
        for ((x, y), want) in [((160, 120), [255, 241, 2]), ((40, 200), [255, 166, 0]), ((250, 40), [255, 24, 0]), ((80, 60), [255, 39, 253])] {
            close(pixel(rgba(&frames[0]), 320, x, y), want, &format!("{file} at {x},{y}"));
        }
    }
}

#[test]
fn the_player_converts_every_vp9_chroma_format_and_depth_alike() {
    // Six 160x90 clips of one source in different chroma formats and depths: the pictures differ only by what each
    // format loses, so a wrong plane, shift, scale or bit depth shows as a large difference from the 4:4:4 12-bit one.
    let first = |name: &str| {
        let mut player = Player::open(Bytes::from(fixture(name))).unwrap();
        let frame = player.frame_at(0.).unwrap_or_else(|| panic!("{name}: no frame"));
        (frame.width, frame.height, frame.rgba.to_vec())
    };
    let reference = first("vp93-2-20-12bit-yuv444.webm");
    assert_eq!((reference.0, reference.1), (160, 90));
    for (name, limit) in [
        ("vp91-2-04-yuv422.webm", 6.0),
        ("vp91-2-04-yuv440.webm", 6.0),
        ("vp92-2-20-10bit-yuv420.webm", 6.0),
        ("vp92-2-20-12bit-yuv420.webm", 6.0),
        ("vp93-2-20-10bit-yuv422.webm", 6.0),
    ] {
        let other = first(name);
        assert_eq!((other.0, other.1), (160, 90), "{name}");
        let sum: u64 = other.2.iter().zip(&reference.2).map(|(x, y)| u64::from(x.abs_diff(*y))).sum();
        let mean = sum as f64 / other.2.len() as f64;
        eprintln!("{name}: mean difference from 4:4:4 12-bit {mean:.2}");
        assert!(mean < limit, "{name}: mean difference {mean}");
    }
    // The 8-bit 4:4:4 clip is another source (352x288).
    let (w, h, rgba) = first("vp91-2-04-yuv444.webm");
    assert_eq!((w, h, rgba.len()), (352, 288, 352 * 288 * 4));
    assert!(rgba.chunks(4).any(|p| p[..3] != rgba[..3]));
}

// ---- found by the fuzz target `webm_demux` ----------------------------------------------------------------------

#[test]
fn a_block_header_that_runs_past_its_element_is_not_a_block() {
    // A SimpleBlock whose track number, timestamp and flags need more bytes than its element has: the sample size
    // `end - data` underflowed (a panic with overflow checks on, the test and fuzz profiles).
    let data = fixture("fuzz-matroska-block-underflow.bin");
    let track = demux::video_track(&data);
    assert!(track.is_none_or(|t| t.samples.iter().all(|s| s.offset + s.size <= data.len())));
}

#[test]
fn a_composition_offset_run_longer_than_the_samples_is_cut_short() {
    // `ctts` says one entry of 4 billion samples for a track of a few: the loop counted all of them, 20 seconds for a
    // 1.9 KB file. The track lists the samples it has.
    let data = fixture("fuzz-mp4-ctts-run.bin");
    let track = demux::video_track(&data);
    assert!(track.is_none_or(|t| t.samples.iter().all(|s| s.offset + s.size <= data.len())));
}

// ---- the security review of the first version of this branch -----------------------------------------------------

/// Everything a stream decodes to, as one string: a hash of each picture, "E" for each packet that failed.
fn run_stream(config: &PacketConfig, packets: &[Vec<u8>]) -> String {
    let mut decoder = config.decoder().unwrap();
    let mut out = Vec::new();
    for (tag, packet) in packets.iter().enumerate() {
        match decoder.decode(packet, tag as u64) {
            Ok(frames) => out.extend(frames.iter().map(|f| format!("{:x}", fnv(rgba(f))))),
            Err(_) => out.push("E".into()),
        }
    }
    out.join(",")
}

#[test]
fn vp8_frames_with_a_reserved_version_are_not_frames() {
    let (_, samples) = packets("vp8.webm");
    let config = PacketConfig::parse("vp8", None).unwrap();
    for version in 4..8u8 {
        let mut decoder = config.decoder().unwrap();
        let mut key = samples[0].0.clone();
        key[0] = (key[0] & !0x0e) | (version << 1);
        assert!(decoder.decode(&key, 0).is_err(), "version {version}");
        assert_eq!(counters(&decoder).packets_to_codec, 0, "version {version} reached libvpx");
    }
    // Versions 0 to 3 are frames.
    for version in 0..4u8 {
        let mut decoder = config.decoder().unwrap();
        let mut key = samples[0].0.clone();
        key[0] = (key[0] & !0x0e) | (version << 1);
        let _ = decoder.decode(&key, 0);
        assert_eq!(counters(&decoder).packets_to_codec, 1, "version {version}");
    }
}

/// A VP9 superframe of the given frames, with an index of 4-byte sizes.
fn superframe(frames: &[Vec<u8>]) -> Vec<u8> {
    let marker = 0xc0 | (3 << 3) | (frames.len() as u8 - 1);
    let mut out: Vec<u8> = frames.concat();
    out.push(marker);
    for f in frames {
        out.extend_from_slice(&(f.len() as u32).to_le_bytes());
    }
    out.push(marker);
    out
}

#[test]
fn a_superframe_is_counted_frame_by_frame() {
    // Eight key frames alternating between two sizes in one packet. Counted by packet it was
    // one size change (or none); 120 such packets made 960 changes and held 1.5 GB for one decoder.
    let key = packets("vp9.mp4").1[0].0.clone();
    let config = PacketConfig::parse(VP9, None).unwrap();
    let frames: Vec<Vec<u8>> = (0..8).map(|i| if i % 2 == 0 { vp9_key_sized(&key, 4096, 2304) } else { vp9_key_sized(&key, 2304, 4096) }).collect();
    let mut decoder = config.decoder().unwrap();
    assert!(decoder.decode(&superframe(&frames), 0).is_err());
    assert_eq!(counters(&decoder).packets_to_codec, 0, "reached libvpx");
    assert_eq!(counters(&decoder).refused_before_codec, 1);
    // Layered video is not that: three sizes in every packet (what the libvpx SVC vectors and WebRTC send) pass the
    // check, 40 packets in a row. These frames are cut from another stream, so libvpx rejects them, which is why the
    // counters, not the output, say they were let through.
    let layers: Vec<Vec<u8>> = [(320, 180), (640, 360), (1280, 720)].iter().map(|&(w, h)| vp9_key_sized(&key, w, h)).collect();
    let packet = superframe(&layers);
    let mut decoder = config.decoder().unwrap();
    for tag in 0..40 {
        let _ = decoder.decode(&packet, tag);
    }
    assert_eq!(counters(&decoder).refused_before_codec, 0);
    assert_eq!(counters(&decoder).packets_to_codec, 40);
    // Five changes in a packet are the most layers there are; six are not.
    let alternating = |n: usize| -> Vec<Vec<u8>> { (0..n).map(|i| vp9_key_sized(&key, if i % 2 == 0 { 640 } else { 320 }, 240)).collect() };
    let mut decoder = config.decoder().unwrap();
    assert!(decoder.decode(&superframe(&alternating(6)), 0).is_ok() || counters(&decoder).packets_to_codec == 1);
    let mut decoder = config.decoder().unwrap();
    assert!(decoder.decode(&superframe(&alternating(8)), 0).is_err());
    assert_eq!(counters(&decoder).packets_to_codec, 0);
    // Five frames that go back and forth between two sizes stay under the per-packet limit and end on the size they
    // began with, so the packet's last size never changes: 150 such packets made 750 changes. Each step back counts in
    // the window now, and the third packet is refused.
    let frames: Vec<Vec<u8>> = (0..5).map(|i| if i % 2 == 0 { vp9_key_sized(&key, 4096, 2304) } else { vp9_key_sized(&key, 2304, 4096) }).collect();
    let packet = superframe(&frames);
    let mut decoder = config.decoder().unwrap();
    let mut refused_at = None;
    for tag in 0..150 {
        if decoder.decode(&packet, tag).is_err() && counters(&decoder).refused_before_codec == 1 {
            refused_at = Some(tag);
            break;
        }
    }
    assert_eq!(refused_at, Some(2));
    assert_eq!(counters(&decoder).packets_to_codec, 2);
}

#[test]
fn decoders_made_on_many_threads_at_once_all_decode() {
    // libvpx's one-time setup is not synchronised in this build (no threads): the first decoders of the process are
    // made under a Once, here from several threads together. Results are compared, not timed.
    let vp8: Vec<Vec<u8>> = packets("vp8.webm").1.into_iter().map(|(p, _)| p).collect();
    let vp9: Vec<Vec<u8>> = packets("vp9.mp4").1.into_iter().map(|(p, _)| p).collect();
    let (c8, c9) = (PacketConfig::parse("vp8", None).unwrap(), PacketConfig::parse(VP9, None).unwrap());
    let expected = (run_stream(&c8, &vp8), run_stream(&c9, &vp9));
    let start = std::sync::Barrier::new(8);
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| {
                    start.wait();
                    (run_stream(&c8, &vp8), run_stream(&c9, &vp9))
                })
            })
            .collect();
        for h in handles {
            assert_eq!(h.join().unwrap(), expected);
        }
    });
}
