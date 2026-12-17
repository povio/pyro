use super::*;

fn state(clip: &[ClipPath]) -> DrawState<'_> {
    DrawState {
        transform: Affine::IDENTITY,
        alpha: 1.0,
        composite: Composite::SourceOver,
        clip,
        shadow: None,
        smoothing: true, filter: None,
    }
}

fn rgb(r: u8, g: u8, b: u8) -> Paint {
    Paint::Color(Color::from_rgba8(r, g, b, 255))
}

fn px(s: &mut Surface, x: i64, y: i64) -> [u8; 4] {
    let d = s.get_image_data(x, y, 1, 1);
    [d[0], d[1], d[2], d[3]]
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> BezPath {
    Rect::new(x, y, x + w, y + h).to_path(0.1)
}

#[test]
fn unallocated_until_drawn() {
    let mut s = Surface::new(10, 10);
    assert_eq!(px(&mut s, 0, 0), [0, 0, 0, 0]);
    assert!(!s.is_allocated());
    s.clear_rect(Rect::new(0.0, 0.0, 5.0, 5.0), Affine::IDENTITY, &[]);
    assert!(!s.is_allocated());
    s.fill(&rect(0.0, 0.0, 5.0, 5.0), false, &rgb(255, 0, 0), &state(&[]));
    assert!(s.is_allocated());
    assert_eq!(px(&mut s, 2, 2), [255, 0, 0, 255]);
    assert_eq!(px(&mut s, 7, 7), [0, 0, 0, 0]);
    assert_eq!(px(&mut s, -1, 0), [0, 0, 0, 0]);
}

#[test]
fn composite_operators() {
    let mut s = Surface::new(10, 10);
    s.fill(&rect(0.0, 0.0, 10.0, 10.0), false, &rgb(255, 0, 0), &state(&[]));
    let mut st = state(&[]);
    st.composite = Composite::DestinationOut;
    s.fill(&rect(0.0, 0.0, 5.0, 10.0), false, &rgb(0, 0, 255), &st);
    assert_eq!(px(&mut s, 2, 2), [0, 0, 0, 0]);
    assert_eq!(px(&mut s, 7, 2), [255, 0, 0, 255]);
    st.composite = Composite::Copy;
    s.fill(&rect(0.0, 0.0, 2.0, 2.0), false, &rgb(0, 255, 0), &st);
    assert_eq!(px(&mut s, 1, 1), [0, 255, 0, 255]);
    assert_eq!(px(&mut s, 7, 7), [0, 0, 0, 0], "copy clears outside the shape");
    st.composite = Composite::Multiply;
    s.fill(&rect(0.0, 0.0, 2.0, 2.0), false, &rgb(128, 128, 128), &st);
    assert_eq!(px(&mut s, 1, 1), [0, 128, 0, 255]);
}

#[test]
fn global_alpha_and_clip() {
    let mut s = Surface::new(10, 10);
    let clip = [ClipPath { path: rect(0.0, 0.0, 5.0, 10.0), evenodd: false }];
    let mut st = state(&clip);
    st.alpha = 0.5;
    s.fill(&rect(0.0, 0.0, 10.0, 10.0), false, &rgb(255, 0, 0), &st);
    assert_eq!(px(&mut s, 2, 2), [255, 0, 0, 128]);
    assert_eq!(px(&mut s, 7, 2), [0, 0, 0, 0]);
}

#[test]
fn gradients_and_patterns() {
    let mut s = Surface::new(100, 10);
    let g = Gradient {
        kind: GradientKind::Linear { start: Point::new(0.0, 0.0), end: Point::new(100.0, 0.0) },
        stops: vec![(0.0, Color::from_rgba8(255, 0, 0, 255)), (1.0, Color::from_rgba8(0, 0, 255, 255))],
        interpolation_cs: None,
        hue_direction: peniko::color::HueDirection::Shorter,
    };
    s.fill(&rect(0.0, 0.0, 100.0, 10.0), false, &Paint::Gradient(Arc::new(g)), &state(&[]));
    let left = px(&mut s, 0, 5);
    let right = px(&mut s, 99, 5);
    assert!(left[0] > 240 && left[2] < 15, "{left:?}");
    assert!(right[2] > 240 && right[0] < 15, "{right:?}");
    let mid = px(&mut s, 50, 5);
    assert!((100..156).contains(&mid[0]) && (100..156).contains(&mid[2]), "{mid:?}");

    let mut tile = Pixmap::new(2, 2);
    tile.data_as_u8_slice_mut()[..4].copy_from_slice(&[0, 255, 0, 255]);
    let p = Pattern { image: Bitmap::new(tile).unwrap(), repeat_x: true, repeat_y: true, transform: Affine::IDENTITY };
    let mut s = Surface::new(10, 10);
    let mut st = state(&[]);
    st.smoothing = false;
    s.fill(&rect(0.0, 0.0, 10.0, 10.0), false, &Paint::Pattern(Arc::new(p)), &st);
    assert_eq!(px(&mut s, 0, 0), [0, 255, 0, 255]);
    assert_eq!(px(&mut s, 1, 0), [0, 0, 0, 0]);
    assert_eq!(px(&mut s, 4, 4), [0, 255, 0, 255]);
}

#[test]
fn strokes_dashes_and_transforms() {
    let mut s = Surface::new(20, 20);
    let mut path = BezPath::new();
    path.move_to((0.0, 10.0));
    path.line_to((20.0, 10.0));
    s.stroke(&path, &Stroke::new(4.0), &rgb(0, 0, 255), &state(&[]));
    assert_eq!(px(&mut s, 5, 9), [0, 0, 255, 255]);
    assert_eq!(px(&mut s, 5, 13), [0, 0, 0, 0]);
    // Scaled 2x vertically: the pen is 8 px tall.
    let mut s = Surface::new(20, 40);
    let mut st = state(&[]);
    st.transform = Affine::scale_non_uniform(1.0, 2.0);
    s.stroke(&(st.transform * path.clone()), &Stroke::new(4.0), &rgb(0, 0, 255), &st);
    assert_eq!(px(&mut s, 5, 17), [0, 0, 255, 255]);
    assert_eq!(px(&mut s, 5, 23), [0, 0, 255, 255]);
    // Dashes 5 on, 5 off.
    let mut s = Surface::new(20, 20);
    s.stroke(&path, &Stroke::new(4.0).with_dashes(0.0, [5.0, 5.0]), &rgb(0, 0, 255), &state(&[]));
    assert_eq!(px(&mut s, 2, 10), [0, 0, 255, 255]);
    assert_eq!(px(&mut s, 7, 10), [0, 0, 0, 0]);
}

#[test]
fn image_data_round_trip_and_draw_image() {
    let mut s = Surface::new(4, 4);
    let data: Vec<u8> = (0..16).flat_map(|i| [i * 10, 0, 255 - i * 10, 255]).collect();
    s.put_image_data(&data, 4, 4, 0, 0, (0, 0, 4, 4));
    assert_eq!(s.get_image_data(0, 0, 4, 4), data);
    let snap = s.snapshot().unwrap();
    let mut t = Surface::new(8, 8);
    let mut st = state(&[]);
    st.smoothing = false;
    t.draw_image(&snap, Rect::new(0.0, 0.0, 4.0, 4.0), Rect::new(0.0, 0.0, 8.0, 8.0), &st);
    assert_eq!(px(&mut t, 0, 0), [0, 0, 255, 255]);
    assert_eq!(px(&mut t, 7, 7), [150, 0, 105, 255]);
}

#[test]
fn shadow_is_drawn_offset() {
    let mut s = Surface::new(20, 20);
    let mut st = state(&[]);
    st.shadow = Some(Shadow { color: Color::from_rgba8(0, 0, 0, 255), blur: 0.0, offset: Vec2::new(5.0, 5.0) });
    s.fill(&rect(0.0, 0.0, 5.0, 5.0), false, &rgb(255, 0, 0), &st);
    assert_eq!(px(&mut s, 2, 2), [255, 0, 0, 255]);
    assert_eq!(px(&mut s, 7, 7), [0, 0, 0, 255]);
    assert_eq!(px(&mut s, 12, 12), [0, 0, 0, 0]);
}

#[test]
fn shadow_of_geometry_off_the_bitmap() {
    // 2d.shadow.*: a shape above the canvas, its shadow offset onto it.
    let mut s = Surface::new(100, 50);
    let mut st = state(&[]);
    st.shadow = Some(Shadow { color: Color::from_rgba8(0, 255, 0, 255), blur: 0.0, offset: Vec2::new(0.0, 50.0) });
    s.fill(&rect(0.0, -50.0, 100.0, 50.0), false, &rgb(255, 0, 0), &st);
    assert_eq!(px(&mut s, 50, 25), [0, 255, 0, 255]);
    assert_eq!(px(&mut s, 0, 0), [0, 255, 0, 255]);
    assert_eq!(px(&mut s, 99, 49), [0, 255, 0, 255]);
    // A blurred shadow of a shape just off the bitmap reaches onto it.
    let mut s = Surface::new(50, 50);
    let mut st = state(&[]);
    st.shadow = Some(Shadow { color: Color::from_rgba8(0, 0, 0, 255), blur: 10.0, offset: Vec2::ZERO });
    s.fill(&rect(-20.0, 0.0, 20.0, 50.0), false, &rgb(255, 0, 0), &st);
    let edge = px(&mut s, 0, 25)[3];
    assert!((100..156).contains(&edge), "{edge}");
    // The clipping region still cuts the shadow.
    let clip = [ClipPath { path: rect(0.0, 0.0, 50.0, 25.0), evenodd: false }];
    let mut s = Surface::new(100, 50);
    let mut st = state(&clip);
    st.shadow = Some(Shadow { color: Color::from_rgba8(0, 255, 0, 255), blur: 0.0, offset: Vec2::new(0.0, 50.0) });
    s.fill(&rect(0.0, -50.0, 100.0, 50.0), false, &rgb(255, 0, 0), &st);
    assert_eq!(px(&mut s, 10, 10), [0, 255, 0, 255]);
    assert_eq!(px(&mut s, 75, 10)[3], 0);
    assert_eq!(px(&mut s, 10, 40)[3], 0);
}

/// The canvas of the 2d.shadow.* WPT pages: 100 by 50, red, and a shadow
/// state with `color` offset by (`x`, `y`).
fn shadow_case(color: Color, x: f64, y: f64) -> (Surface, Option<Shadow>) {
    let mut s = Surface::new(100, 50);
    s.fill(&rect(0.0, 0.0, 100.0, 50.0), false, &rgb(255, 0, 0), &state(&[]));
    (s, Some(Shadow { color, blur: 0.0, offset: Vec2::new(x, y) }))
}

#[test]
fn wpt_shadow_controls() {
    let green = Color::from_rgba8(0, 255, 0, 255);
    // 2d.shadow.alpha.2: a translucent shadow of an opaque fill above.
    let (mut s, shadow) = shadow_case(Color::from_rgba8(0, 0, 255, 128), 0.0, 50.0);
    let mut st = state(&[]);
    st.shadow = shadow;
    s.fill(&rect(0.0, -50.0, 100.0, 50.0), false, &rgb(255, 0, 0), &st);
    let p = px(&mut s, 50, 25);
    assert!(p[0].abs_diff(127) <= 2 && p[1] == 0 && p[2].abs_diff(127) <= 2 && p[3] == 255, "{p:?}");
    // 2d.shadow.stroke.basic: a wide stroke above.
    let (mut s, shadow) = shadow_case(green, 0.0, 50.0);
    let mut st = state(&[]);
    st.shadow = shadow;
    let mut line = BezPath::new();
    line.move_to((0.0, -25.0));
    line.line_to((100.0, -25.0));
    s.stroke(&line, &Stroke::new(50.0), &rgb(255, 0, 0), &st);
    for x in [1, 50, 98] {
        assert_eq!(px(&mut s, x, 25), [0, 255, 0, 255]);
    }
    // 2d.shadow.transform.2: the offset ignores the transform (rotate(π)).
    let (mut s, shadow) = shadow_case(green, 0.0, 50.0);
    let mut st = state(&[]);
    st.shadow = shadow;
    st.transform = Affine::rotate(std::f64::consts::PI);
    s.fill(&(st.transform * rect(-100.0, 0.0, 100.0, 50.0)), false, &rgb(255, 0, 0), &st);
    assert_eq!(px(&mut s, 50, 25), [0, 255, 0, 255]);
    // 2d.shadow.composite.1: shadow and drawing composite one after the other.
    let (mut s, shadow) = shadow_case(Color::from_rgba8(255, 0, 0, 255), 100.0, 0.0);
    let mut st = state(&[]);
    st.shadow = shadow;
    st.composite = Composite::Xor;
    s.fill(&rect(-100.0, 0.0, 200.0, 50.0), false, &rgb(0, 255, 0), &st);
    assert_eq!(px(&mut s, 50, 25), [0, 255, 0, 255]);
    // 2d.shadow.outside: shadows from all four sides.
    let (mut s, _) = shadow_case(green, 0.0, 0.0);
    for (r, (x, y)) in [
        (rect(-100.0, 0.0, 25.0, 50.0), (100.0, 0.0)),
        (rect(175.0, 0.0, 25.0, 50.0), (-100.0, 0.0)),
        (rect(25.0, -100.0, 50.0, 25.0), (0.0, 100.0)),
        (rect(25.0, 125.0, 50.0, 25.0), (0.0, -100.0)),
    ] {
        let mut st = state(&[]);
        st.shadow = Some(Shadow { color: green, blur: 0.0, offset: Vec2::new(x, y) });
        s.fill(&r, false, &rgb(255, 0, 0), &st);
    }
    for (x, y) in [(12, 25), (87, 25), (50, 12), (50, 37)] {
        assert_eq!(px(&mut s, x, y), [0, 255, 0, 255]);
    }
}

#[test]
fn hostile_geometry_finishes() {
    let mut s = Surface::new(50, 50);
    let mut path = BezPath::new();
    path.move_to((0.0, 0.0));
    path.curve_to((1e300, 1e300), (-1e300, 1e300), (10.0, 10.0));
    s.fill(&path, false, &rgb(255, 0, 0), &state(&[]));
    s.stroke(&path, &Stroke::new(1e300), &rgb(255, 0, 0), &state(&[]));
    let _ = px(&mut s, 0, 0);
    // Tiny dashes along a long line, and a pen through a huge transform.
    let mut line = BezPath::new();
    line.move_to((0.0, 10.5));
    line.line_to((1e6, 10.5));
    s.stroke(&line, &Stroke::new(1.0).with_dashes(0.0, [1e-3, 1e-3]), &rgb(0, 0, 255), &state(&[]));
    assert_eq!(px(&mut s, 5, 10)[2], 255, "too many dashes draw solid");
    let mut st = state(&[]);
    st.transform = Affine::new([1e-9, 0.0, 0.0, 1e9, 0.0, 0.0]);
    s.stroke(&(st.transform * line.clone()), &Stroke::new(1e9).with_caps(kurbo::Cap::Round), &rgb(0, 0, 255), &st);
    // drawImage into a huge, rotated rectangle.
    let image = Bitmap::new(Pixmap::new(2, 2)).unwrap();
    st.transform = Affine::rotate(0.3);
    s.draw_image(&image, Rect::new(0.0, 0.0, 2.0, 2.0), Rect::new(-1e12, -1e12, 1e12, 1e12), &st);
    // Text at an absurd scale.
    let layout = text::layout(
        "W",
        &text::TextStyle {
            family: "sans-serif",
            size: 10.0,
            weight: 400.0,
            stretch: 1.0,
            italic: false,
            letter_spacing: 0.0,
            word_spacing: 0.0,
            lang: None,
            variant_caps: "normal",
            kerning: true,
            rtl: None,
        },
    );
    st.transform = Affine::scale(1e200);
    s.text(&layout, Point::ZERO, 1.0, None, &rgb(0, 0, 0), &st);
    let _ = px(&mut s, 0, 0);
    let mut big = Surface::new(MAX_SIDE + 1, 1);
    big.fill(&rect(0.0, 0.0, 5.0, 5.0), false, &rgb(255, 0, 0), &state(&[]));
    assert!(!big.is_allocated());
}

#[test]
fn encodes_png() {
    let mut s = Surface::new(3, 2);
    s.fill(&rect(0.0, 0.0, 3.0, 2.0), false, &rgb(255, 0, 0), &state(&[]));
    let png = s.encode(Encoding::Png).unwrap();
    let decoded = codec::decode(&png).unwrap();
    assert_eq!((decoded.width(), decoded.height()), (3, 2));
    assert_eq!(&decoded.data_as_u8_slice()[..4], &[255, 0, 0, 255]);
    assert!(s.encode(Encoding::Jpeg(0.9)).unwrap().starts_with(&[0xff, 0xd8]));
    assert!(s.encode(Encoding::Webp).unwrap().starts_with(b"RIFF"));
}

#[test]
fn text_has_ink_and_metrics() {
    let style = text::TextStyle {
        family: "sans-serif",
        size: 20.0,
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
    let layout = text::layout("Hello", &style);
    assert!(layout.width > 30.0 && layout.width < 80.0, "{}", layout.width);
    assert!(layout.ascent > 10.0 && layout.descent > 0.0);
    let ink = layout.ink.unwrap();
    assert!(ink.y0 < -10.0 && ink.y1 <= 1.0, "{ink:?}");
    let mut s = Surface::new(100, 40);
    s.text(&layout, Point::new(5.0, 30.0), 1.0, None, &rgb(0, 0, 0), &state(&[]));
    let data = s.get_image_data(0, 0, 100, 40);
    assert!(data.chunks_exact(4).filter(|p| p[3] > 128).count() > 50);
    assert_eq!(text::layout("", &style).width, 0.0);
}

#[test]
fn huge_sizes_and_offsets_do_not_overflow() {
    // A canvas size no bitmap can have: the pen limit is computed in f64.
    let mut s = Surface::new(u32::MAX, u32::MAX);
    let mut line = BezPath::new();
    line.move_to((0.0, 0.0));
    line.line_to((1.0, 1.0));
    s.stroke(&line, &Stroke::new(1.0), &rgb(0, 0, 0), &state(&[]));
    assert!(!s.is_allocated());
    // Shadow offsets far past the bitmap (saturating casts) draw no shadow.
    let mut s = Surface::new(8, 8);
    for offset in [Vec2::new(0.0, -1e300), Vec2::new(1e300, 0.0), Vec2::new(-1e300, 1e300)] {
        let mut st = state(&[]);
        st.shadow = Some(Shadow { color: Color::from_rgba8(0, 0, 0, 255), blur: 0.0, offset });
        s.fill(&rect(2.0, 2.0, 2.0, 2.0), false, &rgb(255, 0, 0), &st);
    }
    assert_eq!(px(&mut s, 0, 0)[3], 0);
    assert_eq!(px(&mut s, 3, 3), [255, 0, 0, 255]);
}

#[test]
fn snapshots_keep_their_pixels_and_count() {
    let mut s = Surface::new(4, 4);
    s.fill(&rect(0.0, 0.0, 4.0, 4.0), false, &rgb(255, 0, 0), &state(&[]));
    let snap = s.snapshot().unwrap();
    assert_eq!(snap.byte_len(), 64);
    // A write copies the shared bitmap; the snapshot is unchanged.
    s.fill(&rect(0.0, 0.0, 4.0, 4.0), false, &rgb(0, 0, 255), &state(&[]));
    assert_eq!(&snap.data_as_u8_slice()[..4], &[255, 0, 0, 255]);
    assert_eq!(px(&mut s, 0, 0), [0, 0, 255, 255]);
    // A full clear while shared drops the surface's bitmap, not the snapshot's.
    let snap2 = s.snapshot().unwrap();
    s.clear_rect(Rect::new(0.0, 0.0, 4.0, 4.0), Affine::IDENTITY, &[]);
    assert_eq!(px(&mut s, 0, 0)[3], 0);
    assert_eq!(&snap2.data_as_u8_slice()[..4], &[0, 0, 255, 255]);
}

#[test]
fn clear_operator() {
    assert_eq!(Composite::from_name("clear"), Some(Composite::Clear));
    assert_eq!(Composite::Clear.name(), "clear");
    let mut s = Surface::new(10, 10);
    s.fill(&rect(0.0, 0.0, 10.0, 10.0), false, &Paint::Color(Color::from_rgba8(0, 255, 0, 128)), &state(&[]));
    let mut st = state(&[]);
    st.composite = Composite::Clear;
    // The paint's colour and alpha do not matter: where it is drawn becomes
    // transparent black.
    s.fill(&rect(0.0, 0.0, 5.0, 10.0), false, &Paint::Color(Color::from_rgba8(0, 0, 255, 191)), &st);
    assert_eq!(px(&mut s, 2, 2), [0, 0, 0, 0]);
    assert_eq!(px(&mut s, 7, 2), [0, 255, 0, 128], "outside the shape is kept");
}

#[test]
fn clear_operator_within_the_clip() {
    let mut s = Surface::new(10, 10);
    s.fill(&rect(0.0, 0.0, 10.0, 10.0), false, &rgb(0, 255, 0), &state(&[]));
    let clip = [ClipPath { path: rect(-20.0, -20.0, 10.0, 10.0), evenodd: false }];
    let mut st = state(&clip);
    st.composite = Composite::Clear;
    s.fill(&rect(0.0, 0.0, 5.0, 10.0), false, &rgb(255, 0, 0), &st);
    assert_eq!(px(&mut s, 2, 2), [0, 255, 0, 255], "outside the clip is kept");
    let clip = [ClipPath { path: rect(0.0, 0.0, 3.0, 10.0), evenodd: false }];
    let mut st = state(&clip);
    st.composite = Composite::Clear;
    s.fill(&rect(0.0, 0.0, 5.0, 10.0), false, &rgb(255, 0, 0), &st);
    assert_eq!(px(&mut s, 1, 1), [0, 0, 0, 0]);
    assert_eq!(px(&mut s, 4, 1), [0, 255, 0, 255]);
}

#[test]
fn transparent_image_source() {
    let dst = Rect::new(0.0, 0.0, 5.0, 5.0);
    let whole = Rect::new(0.0, 0.0, 5.0, 5.0);
    // Operators a transparent source leaves alone: nothing changes, nothing
    // is allocated.
    let mut s = Surface::new(10, 10);
    s.draw_transparent_image(5, 5, whole, dst, &state(&[]));
    assert!(!s.is_allocated());
    s.fill(&rect(0.0, 0.0, 10.0, 10.0), false, &Paint::Color(Color::from_rgba8(0, 255, 255, 128)), &state(&[]));
    for op in [Composite::SourceOver, Composite::DestinationOut, Composite::Xor, Composite::Lighter, Composite::Multiply] {
        let mut st = state(&[]);
        st.composite = op;
        s.draw_transparent_image(5, 5, whole, dst, &st);
        assert_eq!(px(&mut s, 2, 2), [0, 255, 255, 128], "{op:?}");
    }
    // Those that don't: transparent black, over the whole bitmap as for any
    // other source.
    for op in [Composite::Copy, Composite::SourceIn, Composite::SourceOut, Composite::DestinationIn] {
        let mut s = Surface::new(10, 10);
        s.fill(&rect(0.0, 0.0, 10.0, 10.0), false, &Paint::Color(Color::from_rgba8(0, 255, 255, 128)), &state(&[]));
        let mut st = state(&[]);
        st.composite = op;
        s.draw_transparent_image(5, 5, whole, dst, &st);
        assert_eq!(px(&mut s, 2, 2), [0, 0, 0, 0], "{op:?}");
        assert_eq!(px(&mut s, 7, 7), [0, 0, 0, 0], "{op:?}");
    }
    // destination-atop keeps the destination where the source is transparent
    // (Fa = 1 - aB, Fb = aA = 0): transparent black too.
    let mut s = Surface::new(10, 10);
    s.fill(&rect(0.0, 0.0, 10.0, 10.0), false, &Paint::Color(Color::from_rgba8(0, 255, 255, 128)), &state(&[]));
    let mut st = state(&[]);
    st.composite = Composite::DestinationAtop;
    s.draw_transparent_image(5, 5, whole, dst, &st);
    assert_eq!(px(&mut s, 2, 2), [0, 0, 0, 0]);
    // The clip still applies, and a source rectangle off the image draws nothing.
    let mut s = Surface::new(10, 10);
    s.fill(&rect(0.0, 0.0, 10.0, 10.0), false, &rgb(0, 255, 0), &state(&[]));
    let clip = [ClipPath { path: rect(0.0, 0.0, 3.0, 10.0), evenodd: false }];
    let mut st = state(&clip);
    st.composite = Composite::Copy;
    s.draw_transparent_image(5, 5, whole, dst, &st);
    assert_eq!(px(&mut s, 1, 1), [0, 0, 0, 0]);
    assert_eq!(px(&mut s, 7, 7), [0, 255, 0, 255]);
    let mut st = state(&[]);
    st.composite = Composite::Copy;
    s.draw_transparent_image(5, 5, Rect::new(6.0, 6.0, 8.0, 8.0), dst, &st);
    assert_eq!(px(&mut s, 7, 7), [0, 255, 0, 255]);
}

/// Whether two pixels agree within the rounding of compositing.
fn near(got: [u8; 4], want: [u8; 4]) -> bool {
    got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= 2)
}

/// The canvas's own pixels (what is shown), whatever layers are open.
fn shown(s: &mut Surface, x: usize, y: usize) -> [u8; 4] {
    match s.snapshot() {
        Some(bitmap) => {
            let d = bitmap.data_as_u8_slice();
            let at = (y * usize::from(bitmap.width()) + x) * 4;
            [d[at], d[at + 1], d[at + 2], d[at + 3]]
        }
        None => [0; 4],
    }
}

#[test]
fn layers_draw_apart_and_composite_on_end() {
    let mut s = Surface::new(10, 10);
    s.fill(&rect(0.0, 0.0, 10.0, 10.0), false, &rgb(255, 0, 0), &state(&[]));
    s.begin_layer();
    s.fill(&rect(0.0, 0.0, 5.0, 10.0), false, &rgb(0, 0, 255), &state(&[]));
    assert_eq!(px(&mut s, 2, 2), [0, 0, 255, 255], "draws go to the layer");
    assert_eq!(px(&mut s, 7, 2), [0, 0, 0, 0], "a layer starts transparent");
    assert!(near(shown(&mut s, 2, 2), [255, 0, 0, 255]), "the layer is not shown before endLayer");
    // A nested layer is composited onto the layer, not the canvas.
    s.begin_layer();
    s.fill(&rect(5.0, 0.0, 5.0, 10.0), false, &rgb(0, 255, 0), &state(&[]));
    s.end_layer(&state(&[]), None);
    assert!(near(shown(&mut s, 7, 2), [255, 0, 0, 255]));
    s.end_layer(&state(&[]), None);
    assert!(near(shown(&mut s, 2, 2), [0, 0, 255, 255]));
    assert!(near(shown(&mut s, 7, 2), [0, 255, 0, 255]));
    // Closing with no layer open does nothing; the layer's alpha applies to it as a whole.
    s.end_layer(&state(&[]), None);
    s.begin_layer();
    s.fill(&rect(0.0, 0.0, 10.0, 10.0), false, &rgb(255, 255, 255), &state(&[]));
    s.fill(&rect(0.0, 0.0, 10.0, 10.0), false, &rgb(255, 255, 255), &state(&[]));
    let mut half = state(&[]);
    half.alpha = 0.5;
    s.end_layer(&half, None);
    let [r, g, b, a] = shown(&mut s, 2, 2);
    assert!(a >= 253 && (126..=130).contains(&r) && (126..=130).contains(&g) && b >= 253, "{r},{g},{b},{a}");
}

#[test]
fn resizing_closes_layers() {
    let mut s = Surface::new(10, 10);
    s.begin_layer();
    s.fill(&rect(0.0, 0.0, 10.0, 10.0), false, &rgb(255, 0, 0), &state(&[]));
    s.resize(10, 10);
    s.fill(&rect(0.0, 0.0, 10.0, 10.0), false, &rgb(0, 255, 0), &state(&[]));
    assert!(near(shown(&mut s, 1, 1), [0, 255, 0, 255]), "draws after the reset go to the canvas");
    s.end_layer(&state(&[]), None);
    assert!(near(shown(&mut s, 1, 1), [0, 255, 0, 255]));
}

/// `getContext('2d', {alpha: false})`: opaque black from the start, black again after `clearRect`
/// and `copy`/`destination-out` draws, a translucent draw lands over black, and no pixel is ever
/// transparent (WPT html/canvas/element/manual/context-attributes `*_alpha_false`).
#[test]
fn an_opaque_surface_is_never_transparent() {
    let mut s = Surface::new(10, 10);
    s.set_opaque();
    assert!(s.is_opaque() && s.is_allocated());
    assert_eq!(px(&mut s, 5, 5), [0, 0, 0, 255], "black before anything is drawn");
    let mut st = state(&[]);
    st.alpha = 0.5;
    s.fill(&rect(0.0, 0.0, 5.0, 5.0), false, &rgb(255, 255, 255), &st);
    let lit = px(&mut s, 2, 2);
    assert_eq!(lit[3], 255);
    assert!(lit[0] > 100 && lit[0] < 160, "half white over black: {lit:?}");
    let mut st = state(&[]);
    st.composite = Composite::Copy;
    s.fill(&rect(0.0, 0.0, 2.0, 2.0), false, &rgb(0, 255, 0), &st);
    assert_eq!(px(&mut s, 1, 1), [0, 255, 0, 255]);
    assert_eq!(px(&mut s, 7, 7), [0, 0, 0, 255], "copy leaves black outside the shape");
    st.composite = Composite::DestinationOut;
    s.fill(&rect(0.0, 0.0, 10.0, 10.0), false, &rgb(0, 0, 255), &st);
    assert_eq!(px(&mut s, 1, 1), [0, 0, 0, 255]);
    s.fill(&rect(0.0, 0.0, 10.0, 10.0), false, &rgb(255, 0, 0), &state(&[]));
    s.clear_rect(Rect::new(0.0, 0.0, 4.0, 4.0), Affine::IDENTITY, &[]);
    assert_eq!(px(&mut s, 2, 2), [0, 0, 0, 255], "clearRect clears to opaque black");
    assert_eq!(px(&mut s, 7, 7), [255, 0, 0, 255]);
    s.clear_rect(Rect::new(-1.0, -1.0, 20.0, 20.0), Affine::IDENTITY, &[]);
    assert_eq!(px(&mut s, 7, 7), [0, 0, 0, 255], "a whole clear too");
    s.fill(&rect(0.0, 0.0, 10.0, 10.0), false, &rgb(255, 0, 0), &state(&[]));
    s.resize(10, 10);
    assert_eq!(px(&mut s, 7, 7), [0, 0, 0, 255], "a resize (reset) restores black");
}

/// Antialiased edges of source-over draws onto an opaque bitmap leave every alpha at 255 (the
/// batched path does no alpha pass), and nothing but the touched pixels is looked at.
#[test]
fn an_opaque_surface_stays_opaque_under_antialiasing() {
    let mut s = Surface::new(40, 40);
    s.set_opaque();
    assert!(!s.is_allocated() || s.is_opaque(), "no bitmap needed for a fresh opaque surface");
    let mut st = state(&[]);
    st.alpha = 0.37;
    for i in 0..20 {
        let f = f64::from(i) * 0.37;
        s.fill(&rect(1.3 + f, 2.7 + f, 17.4, 9.1), false, &rgb(200, 30, 90), &st);
    }
    for y in 0..40 {
        for x in 0..40 {
            assert_eq!(px(&mut s, x, y)[3], 255, "alpha at {x},{y}");
        }
    }
    // putImageData of a transparent pixel: only its rectangle is made opaque again.
    s.put_image_data(&[9, 9, 9, 0], 1, 1, 3, 3, (0, 0, 1, 1));
    assert_eq!(px(&mut s, 3, 3)[3], 255);
}

#[test]
fn subpixel_y_above_64_and_rotated_tile_boundary_rects_match_exact() {
    let mut s_lo = Surface::new(16, 80);
    s_lo.fill(&rect(0.0, 0.7, 10.0, 1.0), false, &rgb(0, 0, 0), &state(&[]));
    let mut s_hi = Surface::new(16, 80);
    s_hi.fill(&rect(0.0, 64.7, 10.0, 1.0), false, &rgb(0, 0, 0), &state(&[]));
    assert_eq!(px(&mut s_hi, 5, 64), px(&mut s_lo, 5, 0));
    assert_eq!(px(&mut s_hi, 5, 65), px(&mut s_lo, 5, 1));

    let t = Affine::translate((30.0, 90.0))
        * Affine::scale(2.0)
        * Affine::rotate(std::f64::consts::FRAC_PI_2);
    let mut p_rot = rect(-30.0, -5.0, 60.0, 10.0);
    p_rot.apply_affine(t);
    let mut s_rot = Surface::new(200, 200);
    s_rot.fill(&p_rot, false, &rgb(128, 128, 128), &state(&[]));
    let mut s_exact = Surface::new(200, 200);
    s_exact.fill(&rect(20.0, 30.0, 20.0, 120.0), false, &rgb(128, 128, 128), &state(&[]));
    for y in 0..200 {
        for x in 0..200 {
            assert_eq!(px(&mut s_rot, x, y), px(&mut s_exact, x, y), "pixel ({x}, {y})");
        }
    }
}

#[test]
fn neon_premultiply_and_source_over_match_scalar() {
    let mut data = Vec::with_capacity(256 * 4 * 4);
    for a in 0..=255u8 {
        for c in [0u8, 1, 64, 127, 200, 255] {
            data.extend_from_slice(&[c, c.wrapping_mul(3), 255 - c, a]);
        }
    }
    let mut scalar = data.clone();
    for p in scalar.chunks_exact_mut(4) {
        let a = u32::from(p[3]);
        if a == 255 {
            continue;
        }
        if a == 0 {
            p[..3].fill(0);
            continue;
        }
        for c in &mut p[..3] {
            let t = u32::from(*c) * a + 128;
            *c = ((t + (t >> 8)) >> 8) as u8;
        }
    }
    let mut simd = data;
    premultiply(&mut simd);
    assert_eq!(simd, scalar);

    let mut dst_simd = vec![100u8; simd.len()];
    let mut dst_scalar = dst_simd.clone();
    composite::apply(&mut dst_simd, &simd, 1.0, Composite::SourceOver, None);
    for (d, s) in dst_scalar.chunks_exact_mut(4).zip(simd.chunks_exact(4)) {
        let sa = u32::from(s[3]);
        let inv = 255 - sa;
        for k in 0..4 {
            let x = u32::from(s[k]) * 255 + u32::from(d[k]) * inv;
            let t = x + 128;
            d[k] = (((t + (t >> 8)) >> 8) as u32).min(255) as u8;
        }
    }
    assert_eq!(dst_simd, dst_scalar);
}

#[test]
fn neon_unpremultiply_and_porter_duff_match_scalar() {
    static RECIP: std::sync::LazyLock<[u64; 256]> = std::sync::LazyLock::new(|| {
        let mut t = [0u64; 256];
        let mut a = 1usize;
        while a < 256 {
            t[a] = (1u64 << 32) / (a as u64) + 1;
            a += 1;
        }
        t
    });
    let mut data = Vec::with_capacity(256 * 256 * 4);
    for a in 0..=255u8 {
        for c in 0..=255u8 {
            data.extend_from_slice(&[c, c.wrapping_add(17), 255 - c, a]);
        }
    }
    let mut scalar = data.clone();
    unpremultiply_scalar(&mut scalar, &RECIP);
    let mut simd = data.clone();
    unpremultiply(&mut simd);
    assert_eq!(simd, scalar);

    // Check Porter-Duff with globalAlpha = 0.5 and Lighter.
    let mut dst_simd = vec![120u8; 4096];
    let src: Vec<u8> = (0..4096).map(|i| ((i * 73) % 256) as u8).collect();
    let mut dst_scalar = dst_simd.clone();
    composite::apply(&mut dst_simd, &src, 0.5, Composite::SourceOver, None);
    let alpha_u32 = (0.5f32 * 255.0 + 0.5) as u32;
    for (d, s) in dst_scalar.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
        if s[3] == 0 {
            continue;
        }
        let sp = [0, 1, 2, 3].map(|k| {
            let t = u32::from(s[k]) * alpha_u32 + 128;
            ((t + (t >> 8)) >> 8) as u8
        });
        let inv = 255 - u32::from(sp[3]);
        for k in 0..4 {
            let t = u32::from(sp[k]) * 255 + u32::from(d[k]) * inv + 128;
            d[k] = (((t + (t >> 8)) >> 8) as u32).min(255) as u8;
        }
    }
    assert_eq!(dst_simd, dst_scalar);

    let mut l_simd = vec![200u8; 4096];
    let mut l_scalar = l_simd.clone();
    composite::apply(&mut l_simd, &src, 1.0, Composite::Lighter, None);
    for (d, s) in l_scalar.iter_mut().zip(&src) {
        *d = d.saturating_add(*s);
    }
    assert_eq!(l_simd, l_scalar);
}

