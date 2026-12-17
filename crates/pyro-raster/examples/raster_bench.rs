//! Release benchmark suite for `pyro-raster` architectural optimizations.
//!
//! Run with:
//! `CARGO_TARGET_DIR=/Users/xban1x/pyro/target cargo run --release -p pyro-raster --example raster_bench`

use std::io::Cursor;
use std::sync::Arc;
use std::time::{Duration, Instant};

use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
use pyro_raster::PageRasters;

fn bench<F: FnMut()>(name: &str, warmup: usize, iters: usize, mut f: F) {
    for _ in 0..warmup {
        f();
    }
    let start = Instant::now();
    for _ in 0..iters {
        f();
    }
    let elapsed = start.elapsed();
    let per_iter = elapsed / (iters as u32);
    println!("{name:<46} {:>10.2} us/iter  (total {:?}, n={iters})", per_iter.as_secs_f64() * 1e6, elapsed);
}

fn make_gradient_rgb(w: u32, h: u32, seed: u8) -> image::RgbImage {
    image::RgbImage::from_fn(w, h, |x, y| {
        image::Rgb([
            ((x.wrapping_mul(3) ^ y) as u8).wrapping_add(seed),
            ((y.wrapping_mul(5) + x) as u8).wrapping_add(seed.wrapping_mul(7)),
            (((x + y).wrapping_mul(11)) as u8) ^ seed,
        ])
    })
}

fn make_gradient_rgba(w: u32, h: u32, seed: u8) -> RgbaImage {
    RgbaImage::from_fn(w, h, |x, y| {
        Rgba([
            ((x.wrapping_mul(3) ^ y) as u8).wrapping_add(seed),
            ((y.wrapping_mul(5) + x) as u8).wrapping_add(seed.wrapping_mul(7)),
            (((x + y).wrapping_mul(11)) as u8) ^ seed,
            if (x + y) % 5 == 0 { 180 } else { 255 },
        ])
    })
}

fn encode_png_rgb(w: u32, h: u32, seed: u8) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    make_gradient_rgb(w, h, seed).write_to(&mut out, ImageFormat::Png).unwrap();
    out.into_inner()
}

fn encode_png_rgba_cicp_p3(w: u32, h: u32) -> Vec<u8> {
    let mut base = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut base, w, h);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        let img = make_gradient_rgba(w, h, 3);
        writer.write_image_data(img.as_raw()).unwrap();
    }
    // Insert cICP chunk (Display P3: primaries=12, transfer=13, matrix=0, range=1) before IDAT.
    let idat = base.windows(4).position(|w| w == b"IDAT").unwrap() - 4;
    let cicp_data = [12u8, 13, 0, 1];
    let mut chunk = Vec::new();
    chunk.extend_from_slice(&(cicp_data.len() as u32).to_be_bytes());
    chunk.extend_from_slice(b"cICP");
    chunk.extend_from_slice(&cicp_data);
    // CRC32
    let mut crc = !0u32;
    for &b in b"cICP".iter().chain(&cicp_data) {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 { 0xedb8_8320 ^ (crc >> 1) } else { crc >> 1 };
        }
    }
    chunk.extend_from_slice(&(!crc).to_be_bytes());
    let mut out = base[..idat].to_vec();
    out.extend_from_slice(&chunk);
    out.extend_from_slice(&base[idat..]);
    out
}

fn encode_png_16bit_p3(w: u32, h: u32) -> Vec<u8> {
    let mut base = Vec::new();
    let icc = moxcms::ColorProfile::new_display_p3().encode().unwrap();
    let mut pixels = Vec::with_capacity((w * h * 8) as usize);
    for y in 0..h {
        for x in 0..w {
            let r = ((x * 65535) / w.max(1)) as u16;
            let g = ((y * 65535) / h.max(1)) as u16;
            let b = (((x + y) * 32767) / (w + h).max(1)) as u16;
            pixels.extend_from_slice(&r.to_be_bytes());
            pixels.extend_from_slice(&g.to_be_bytes());
            pixels.extend_from_slice(&b.to_be_bytes());
            pixels.extend_from_slice(&65535u16.to_be_bytes());
        }
    }
    {
        let mut encoder = png::Encoder::new(&mut base, w, h);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Sixteen);
        let mut writer = encoder.write_header().unwrap();
        // Write iCCP chunk.
        let mut iccp = b"Display P3\0\0".to_vec();
        iccp.extend_from_slice(&miniz_oxide::deflate::compress_to_vec_zlib(&icc, 1));
        writer.write_chunk(png::chunk::ChunkType(*b"iCCP"), &iccp).unwrap();
        writer.write_image_data(&pixels).unwrap();
    }
    base
}

