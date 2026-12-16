//! Display-list hash: equal hashes mean the same pixels for one backend, so a
//! match whose hash equals the baseline's skips raster and compare.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::Arc;

use anyrender::recording::{RenderCommand, Scene};
use anyrender::Paint;
use kurbo::{Affine, BezPath, PathEl};
use peniko::{Color, GradientKind};
use xxhash_rust::xxh3::{xxh3_64, Xxh3};

/// Zero-allocation `fmt::Write` sink directly into an `Xxh3` hasher for
/// complex/opaque types (e.g. SVG filter graphs) without allocating a `String`.
struct Xxh3Writer<'a>(&'a mut Xxh3);

impl std::fmt::Write for Xxh3Writer<'_> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        self.0.update(s.as_bytes());
        Ok(())
    }
}

/// Hash of every command of `scene` and the image size. Glyph fonts and
/// images are hashed by content, memoized per blob in `blob_hashes` (a blob's
/// id is unique and its bytes never change), so the hash is stable across
/// processes and can be stored with a baseline. Before images were memoized,
/// a page showing a 6168x3600 image spent 4 ms of every frame hashing its
/// 89 MB of pixels (a tenth of a 3840x2160 frame's CPU time).
pub fn scene_hash<S: std::hash::BuildHasher>(
    scene: &Scene,
    width: u32,
    height: u32,
    blob_hashes: &mut HashMap<u64, u64, S>,
) -> u64 {
    // Every new canvas bitmap or decoded image is a new blob: forget them now and then.
    if blob_hashes.len() > BLOB_HASHES {
        blob_hashes.clear();
    }
    let mut h = Xxh3::new();
    h.update(&width.to_le_bytes());
    h.update(&height.to_le_bytes());
    for cmd in &scene.commands {
        match cmd {
            RenderCommand::PushLayer(c) => {
                h.update(&[1, c.fill as u8, c.blend.mix as u8, c.blend.compose as u8]);
                h.update(&c.alpha.to_bits().to_le_bytes());
                affine(&mut h, &c.transform);
                path(&mut h, &c.clip);
                if c.filter.is_some() || c.backdrop_filter.is_some() {
                    let _ = write!(Xxh3Writer(&mut h), "{:?}{:?}", c.filter, c.backdrop_filter);
                }
            }
            RenderCommand::PushClipLayer(c) => {
                h.update(&[2, c.fill as u8]);
                affine(&mut h, &c.transform);
                path(&mut h, &c.clip);
            }
            RenderCommand::PopLayer => h.update(&[3]),
            RenderCommand::Stroke(c) => {
                let mut hdr = [0u8; 28];
                hdr[0..4].copy_from_slice(&[4, c.style.join as u8, c.style.start_cap as u8, c.style.end_cap as u8]);
                hdr[4..12].copy_from_slice(&c.style.width.to_bits().to_le_bytes());
                hdr[12..20].copy_from_slice(&c.style.miter_limit.to_bits().to_le_bytes());
                hdr[20..28].copy_from_slice(&c.style.dash_offset.to_bits().to_le_bytes());
                h.update(&hdr);
                for v in c.style.dash_pattern.iter() {
                    h.update(&v.to_bits().to_le_bytes());
                }
                affine(&mut h, &c.transform);
                paint(&mut h, &c.brush, blob_hashes);
                opt_affine(&mut h, &c.brush_transform);
                path(&mut h, &c.shape);
            }
            RenderCommand::Fill(c) => {
                h.update(&[5, c.fill as u8]);
                affine(&mut h, &c.transform);
                paint(&mut h, &c.brush, blob_hashes);
                opt_affine(&mut h, &c.brush_transform);
                path(&mut h, &c.shape);
            }
            RenderCommand::GlyphRun(c) => {
                h.update(&[6, c.hint as u8]);
                let blob = &c.font_data.data;
                let fh = *blob_hashes.entry(blob.id()).or_insert_with(|| xxh3_64(blob.data()));
                h.update(&fh.to_le_bytes());
                h.update(&c.font_data.index.to_le_bytes());
                h.update(&c.font_size.to_bits().to_le_bytes());
                for v in &c.normalized_coords {
                    h.update(&v.to_le_bytes());
                }
                h.update(&c.embolden.x.to_bits().to_le_bytes());
                h.update(&c.embolden.y.to_bits().to_le_bytes());
                match &c.style {
                    peniko::Style::Fill(f) => h.update(&[0, *f as u8]),
                    peniko::Style::Stroke(s) => {
                        h.update(&[1, s.join as u8, s.start_cap as u8, s.end_cap as u8]);
                        for v in [s.width, s.miter_limit, s.dash_offset] {
                            h.update(&v.to_bits().to_le_bytes());
                        }
                        for v in s.dash_pattern.iter() {
                            h.update(&v.to_bits().to_le_bytes());
                        }
                    }
                }
                paint(&mut h, &c.brush, blob_hashes);
                h.update(&c.brush_alpha.to_bits().to_le_bytes());
                affine(&mut h, &c.transform);
                opt_affine(&mut h, &c.glyph_transform);
                let mut gbuf = [0u8; 240]; // 20 glyphs * 12 bytes
                let mut gpos = 0usize;
                for g in &c.glyphs {
                    gbuf[gpos..gpos + 4].copy_from_slice(&g.id.to_le_bytes());
                    gbuf[gpos + 4..gpos + 8].copy_from_slice(&g.x.to_bits().to_le_bytes());
                    gbuf[gpos + 8..gpos + 12].copy_from_slice(&g.y.to_bits().to_le_bytes());
                    gpos += 12;
                    if gpos == gbuf.len() {
                        h.update(&gbuf);
                        gpos = 0;
                    }
                }
                if gpos > 0 {
                    h.update(&gbuf[..gpos]);
                }
            }
            RenderCommand::BoxShadow(c) => {
                let mut buf = [0u8; 49];
                buf[0] = 7;
                for (i, v) in [c.rect.x0, c.rect.y0, c.rect.x1, c.rect.y1, c.radius, c.std_dev].into_iter().enumerate() {
                    buf[1 + i * 8..1 + (i + 1) * 8].copy_from_slice(&v.to_bits().to_le_bytes());
                }
                h.update(&buf);
                affine(&mut h, &c.transform);
                color(&mut h, &c.brush);
            }
        }
    }
    h.digest()
}