#[test]
fn text_layout_cache_matches_uncached() {
    let style = text::TextStyle {
        family: "sans-serif",
        size: 16.0,
        weight: 400.0,
        stretch: 1.0,
        italic: false,
        letter_spacing: 0.5,
        word_spacing: 1.0,
        lang: Some("en"),
        variant_caps: "normal",
        kerning: true,
        rtl: None,
    };
    text::release_thread();
    let a = text::layout("Hello, Canvas 2D!", &style);
    let b = text::layout("Hello, Canvas 2D!", &style);
    assert_eq!(a.width, b.width);
    assert_eq!(a.ascent, b.ascent);
    assert_eq!(a.descent, b.descent);
    assert_eq!(a.ink, b.ink);
    assert_eq!(a.runs.len(), b.runs.len());
    assert_eq!(a.runs[0].glyphs.len(), b.runs[0].glyphs.len());
}

#[test]
fn neon_separable_blend_modes_match_scalar() {
    let ops = [
        Composite::Multiply,
        Composite::Screen,
        Composite::Overlay,
        Composite::Darken,
        Composite::Lighten,
        Composite::HardLight,
        Composite::Difference,
        Composite::Exclusion,
    ];
    // Premultiplied pixels: channels <= alpha so integer u16 formulas are within valid range.
    let mut src: Vec<u8> = (0..4096).map(|i| ((i * 73 + 11) % 256) as u8).collect();
    premultiply(&mut src);
    let mut dst_init: Vec<u8> = (0..4096).map(|i| ((i * 41 + 7) % 256) as u8).collect();
    premultiply(&mut dst_init);
    for op in ops {
        for alpha in [1.0f32, 0.5] {
            let mut dst_simd = dst_init.clone();
            composite::apply(&mut dst_simd, &src, alpha, op, None);
            // Force scalar path by passing an all-255 mask.
            let mask = vec![255u8; 1024];
            let mut dst_scalar = dst_init.clone();
            composite::apply(&mut dst_scalar, &src, alpha, op, Some(&mask));
            for (i, (a, b)) in dst_simd.iter().zip(&dst_scalar).enumerate() {
                assert!(
                    a.abs_diff(*b) <= 1,
                    "op={op:?} alpha={alpha} byte={i}: simd={a} scalar={b}"
                );
            }
        }
    }
}

