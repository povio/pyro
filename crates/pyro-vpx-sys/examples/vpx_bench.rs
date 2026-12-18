//! Encode and decode throughput of the libvpx this crate builds, on synthetic moving 4:2:0 8-bit video.
//!
//! `cargo run --release -p pyro-vpx-sys --example vpx_bench [frames] [runs]`
//!
//! For each of VP8 and VP9 at 720p and 1080p: encodes `frames` pictures through `enc.c` (the settings pyro-media's
//! WebCodecs `VideoEncoder` uses: VBR at its default bitrate of 3 bits a pixel a second, 30 fps), decodes the packets
//! on one thread (as pyro-media's decoder does), and prints the best of `runs` for each, the stream size and the luma
//! PSNR of the decoded pictures against the source (the quality check for encoder setting changes).
use std::os::raw::c_int;
use std::ptr;
use std::time::{Duration, Instant};

use pyro_vpx_sys as sys;

struct Clip {
    width: usize,
    height: usize,
    /// Packed I420 pictures.
    frames: Vec<Vec<u8>>,
}

/// Deterministic content with texture, global motion and a few moving objects, so motion search and the entropy coder
/// both have work to do.
fn clip(width: usize, height: usize, count: usize) -> Clip {
    let (cw, ch) = (width.div_ceil(2), height.div_ceil(2));
    let mut noise = vec![0u8; (width + 256) * (height + 256)];
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    for n in noise.iter_mut() {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        *n = (seed >> 56) as u8;
    }
    let nw = width + 256;
    let frames = (0..count)
        .map(|t| {
            let mut f = vec![0u8; width * height + 2 * cw * ch];
            let (y, uv) = f.split_at_mut(width * height);
            let (u, v) = uv.split_at_mut(cw * ch);
            // Pan of 3 pixels right and 1 down a frame over a textured gradient.
            let (px, py) = ((t * 3) % 256, t % 256);
            for row in 0..height {
                for col in 0..width {
                    let tex = noise[(row + py) * nw + col + px] as usize;
                    let grad = (col + px + row + py) * 255 / (width + height + 512);
                    y[row * width + col] = ((grad * 3 + tex) / 4) as u8;
                }
            }
            // Moving boxes with their own texture.
            for b in 0..6usize {
                let bw = width / 8 + b * 16;
                let bh = height / 8 + b * 8;
                let bx = (b * width / 6 + t * (2 + b * 3)) % (width - bw);
                let by = (b * height / 7 + t * (1 + b)) % (height - bh);
                for row in by..by + bh {
                    for col in bx..bx + bw {
                        let tex = noise[(row - by) * nw + (col - bx) + b * 31] as usize;
                        y[row * width + col] = ((40 + b * 35 + tex / 4) & 0xff) as u8;
                    }
                }
            }
            for row in 0..ch {
                for col in 0..cw {
                    u[row * cw + col] = (96 + ((col + t) * 64 / cw) as u8) ^ ((row * 3 / ch) as u8);
                    v[row * cw + col] = 160 - ((row + 2 * t) % ch * 64 / ch) as u8;
                }
            }
            f
        })
        .collect();
    Clip { width, height, frames }
}

struct Encoded {
    packets: Vec<Vec<u8>>,
    elapsed: Duration,
}

fn encode(clip: &Clip, vp9: bool) -> Encoded {
    let (w, h) = (clip.width, clip.height);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let bitrate_kbps = ((w * h * 3).clamp(64_000, 50_000_000) / 1000) as u32;
    // SAFETY: scalar arguments; null on failure.
    let enc = unsafe { sys::pyro_vpx_enc_open(c_int::from(vp9), 0, 8, 0, w as u32, h as u32, bitrate_kbps, 0, 0) };
    assert!(!enc.is_null(), "encoder open failed");
    let mut packets = Vec::with_capacity(clip.frames.len());
    let start = Instant::now();
    for (n, frame) in clip.frames.iter().enumerate() {
        let y = frame.as_ptr();
        // SAFETY: inside `frame`, whose size is that of a packed I420 picture of w x h.
        let (u, v) = unsafe { (y.add(w * h), y.add(w * h + cw * ch)) };
        let (mut out, mut len, mut key, mut tl) = (ptr::null(), 0usize, 0, 0u8);
        // SAFETY: valid encoder and planes; the outputs are written before return.
        let rc = unsafe {
            sys::pyro_vpx_enc_encode(
                enc,
                y,
                u,
                v,
                w as c_int,
                cw as c_int,
                n as i64 * 33_333,
                33_333,
                0,
                -1,
                &mut out,
                &mut len,
                &mut key,
                &mut tl,
            )
        };
        assert_eq!(rc, 0, "encode failed at frame {n}");
        // SAFETY: `len` bytes owned by the encoder until the next call.
        packets.push(unsafe { std::slice::from_raw_parts(out, len) }.to_vec());
    }
    let elapsed = start.elapsed();
    // SAFETY: opened above, closed once.
    unsafe { sys::pyro_vpx_enc_close(enc) };
    Encoded { packets, elapsed }
}