#[inline]
fn affine(h: &mut Xxh3, a: &Affine) {
    let c = a.as_coeffs();
    let mut buf = [0u8; 48];
    for i in 0..6 {
        buf[i * 8..(i + 1) * 8].copy_from_slice(&c[i].to_bits().to_le_bytes());
    }
    h.update(&buf);
}

#[inline]
fn opt_affine(h: &mut Xxh3, a: &Option<Affine>) {
    match a {
        Some(a) => {
            let c = a.as_coeffs();
            let mut buf = [0u8; 49];
            buf[0] = 1;
            for i in 0..6 {
                buf[1 + i * 8..1 + (i + 1) * 8].copy_from_slice(&c[i].to_bits().to_le_bytes());
            }
            h.update(&buf);
        }
        None => h.update(&[0]),
    }
}

#[inline]
fn color(h: &mut Xxh3, c: &Color) {
    let mut buf = [0u8; 16];
    for i in 0..4 {
        buf[i * 4..(i + 1) * 4].copy_from_slice(&c.components[i].to_bits().to_le_bytes());
    }
    h.update(&buf);
}

/// Blobs [`scene_hash`] remembers the hash of, at most.
const BLOB_HASHES: usize = 4096;

fn paint<S: std::hash::BuildHasher>(h: &mut Xxh3, p: &Paint, blob_hashes: &mut HashMap<u64, u64, S>) {
    match p {
        Paint::Solid(c) => {
            h.update(&[0]);
            color(h, c);
        }
        Paint::Gradient(g) => {
            h.update(&[1, g.extend as u8, g.interpolation_cs as u8, g.hue_direction as u8]);
            match &g.kind {
                GradientKind::Linear(l) => {
                    h.update(&[0]);
                    for v in [l.start.x, l.start.y, l.end.x, l.end.y] {
                        h.update(&v.to_bits().to_le_bytes());
                    }
                }
                GradientKind::Radial(r) => {
                    h.update(&[1]);
                    for v in [r.start_center.x, r.start_center.y, r.end_center.x, r.end_center.y] {
                        h.update(&v.to_bits().to_le_bytes());
                    }
                    h.update(&r.start_radius.to_bits().to_le_bytes());
                    h.update(&r.end_radius.to_bits().to_le_bytes());
                }
                GradientKind::Sweep(s) => {
                    h.update(&[2]);
                    for v in [s.center.x, s.center.y] {
                        h.update(&v.to_bits().to_le_bytes());
                    }
                    h.update(&s.start_angle.to_bits().to_le_bytes());
                    h.update(&s.end_angle.to_bits().to_le_bytes());
                }
            }
            h.update(&(g.stops.0.len() as u32).to_le_bytes());
            let mut sbuf = [0u8; 210]; // 10 stops * 21 bytes
            let mut spos = 0usize;
            for stop in &g.stops.0 {
                sbuf[spos..spos + 4].copy_from_slice(&stop.offset.to_bits().to_le_bytes());
                for (ci, c) in stop.color.components.into_iter().enumerate() {
                    sbuf[spos + 4 + ci * 4..spos + 8 + ci * 4].copy_from_slice(&c.to_bits().to_le_bytes());
                }
                sbuf[spos + 20] = stop.color.cs as u8;
                spos += 21;
                if spos == sbuf.len() {
                    h.update(&sbuf);
                    spos = 0;
                }
            }
            if spos > 0 {
                h.update(&sbuf[..spos]);
            }
        }
        Paint::Image(i) => {
            h.update(&[2, i.sampler.x_extend as u8, i.sampler.y_extend as u8, i.sampler.quality as u8]);
            h.update(&i.sampler.alpha.to_bits().to_le_bytes());
            let blob = &i.image.data;
            let ih = *blob_hashes.entry(blob.id()).or_insert_with(|| xxh3_64(blob.data()));
            h.update(&ih.to_le_bytes());
        }
        Paint::Resource(r) => {
            h.update(&[3]);
            let _ = write!(Xxh3Writer(h), "{r:?}");
        }
        // Opaque backend-specific paint: hash identity only.
        Paint::Custom(c) => {
            h.update(&[4]);
            h.update(&(Arc::as_ptr(c) as *const u8 as usize).to_le_bytes());
        }
    }
}