#[test]
fn direct_solid_rect_and_1to1_draw_image_match_reference() {
    let bg_paint = Paint::Color(Color::from_rgba8(60, 140, 210, 200));
    let fg_paint = Paint::Color(Color::from_rgba8(220, 70, 40, 160));
    let ops = [
        Composite::SourceOver,
        Composite::Copy,
        Composite::Clear,
        Composite::DestinationOut,
        Composite::Xor,
        Composite::Lighter,
        Composite::Multiply,
        Composite::Screen,
        Composite::Overlay,
        Composite::HardLight,
        Composite::Darken,
        Composite::Lighten,
        Composite::Difference,
        Composite::Exclusion,
    ];
    // 5-vertex polygon equivalent to rect(0, 0, 64, 64) so `axis_aligned_rect` returns None
    // and forces the full `vello_cpu` + `clip_mask` reference path.
    let mut full_poly = BezPath::new();
    full_poly.move_to((0.0, 0.0));
    full_poly.line_to((32.0, 0.0));
    full_poly.line_to((64.0, 0.0));
    full_poly.line_to((64.0, 64.0));
    full_poly.line_to((0.0, 64.0));
    full_poly.close_path();
    let full_clip = [ClipPath { path: full_poly, evenodd: false }];
    for op in ops {
        for alpha in [1.0f32, 0.6] {
            let mut fast = Surface::new(64, 64);
            fast.fill(&rect(0.0, 0.0, 64.0, 64.0), false, &bg_paint, &state(&[]));
            let mut st_fast = state(&[]);
            st_fast.composite = op;
            st_fast.alpha = alpha;
            fast.fill(&rect(8.0, 12.0, 40.0, 32.0), false, &fg_paint, &st_fast);

            let mut ref_s = Surface::new(64, 64);
            ref_s.fill(&rect(0.0, 0.0, 64.0, 64.0), false, &bg_paint, &state(&full_clip));
            let mut st_ref = state(&full_clip);
            st_ref.composite = op;
            st_ref.alpha = alpha;
            ref_s.fill(&rect(8.0, 12.0, 40.0, 32.0), false, &fg_paint, &st_ref);

            let got = fast.get_image_data(0, 0, 64, 64);
            let want = ref_s.get_image_data(0, 0, 64, 64);
            for (i, (a, b)) in got.iter().zip(&want).enumerate() {
                assert!(
                    a.abs_diff(*b) <= 2,
                    "solid fill op={op:?} alpha={alpha} byte={i}: fast={a} ref={b}"
                );
            }
        }
    }

    // Direct 1:1 drawImage (with src crop, negative dst offset, partial clipping at canvas border)
    let mut sprite_px = Pixmap::new(32, 32);
    for (i, p) in sprite_px.data_as_u8_slice_mut().chunks_exact_mut(4).enumerate() {
        p[0] = ((i * 19) % 256) as u8;
        p[1] = ((i * 37) % 256) as u8;
        p[2] = ((i * 53) % 256) as u8;
        p[3] = ((i * 29) % 256) as u8;
    }
    premultiply(sprite_px.data_as_u8_slice_mut());
    let sprite = Bitmap::new(sprite_px).unwrap();
    for op in [Composite::SourceOver, Composite::Copy, Composite::Multiply, Composite::Xor] {
        let mut fast = Surface::new(64, 64);
        let mut ref_s = Surface::new(64, 64);
        fast.fill(&rect(0.0, 0.0, 64.0, 64.0), false, &bg_paint, &state(&[]));
        ref_s.fill(&rect(0.0, 0.0, 64.0, 64.0), false, &bg_paint, &state(&full_clip));
        let src_r = Rect::new(4.0, 6.0, 28.0, 30.0);
        let dst_r = Rect::new(-4.0, 10.0, 20.0, 34.0);
        let mut st_fast = state(&[]);
        st_fast.composite = op;
        st_fast.alpha = 0.75;
        fast.draw_image(&sprite, src_r, dst_r, &st_fast);
        let mut st_ref = state(&full_clip);
        st_ref.composite = op;
        st_ref.alpha = 0.75;
        ref_s.draw_image(&sprite, src_r, dst_r, &st_ref);
        let got = fast.get_image_data(0, 0, 64, 64);
        let want = ref_s.get_image_data(0, 0, 64, 64);
        for (i, (a, b)) in got.iter().zip(&want).enumerate() {
            assert!(a.abs_diff(*b) <= 2, "drawImage op={op:?} byte={i}: fast={a} ref={b}");
        }
    }
}