fn encode_jpeg(w: u32, h: u32, seed: u8, exif_orientation: Option<u8>) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    make_gradient_rgb(w, h, seed).write_to(&mut out, ImageFormat::Jpeg).unwrap();
    let plain = out.into_inner();
    let Some(orient) = exif_orientation else {
        return plain;
    };
    let mut exif = b"Exif\0\0MM\0\x2a\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0".to_vec();
    exif.extend_from_slice(&[orient, 0, 0, 0, 0, 0, 0]);
    let mut out = plain[..2].to_vec();
    out.extend_from_slice(&[0xff, 0xe1]);
    out.extend_from_slice(&(exif.len() as u16 + 2).to_be_bytes());
    out.extend_from_slice(&exif);
    out.extend_from_slice(&plain[2..]);
    out
}

fn encode_animated_gif(w: u16, h: u16, num_frames: usize) -> Vec<u8> {
    let mut buf = Vec::new();
    {
        let mut encoder = image::codecs::gif::GifEncoder::new(&mut buf);
        encoder.set_repeat(image::codecs::gif::Repeat::Infinite).unwrap();
        for i in 0..num_frames {
            let img = RgbaImage::from_fn(w as u32, h as u32, |x, y| {
                Rgba([
                    ((x + i as u32 * 5) & 255) as u8,
                    ((y + i as u32 * 3) & 255) as u8,
                    ((i * 11) & 255) as u8,
                    255,
                ])
            });
            let frame = image::Frame::from_parts(img, 0, 0, image::Delay::from_numer_denom_ms(40, 1));
            encoder.encode_frame(frame).unwrap();
        }
    }
    buf
}

fn encode_animated_apng(w: u32, h: u32, num_frames: u32, with_p3_cicp: bool) -> Vec<u8> {
    let mut base = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut base, w, h);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_animated(num_frames, 0).unwrap();
        encoder.set_frame_delay(40, 1000).unwrap();
        let mut writer = encoder.write_header().unwrap();
        // Frame 0: full canvas
        let full = make_gradient_rgba(w, h, 0);
        writer.write_image_data(full.as_raw()).unwrap();
        // Frames 1..N: small 32x32 dirty rect subframe
        let sw = 32.min(w);
        let sh = 32.min(h);
        for i in 1..num_frames {
            writer.set_frame_dimension(sw, sh).unwrap();
            writer.set_frame_position((i * 3) % (w - sw).max(1), (i * 2) % (h - sh).max(1)).unwrap();
            writer.set_dispose_op(png::DisposeOp::None).unwrap();
            writer.set_blend_op(png::BlendOp::Over).unwrap();
            let sub = make_gradient_rgba(sw, sh, i as u8);
            writer.write_image_data(sub.as_raw()).unwrap();
        }
    }
    if !with_p3_cicp {
        return base;
    }
    let idat = base.windows(4).position(|w| w == b"IDAT").unwrap() - 4;
    let cicp_data = [12u8, 13, 0, 1];
    let mut chunk = Vec::new();
    chunk.extend_from_slice(&(cicp_data.len() as u32).to_be_bytes());
    chunk.extend_from_slice(b"cICP");
    chunk.extend_from_slice(&cicp_data);
    let mut crc = !0u32;
    for &b in b"cICP".iter().chain(&cicp_data) {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 { 0xedb8_8320 ^ (crc >> 1) } else { crc >> 1 };
        }
    }
    chunk.extend_from_slice(&(!crc).to_be_bytes());
    let mut out = base[..idat].to_vec();
    out.extend_from_slice(&chunk);
    out.extend_from_slice(&base[idat..]);
    out
}

fn encode_webp_lossy_via_cwebp(w: u32, h: u32) -> Option<Vec<u8>> {
    let png_bytes = encode_png_rgb(w, h, 42);
    let tmp_in = std::env::temp_dir().join("pyro_raster_bench_in.png");
    let tmp_out = std::env::temp_dir().join("pyro_raster_bench_out.webp");
    std::fs::write(&tmp_in, &png_bytes).ok()?;
    let ok = std::process::Command::new("cwebp")
        .args(["-quiet", "-q", "80"])
        .arg(&tmp_in)
        .arg("-o")
        .arg(&tmp_out)
        .status()
        .ok()?
        .success();
    let _ = std::fs::remove_file(&tmp_in);
    if !ok {
        return None;
    }
    let data = std::fs::read(&tmp_out).ok();
    let _ = std::fs::remove_file(&tmp_out);
    data
}

fn encode_webp_lossless(w: u32, h: u32) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    make_gradient_rgba(w, h, 7).write_to(&mut out, ImageFormat::WebP).unwrap();
    out.into_inner()
}

