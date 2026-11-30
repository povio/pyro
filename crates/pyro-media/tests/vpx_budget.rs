//! The process-wide decoder memory budget, in a process of its own (the budget is shared by every decoder of the process,
//! and the other tests' decoders would draw on it). The security review's amplification: 100 live VideoDecoders, each one
//! 4096x2304 4:4:4 12-bit key frame (the area at the WebCodecs cap), took a process from 57 MB to 8 GB.
#![cfg(feature = "vpx")]
use pyro_media::video::{vpx_memory_in_use, PacketConfig};

struct Bits {
    bytes: Vec<u8>,
    len: usize,
}

impl Bits {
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

/// The start of a VP9 profile 3 key frame, 12-bit 4:4:4, of `width` x `height`, then zeros: libvpx parses the header,
/// allocates for the size, and fails on the data, which is what a hostile 1 MB packet does.
fn key_444_12(width: u32, height: u32) -> Vec<u8> {
    let mut b = Bits { bytes: Vec::new(), len: 0 };
    b.push(2, 2); // frame marker
    b.push(1, 1); // profile low
    b.push(1, 1); // profile high
    b.push(0, 1); // reserved for profile 3
    b.push(0, 1); // show_existing_frame
    b.push(0, 1); // key frame
    b.push(1, 1); // shown
    b.push(0, 1); // not error resilient
    b.push(0x49, 8);
    b.push(0x83, 8);
    b.push(0x42, 8);
    b.push(1, 1); // 12-bit
    b.push(1, 3); // BT.601
    b.push(0, 1); // studio range
    b.push(0, 1); // subsampling x
    b.push(0, 1); // subsampling y
    b.push(0, 1); // reserved
    b.push(width - 1, 16);
    b.push(height - 1, 16);
    b.push(0, 1); // render size equals frame size
    let mut frame = b.bytes;
    frame.resize(1 << 20, 0);
    frame
}

#[test]
fn a_hundred_large_decoders_cannot_exhaust_the_process() {
    const LIMIT: usize = 2 << 30;
    let config = PacketConfig::parse("vp09.03.10.12.03", None).unwrap();
    let frame = key_444_12(4096, 2304);
    assert_eq!(vpx_memory_in_use(), 0);
    let mut live = Vec::new();
    let (mut reached_libvpx, mut refused_by_budget) = (0, 0);
    for n in 0..100u64 {
        let mut decoder = config.decoder().unwrap();
        // The zero payload fails in libvpx; what matters is where the packet stopped and what the process holds.
        let _ = decoder.decode(&frame, n);
        let c = decoder.counters().unwrap();
        reached_libvpx += c.packets_to_codec;
        refused_by_budget += c.refused_before_codec;
        assert!(vpx_memory_in_use() <= LIMIT, "decoder {n}: the process holds {} bytes", vpx_memory_in_use());
        live.push(decoder);
    }
    eprintln!("served {reached_libvpx}, refused {refused_by_budget}, holding {} MB", vpx_memory_in_use() >> 20);
    // The first decoders were served (a 4096x2304 4:4:4 12-bit buffer is 56 MB, plus libvpx's own about 38 MB); the rest were
    // refused before libvpx saw their packet or when its buffer request was.
    assert!(reached_libvpx >= 10, "only {reached_libvpx} decoders were served");
    assert!(refused_by_budget >= 50, "{refused_by_budget} of 100 were refused by the budget");
    assert!(vpx_memory_in_use() > LIMIT / 2, "the budget was used: {}", vpx_memory_in_use());
    drop(live);
    assert_eq!(vpx_memory_in_use(), 0, "dropping the decoders gives everything back");
    // And a new decoder is served again.
    let mut decoder = config.decoder().unwrap();
    let _ = decoder.decode(&frame, 0);
    assert_eq!(decoder.counters().unwrap().packets_to_codec, 1);
}