#[test]
fn persistent_batch_clip_stack_handles_changes() {
    let mut s = Surface::new(40, 40);
    let c1 = [ClipPath { path: rect(0.0, 0.0, 20.0, 40.0), evenodd: false }];
    let c2 = [
        ClipPath { path: rect(0.0, 0.0, 20.0, 40.0), evenodd: false },
        ClipPath { path: rect(0.0, 0.0, 40.0, 20.0), evenodd: false },
    ];
    s.fill(&rect(0.0, 0.0, 40.0, 40.0), false, &rgb(255, 0, 0), &state(&c1));
    s.fill(&rect(0.0, 0.0, 40.0, 40.0), false, &rgb(0, 255, 0), &state(&c2));
    s.fill(&rect(25.0, 25.0, 10.0, 10.0), false, &rgb(0, 0, 255), &state(&[]));
    assert_eq!(px(&mut s, 10, 10), [0, 255, 0, 255]);
    assert_eq!(px(&mut s, 10, 30), [255, 0, 0, 255]);
    assert_eq!(px(&mut s, 30, 10), [0, 0, 0, 0]);
    assert_eq!(px(&mut s, 30, 30), [0, 0, 255, 255]);
}

#[test]
fn polyline_overreach_precheck_matches_exact() {
    // Non-overreaching wide rectangle (sides 100, width 4 => radius 2 < 100).
    let r = rect(0.0, 0.0, 100.0, 100.0);
    assert!(!polyline_overreaches(&r, 2.0));
    // Overreaching sharp turn: segments of length 10 with width 200 (radius 100 > 10).
    let mut sharp = BezPath::new();
    sharp.move_to((0.0, 0.0));
    sharp.line_to((10.0, 0.0));
    sharp.line_to((10.0, 10.0));
    assert!(polyline_overreaches(&sharp, 100.0));
    // Closed triangle with explicit duplicate end vertex.
    let mut tri = BezPath::new();
    tri.move_to((0.0, 0.0));
    tri.line_to((10.0, 0.0));
    tri.line_to((5.0, 2.0));
    tri.line_to((0.0, 0.0));
    tri.close_path();
    assert!(polyline_overreaches(&tri, 50.0));
    assert!(!polyline_overreaches(&tri, 0.1));
}