fn path(h: &mut Xxh3, p: &BezPath) {
    let mut buf = [0u8; 256];
    let mut pos = 0usize;
    let flush = |h: &mut Xxh3, buf: &[u8], pos: &mut usize| {
        if *pos > 0 {
            h.update(&buf[..*pos]);
            *pos = 0;
        }
    };
    for el in p.elements() {
        // Max single PathEl is 1 + 6 * 8 = 49 bytes.
        if pos + 49 > buf.len() {
            flush(h, &buf, &mut pos);
        }
        match *el {
            PathEl::MoveTo(p) => {
                buf[pos] = 0;
                buf[pos + 1..pos + 9].copy_from_slice(&p.x.to_bits().to_le_bytes());
                buf[pos + 9..pos + 17].copy_from_slice(&p.y.to_bits().to_le_bytes());
                pos += 17;
            }
            PathEl::LineTo(p) => {
                buf[pos] = 1;
                buf[pos + 1..pos + 9].copy_from_slice(&p.x.to_bits().to_le_bytes());
                buf[pos + 9..pos + 17].copy_from_slice(&p.y.to_bits().to_le_bytes());
                pos += 17;
            }
            PathEl::QuadTo(a, b) => {
                buf[pos] = 2;
                buf[pos + 1..pos + 9].copy_from_slice(&a.x.to_bits().to_le_bytes());
                buf[pos + 9..pos + 17].copy_from_slice(&a.y.to_bits().to_le_bytes());
                buf[pos + 17..pos + 25].copy_from_slice(&b.x.to_bits().to_le_bytes());
                buf[pos + 25..pos + 33].copy_from_slice(&b.y.to_bits().to_le_bytes());
                pos += 33;
            }
            PathEl::CurveTo(a, b, c) => {
                buf[pos] = 3;
                buf[pos + 1..pos + 9].copy_from_slice(&a.x.to_bits().to_le_bytes());
                buf[pos + 9..pos + 17].copy_from_slice(&a.y.to_bits().to_le_bytes());
                buf[pos + 17..pos + 25].copy_from_slice(&b.x.to_bits().to_le_bytes());
                buf[pos + 25..pos + 33].copy_from_slice(&b.y.to_bits().to_le_bytes());
                buf[pos + 33..pos + 41].copy_from_slice(&c.x.to_bits().to_le_bytes());
                buf[pos + 41..pos + 49].copy_from_slice(&c.y.to_bits().to_le_bytes());
                pos += 49;
            }
            PathEl::ClosePath => {
                buf[pos] = 4;
                pos += 1;
            }
        }
    }
    flush(h, &buf, &mut pos);
}
