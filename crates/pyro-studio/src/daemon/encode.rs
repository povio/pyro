//! Tile encodings. All take a tight straight-RGBA8 tile (`w * h * 4` bytes).
//!
//! `rle` is written for UI content (flat fills, borders, text on a flat background): the tile is
//! walked in raster order as `u32` pixels and cut into ops `kind, varint n, [literal pixels]`:
//! kind 0 = `n` literal pixels follow; kind 1 = `n` pixels equal to the pixel one row above (a run
//! never leaves its row, so a client can `copyWithin`); kind 2 = `n` pixels equal to the previous
//! pixel in raster order (`fill`). Runs shorter than [`MIN_RUN`] are folded into literals.

use std::io::{Read, Write};

const MIN_RUN: usize = 4;

fn px(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([b[i * 4], b[i * 4 + 1], b[i * 4 + 2], b[i * 4 + 3]])
}

fn varint(out: &mut Vec<u8>, mut n: usize) {
    while n >= 0x80 {
        out.push((n & 0x7f) as u8 | 0x80);
        n >>= 7;
    }
    out.push(n as u8);
}

pub fn rle_encode(tile: &[u8], w: u32, h: u32, out: &mut Vec<u8>) {
    let (w, h) = (w as usize, h as usize);
    let n = w * h;
    debug_assert_eq!(tile.len(), n * 4);
    let mut i = 0;
    let mut lit_start = 0;
    let flush = |out: &mut Vec<u8>, from: usize, to: usize| {
        if to > from {
            out.push(0);
            varint(out, to - from);
            out.extend_from_slice(&tile[from * 4..to * 4]);
        }
    };
    while i < n {
        let x = i % w;
        let p = px(tile, i);
        // Longest run of "same as above" (inside this row) and of "same as left".
        let mut up = 0;
        if i >= w && p == px(tile, i - w) {
            let max = w - x;
            while up < max && px(tile, i + up) == px(tile, i + up - w) {
                up += 1;
            }
        }
        let mut left = 0;
        if i > 0 && p == px(tile, i - 1) {
            while i + left < n && px(tile, i + left) == px(tile, i - 1) {
                left += 1;
            }
        }
        let (kind, run) = if left >= up { (2u8, left) } else { (1u8, up) };
        if run >= MIN_RUN {
            flush(out, lit_start, i);
            out.push(kind);
            varint(out, run);
            i += run;
            lit_start = i;
        } else {
            i += 1;
        }
    }
    flush(out, lit_start, n);
}

pub fn rle_decode(data: &[u8], w: u32, h: u32) -> Result<Vec<u8>, String> {
    let (w, h) = (w as usize, h as usize);
    let mut out = vec![0u8; w * h * 4];
    let (mut o, mut i) = (0, 0);
    while o < data.len() {
        let kind = data[o];
        o += 1;
        let (mut n, mut shift) = (0usize, 0);
        loop {
            let b = *data.get(o).ok_or("truncated varint")?;
            o += 1;
            n |= ((b & 0x7f) as usize) << shift;
            shift += 7;
            if b & 0x80 == 0 {
                break;
            }
        }
        if i + n > w * h {
            return Err("run past the end".into());
        }
        match kind {
            0 => {
                let src = data.get(o..o + n * 4).ok_or("truncated literal")?;
                out[i * 4..(i + n) * 4].copy_from_slice(src);
                o += n * 4;
            }
            1 => {
                if i < w || i % w + n > w {
                    return Err("bad up run".into());
                }
                out.copy_within((i - w) * 4..(i - w + n) * 4, i * 4);
            }
            2 => {
                if i == 0 {
                    return Err("left run at 0".into());
                }
                let p: [u8; 4] = out[(i - 1) * 4..i * 4].try_into().unwrap();
                for k in 0..n {
                    out[(i + k) * 4..(i + k + 1) * 4].copy_from_slice(&p);
                }
            }
            _ => return Err("unknown op".into()),
        }
        i += n;
    }
    if i != w * h {
        return Err("short".into());
    }
    Ok(out)
}

pub fn deflate_encode(tile: &[u8], out: &mut Vec<u8>) {
    let mut e = flate2::write::DeflateEncoder::new(std::mem::take(out), flate2::Compression::fast());
    let _ = e.write_all(tile);
    *out = e.finish().unwrap_or_default();
}

pub fn deflate_decode(data: &[u8]) -> Result<Vec<u8>, String> {
    let mut v = Vec::new();
    flate2::read::DeflateDecoder::new(data).read_to_end(&mut v).map_err(|e| e.to_string())?;
    Ok(v)
}

pub fn png_encode(tile: &[u8], w: u32, h: u32, out: &mut Vec<u8>) {
    let mut enc = png::Encoder::new(&mut *out, w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    enc.set_filter(png::Filter::Up);
    if let Ok(mut wr) = enc.write_header() {
        let _ = wr.write_image_data(tile);
    }
}

pub fn png_decode(data: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let mut r = png::Decoder::new(std::io::Cursor::new(data)).read_info().map_err(|e| e.to_string())?;
    let mut buf = vec![0u8; r.output_buffer_size().ok_or("size")?];
    let info = r.next_frame(&mut buf).map_err(|e| e.to_string())?;
    buf.truncate(info.buffer_size());
    Ok((info.width, info.height, buf))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ui_tile(w: u32, h: u32) -> Vec<u8> {
        let mut v = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let p: [u8; 4] = if x < 3 || y < 3 {
                    [200, 0, 0, 255]
                } else if (x / 5 + y / 7) % 11 == 0 {
                    [x as u8, y as u8, (x ^ y) as u8, 255]
                } else {
                    [255, 255, 255, 255]
                };
                v.extend_from_slice(&p);
            }
        }
        v
    }

    #[test]
    fn rle_round_trips_and_shrinks_ui() {
        for (w, h) in [(1, 1), (7, 3), (64, 64), (300, 40)] {
            let t = ui_tile(w, h);
            let mut out = Vec::new();
            rle_encode(&t, w, h, &mut out);
            assert_eq!(rle_decode(&out, w, h).unwrap(), t, "{w}x{h}");
            if w * h > 1000 {
                assert!(out.len() < t.len() / 3, "{} vs {}", out.len(), t.len());
            }
        }
    }

    #[test]
    fn rle_handles_noise_and_flat() {
        let noise: Vec<u8> = (0..4096u32).flat_map(|i| (i.wrapping_mul(2654435761)).to_le_bytes()).collect();
        let mut out = Vec::new();
        rle_encode(&noise, 64, 64, &mut out);
        assert_eq!(rle_decode(&out, 64, 64).unwrap(), noise);
        let flat = vec![9u8; 100 * 100 * 4];
        out.clear();
        rle_encode(&flat, 100, 100, &mut out);
        assert!(out.len() < 40);
        assert_eq!(rle_decode(&out, 100, 100).unwrap(), flat);
    }

    #[test]
    fn rle_rejects_garbage() {
        assert!(rle_decode(&[1, 5], 4, 4).is_err());
        assert!(rle_decode(&[0, 200], 4, 4).is_err());
    }

    #[test]
    fn deflate_and_png_round_trip() {
        let t = ui_tile(120, 50);
        let mut d = Vec::new();
        deflate_encode(&t, &mut d);
        assert_eq!(deflate_decode(&d).unwrap(), t);
        let mut p = Vec::new();
        png_encode(&t, 120, 50, &mut p);
        let (w, h, px) = png_decode(&p).unwrap();
        assert_eq!((w, h), (120, 50));
        assert_eq!(px, t);
    }
}
