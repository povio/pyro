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

/// Stack-buffered wrapper around [`Xxh3`] that batches many small field writes
/// across render commands into fewer `Xxh3::update` calls while feeding the
/// exact same byte stream.
struct HashBuf {
    h: Xxh3,
    buf: [u8; 1024],
    pos: usize,
}

impl HashBuf {
    #[inline]
    fn new() -> Self {
        Self { h: Xxh3::new(), buf: [0u8; 1024], pos: 0 }
    }

    #[inline]
    fn flush(&mut self) {
        if self.pos > 0 {
            self.h.update(&self.buf[..self.pos]);
            self.pos = 0;
        }
    }

    #[inline]
    fn push(&mut self, bytes: &[u8]) {
        let len = bytes.len();
        if self.pos + len <= self.buf.len() {
            self.buf[self.pos..self.pos + len].copy_from_slice(bytes);
            self.pos += len;
        } else {
            self.flush();
            if len <= self.buf.len() {
                self.buf[..len].copy_from_slice(bytes);
                self.pos = len;
            } else {
                self.h.update(bytes);
            }
        }
    }

    #[inline]
    fn ensure(&mut self, needed: usize) {
        if self.pos + needed > self.buf.len() {
            self.flush();
        }
    }

    #[inline]
    fn push_u8(&mut self, v: u8) {
        self.ensure(1);
        self.buf[self.pos] = v;
        self.pos += 1;
    }

    #[inline]
    fn push_u32(&mut self, v: u32) {
        self.ensure(4);
        self.buf[self.pos..self.pos + 4].copy_from_slice(&v.to_le_bytes());
        self.pos += 4;
    }

    #[inline]
    fn push_u64(&mut self, v: u64) {
        self.ensure(8);
        self.buf[self.pos..self.pos + 8].copy_from_slice(&v.to_le_bytes());
        self.pos += 8;
    }

    #[inline]
    fn push_f32(&mut self, v: f32) {
        self.push_u32(v.to_bits());
    }

    #[inline]
    fn push_f64(&mut self, v: f64) {
        self.push_u64(v.to_bits());
    }

    #[inline]
    fn digest(mut self) -> u64 {
        self.flush();
        self.h.digest()
    }
}

/// Zero-allocation `fmt::Write` sink directly into a [`HashBuf`] for
/// complex/opaque types (e.g. SVG filter graphs) without allocating a `String`.
struct HashBufWriter<'a>(&'a mut HashBuf);