fn poly_rect(x: f64, y: f64, w: f64, h: f64) -> BezPath {
    let mut p = BezPath::new();
    p.move_to((x, y));
    p.line_to((x + w * 0.5, y));
    p.line_to((x + w, y));
    p.line_to((x + w, y + h));
    p.line_to((x, y + h));
    p.close_path();
    p
}

#[test]
fn multiscale_gaussian_blur_matches_direct() {
    let (w, h) = (160, 160);
    let mut rect_in = vec![0.0f32; w * h];
    for y in 48..112 {
        for x in 48..112 {
            rect_in[y * w + x] = 1.0;
        }
    }
    let mut circle_in = vec![0.0f32; w * h];
    for y in 0..h {
        for x in 0..w {
            let dx = x as f32 - 80.0;
            let dy = y as f32 - 80.0;
            if dx * dx + dy * dy <= 35.0 * 35.0 {
                circle_in[y * w + x] = 1.0;
            }
        }
    }
    for sigma in [4.0, 5.5, 8.0, 12.0, 20.0, 32.0] {
        let diff_r = composite::test_multiscale_blur_max_diff_u8(&rect_in, w, h, sigma);
        let diff_c = composite::test_multiscale_blur_max_diff_u8(&circle_in, w, h, sigma);
        assert!(diff_r <= 2, "sigma={sigma} rect max_diff={diff_r}");
        assert!(diff_c <= 2, "sigma={sigma} circle max_diff={diff_c}");
    }
}

