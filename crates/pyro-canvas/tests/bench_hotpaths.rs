use std::hint::black_box;
use std::time::Instant;

use pyro_canvas::image_decoder::{decode as decode_frame, ImageType};
use pyro_canvas::kurbo::{Affine, BezPath, Circle, Rect, Shape, Stroke, Vec2};
use pyro_canvas::text::{self, TextStyle};
use pyro_canvas::{unpremultiply, Bitmap, ClipPath, Color, Composite, DrawState, Paint, Pixmap, Shadow, Surface};
use pyro_raster::PageRasters;

fn base_state<'a>(clip: &'a [ClipPath]) -> DrawState<'a> {
    DrawState {
        transform: Affine::IDENTITY,
        alpha: 1.0,
        composite: Composite::SourceOver,
        clip,
        shadow: None,
        smoothing: true,
        filter: None,
    }
}

fn rect_path(x: f64, y: f64, w: f64, h: f64) -> BezPath {
    Rect::new(x, y, x + w, y + h).to_path(0.1)
}

fn time_ms(name: &str, iters: usize, mut f: impl FnMut()) {
    // Warmup
    f();
    let t0 = Instant::now();
    for _ in 0..iters {
        f();
    }
    let elapsed = t0.elapsed().as_secs_f64() * 1000.0;
    println!("BENCH {:<44} {:>9.3} ms  ({:.3} ms/iter, {} iters)", name, elapsed, elapsed / iters as f64, iters);
}

fn make_animated_gif(w: u16, h: u16, num_frames: usize) -> Vec<u8> {
    use image::codecs::gif::GifEncoder;
    use image::{Delay, Frame, Rgba, RgbaImage};
    let mut out = Vec::new();
    {
        let mut enc = GifEncoder::new(&mut out);
        for i in 0..num_frames {
            let mut img = RgbaImage::from_pixel(u32::from(w), u32::from(h), Rgba([10, 20, 30, 255]));
            let x0 = ((i * 7) % (w as usize - 16)) as u32;
            let y0 = ((i * 5) % (h as usize - 16)) as u32;
            let r = ((i * 19) % 255) as u8;
            let g = ((i * 37) % 255) as u8;
            for y in y0..y0 + 16 {
                for x in x0..x0 + 16 {
                    img.put_pixel(x, y, Rgba([r, g, 200, 255]));
                }
            }
            let frame = Frame::from_parts(img, 0, 0, Delay::from_numer_denom_ms(20, 1));
            enc.encode_frame(frame).unwrap();
        }
    }
    out
}

