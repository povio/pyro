//! Screenshot annotation (`pyro screenshot --annotate`): draws crisp bounding
//! boxes and `@eN` labels directly onto a PNG screenshot using a tiny built-in
//! 5x7 bitmap font (zero external font/image dependencies).

use std::io::Cursor;

#[derive(Debug, Clone)]
pub struct AnnotationBox {
    pub label: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Decode a PNG, draw red bounding boxes + high-contrast `@eN` badges for each
/// `AnnotationBox` (in pixel coordinates matching the PNG), and re-encode as PNG.
pub fn annotate_png(png_bytes: &[u8], boxes: &[AnnotationBox]) -> Result<Vec<u8>, String> {
    let mut decoder = png::Decoder::new(Cursor::new(png_bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::ALPHA);
    let mut reader = decoder.read_info().map_err(|e| format!("decode png: {e}"))?;
    let mut buf = vec![0u8; reader.output_buffer_size().ok_or("png buffer size overflow")?];
    let info = reader.next_frame(&mut buf).map_err(|e| format!("read png frame: {e}"))?;
    let w = info.width as usize;
    let h = info.height as usize;
    let frame_len = info.buffer_size();

    // Convert to RGBA if needed (png EXPAND+ALPHA yields RGBA or GrayscaleAlpha), reusing `buf` when already RGBA.
    let mut rgba = match info.color_type {
        png::ColorType::Rgba => {
            buf.truncate(frame_len);
            buf
        }
        png::ColorType::Rgb => {
            let bytes = &buf[..frame_len];
            let mut out = Vec::with_capacity(w * h * 4);
            for chunk in bytes.chunks_exact(3) {
                out.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
            }
            out
        }
        _ => return Ok(png_bytes.to_vec()),
    };

    annotate_rgba(&mut rgba, w, h, boxes)
}

/// Draw red bounding boxes + high-contrast `@eN` badges directly onto an
/// in-memory `w * h * 4` RGBA pixel buffer and encode as PNG.
pub fn annotate_rgba(rgba: &mut [u8], w: usize, h: usize, boxes: &[AnnotationBox]) -> Result<Vec<u8>, String> {
    if rgba.len() < w.saturating_mul(h).saturating_mul(4) {
        return Err(format!("rgba buffer too small for {w}x{h}"));
    }

    for b in boxes {
        let x0 = (b.x.round() as isize).clamp(0, w.saturating_sub(1) as isize) as usize;
        let y0 = (b.y.round() as isize).clamp(0, h.saturating_sub(1) as isize) as usize;
        let x1 = ((b.x + b.width).round() as isize).clamp(0, w.saturating_sub(1) as isize) as usize;
        let y1 = ((b.y + b.height).round() as isize).clamp(0, h.saturating_sub(1) as isize) as usize;
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        // 2px border in high-contrast crimson (#e11d48).
        let border = [225u8, 29, 72, 255];
        draw_rect_outline(rgba, w, h, x0, y0, x1, y1, 2, border);

        // Label badge at top-left of the box.
        let scale = 2usize;
        let pad = 3usize;
        let badge_w = b.label.len() * (6 * scale) + pad * 2;
        let badge_h = 7 * scale + pad * 2;
        let by = y0.saturating_sub(badge_h).max(0);
        let bx = x0.min(w.saturating_sub(badge_w));
        fill_rect(rgba, w, h, bx, by, (bx + badge_w).min(w), (by + badge_h).min(h), border);
        draw_text(
            rgba,
            w,
            h,
            bx + pad,
            by + pad,
            &b.label,
            scale,
            [255, 255, 255, 255],
        );
    }

    let mut out = Vec::with_capacity((w * h) / 4);
    {
        let mut encoder = png::Encoder::new(&mut out, w as u32, h as u32);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        encoder.set_filter(png::Filter::Sub);
        let mut writer = encoder.write_header().map_err(|e| format!("encode png header: {e}"))?;
        writer.write_image_data(&rgba[..w * h * 4]).map_err(|e| format!("encode png data: {e}"))?;
    }
    Ok(out)
}

#[inline]
fn set_px(rgba: &mut [u8], w: usize, h: usize, x: usize, y: usize, color: [u8; 4]) {
    if x < w && y < h {
        let idx = (y * w + x) * 4;
        rgba[idx..idx + 4].copy_from_slice(&color);
    }
}

fn fill_rect(rgba: &mut [u8], w: usize, h: usize, x0: usize, y0: usize, x1: usize, y1: usize, color: [u8; 4]) {
    let x_start = x0.min(w);
    let x_end = x1.min(w);
    if x_start >= x_end {
        return;
    }
    for y in y0.min(h)..y1.min(h) {
        let row_start = (y * w + x_start) * 4;
        let row_end = (y * w + x_end) * 4;
        for px in rgba[row_start..row_end].chunks_exact_mut(4) {
            px.copy_from_slice(&color);
        }
    }
}

fn draw_rect_outline(
    rgba: &mut [u8],
    w: usize,
    h: usize,
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
    thickness: usize,
    color: [u8; 4],
) {
    for t in 0..thickness {
        for x in x0..=x1 {
            set_px(rgba, w, h, x, y0 + t, color);
            set_px(rgba, w, h, x, y1.saturating_sub(t), color);
        }
        for y in y0..=y1 {
            set_px(rgba, w, h, x0 + t, y, color);
            set_px(rgba, w, h, x1.saturating_sub(t), y, color);
        }
    }
}

fn draw_text(
    rgba: &mut [u8],
    w: usize,
    h: usize,
    x: usize,
    y: usize,
    text: &str,
    scale: usize,
    color: [u8; 4],
) {
    for (ci, ch) in text.chars().enumerate() {
        let glyph = glyph_5x7(ch);
        let gx = x + ci * (6 * scale);
        for (row, bits) in glyph.iter().enumerate() {
            for col in 0..5 {
                if (bits >> (4 - col)) & 1 != 0 {
                    fill_rect(
                        rgba,
                        w,
                        h,
                        gx + col * scale,
                        y + row * scale,
                        gx + (col + 1) * scale,
                        y + (row + 1) * scale,
                        color,
                    );
                }
            }
        }
    }
}

/// Minimal 5x7 bitmap font for `@`, `e`, `f`, and digits `0`-`9`.
fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        '@' => [0b01110, 0b10001, 0b10111, 0b10101, 0b10111, 0b10000, 0b01110],
        'e' | 'E' => [0b00000, 0b01110, 0b10001, 0b11111, 0b10000, 0b01110, 0b00000],
        'f' | 'F' => [0b00110, 0b01001, 0b01000, 0b11100, 0b01000, 0b01000, 0b01000],
        '0' => [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110],
        '1' => [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        '2' => [0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111],
        '3' => [0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110],
        '4' => [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
        '5' => [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110],
        '6' => [0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110],
        '7' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000],
        '8' => [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
        '9' => [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100],
        _ => [0b00000; 7],
    }
}