#[test]
fn shadow_solid_rect_matches_reference() {
    let (w, h) = (160u32, 160u32);
    let bg = Paint::Color(Color::from_rgba8(60, 120, 180, 210));
    let fg_opaque = Paint::Color(Color::from_rgba8(220, 40, 60, 255));
    let fg_semi = Paint::Color(Color::from_rgba8(220, 40, 60, 150));
    let ref_full_clip = [ClipPath { path: poly_rect(0.0, 0.0, f64::from(w), f64::from(h)), evenodd: false }];
    let rect_clip = [ClipPath { path: rect(20.0, 24.0, 110.0, 100.0), evenodd: false }];
    let poly_clip = [ClipPath { path: poly_rect(20.0, 24.0, 110.0, 100.0), evenodd: false }];

    let cases: &[(&str, BezPath, &Paint, Shadow, Composite, f32, bool)] = &[
        (
            "black_gauss24",
            rect(40.0, 40.0, 60.0, 50.0),
            &fg_opaque,
            Shadow { color: Color::from_rgba8(0, 0, 0, 180), blur: 24.0, offset: Vec2::new(8.0, 10.0) },
            Composite::SourceOver,
            1.0,
            false,
        ),
        (
            "colored_gauss10_semi",
            rect(40.0, 40.0, 60.0, 50.0),
            &fg_semi,
            Shadow { color: Color::from_rgba8(30, 120, 210, 190), blur: 10.0, offset: Vec2::new(-6.0, 8.0) },
            Composite::SourceOver,
            0.65,
            false,
        ),
        (
            "box80_clipped",
            rect(40.0, 40.0, 60.0, 50.0),
            &fg_opaque,
            Shadow { color: Color::from_rgba8(0, 0, 0, 180), blur: 80.0, offset: Vec2::new(6.0, 6.0) },
            Composite::SourceOver,
            1.0,
            true,
        ),
        (
            "zero_blur_xor",
            rect(30.0, 30.0, 50.0, 50.0),
            &fg_semi,
            Shadow { color: Color::from_rgba8(0, 200, 50, 200), blur: 0.0, offset: Vec2::new(10.0, 12.0) },
            Composite::Xor,
            0.8,
            true,
        ),
        (
            "off_canvas_gauss12",
            rect(-20.0, 30.0, 40.0, 50.0),
            &fg_opaque,
            Shadow { color: Color::from_rgba8(0, 0, 0, 200), blur: 12.0, offset: Vec2::new(16.0, 4.0) },
            Composite::SourceOver,
            1.0,
            false,
        ),
        (
            "dest_out_gauss8",
            rect(40.0, 40.0, 50.0, 50.0),
            &fg_opaque,
            Shadow { color: Color::from_rgba8(0, 0, 0, 200), blur: 8.0, offset: Vec2::new(6.0, 6.0) },
            Composite::DestinationOut,
            0.75,
            false,
        ),
    ];

    for (name, path, paint, shadow, op, alpha, clipped) in cases {
        let mut fast = Surface::new(w, h);
        let mut ref_s = Surface::new(w, h);
        fast.fill(&rect(0.0, 0.0, f64::from(w), f64::from(h)), false, &bg, &state(&[]));
        ref_s.fill(&rect(0.0, 0.0, f64::from(w), f64::from(h)), false, &bg, &state(&[]));

        let mut st_fast = state(if *clipped { &rect_clip } else { &[] });
        st_fast.shadow = Some(*shadow);
        st_fast.composite = *op;
        st_fast.alpha = *alpha;
        fast.fill(path, false, paint, &st_fast);

        let mut st_ref = state(if *clipped { &poly_clip } else { &ref_full_clip });
        st_ref.shadow = Some(*shadow);
        st_ref.composite = *op;
        st_ref.alpha = *alpha;
        ref_s.fill(path, false, paint, &st_ref);

        let got_snap = fast.snapshot().unwrap();
        let want_snap = ref_s.snapshot().unwrap();
        let got = got_snap.data_as_u8_slice();
        let want = want_snap.data_as_u8_slice();
        let mut max_diff = 0u8;
        let mut worst = (0usize, 0usize, [0u8; 4], [0u8; 4]);
        for (idx, (g, wa)) in got.chunks_exact(4).zip(want.chunks_exact(4)).enumerate() {
            let d = g.iter().zip(wa).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
            if d > max_diff {
                max_diff = d;
                worst = (idx % w as usize, idx / w as usize, [g[0], g[1], g[2], g[3]], [wa[0], wa[1], wa[2], wa[3]]);
            }
        }
        assert!(max_diff <= 2, "case={name}: premul max_diff={max_diff} at ({}, {}) got={:?} want={:?}", worst.0, worst.1, worst.2, worst.3);
    }
}

