//! Standalone benchmark harness for `pyro-vpx-sys` (VP8/VP9 encode + decode).
//!
//! Run with:
//!   CARGO_TARGET_DIR=/Users/xban1x/pyro/target cargo run --release -p pyro-vpx-sys --example bench_vpx
//!
//! Saves/reuses deterministic compressed bitstreams under `/tmp/pyro_vpx_bench_*.ivf` so Before and After
//! decode measurements use identical input bitstreams.
use std::env;
use std::fs;
use std::path::PathBuf;
use std::ptr;
use std::time::Instant;

use pyro_vpx_sys as sys;

fn make_motion_frame_8bit(w: usize, h: usize, frame_idx: usize) -> Vec<u8> {
    let cw = w.div_ceil(2);
    let ch = h.div_ceil(2);
    let y_len = w * h;
    let uv_len = cw * ch;
    let mut buf = vec![0u8; y_len + 2 * uv_len];
    let (y, uv) = buf.split_at_mut(y_len);
    let (u, v) = uv.split_at_mut(uv_len);
    let dx = (frame_idx * 7) & 0xff;
    let dy = (frame_idx * 5) & 0xff;
    for row in 0..h {
        let base = row * w;
        let ry = row.wrapping_add(dy);
        for col in 0..w {
            let rx = col.wrapping_add(dx);
            // Rich spatial texture (high-frequency + gradients) so codec does realistic work.
            let val = ((rx ^ ry) & 0x3f) + ((rx * 3 + ry * 5) & 0x7f) + 16;
            y[base + col] = (val.min(235)) as u8;
        }
    }
    for row in 0..ch {
        let base = row * cw;
        for col in 0..cw {
            u[base + col] = (64 + ((col + frame_idx * 2) & 0x7f)) as u8;
            v[base + col] = (64 + ((row + frame_idx * 3) & 0x7f)) as u8;
        }
    }
    buf
}

fn make_screen_frame_8bit(w: usize, h: usize, frame_idx: usize, base_frame: &[u8]) -> Vec<u8> {
    let mut buf = base_frame.to_vec();
    // Modify only a 256x128 moving UI region (~2% of 1080p) to model browser/screen recording.
    let bx = (frame_idx * 24) % (w.saturating_sub(256).max(1));
    let by = (frame_idx * 16) % (h.saturating_sub(128).max(1));
    for row in by..(by + 128).min(h) {
        let rbase = row * w;
        for col in bx..(bx + 256).min(w) {
            buf[rbase + col] = ((col + row + frame_idx * 13) & 0xbf) as u8 + 32;
        }
    }
    buf
}

fn make_motion_frame_10bit(w: usize, h: usize, frame_idx: usize) -> Vec<u8> {
    let cw = w.div_ceil(2);
    let ch = h.div_ceil(2);
    let y_samples = w * h;
    let uv_samples = cw * ch;
    let mut buf = vec![0u8; (y_samples + 2 * uv_samples) * 2];
    let dx = frame_idx * 7;
    let dy = frame_idx * 5;
    for row in 0..h {
        let base = row * w;
        for col in 0..w {
            let v: u16 = (64 + (((col + dx) ^ (row + dy)) & 0x1ff) + (((col + row) & 0xff))) as u16;
            let clamped = v.min(940);
            let idx = (base + col) * 2;
            buf[idx..idx + 2].copy_from_slice(&clamped.to_le_bytes());
        }
    }
    let uv_off = y_samples * 2;
    for i in 0..(2 * uv_samples) {
        let val: u16 = 512;
        let idx = uv_off + i * 2;
        buf[idx..idx + 2].copy_from_slice(&val.to_le_bytes());
    }
    buf
}

fn read_ivf_packets(data: &[u8]) -> Vec<Vec<u8>> {
    assert!(data.starts_with(b"DKIF"), "not an IVF file");
    let mut at = usize::from(u16::from_le_bytes([data[6], data[7]]));
    let mut out = Vec::new();
    while at + 12 <= data.len() {
        let size = u32::from_le_bytes(data[at..at + 4].try_into().unwrap()) as usize;
        at += 12;
        out.push(data[at..at + size].to_vec());
        at += size;
    }
    out
}