fn encode_animated_avif_via_ffmpeg(w: u32, h: u32, frames: u32) -> Option<Vec<u8>> {
    let tmp_out = std::env::temp_dir().join("pyro_raster_bench_anim.avif");
    let dur = format!("{:.3}", frames as f64 / 30.0);
    let size = format!("{w}x{h}");
    let ok = std::process::Command::new("ffmpeg")
        .args([
            "-y",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            &format!("testsrc=duration={dur}:size={size}:rate=30"),
            "-c:v",
            "libsvtav1",
            "-pix_fmt",
            "yuv420p",
            "-f",
            "avif",
        ])
        .arg(&tmp_out)
        .status()
        .ok()?
        .success();
    if !ok {
        return None;
    }
    let data = std::fs::read(&tmp_out).ok();
    let _ = std::fs::remove_file(&tmp_out);
    data
}

fn main() {
    println!("=== pyro-raster release benchmark ===\n");

    // 1. Animated image decode (frame 0 initial paint + memory)
    let anim_gif = encode_animated_gif(256, 256, 80);
    let anim_apng_srgb = encode_animated_apng(512, 512, 60, false);
    let anim_apng_p3 = encode_animated_apng(512, 512, 60, true);
    println!("Inputs: gif={}KB (80f 256x256), apng={}KB (60f 512x512)", anim_gif.len() / 1024, anim_apng_srgb.len() / 1024);

    bench("1a. anim_gif_decode_frame0 (80f 256x256)", 1, 5, || {
        let page = PageRasters::default();
        let r = page.decode(&anim_gif).unwrap();
        let _ = std::hint::black_box(r.blob.data()[0]);
    });
    {
        let page = PageRasters::default();
        let _r = page.decode(&anim_gif).unwrap();
        println!("    -> anim_gif peak page.used() = {} KB", page.used() / 1024);
    }

    bench("1b. anim_apng_srgb_decode_frame0 (60f 512x512)", 1, 5, || {
        let page = PageRasters::default();
        let r = page.decode(&anim_apng_srgb).unwrap();
        let _ = std::hint::black_box(r.blob.data()[0]);
    });
    bench("1c. anim_apng_p3_decode_frame0 (60f 512x512)", 1, 3, || {
        let page = PageRasters::default();
        let r = page.decode(&anim_apng_p3).unwrap();
        let _ = std::hint::black_box(r.blob.data()[0]);
    });
    bench("1d. anim_apng_p3_full_sweep (60f 512x512)", 1, 3, || {
        let page = PageRasters::default();
        let r = page.decode(&anim_apng_p3).unwrap();
        let anim = r.animation.as_ref().unwrap();
        let mut sum = 0u64;
        for i in 0..60 {
            sum += anim.frame_at(i as f64 * 40.0 + 1.0).data()[0] as u64;
        }
        std::hint::black_box(sum);
    });

    // 2. WebCodecs sequential multi-frame JXL & AVIF
    let jxl_5f_path = std::env::var("HOME").ok().map(|h| {
        format!("{h}/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/jxl-0.8.0/tests/testdata/5_frames_numbered_jxli.jxl")
    });
    if let Some(bytes) = jxl_5f_path.and_then(|p| std::fs::read(p).ok()) {
        bench("2a. webcodecs_jxl_seq_5_frames", 1, 20, || {
            for idx in 0..5u32 {
                let (_, _, _, rgba) = pyro_raster::decode_jxl_frame(&bytes, idx, 64 << 20).unwrap();
                std::hint::black_box(rgba[0]);
            }
        });
    }
    if let Some(avif_bytes) = encode_animated_avif_via_ffmpeg(256, 256, 30) {
        let track = pyro_raster::avif_track(&avif_bytes, true).unwrap().unwrap();
        let n = track.frames.len() as u32;
        println!("Input: anim_avif={}KB ({n}f 256x256)", avif_bytes.len() / 1024);
        bench("2b. webcodecs_avif_seq_30_frames", 1, 5, || {
            for idx in 0..n {
                let (_, _, _, rgba) = pyro_raster::decode_avif_frame(&avif_bytes, idx, 64 << 20).unwrap();
                std::hint::black_box(rgba[0]);
            }
        });
        bench("2c. anim_avif_decode_frame0 (30f 256x256)", 1, 5, || {
            let page = PageRasters::default();
            let r = page.decode(&avif_bytes).unwrap();
            std::hint::black_box(r.blob.data()[0]);
        });
    }

    // 3. WebP decoding (lossy VP8 + lossless VP8L)
    if let Some(webp_vp8) = encode_webp_lossy_via_cwebp(1280, 720) {
        bench("3a. webp_vp8_lossy_720p", 2, 20, || {
            let page = PageRasters::default();
            let r = page.decode(&webp_vp8).unwrap();
            std::hint::black_box(r.blob.data()[0]);
        });
    }
    let webp_vp8l = encode_webp_lossless(1024, 1024);
    bench("3b. webp_vp8l_lossless_1024x1024", 2, 10, || {
        let page = PageRasters::default();
        let r = page.decode(&webp_vp8l).unwrap();
        std::hint::black_box(r.blob.data()[0]);
    });

    // 4. Cache thrashing (>64 entries) + cache-hit re-hashing
    let small_pngs: Vec<Vec<u8>> = (0..128u8).map(|i| encode_png_rgb(48, 48, i)).collect();
    bench("4a. cache_128_images_2_passes", 1, 10, || {
        let page = PageRasters::default();
        for img in &small_pngs {
            let r = page.decode(img).unwrap();
            std::hint::black_box(r.width);
        }
        // Second pass (hits cache if cap >= 128, thrashes 100% if cap == 64)
        for img in &small_pngs {
            let r = page.decode(img).unwrap();
            std::hint::black_box(r.width);
        }
    });
    let big_png = Arc::new(encode_png_rgb(1024, 1024, 9));
    {
        let page = PageRasters::default();
        let lease = page.retain_source(big_png.clone()).unwrap();
        let _ = page.decode_lease(&lease).unwrap();
        bench("4b. cache_hit_big_png (decode(&bytes))", 10, 500, || {
            let r = page.decode(&big_png).unwrap();
            std::hint::black_box(r.blob.id());
        });
        bench("4c. cache_hit_big_png (decode_lease)", 10, 5000, || {
            let r = page.decode_lease(&lease).unwrap();
            std::hint::black_box(r.blob.id());
        });
    }

    // 5. PNG direct decode + cICP static transform + 16-bit ICC
    let png_rgb_1080p = encode_png_rgb(1920, 1080, 1);
    let png_p3_cicp = encode_png_rgba_cicp_p3(1024, 1024);
    let png_16_p3 = encode_png_16bit_p3(512, 512);
    bench("5a. png_rgb8_1080p_decode", 2, 15, || {
        let page = PageRasters::default();
        let r = page.decode(&png_rgb_1080p).unwrap();
        std::hint::black_box(r.blob.data()[0]);
    });
    bench("5b. png_rgba8_cicp_p3_1024x1024", 2, 15, || {
        let page = PageRasters::default();
        let r = page.decode(&png_p3_cicp).unwrap();
        std::hint::black_box(r.blob.data()[0]);
    });
    bench("5c. png_16bit_icc_p3_512x512", 2, 15, || {
        let page = PageRasters::default();
        let r = page.decode(&png_16_p3).unwrap();
        std::hint::black_box(r.blob.data()[0]);
    });

    // 6. Hot-path bundle: JPEG decode (plain + EXIF-6), SVG display-p3 scan, ICC apply
    let jpeg_1080p = encode_jpeg(1920, 1080, 5, None);
    let jpeg_rot90 = encode_jpeg(1920, 1080, 5, Some(6));
    bench("6a. jpeg_1080p_plain_decode", 2, 20, || {
        let page = PageRasters::default();
        let r = page.decode(&jpeg_1080p).unwrap();
        std::hint::black_box(r.blob.data()[0]);
    });
    bench("6b. jpeg_1080p_exif6_rotate90", 2, 20, || {
        let page = PageRasters::default();
        let r = page.decode(&jpeg_rot90).unwrap();
        std::hint::black_box(r.blob.data()[0]);
    });

    // 500 KB SVG without display-p3 (99.9% common case)
    let mut big_svg = String::with_capacity(512 * 1024);
    big_svg.push_str("<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 1000 1000\">");
    for i in 0..8000 {
        big_svg.push_str(&format!("<rect x=\"{}\" y=\"{}\" width=\"10\" height=\"10\" fill=\"#336699\"/>", i % 1000, i / 1000));
    }
    big_svg.push_str("</svg>");
    let big_svg_bytes = big_svg.into_bytes();
    bench("6c. rewrite_svg_display_p3_miss_500KB", 10, 500, || {
        let res = pyro_raster::rewrite_svg_display_p3(&big_svg_bytes, true);
        std::hint::black_box(res);
    });

    // ICC in-place transform on 1024x1024 RGBA
    let p3_icc = moxcms::ColorProfile::new_display_p3().encode().unwrap();
    let mut rgba_1m = vec![128u8; 1024 * 1024 * 4];
    bench("6d. icc_to_srgb_1024x1024", 2, 30, || {
        pyro_raster::apply_icc_to_srgb(&p3_icc, &mut rgba_1m);
        std::hint::black_box(rgba_1m[0]);
    });

    // Suppress unused warning on Duration / DynamicImage
    let _ = (Duration::ZERO, DynamicImage::new_rgba8(1, 1));
}