#[test]
fn inbounds_curved_shadow_reuse_matches_reference_and_extends_blur() {
    let mut blob = BezPath::new();
    let (cx, cy, r) = (80.0, 80.0, 25.0);
    let k = 0.55228475 * r;
    blob.move_to((cx, cy - r));
    blob.curve_to((cx + k, cy - r), (cx + r, cy - k), (cx + r, cy));
    blob.curve_to((cx + r, cy + k), (cx + k, cy + r), (cx, cy + r));
    blob.curve_to((cx - k, cy + r), (cx - r, cy + k), (cx - r, cy));
    blob.curve_to((cx - r, cy - k), (cx - k, cy - r), (cx, cy - r));
    blob.close_path();

    for blur in [0.0, 16.0] {
        let mut fast = Surface::new(160, 160);
        let mut st_fast = state(&[]);
        st_fast.shadow = Some(Shadow { color: Color::from_rgba8(0, 0, 0, 200), blur, offset: Vec2::new(8.0, 10.0) });
        fast.fill(&blob, false, &rgb(220, 40, 60), &st_fast);

        // Tiny fractional offset forces `shadow_source_in` instead of `ReuseSrc`.
        let mut ref_s = Surface::new(160, 160);
        let mut st_ref = state(&[]);
        st_ref.shadow = Some(Shadow {
            color: Color::from_rgba8(0, 0, 0, 200),
            blur,
            offset: Vec2::new(8.0001, 10.0),
        });
        ref_s.fill(&blob, false, &rgb(220, 40, 60), &st_ref);

        let got = fast.get_image_data(0, 0, 160, 160);
        let want = ref_s.get_image_data(0, 0, 160, 160);
        let max_diff = got.iter().zip(&want).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
        assert!(max_diff <= 2, "blur={blur}: max_diff={max_diff}");
        if blur > 0.0 {
            // 10px past the shifted circle's right edge (80+8+25 = 113 -> x=123, y=90) must have visible blur.
            let tail = px(&mut fast, 123, 90);
            assert!(tail[3] > 10, "blurred shadow should extend beyond tight shape bbox: {tail:?}");
        }
    }
}