fn write_ivf(path: &PathBuf, fourcc: &[u8; 4], w: u16, h: u16, packets: &[Vec<u8>]) {
    let mut out = Vec::new();
    out.extend_from_slice(b"DKIF");
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(fourcc);
    out.extend_from_slice(&w.to_le_bytes());
    out.extend_from_slice(&h.to_le_bytes());
    out.extend_from_slice(&30u32.to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(&(packets.len() as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    for (i, pkt) in packets.iter().enumerate() {
        out.extend_from_slice(&(pkt.len() as u32).to_le_bytes());
        out.extend_from_slice(&(i as u64).to_le_bytes());
        out.extend_from_slice(pkt);
    }
    fs::write(path, out).expect("write ivf");
}

fn bench_encode(
    label: &str,
    is_vp9: bool,
    profile: u32,
    bit_depth: u32,
    w: u32,
    h: u32,
    bitrate_kbps: u32,
    rc_mode: u32,
    frames: &[Vec<u8>],
    varying_qp: bool,
    save_ivf: Option<&PathBuf>,
) -> Vec<Vec<u8>> {
    let bpp = if bit_depth > 8 { 2usize } else { 1usize };
    let y_bytes = w as usize * h as usize * bpp;
    let cw = (w as usize).div_ceil(2);
    let ch = (h as usize).div_ceil(2);
    let uv_bytes = cw * ch * bpp;

    let enc = unsafe {
        sys::pyro_vpx_enc_open(
            i32::from(is_vp9),
            profile,
            bit_depth,
            0,
            w,
            h,
            bitrate_kbps,
            rc_mode,
            0,
        )
    };
    assert!(!enc.is_null(), "pyro_vpx_enc_open failed for {label}");

    let mut packets = Vec::with_capacity(frames.len());
    let mut total_bytes = 0usize;
    let t0 = Instant::now();
    for (i, frame) in frames.iter().enumerate() {
        let y = frame.as_ptr();
        let u = unsafe { y.add(y_bytes) };
        let v = unsafe { u.add(uv_bytes) };
        let qp = if varying_qp { (80 + (i % 8) * 16) as i32 } else { -1 };
        let mut out_ptr: *const u8 = ptr::null();
        let mut out_len: usize = 0;
        let mut out_key: i32 = 0;
        let mut out_tl: u8 = 0;
        let rc = unsafe {
            sys::pyro_vpx_enc_encode(
                enc,
                y,
                u,
                v,
                (w as usize * bpp) as i32,
                (cw * bpp) as i32,
                (i as i64) * 33_333,
                33_333,
                i32::from(i == 0),
                qp,
                &mut out_ptr,
                &mut out_len,
                &mut out_key,
                &mut out_tl,
            )
        };
        assert_eq!(rc, 0, "{label} frame {i} encode failed ({rc})");
        let pkt = unsafe { std::slice::from_raw_parts(out_ptr, out_len) }.to_vec();
        total_bytes += pkt.len();
        packets.push(pkt);
    }
    let dt = t0.elapsed();
    unsafe { sys::pyro_vpx_enc_close(enc) };

    let ms_per_frame = dt.as_secs_f64() * 1000.0 / frames.len() as f64;
    let fps = frames.len() as f64 / dt.as_secs_f64();
    let avg_kb = total_bytes as f64 / frames.len() as f64 / 1024.0;
    println!(
        "{label:<28} | {:>7.2} ms/f | {:>7.1} fps | {:>6.1} KB/f | total {:>7.1} ms",
        ms_per_frame,
        fps,
        avg_kb,
        dt.as_secs_f64() * 1000.0
    );

    if let Some(path) = save_ivf {
        if !path.exists() {
            write_ivf(path, if is_vp9 { b"VP90" } else { b"VP80" }, w as u16, h as u16, &packets);
        }
    }
    packets
}

fn bench_decode_libvpx(
    label: &str,
    is_vp9: bool,
    packets: &[Vec<u8>],
    repeats: usize,
    threads: u32,
    row_mt: bool,
) {
    let mut ctx = sys::vpx_codec_ctx_t::zeroed();
    let cfg = sys::vpx_codec_dec_cfg_t { threads, w: 0, h: 0 };
    let iface = unsafe { if is_vp9 { sys::vpx_codec_vp9_dx() } else { sys::vpx_codec_vp8_dx() } };
    let rc = unsafe { sys::vpx_codec_dec_init_ver(&mut ctx, iface, &cfg, 0, sys::VPX_DECODER_ABI_VERSION) };
    assert_eq!(rc, sys::VPX_CODEC_OK, "dec_init failed for {label}");
    if is_vp9 && row_mt {
        assert_eq!(unsafe { sys::pyro_vpx_dec_set_row_mt(&mut ctx, 1) }, sys::VPX_CODEC_OK);
        assert_eq!(unsafe { sys::pyro_vpx_dec_set_loop_filter_opt(&mut ctx, 1) }, sys::VPX_CODEC_OK);
    }

    // Warmup one pass.
    for pkt in packets {
        let rc = unsafe { sys::vpx_codec_decode(&mut ctx, pkt.as_ptr(), pkt.len() as u32, ptr::null_mut(), 0) };
        assert_eq!(rc, sys::VPX_CODEC_OK, "{label} warmup decode failed");
        let mut iter: sys::vpx_codec_iter_t = ptr::null();
        while !unsafe { sys::vpx_codec_get_frame(&mut ctx, &mut iter) }.is_null() {}
    }

    let mut decoded_frames = 0usize;
    let mut checksum: u64 = 0;
    let t0 = Instant::now();
    for _ in 0..repeats {
        for pkt in packets {
            let rc = unsafe { sys::vpx_codec_decode(&mut ctx, pkt.as_ptr(), pkt.len() as u32, ptr::null_mut(), 0) };
            assert_eq!(rc, sys::VPX_CODEC_OK, "{label} decode failed");
            let mut iter: sys::vpx_codec_iter_t = ptr::null();
            while let Some(img) = unsafe { sys::vpx_codec_get_frame(&mut ctx, &mut iter).as_ref() } {
                decoded_frames += 1;
                let y0 = unsafe { *img.planes[0] };
                checksum = checksum.wrapping_add(u64::from(y0));
            }
        }
    }
    let dt = t0.elapsed();
    unsafe { sys::vpx_codec_destroy(&mut ctx) };

    let ms_per_frame = dt.as_secs_f64() * 1000.0 / decoded_frames as f64;
    let fps = decoded_frames as f64 / dt.as_secs_f64();
    println!(
        "{label:<28} | {:>7.3} ms/f | {:>7.1} fps | {:>4} frames | sum={checksum}",
        ms_per_frame, fps, decoded_frames
    );
}

#[cfg(target_os = "macos")]
fn bench_decode_vt(label: &str, w: u32, h: u32, packets: &[Vec<u8>], repeats: usize) {
    if unsafe { sys::pyro_vt_vp9_is_supported() } == 0 {
        println!("{label:<28} | (VideoToolbox VP9 HW not supported on this machine)");
        return;
    }
    let dec = unsafe { sys::pyro_vt_vp9_open(w, h, 0, 8, 0, sys::VPX_CS_BT_709) };
    assert!(!dec.is_null(), "pyro_vt_vp9_open failed for {label}");
    let mut frame = sys::PyroVtVp9Frame {
        y_plane: ptr::null(),
        uv_plane: ptr::null(),
        y_stride: 0,
        uv_stride: 0,
        width: 0,
        height: 0,
        is_10bit: 0,
        pixel_format: 0,
    };

    // Warmup one pass.
    for pkt in packets {
        let rc = unsafe { sys::pyro_vt_vp9_decode(dec, pkt.as_ptr(), pkt.len(), &mut frame) };
        assert!(rc >= 0, "{label} warmup vt decode failed ({rc})");
    }

    let mut decoded_frames = 0usize;
    let mut checksum: u64 = 0;
    let t0 = Instant::now();
    for _ in 0..repeats {
        for pkt in packets {
            let rc = unsafe { sys::pyro_vt_vp9_decode(dec, pkt.as_ptr(), pkt.len(), &mut frame) };
            assert!(rc >= 0, "{label} vt decode failed ({rc})");
            if rc == 0 {
                decoded_frames += 1;
                let y0 = unsafe { *frame.y_plane };
                checksum = checksum.wrapping_add(u64::from(y0));
            }
        }
    }
    let dt = t0.elapsed();
    unsafe { sys::pyro_vt_vp9_close(dec) };

    let ms_per_frame = dt.as_secs_f64() * 1000.0 / decoded_frames as f64;
    let fps = decoded_frames as f64 / dt.as_secs_f64();
    println!(
        "{label:<28} | {:>7.3} ms/f | {:>7.1} fps | {:>4} frames | sum={checksum}",
        ms_per_frame, fps, decoded_frames
    );
}

fn main() {
    assert!(sys::abi_matches(), "ABI mismatch");
    let mode = env::args().nth(1).unwrap_or_else(|| "all".into());
    println!("=== pyro-vpx-sys benchmark (mode={mode}) ===");

    let tmp = PathBuf::from("/tmp");
    let ivf_vp9_1080p = tmp.join("pyro_vpx_bench_vp9_1080p.ivf");
    let ivf_vp9_4k = tmp.join("pyro_vpx_bench_vp9_4k.ivf");
    let ivf_vp8_1080p = tmp.join("pyro_vpx_bench_vp8_1080p.ivf");

    if mode == "all" || mode == "encode" {
        println!("\n--- ENCODE ---");
        let f720: Vec<_> = (0..60).map(|i| make_motion_frame_8bit(1280, 720, i)).collect();
        bench_encode("vp9_enc_720p_motion", true, 0, 8, 1280, 720, 2000, 0, &f720, false, None);

        let f1080: Vec<_> = (0..60).map(|i| make_motion_frame_8bit(1920, 1080, i)).collect();
        bench_encode("vp9_enc_1080p_motion", true, 0, 8, 1920, 1080, 4000, 0, &f1080, false, Some(&ivf_vp9_1080p));

        let base_screen = make_motion_frame_8bit(1920, 1080, 0);
        let fscreen: Vec<_> = (0..60).map(|i| make_screen_frame_8bit(1920, 1080, i, &base_screen)).collect();
        bench_encode("vp9_enc_1080p_screen", true, 0, 8, 1920, 1080, 2000, 1, &fscreen, false, None);

        bench_encode("vp9_enc_1080p_qmode", true, 0, 8, 1920, 1080, 4000, 2, &f1080[..40], true, None);

        let f1080_10: Vec<_> = (0..30).map(|i| make_motion_frame_10bit(1920, 1080, i)).collect();
        bench_encode("vp9_enc_1080p_10bit", true, 2, 10, 1920, 1080, 4000, 0, &f1080_10, false, None);

        let f4k: Vec<_> = (0..24).map(|i| make_motion_frame_8bit(3840, 2160, i)).collect();
        bench_encode("vp9_enc_4k_motion", true, 0, 8, 3840, 2160, 12000, 0, &f4k, false, Some(&ivf_vp9_4k));

        bench_encode("vp8_enc_1080p_motion", false, 0, 8, 1920, 1080, 4000, 0, &f1080, false, Some(&ivf_vp8_1080p));
    }

    if mode == "all" || mode == "decode" {
        println!("\n--- DECODE (libvpx 1t vs MT+row_mt vs VideoToolbox HW) ---");
        let svc_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../pyro-media/tests/fixtures/vpx/vp90-2-22-svc_1280x720_3.ivf");
        if svc_path.exists() {
            let pkts = read_ivf_packets(&fs::read(&svc_path).unwrap());
            bench_decode_libvpx("vp9_dec_720p_svc_1t", true, &pkts, 10, 1, false);
            let t = sys::recommended_decode_threads(1280, 720, true);
            bench_decode_libvpx(&format!("vp9_dec_720p_svc_{t}t_rmt"), true, &pkts, 10, t, true);
        }
        if ivf_vp9_1080p.exists() {
            let pkts = read_ivf_packets(&fs::read(&ivf_vp9_1080p).unwrap());
            bench_decode_libvpx("vp9_dec_1080p_1t", true, &pkts, 5, 1, false);
            let t = sys::recommended_decode_threads(1920, 1080, true);
            bench_decode_libvpx(&format!("vp9_dec_1080p_{t}t_rmt"), true, &pkts, 5, t, true);
            #[cfg(target_os = "macos")]
            bench_decode_vt("vp9_dec_1080p_vt_hw", 1920, 1080, &pkts, 5);
        }
        if ivf_vp9_4k.exists() {
            let pkts = read_ivf_packets(&fs::read(&ivf_vp9_4k).unwrap());
            bench_decode_libvpx("vp9_dec_4k_1t", true, &pkts, 5, 1, false);
            let t = sys::recommended_decode_threads(3840, 2160, true);
            bench_decode_libvpx(&format!("vp9_dec_4k_{t}t_rmt"), true, &pkts, 5, t, true);
            #[cfg(target_os = "macos")]
            bench_decode_vt("vp9_dec_4k_vt_hw", 3840, 2160, &pkts, 5);
        }
        if ivf_vp8_1080p.exists() {
            let pkts = read_ivf_packets(&fs::read(&ivf_vp8_1080p).unwrap());
            bench_decode_libvpx("vp8_dec_1080p_1t", false, &pkts, 5, 1, false);
            let t = sys::recommended_decode_threads(1920, 1080, false);
            bench_decode_libvpx(&format!("vp8_dec_1080p_{t}t"), false, &pkts, 5, t, false);
        }
    }
}