impl std::fmt::Write for HashBufWriter<'_> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        self.0.push(s.as_bytes());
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
    let mut h = HashBuf::new();
    h.push_u32(width);
    h.push_u32(height);
    for cmd in &scene.commands {
        match cmd {
            RenderCommand::PushLayer(c) => {
                h.ensure(8);
                let p = h.pos;
                h.buf[p..p + 4].copy_from_slice(&[1, c.fill as u8, c.blend.mix as u8, c.blend.compose as u8]);
                h.buf[p + 4..p + 8].copy_from_slice(&c.alpha.to_bits().to_le_bytes());
                h.pos = p + 8;
                affine(&mut h, &c.transform);
                path(&mut h, &c.clip);
                if c.filter.is_some() || c.backdrop_filter.is_some() {
                    let _ = write!(HashBufWriter(&mut h), "{:?}{:?}", c.filter, c.backdrop_filter);
                }
            }
            RenderCommand::PushClipLayer(c) => {
                h.push(&[2, c.fill as u8]);
                affine(&mut h, &c.transform);
                path(&mut h, &c.clip);
            }
            RenderCommand::PopLayer => h.push_u8(3),
            RenderCommand::Stroke(c) => {
                h.ensure(28);
                let p = h.pos;
                h.buf[p..p + 4].copy_from_slice(&[4, c.style.join as u8, c.style.start_cap as u8, c.style.end_cap as u8]);
                h.buf[p + 4..p + 12].copy_from_slice(&c.style.width.to_bits().to_le_bytes());
                h.buf[p + 12..p + 20].copy_from_slice(&c.style.miter_limit.to_bits().to_le_bytes());
                h.buf[p + 20..p + 28].copy_from_slice(&c.style.dash_offset.to_bits().to_le_bytes());
                h.pos = p + 28;
                for v in c.style.dash_pattern.iter() {
                    h.push_f64(*v);
                }
                affine(&mut h, &c.transform);
                paint(&mut h, &c.brush, blob_hashes);
                opt_affine(&mut h, &c.brush_transform);
                path(&mut h, &c.shape);
            }
            RenderCommand::Fill(c) => {
                h.push(&[5, c.fill as u8]);
                affine(&mut h, &c.transform);
                paint(&mut h, &c.brush, blob_hashes);
                opt_affine(&mut h, &c.brush_transform);
                path(&mut h, &c.shape);
            }
            RenderCommand::GlyphRun(c) => {
                let blob = &c.font_data.data;
                let fh = *blob_hashes.entry(blob.id()).or_insert_with(|| xxh3_64(blob.data()));
                h.ensure(18);
                let p = h.pos;
                h.buf[p] = 6;
                h.buf[p + 1] = c.hint as u8;
                h.buf[p + 2..p + 10].copy_from_slice(&fh.to_le_bytes());
                h.buf[p + 10..p + 14].copy_from_slice(&c.font_data.index.to_le_bytes());
                h.buf[p + 14..p + 18].copy_from_slice(&c.font_size.to_bits().to_le_bytes());
                h.pos = p + 18;
                for v in &c.normalized_coords {
                    h.push(&v.to_le_bytes());
                }
                h.ensure(16);
                let p = h.pos;
                h.buf[p..p + 8].copy_from_slice(&c.embolden.x.to_bits().to_le_bytes());
                h.buf[p + 8..p + 16].copy_from_slice(&c.embolden.y.to_bits().to_le_bytes());
                h.pos = p + 16;
                match &c.style {
                    peniko::Style::Fill(f) => h.push(&[0, *f as u8]),
                    peniko::Style::Stroke(s) => {
                        h.ensure(28);
                        let p = h.pos;
                        h.buf[p..p + 4].copy_from_slice(&[1, s.join as u8, s.start_cap as u8, s.end_cap as u8]);
                        h.buf[p + 4..p + 12].copy_from_slice(&s.width.to_bits().to_le_bytes());
                        h.buf[p + 12..p + 20].copy_from_slice(&s.miter_limit.to_bits().to_le_bytes());
                        h.buf[p + 20..p + 28].copy_from_slice(&s.dash_offset.to_bits().to_le_bytes());
                        h.pos = p + 28;
                        for v in s.dash_pattern.iter() {
                            h.push_f64(*v);
                        }
                    }
                }
                paint(&mut h, &c.brush, blob_hashes);
                h.push_f32(c.brush_alpha);
                affine(&mut h, &c.transform);
                opt_affine(&mut h, &c.glyph_transform);
                for g in &c.glyphs {
                    h.ensure(12);
                    let p = h.pos;
                    h.buf[p..p + 4].copy_from_slice(&g.id.to_le_bytes());
                    h.buf[p + 4..p + 8].copy_from_slice(&g.x.to_bits().to_le_bytes());
                    h.buf[p + 8..p + 12].copy_from_slice(&g.y.to_bits().to_le_bytes());
                    h.pos = p + 12;
                }
            }
            RenderCommand::BoxShadow(c) => {
                h.ensure(49);
                let p = h.pos;
                h.buf[p] = 7;
                h.buf[p + 1..p + 9].copy_from_slice(&c.rect.x0.to_bits().to_le_bytes());
                h.buf[p + 9..p + 17].copy_from_slice(&c.rect.y0.to_bits().to_le_bytes());
                h.buf[p + 17..p + 25].copy_from_slice(&c.rect.x1.to_bits().to_le_bytes());
                h.buf[p + 25..p + 33].copy_from_slice(&c.rect.y1.to_bits().to_le_bytes());
                h.buf[p + 33..p + 41].copy_from_slice(&c.radius.to_bits().to_le_bytes());
                h.buf[p + 41..p + 49].copy_from_slice(&c.std_dev.to_bits().to_le_bytes());
                h.pos = p + 49;
                affine(&mut h, &c.transform);
                color(&mut h, &c.brush);
            }
        }
    }
    h.digest()
}

#[inline]
fn affine(h: &mut HashBuf, a: &Affine) {
    let c = a.as_coeffs();
    h.ensure(48);
    let p = h.pos;
    for i in 0..6 {
        h.buf[p + i * 8..p + (i + 1) * 8].copy_from_slice(&c[i].to_bits().to_le_bytes());
    }
    h.pos = p + 48;
}

#[inline]
fn opt_affine(h: &mut HashBuf, a: &Option<Affine>) {
    match a {
        Some(a) => {
            let c = a.as_coeffs();
            h.ensure(49);
            let p = h.pos;
            h.buf[p] = 1;
            for i in 0..6 {
                h.buf[p + 1 + i * 8..p + 1 + (i + 1) * 8].copy_from_slice(&c[i].to_bits().to_le_bytes());
            }
            h.pos = p + 49;
        }
        None => h.push_u8(0),
    }
}

#[inline]
fn color(h: &mut HashBuf, c: &Color) {
    h.ensure(16);
    let p = h.pos;
    for i in 0..4 {
        h.buf[p + i * 4..p + (i + 1) * 4].copy_from_slice(&c.components[i].to_bits().to_le_bytes());
    }
    h.pos = p + 16;
}

/// Blobs [`scene_hash`] remembers the hash of, at most.
const BLOB_HASHES: usize = 4096;