#[test]
fn rect_clipped_direct_paths_match_reference() {
    let bg = Paint::Color(Color::from_rgba8(50, 130, 200, 220));
    let fg = Paint::Color(Color::from_rgba8(210, 80, 40, 170));
    let r_clip = [
        ClipPath { path: rect(10.0, 12.0, 44.0, 40.0), evenodd: false },
        ClipPath { path: rect(16.0, 8.0, 40.0, 38.0), evenodd: false },
    ];
    let p_clip = [
        ClipPath { path: poly_rect(10.0, 12.0, 44.0, 40.0), evenodd: false },
        ClipPath { path: poly_rect(16.0, 8.0, 40.0, 38.0), evenodd: false },
    ];

    for op in [
        Composite::SourceOver,
        Composite::Copy,
        Composite::Clear,
        Composite::DestinationOut,
        Composite::Multiply,
        Composite::Screen,
        Composite::Xor,
    ] {
        for alpha in [1.0f32, 0.6] {
            let mut fast = Surface::new(64, 64);
            let mut ref_s = Surface::new(64, 64);
            fast.fill(&rect(0.0, 0.0, 64.0, 64.0), false, &bg, &state(&[]));
            ref_s.fill(&rect(0.0, 0.0, 64.0, 64.0), false, &bg, &state(&[]));

            let mut st_f = state(&r_clip);
            st_f.composite = op;
            st_f.alpha = alpha;
            fast.fill(&rect(8.0, 10.0, 36.0, 34.0), false, &fg, &st_f);

            let mut st_r = state(&p_clip);
            st_r.composite = op;
            st_r.alpha = alpha;
            ref_s.fill(&rect(8.0, 10.0, 36.0, 34.0), false, &fg, &st_r);

            let got = fast.get_image_data(0, 0, 64, 64);
            let want = ref_s.get_image_data(0, 0, 64, 64);
            let max_diff = got.iter().zip(&want).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
            assert!(max_diff <= 2, "rect-clipped fill op={op:?} alpha={alpha}: max_diff={max_diff}");
        }
    }

    // Rect-clipped clearRect (transparent & opaque)
    for opaque in [false, true] {
        let mut fast = Surface::new(64, 64);
        let mut ref_s = Surface::new(64, 64);
        if opaque {
            fast.set_opaque();
            ref_s.set_opaque();
        }
        fast.fill(&rect(0.0, 0.0, 64.0, 64.0), false, &bg, &state(&[]));
        ref_s.fill(&rect(0.0, 0.0, 64.0, 64.0), false, &bg, &state(&[]));
        fast.clear_rect(Rect::new(4.0, 6.0, 48.0, 42.0), Affine::IDENTITY, &r_clip);
        ref_s.clear_rect(Rect::new(4.0, 6.0, 48.0, 42.0), Affine::IDENTITY, &p_clip);
        assert_eq!(fast.get_image_data(0, 0, 64, 64), ref_s.get_image_data(0, 0, 64, 64));
    }

    // Rect-clipped 1:1 drawImage (including completely outside clip with Copy!)
    let mut spx = Pixmap::new(32, 32);
    for (i, p) in spx.data_as_u8_slice_mut().chunks_exact_mut(4).enumerate() {
        p[0] = ((i * 23) % 256) as u8;
        p[1] = ((i * 41) % 256) as u8;
        p[2] = ((i * 67) % 256) as u8;
        p[3] = ((i * 31) % 256) as u8;
    }
    premultiply(spx.data_as_u8_slice_mut());
    let sprite = Bitmap::new(spx).unwrap();
    for (op, dst) in [
        (Composite::SourceOver, Rect::new(8.0, 8.0, 40.0, 40.0)),
        (Composite::Copy, Rect::new(8.0, 8.0, 40.0, 40.0)),
        (Composite::Multiply, Rect::new(8.0, 8.0, 40.0, 40.0)),
        (Composite::Copy, Rect::new(100.0, 100.0, 132.0, 132.0)),
    ] {
        let mut fast = Surface::new(64, 64);
        let mut ref_s = Surface::new(64, 64);
        fast.fill(&rect(0.0, 0.0, 64.0, 64.0), false, &bg, &state(&[]));
        ref_s.fill(&rect(0.0, 0.0, 64.0, 64.0), false, &bg, &state(&[]));
        let mut st_f = state(&r_clip);
        st_f.composite = op;
        st_f.alpha = 0.75;
        fast.draw_image(&sprite, Rect::new(0.0, 0.0, 32.0, 32.0), dst, &st_f);
        let mut st_r = state(&p_clip);
        st_r.composite = op;
        st_r.alpha = 0.75;
        ref_s.draw_image(&sprite, Rect::new(0.0, 0.0, 32.0, 32.0), dst, &st_r);
        let got = fast.get_image_data(0, 0, 64, 64);
        let want = ref_s.get_image_data(0, 0, 64, 64);
        let max_diff = got.iter().zip(&want).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
        assert!(max_diff <= 2, "rect-clipped drawImage op={op:?} dst={dst:?}: max_diff={max_diff}");
    }
}

#[test]
fn neon_masked_blends_match_scalar() {
    let ops = [
        Composite::SourceOver,
        Composite::SourceIn,
        Composite::SourceOut,
        Composite::SourceAtop,
        Composite::DestinationOver,
        Composite::DestinationIn,
        Composite::DestinationOut,
        Composite::DestinationAtop,
        Composite::Copy,
        Composite::Clear,
        Composite::Xor,
        Composite::Lighter,
        Composite::Multiply,
        Composite::Screen,
        Composite::Darken,
        Composite::Lighten,
        Composite::Difference,
        Composite::Exclusion,
    ];
    let n = 1024usize;
    let mut src: Vec<u8> = (0..n * 4).map(|i| ((i * 73 + 11) % 256) as u8).collect();
    // Force some transparent source pixels to verify Clear / bounded edge handling.
    for px in src.chunks_exact_mut(4).step_by(7) {
        px.fill(0);
    }
    premultiply(&mut src);
    let mut dst_init: Vec<u8> = (0..n * 4).map(|i| ((i * 41 + 7) % 256) as u8).collect();
    premultiply(&mut dst_init);
    // Mix of all-0 chunks, all-255 chunks, and partial-coverage chunks.
    let mut mask = vec![0u8; n];
    for (i, m) in mask.iter_mut().enumerate() {
        *m = match (i / 16) % 4 {
            0 => 0,
            1 => 255,
            2 => ((i * 19 + 5) % 256) as u8,
            _ => if i % 3 == 0 { 0 } else if i % 3 == 1 { 255 } else { 128 },
        };
    }
    for op in ops {
        for alpha in [1.0f32, 0.5] {
            let mut got = dst_init.clone();
            composite::apply(&mut got, &src, alpha, op, Some(&mask));
            let mut want = dst_init.clone();
            composite::test_apply_scalar_ref(&mut want, &src, alpha, op, &mask);
            for (i, (a, b)) in got.iter().zip(&want).enumerate() {
                assert!(
                    a.abs_diff(*b) <= 1,
                    "masked op={op:?} alpha={alpha} byte={i}: simd={a} scalar={b}"
                );
            }
        }
    }
}
