//! What the packet fuzz targets share.
use pyro_media::video::{PacketConfig, PacketDecoder, PacketPixels};

/// The most packets one input may carry, and the most bytes of one packet (the decoder's own limit is 16 MiB; the packets
/// of an 8192-wide frame are larger than a u16 length could say, which an earlier version of this target could not reach).
const MAX_PACKETS: usize = 64;
const MAX_PACKET: usize = 4 << 20;

/// Splits `data` into packets: a u32 little-endian length, then that many bytes (what is left, if less), repeated.
fn split(mut data: &[u8]) -> Vec<&[u8]> {
    let mut packets = Vec::new();
    while packets.len() < MAX_PACKETS {
        let Some((len, rest)) = data.split_first_chunk::<4>() else { break };
        let len = (u32::from_le_bytes(*len) as usize).min(MAX_PACKET).min(rest.len());
        let (packet, rest) = rest.split_at(len);
        packets.push(packet);
        data = rest;
    }
    packets
}

fn hash(bytes: &[u8], mut h: u64) -> u64 {
    for &b in bytes {
        h = (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3);
    }
    h
}

/// Decodes the packets in order the way WebCodecs' `VideoDecoder` does (a decoder that failed is replaced), and says what
/// came out: a hash of every picture, `u64::MAX` for every packet that failed.
fn decode_all(config: &PacketConfig, packets: &[&[u8]]) -> Vec<u64> {
    let mut out = Vec::new();
    let mut decoder: PacketDecoder = config.decoder().expect("decoder");
    for (tag, packet) in packets.iter().enumerate() {
        let _ = config.is_key(packet);
        match decoder.decode(packet, tag as u64) {
            Ok(frames) => {
                for f in frames {
                    let bytes = match &f.pixels {
                        PacketPixels::Rgba(b) | PacketPixels::I420LimitedBt709(b) => b,
                    };
                    out.push(hash(bytes, hash(&[f.width as u8, (f.width >> 8) as u8, f.height as u8, (f.height >> 8) as u8], 0xcbf2_9ce4_8422_2325)));
                }
            }
            Err(_) => {
                out.push(u64::MAX);
                decoder = config.decoder().expect("decoder");
            }
        }
    }
    if let Ok(frames) = decoder.flush() {
        out.extend(frames.iter().map(|f| u64::from(f.width)));
    }
    out
}

/// Fills and frees blocks of many sizes, so that the next allocations are served from memory that held something else.
/// (With AddressSanitizer: `ASAN_OPTIONS=quarantine_size_mb=0:max_malloc_fill_size=0` lets freed memory be reused, and keeps
/// the allocator from filling new blocks itself, which would hide a read of memory nobody wrote.)
fn scribble(seed: u8) {
    let blocks: Vec<Vec<u8>> = (0..48).map(|i| vec![seed ^ (i as u8).wrapping_mul(37) ^ 0xa5; 1 << (6 + i % 17)]).collect();
    drop(blocks);
}

/// Decodes the packets twice, with other allocations made in between, and demands the same pictures: a decoder's output
/// may depend on nothing but the stream. Errors are expected and ignored; a panic, a sanitizer report or a difference is
/// the finding.
pub fn run_packets(codec: &str, data: &[u8]) {
    let Some(config) = PacketConfig::parse(codec, None) else { panic!("{codec} is not supported by this build") };
    let packets = split(data);
    let first = decode_all(&config, &packets);
    scribble(data.len() as u8);
    let second = decode_all(&config, &packets);
    assert_eq!(first, second, "the same packets decoded to different pictures ({} packets)", packets.len());
}