#[test]
#[ignore]
fn bench_all_hotpaths() {
    println!("=== pyro-canvas hotpath benchmarks (--release) ===");

    // 1a. Blended draws (Lighter / Multiply / Screen / DestinationOut) after clear_rect
    {
        let mut s = Surface::new(1024, 1024);
        let paths: Vec<BezPath> = (0..500)
            .map(|i| {
                let x = ((i * 37) % 900) as f64;
                let y = ((i * 53) % 900) as f64;
                rect_path(x, y, 64.0, 64.0)
            })
            .collect();
        let ops = [Composite::Lighter, Composite::Multiply, Composite::Screen, Composite::DestinationOut];
        let bg = Paint::Color(Color::from_rgba8(40, 60, 120, 255));
        let fg = Paint::Color(Color::from_rgba8(200, 120, 60, 180));
        let whole = Rect::new(0.0, 0.0, 1024.0, 1024.0);
        time_ms("1a_blended_500_draws_1024", 5, || {
            s.clear_rect(whole, Affine::IDENTITY, &[]);
            s.fill(&rect_path(0.0, 0.0, 1024.0, 1024.0), false, &bg, &base_state(&[]));
            let mut st = base_state(&[]);
            for (i, p) in paths.iter().enumerate() {
                st.composite = ops[i % ops.len()];
                s.fill(p, false, &fg, &st);
            }
            black_box(s.snapshot());
        });
    }

    // 1b. Pure SourceOver cleared frame (clear_rect + 500 draws)
    {
        let mut s = Surface::new(1024, 1024);
        let paths: Vec<BezPath> = (0..500)
            .map(|i| {
                let x = ((i * 37) % 900) as f64;
                let y = ((i * 53) % 900) as f64;
                rect_path(x, y, 48.0, 48.0)
            })
            .collect();
        let fg = Paint::Color(Color::from_rgba8(200, 80, 40, 200));
        let whole = Rect::new(0.0, 0.0, 1024.0, 1024.0);
        time_ms("1b_cleared_sourceover_500_1024", 20, || {
            s.clear_rect(whole, Affine::IDENTITY, &[]);
            let st = base_state(&[]);
            for p in &paths {
                s.fill(p, false, &fg, &st);
            }
            black_box(s.snapshot());
        });
    }

    // 2a. Incremental small draws interleaved with get_image_data
    {
        let mut s = Surface::new(1024, 1024);
        let bg = Paint::Color(Color::from_rgba8(10, 20, 30, 255));
        s.fill(&rect_path(0.0, 0.0, 1024.0, 1024.0), false, &bg, &base_state(&[]));
        let _ = s.snapshot();
        let fg = Paint::Color(Color::from_rgba8(255, 100, 50, 255));
        time_ms("2a_incremental_fill_getimagedata_200", 5, || {
            let st = base_state(&[]);
            for i in 0..200 {
                let x = ((i * 29) % 1000) as f64;
                let y = ((i * 43) % 1000) as f64;
                s.fill(&rect_path(x, y, 10.0, 10.0), false, &fg, &st);
                black_box(s.get_image_data(x as i64 + 2, y as i64 + 2, 1, 1));
            }
        });
    }

    // 2b. Sprite draw_image blits (2000 x 64x64 on 1280x720)
    {
        let mut s = Surface::new(1280, 720);
        let mut sprite_pix = Pixmap::new(64, 64);
        for px in sprite_pix.data_as_u8_slice_mut().chunks_exact_mut(4) {
            px.copy_from_slice(&[180, 90, 45, 220]);
        }
        let sprite = Bitmap::new(sprite_pix).unwrap();
        let src = Rect::new(0.0, 0.0, 64.0, 64.0);
        let whole = Rect::new(0.0, 0.0, 1280.0, 720.0);
        time_ms("2b_draw_image_2000_sprites_1280x720", 10, || {
            s.clear_rect(whole, Affine::IDENTITY, &[]);
            let st = base_state(&[]);
            for i in 0..2000 {
                let x = ((i * 31) % 1200) as f64;
                let y = ((i * 47) % 640) as f64;
                s.draw_image(&sprite, src, Rect::new(x, y, x + 64.0, y + 64.0), &st);
            }
            black_box(s.snapshot());
        });
    }

    // 2c. Persistent clip path across 2000 draws
    {
        let mut s = Surface::new(1024, 1024);
        let clip_path = Circle::new((512.0, 512.0), 400.0).to_path(0.1);
        let clip = [ClipPath { path: clip_path, evenodd: false }];
        let paths: Vec<BezPath> = (0..2000)
            .map(|i| {
                let x = ((i * 23) % 950) as f64;
                let y = ((i * 41) % 950) as f64;
                rect_path(x, y, 20.0, 20.0)
            })
            .collect();
        let fg = Paint::Color(Color::from_rgba8(60, 180, 240, 200));
        let whole = Rect::new(0.0, 0.0, 1024.0, 1024.0);
        time_ms("2c_clipped_2000_draws_1024", 5, || {
            s.clear_rect(whole, Affine::IDENTITY, &[]);
            let st = base_state(&clip);
            for p in &paths {
                s.fill(p, false, &fg, &st);
            }
            black_box(s.snapshot());
        });
    }

    // 3. Shadows at blur = 0, 16, 48, 80
    for (label, blur) in [
        ("3a_shadow_blur0_40draws_1024", 0.0),
        ("3b_shadow_blur16_40draws_1024", 16.0),
        ("3c_shadow_blur48_20draws_1024", 48.0),
        ("3d_shadow_blur80_20draws_1024", 80.0),
    ] {
        let count = if blur >= 48.0 { 20 } else { 40 };
        let mut s = Surface::new(1024, 1024);
        let fg = Paint::Color(Color::from_rgba8(220, 80, 60, 255));
        let whole = Rect::new(0.0, 0.0, 1024.0, 1024.0);
        let mut st = base_state(&[]);
        st.shadow = Some(Shadow {
            color: Color::from_rgba8(0, 0, 0, 160),
            blur,
            offset: Vec2::new(8.0, 8.0),
        });
        time_ms(label, 3, || {
            s.clear_rect(whole, Affine::IDENTITY, &[]);
            for i in 0..count {
                let x = 80.0 + ((i * 71) % 700) as f64;
                let y = 80.0 + ((i * 59) % 700) as f64;
                s.fill(&rect_path(x, y, 120.0, 80.0), false, &fg, &st);
            }
            black_box(s.snapshot());
        });
    }

    // 4. Animated GIF sequential decode (100 frames, 128x128)
    {
        let gif = make_animated_gif(128, 128, 100);
        let page = PageRasters::default();
        time_ms("4_animated_gif_100frames_128x128", 3, || {
            for idx in 0..100u32 {
                let f = decode_frame(ImageType::Gif, &gif, true, idx, None, true, &page).unwrap().unwrap();
                black_box(f.data[0]);
            }
        });
    }

    // 5a. Text layout cycling over 200 distinct labels (cache thrash)
    {
        let style = TextStyle {
            family: "sans-serif",
            size: 16.0,
            weight: 400.0,
            stretch: 1.0,
            italic: false,
            letter_spacing: 0.0,
            word_spacing: 0.0,
            lang: None,
            variant_caps: "normal",
            kerning: true,
            rtl: None,
        };
        let labels: Vec<String> = (0..200).map(|i| format!("Series Label #{i:03}")).collect();
        time_ms("5a_text_layout_200_labels_x3", 5, || {
            for _ in 0..3 {
                for l in &labels {
                    black_box(text::layout(l, &style));
                }
            }
        });
    }

    // 5b. Text layout unique dynamic numeric strings (1000)
    {
        let style = TextStyle {
            family: "sans-serif",
            size: 14.0,
            weight: 400.0,
            stretch: 1.0,
            italic: false,
            letter_spacing: 0.0,
            word_spacing: 0.0,
            lang: None,
            variant_caps: "normal",
            kerning: true,
            rtl: None,
        };
        let mut counter = 0u64;
        time_ms("5b_text_layout_1000_dynamic_nums", 3, || {
            for _ in 0..1000 {
                counter += 1;
                let s = format!("{:.2}", counter as f64 * 0.13);
                black_box(text::layout(&s, &style));
            }
        });
    }

    // 6a. Polyline strokes (5000 rect strokes) + curved strokes (500 circles)
    {
        let mut s = Surface::new(512, 512);
        let fg = Paint::Color(Color::from_rgba8(30, 140, 220, 255));
        let stroke = Stroke::new(2.0);
        let rects: Vec<BezPath> = (0..5000)
            .map(|i| rect_path(((i * 17) % 450) as f64, ((i * 29) % 450) as f64, 40.0, 30.0))
            .collect();
        let whole = Rect::new(0.0, 0.0, 512.0, 512.0);
        time_ms("6a_polyline_strokes_5000_512", 5, || {
            s.clear_rect(whole, Affine::IDENTITY, &[]);
            let st = base_state(&[]);
            for p in &rects {
                s.stroke(p, &stroke, &fg, &st);
            }
            black_box(s.snapshot());
        });

        let circles: Vec<BezPath> = (0..500)
            .map(|i| Circle::new((50.0 + ((i * 19) % 400) as f64, 50.0 + ((i * 31) % 400) as f64), 24.0).to_path(0.1))
            .collect();
        time_ms("6b_curved_strokes_500_512", 5, || {
            s.clear_rect(whole, Affine::IDENTITY, &[]);
            let st = base_state(&[]);
            for p in &circles {
                s.stroke(p, &stroke, &fg, &st);
            }
            black_box(s.snapshot());
        });
    }

    // 6c. Unfiltered begin_layer + 1000 draws + end_layer
    {
        let mut s = Surface::new(512, 512);
        let fg = Paint::Color(Color::from_rgba8(100, 200, 100, 200));
        let paths: Vec<BezPath> = (0..1000)
            .map(|i| rect_path(((i * 13) % 480) as f64, ((i * 23) % 480) as f64, 20.0, 20.0))
            .collect();
        let whole = Rect::new(0.0, 0.0, 512.0, 512.0);
        time_ms("6c_unfiltered_layer_1000_draws_512", 10, || {
            s.clear_rect(whole, Affine::IDENTITY, &[]);
            s.begin_layer();
            let st = base_state(&[]);
            for p in &paths {
                s.fill(p, false, &fg, &st);
            }
            s.end_layer(&st, None);
            black_box(s.snapshot());
        });
    }

    // 6d. Large 1920x1080 complex scene rasterization
    {
        let mut s = Surface::new(1920, 1080);
        let shapes: Vec<BezPath> = (0..300)
            .map(|i| Circle::new((100.0 + ((i * 97) % 1720) as f64, 100.0 + ((i * 61) % 880) as f64), 80.0).to_path(0.1))
            .collect();
        let whole = Rect::new(0.0, 0.0, 1920.0, 1080.0);
        let colors = [
            Paint::Color(Color::from_rgba8(220, 60, 60, 140)),
            Paint::Color(Color::from_rgba8(60, 200, 80, 140)),
            Paint::Color(Color::from_rgba8(60, 100, 220, 140)),
        ];
        time_ms("6d_large_1080p_300_circles", 10, || {
            s.clear_rect(whole, Affine::IDENTITY, &[]);
            let st = base_state(&[]);
            for (i, p) in shapes.iter().enumerate() {
                s.fill(p, false, &colors[i % 3], &st);
            }
            black_box(s.snapshot());
        });
    }

    // 6e. unpremultiply 1920x1080 translucent buffer
    {
        let orig: Vec<u8> = (0..(1920 * 1080 * 4)).map(|i| ((i * 37 + 13) % 256) as u8).collect();
        let mut buf = orig.clone();
        time_ms("6e_unpremultiply_1080p", 20, || {
            buf.copy_from_slice(&orig);
            unpremultiply(&mut buf);
            black_box(buf[0]);
        });
    }
}