/// Decodes the packets on one thread; with `clip`, returns the mean luma PSNR too.
fn decode(packets: &[Vec<u8>], vp9: bool, clip: Option<&Clip>) -> (Duration, f64) {
    let mut ctx = sys::vpx_codec_ctx_t::zeroed();
    let cfg = sys::vpx_codec_dec_cfg_t { threads: 1, w: 0, h: 0 };
    // SAFETY: a zeroed context of ours; static interface tables.
    let rc = unsafe {
        let iface = if vp9 { sys::vpx_codec_vp9_dx() } else { sys::vpx_codec_vp8_dx() };
        sys::vpx_codec_dec_init_ver(&mut ctx, iface, &cfg, 0, sys::VPX_DECODER_ABI_VERSION)
    };
    assert_eq!(rc, sys::VPX_CODEC_OK);
    let mut psnr_sum = 0.0;
    let mut decode_time = Duration::ZERO;
    for (n, packet) in packets.iter().enumerate() {
        let start = Instant::now();
        // SAFETY: `packet` is readable for its length; libvpx keeps no pointer to it.
        let rc = unsafe { sys::vpx_codec_decode(&mut ctx, packet.as_ptr(), packet.len() as u32, ptr::null_mut(), 0) };
        assert_eq!(rc, sys::VPX_CODEC_OK, "decode failed at frame {n}");
        let mut iter: sys::vpx_codec_iter_t = ptr::null();
        // SAFETY: as above; the picture lives until the next decode call.
        let img = unsafe { sys::vpx_codec_get_frame(&mut ctx, &mut iter).as_ref() }.expect("no picture");
        decode_time += start.elapsed();
        if let Some(clip) = clip {
            let (w, h) = (clip.width, clip.height);
            assert_eq!((img.d_w as usize, img.d_h as usize), (w, h));
            let src = &clip.frames[n][..w * h];
            let mut sse = 0u64;
            for row in 0..h {
                // SAFETY: row `row` of the luma plane libvpx returned (`d_h` rows of `stride` bytes, `d_w` wide).
                let line = unsafe { std::slice::from_raw_parts(img.planes[0].offset(row as isize * img.stride[0] as isize), w) };
                for (a, b) in line.iter().zip(&src[row * w..(row + 1) * w]) {
                    let d = i64::from(*a) - i64::from(*b);
                    sse += (d * d) as u64;
                }
            }
            let mse = sse as f64 / (w * h) as f64;
            psnr_sum += if mse == 0.0 { 99.0 } else { 10.0 * (255.0 * 255.0 / mse).log10() };
        }
    }
    // SAFETY: initialised above.
    unsafe { sys::vpx_codec_destroy(&mut ctx) };
    (decode_time, psnr_sum / packets.len() as f64)
}

fn main() {
    let mut args = std::env::args().skip(1);
    let frames: usize = args.next().map_or(90, |a| a.parse().expect("frames"));
    let runs: usize = args.next().map_or(3, |a| a.parse().expect("runs"));
    assert!(sys::abi_matches());
    println!("{frames} frames, best of {runs} runs");
    println!("{:<12} {:>10} {:>10} {:>10} {:>10} {:>8}", "case", "enc fps", "dec fps", "enc ms/f", "dec ms/f", "PSNR-Y");
    for (w, h) in [(1280, 720), (1920, 1080)] {
        let clip = clip(w, h, frames);
        for vp9 in [false, true] {
            let mut best_enc = Duration::MAX;
            let mut packets = Vec::new();
            for _ in 0..runs {
                let e = encode(&clip, vp9);
                best_enc = best_enc.min(e.elapsed);
                packets = e.packets;
            }
            let (_, psnr) = decode(&packets, vp9, Some(&clip));
            let best_dec = (0..runs).map(|_| decode(&packets, vp9, None).0).min().unwrap();
            let bytes: usize = packets.iter().map(Vec::len).sum();
            let n = frames as f64;
            println!(
                "{:<12} {:>10.1} {:>10.1} {:>10.2} {:>10.2} {:>8.2}  ({} kbit/s)",
                format!("{}{}p", if vp9 { "VP9 " } else { "VP8 " }, h),
                n / best_enc.as_secs_f64(),
                n / best_dec.as_secs_f64(),
                best_enc.as_secs_f64() * 1000.0 / n,
                best_dec.as_secs_f64() * 1000.0 / n,
                psnr,
                bytes * 8 * 30 / frames / 1000,
            );
        }
    }
}
