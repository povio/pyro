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
    let rgba = match info.color_type {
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

    annotate_rgba_owned(rgba, w, h, boxes)
}

/// Draw red bounding boxes + high-contrast `@eN` badges directly onto an
/// in-memory `w * h * 4` RGBA pixel buffer and encode as PNG.
pub fn annotate_rgba(rgba: &mut [u8], w: usize, h: usize, boxes: &[AnnotationBox]) -> Result<Vec<u8>, String> {
    let expected = w.saturating_mul(h).saturating_mul(4);
    if rgba.len() < expected {
        return Err(format!("rgba buffer too small for {w}x{h}"));
    }
    draw_annotations(rgba, w, h, boxes);
    encode_rgba_slice(&rgba[..expected], w as u32, h as u32)
}

/// Owned variant of [`annotate_rgba`] that avoids copying the RGBA buffer when
/// handing it to the parallel PNG encoder.
pub fn annotate_rgba_owned(
    mut rgba: Vec<u8>,
    w: usize,
    h: usize,
    boxes: &[AnnotationBox],
) -> Result<Vec<u8>, String> {
    let expected = w.saturating_mul(h).saturating_mul(4);
    if rgba.len() < expected {
        return Err(format!("rgba buffer too small for {w}x{h}"));
    }
    draw_annotations(&mut rgba, w, h, boxes);
    rgba.truncate(expected);
    encode_rgba_owned(rgba, w as u32, h as u32)
}

fn draw_annotations(rgba: &mut [u8], w: usize, h: usize, boxes: &[AnnotationBox]) {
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
        let by = y0.saturating_sub(badge_h);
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
}

#[cfg(feature = "render")]
fn encode_rgba_owned(data: Vec<u8>, width: u32, height: u32) -> Result<Vec<u8>, String> {
    let img = pyro_render::RgbaImage { width, height, data };
    Ok(pyro_render::encode_png(&img))
}

#[cfg(feature = "render")]
fn encode_rgba_slice(data: &[u8], width: u32, height: u32) -> Result<Vec<u8>, String> {
    encode_rgba_owned(data.to_vec(), width, height)
}

#[cfg(not(feature = "render"))]
fn encode_rgba_owned(data: Vec<u8>, width: u32, height: u32) -> Result<Vec<u8>, String> {
    encode_rgba_slice(&data, width, height)
}

#[cfg(not(feature = "render"))]
fn encode_rgba_slice(data: &[u8], width: u32, height: u32) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(((width as usize) * (height as usize)) / 4);
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        encoder.set_filter(png::Filter::Sub);
        let mut writer = encoder.write_header().map_err(|e| format!("encode png header: {e}"))?;
        writer.write_image_data(data).map_err(|e| format!("encode png data: {e}"))?;
    }
    Ok(out)
}

#[inline]
fn fill_rect(rgba: &mut [u8], w: usize, h: usize, x0: usize, y0: usize, x1: usize, y1: usize, color: [u8; 4]) {
    let x_start = x0.min(w);
    let x_end = x1.min(w);
    let y_start = y0.min(h);
    let y_end = y1.min(h);
    if x_start >= x_end || y_start >= y_end {
        return;
    }
    let row_stride = w * 4;
    let x_start_b = x_start * 4;
    let x_end_b = x_end * 4;
    for y in y_start..y_end {
        let base = y * row_stride;
        for px in rgba[base + x_start_b..base + x_end_b].chunks_exact_mut(4) {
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
    if thickness == 0 || w == 0 || h == 0 {
        return;
    }
    let rx1 = x1.saturating_add(1);
    let ry1 = y1.saturating_add(1);
    fill_rect(rgba, w, h, x0, y0, rx1, y0.saturating_add(thickness), color);
    fill_rect(rgba, w, h, x0, ry1.saturating_sub(thickness), rx1, ry1, color);
    fill_rect(rgba, w, h, x0, y0, x0.saturating_add(thickness), ry1, color);
    fill_rect(rgba, w, h, rx1.saturating_sub(thickness), y0, rx1, ry1, color);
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
    if scale == 0 || w == 0 || h == 0 || y >= h {
        return;
    }
    let row_stride = w * 4;
    let color2 = [
        color[0], color[1], color[2], color[3], color[0], color[1], color[2], color[3],
    ];
    for (ci, ch) in text.chars().enumerate() {
        let gx = x + ci * (6 * scale);
        if gx >= w {
            break;
        }
        let glyph = glyph_5x7(ch);
        if scale == 2 && gx + 10 <= w && y + 14 <= h {
            for (row, &bits) in glyph.iter().enumerate() {
                if bits == 0 {
                    continue;
                }
                let r0 = (y + row * 2) * row_stride;
                let r1 = r0 + row_stride;
                for col in 0..5 {
                    if (bits >> (4 - col)) & 1 != 0 {
                        let px_off = (gx + col * 2) * 4;
                        rgba[r0 + px_off..r0 + px_off + 8].copy_from_slice(&color2);
                        rgba[r1 + px_off..r1 + px_off + 8].copy_from_slice(&color2);
                    }
                }
            }
        } else {
            for (row, &bits) in glyph.iter().enumerate() {
                if bits == 0 {
                    continue;
                }
                let py0 = y + row * scale;
                let py1 = (py0 + scale).min(h);
                if py0 >= py1 {
                    break;
                }
                for col in 0..5 {
                    if (bits >> (4 - col)) & 1 != 0 {
                        let px0 = gx + col * scale;
                        let px1 = (px0 + scale).min(w);
                        if px0 >= px1 {
                            continue;
                        }
                        for py in py0..py1 {
                            let off = py * row_stride;
                            for px in rgba[off + px0 * 4..off + px1 * 4].chunks_exact_mut(4) {
                                px.copy_from_slice(&color);
                            }
                        }
                    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn annotate_rgba_draws_boxes_and_encodes_valid_png() {
        let mut rgba = vec![255u8; 64 * 64 * 4];
        let boxes = vec![AnnotationBox {
            label: "@e1".into(),
            x: 10.0,
            y: 24.0,
            width: 30.0,
            height: 20.0,
        }];
        let png = annotate_rgba(&mut rgba, 64, 64, &boxes).unwrap();
        // Verify border pixel is crimson (#e11d48)
        let off = (24 * 64 + 10) * 4;
        assert_eq!(&rgba[off..off + 4], &[225, 29, 72, 255]);
        // Verify PNG decodes cleanly back to 64x64
        let decoder = png::Decoder::new(Cursor::new(&png));
        let reader = decoder.read_info().unwrap();
        assert_eq!(reader.info().width, 64);
        assert_eq!(reader.info().height, 64);
    }
}