fn paint<S: std::hash::BuildHasher>(h: &mut HashBuf, p: &Paint, blob_hashes: &mut HashMap<u64, u64, S>) {
    match p {
        Paint::Solid(c) => {
            h.ensure(17);
            let pos = h.pos;
            h.buf[pos] = 0;
            for i in 0..4 {
                h.buf[pos + 1 + i * 4..pos + 5 + i * 4].copy_from_slice(&c.components[i].to_bits().to_le_bytes());
            }
            h.pos = pos + 17;
        }
        Paint::Gradient(g) => {
            h.push(&[1, g.extend as u8, g.interpolation_cs as u8, g.hue_direction as u8]);
            match &g.kind {
                GradientKind::Linear(l) => {
                    h.push_u8(0);
                    for v in [l.start.x, l.start.y, l.end.x, l.end.y] {
                        h.push_f64(v);
                    }
                }
                GradientKind::Radial(r) => {
                    h.push_u8(1);
                    for v in [r.start_center.x, r.start_center.y, r.end_center.x, r.end_center.y] {
                        h.push_f64(v);
                    }
                    h.push_f32(r.start_radius);
                    h.push_f32(r.end_radius);
                }
                GradientKind::Sweep(s) => {
                    h.push_u8(2);
                    for v in [s.center.x, s.center.y] {
                        h.push_f64(v);
                    }
                    h.push_f32(s.start_angle);
                    h.push_f32(s.end_angle);
                }
            }
            h.push_u32(g.stops.0.len() as u32);
            for stop in &g.stops.0 {
                h.ensure(21);
                let pos = h.pos;
                h.buf[pos..pos + 4].copy_from_slice(&stop.offset.to_bits().to_le_bytes());
                for (ci, c) in stop.color.components.into_iter().enumerate() {
                    h.buf[pos + 4 + ci * 4..pos + 8 + ci * 4].copy_from_slice(&c.to_bits().to_le_bytes());
                }
                h.buf[pos + 20] = stop.color.cs as u8;
                h.pos = pos + 21;
            }
        }
        Paint::Image(i) => {
            let blob = &i.image.data;
            let ih = *blob_hashes.entry(blob.id()).or_insert_with(|| xxh3_64(blob.data()));
            h.ensure(16);
            let pos = h.pos;
            h.buf[pos..pos + 4].copy_from_slice(&[2, i.sampler.x_extend as u8, i.sampler.y_extend as u8, i.sampler.quality as u8]);
            h.buf[pos + 4..pos + 8].copy_from_slice(&i.sampler.alpha.to_bits().to_le_bytes());
            h.buf[pos + 8..pos + 16].copy_from_slice(&ih.to_le_bytes());
            h.pos = pos + 16;
        }
        Paint::Resource(r) => {
            h.push_u8(3);
            let _ = write!(HashBufWriter(h), "{r:?}");
        }
        // Opaque backend-specific paint: hash identity only.
        Paint::Custom(c) => {
            h.push_u8(4);
            h.push(&(Arc::as_ptr(c) as *const u8 as usize).to_le_bytes());
        }
    }
}

fn path(h: &mut HashBuf, p: &BezPath) {
    for el in p.elements() {
        // Max single PathEl is 1 + 6 * 8 = 49 bytes.
        h.ensure(49);
        let pos = h.pos;
        match *el {
            PathEl::MoveTo(pt) => {
                h.buf[pos] = 0;
                h.buf[pos + 1..pos + 9].copy_from_slice(&pt.x.to_bits().to_le_bytes());
                h.buf[pos + 9..pos + 17].copy_from_slice(&pt.y.to_bits().to_le_bytes());
                h.pos = pos + 17;
            }
            PathEl::LineTo(pt) => {
                h.buf[pos] = 1;
                h.buf[pos + 1..pos + 9].copy_from_slice(&pt.x.to_bits().to_le_bytes());
                h.buf[pos + 9..pos + 17].copy_from_slice(&pt.y.to_bits().to_le_bytes());
                h.pos = pos + 17;
            }
            PathEl::QuadTo(a, b) => {
                h.buf[pos] = 2;
                h.buf[pos + 1..pos + 9].copy_from_slice(&a.x.to_bits().to_le_bytes());
                h.buf[pos + 9..pos + 17].copy_from_slice(&a.y.to_bits().to_le_bytes());
                h.buf[pos + 17..pos + 25].copy_from_slice(&b.x.to_bits().to_le_bytes());
                h.buf[pos + 25..pos + 33].copy_from_slice(&b.y.to_bits().to_le_bytes());
                h.pos = pos + 33;
            }
            PathEl::CurveTo(a, b, c) => {
                h.buf[pos] = 3;
                h.buf[pos + 1..pos + 9].copy_from_slice(&a.x.to_bits().to_le_bytes());
                h.buf[pos + 9..pos + 17].copy_from_slice(&a.y.to_bits().to_le_bytes());
                h.buf[pos + 17..pos + 25].copy_from_slice(&b.x.to_bits().to_le_bytes());
                h.buf[pos + 25..pos + 33].copy_from_slice(&b.y.to_bits().to_le_bytes());
                h.buf[pos + 33..pos + 41].copy_from_slice(&c.x.to_bits().to_le_bytes());
                h.buf[pos + 41..pos + 49].copy_from_slice(&c.y.to_bits().to_le_bytes());
                h.pos = pos + 49;
            }
            PathEl::ClosePath => {
                h.buf[pos] = 4;
                h.pos = pos + 1;
            }
        }
    }
}
