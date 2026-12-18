use blitz_dom::{BaseDocument, NodeId};
use pyro_dom::geometry::TransitionFrame;
use rustc_hash::FxHashMap;

pub(super) struct Resolved {
    live: FxHashMap<(NodeId, bool), blitz_dom::view_transition::Raster>,
    path: Vec<NodeId>,
    installed: bool,
    pub frame: TransitionFrame,
    pub origin: NodeId,
    pub targets: Vec<Option<(NodeId, bool)>>,
}

pub(super) fn resolve_document(
    frames: &[TransitionFrame], document: &str, lookup: impl Fn(u64) -> Option<NodeId>, out: &mut Vec<Resolved>,
) {
    if document.is_empty() || frames.len() > 16 { return; }
    for frame in frames.iter().filter(|f| f.document == document) {
        if frame.old.len() > 256 || frame.new.len() > 256 || frame.samples.len() > 1024 { continue; }
        let Some(origin) = lookup(frame.root) else { continue };
        let targets = frame.new.iter().map(|item| {
            let is_bd = (item.key & super::BACKDROP_KEY_BIT) != 0;
            lookup(item.key & !super::BACKDROP_KEY_BIT).map(|id| (id, is_bd))
        }).collect();
        out.push(Resolved { origin, frame: frame.clone(), targets, path: Vec::new(), installed: false, live: Default::default() });
    }
}

pub(super) fn resolve_children(doc: &BaseDocument, frames: &[TransitionFrame], out: &mut Vec<Resolved>, left: &mut usize, depth: usize) {
    if frames.len() > 16 || depth >= 64 { return; }
    let Some(remaining) = left.checked_sub(doc.tree().len().max(1)) else { *left = 0; return };
    *left = remaining;
    if depth != 0 && frames.iter().any(|f| f.document == doc.snapshot_nonce()) {
        let keys: FxHashMap<_, _> = doc.engine_nodes("data-pyro-key").into_iter()
            .filter_map(|id| Some((doc.engine_attr(id,"data-pyro-key")?.parse::<u64>().ok()?, id))).collect();
        resolve_document(frames, doc.snapshot_nonce(), |key| keys.get(&key).copied(), out);
    }
    for owner in doc.sub_document_node_ids() {
        if *left == 0 { break; }
        if let Some(child) = doc.subdoc(owner) {
            let start = out.len();
            resolve_children(&child.inner(), frames, out, left, depth + 1);
            for scope in &mut out[start..] { scope.path.push(owner); }
        }
    }
}

fn with_doc(doc: &mut BaseDocument, path: &[NodeId], action: impl FnOnce(&mut BaseDocument)) {
    match path.split_last() {
        None => action(doc),
        Some((owner, rest)) => if let Some(child) = doc.subdoc_mut(*owner) { with_doc(&mut child.inner_mut(), rest, action); },
    }
}

impl Resolved {
    pub(super) fn depth(&self, doc: &BaseDocument) -> (usize, usize) {
        fn origin_depth(doc: &BaseDocument, path: &[NodeId], origin: NodeId) -> usize {
            match path.split_last() {
                None => {
                    let mut d = 0usize;
                    let mut cur = doc.get_node(origin).and_then(|n| n.parent);
                    while let Some(id) = cur {
                        d += 1;
                        if d > 1024 { break; }
                        cur = doc.get_node(id).and_then(|n| n.parent);
                    }
                    d
                }
                Some((owner, rest)) => doc
                    .subdoc(*owner)
                    .map_or(0, |child| origin_depth(&child.inner(), rest, origin)),
            }
        }
        (self.path.len(), origin_depth(doc, &self.path, self.origin))
    }

    pub(super) fn capture_with_allowance(
        &mut self,
        doc: &mut BaseDocument,
        allowance: &mut pyro_dom::geometry::TransitionAllowance,
        recordings: &mut usize,
        threshold: Option<u8>,
    ) {
        with_doc(doc, &self.path, |doc| {
            if allowance.work == 0 || allowance.pixels == 0 {
                self.live = Default::default();
                return;
            }
            let phases: Vec<_> = self.frame.new.iter().zip(&self.targets).filter_map(|(item, target)| target.map(|_| super::transition_phase(item.transform))).collect();
            let transforms: Vec<_> = self.frame.new.iter().zip(&self.targets).filter_map(|(item, target)| target.map(|_| item.transform)).collect();
            self.live = record_live(doc, &self.targets, &phases, &transforms, allowance, recordings, threshold).unwrap_or_default();
        });
    }

    pub(super) fn capture(&mut self, doc: &mut BaseDocument, recordings: &mut usize, threshold: Option<u8>) {
        with_doc(doc, &self.path, |doc| {
            self.live = self.frame.job.as_ref().and_then(|job| {
                let mut allowance = job.remaining.lock().unwrap();
                if allowance.work == 0 || allowance.pixels == 0 { return None; }
                let before = allowance.work;
                let phases: Vec<_> = self.frame.new.iter().zip(&self.targets).filter_map(|(item,target)|target.map(|_|super::transition_phase(item.transform))).collect();
                let transforms: Vec<_> = self.frame.new.iter().zip(&self.targets).filter_map(|(item,target)|target.map(|_|item.transform)).collect();
                let result = record_live(doc, &self.targets, &phases, &transforms, &mut allowance, recordings, threshold);
                if result.is_none() { job.lease.debit_failure((before - allowance.work).max(1)); allowance.work = 0; }
                result
            }).unwrap_or_default();
        });
    }

    pub(super) fn install(&mut self, doc: &mut BaseDocument) {
        use blitz_dom::view_transition::{Geometry, Participant, Raster};
        let frame = &self.frame;
        let origin = self.origin;
        let live = &mut self.live;
        let top_level = self.path.is_empty();
        with_doc(doc, &self.path, |doc| {
            // The root's image is painted over the canvas's opaque base colour (white, or Chrome's dark
            // Canvas for a dark colour scheme), not the page showing through it: the document of a
            // top-level browsing context only. A child frame's canvas stays transparent (Chrome; WPT
            // css-view-transitions `snapshot-containing-block-static-iframe`, `transition-in-empty-iframe`).
            let base = (top_level && doc.try_root_element().is_some_and(|root| root.id == origin))
                .then(|| if doc.page_color_scheme_is_dark() { [18, 18, 18] } else { [255; 3] });
            let opaque = |raster: Raster, key: u64| match base {
                Some(base) if key == frame.root => Raster { pixels: under_base(&raster.pixels, base), ..raster },
                _ => raster,
            };
            if frame.new.is_empty() && !(top_level && doc.try_root_element().is_some_and(|root| root.id == origin)) {
                if let Some(paused) = frame.paused.as_deref() {
                    let raster = match paused.rgba.as_ref() {
                        Some(pixels) => opaque(Raster { pixels: pixels.clone(), ink: paused.ink, size: paused.size, raster_size: paused.raster_size }, paused.key),
                        None => Raster { pixels: std::sync::Arc::new(Vec::new()), ink: [0.0; 4], size: paused.size, raster_size: (0, 0) },
                    };
                    self.installed = doc.install_paused_transition_scope(origin, paused.size, paused.transform, raster);
                    return;
                }
            }
            let mut groups = Vec::<Participant>::new();
            let mut indices = FxHashMap::default();
            let mut rasters = Vec::new();
            for (items, before) in [(&frame.old, true), (&frame.new, false)] {
                for (offset, item) in items.iter().enumerate() {
                    let auto = item.name == "match-element";
                    let index = *indices.entry((&item.name, auto.then_some(item.key))).or_insert_with(|| {
                        rasters.push((None, None));
                        groups.push(Participant {
                            name: if auto { format!("-ua-vt-{}", item.key) } else { item.name.clone() },
                            target: None,
                            target_is_backdrop: false,
                            old: None,
                            new: None,
                            containing_group: None,
                            children_border: String::new(),
                            old_children_border: String::new(),
                            children_border_insets: [0.0, 0.0],
                        });
                        groups.len()-1
                    });
                    let part = &mut groups[index];
                    let geometry = Some(Geometry { size: item.size, transform: item.transform, transform_3d: item.transform_3d });
                    if before {
                        part.old = geometry;
                        if part.containing_group.is_none() {
                            part.containing_group = item.containing_group.clone();
                        }
                        if part.children_border.is_empty() && !item.children_border.is_empty() {
                            part.children_border = item.children_border.clone();
                            part.old_children_border = item.children_border.clone();
                            part.children_border_insets = item.children_border_insets;
                        }
                        rasters[index].0 = item.rgba.as_ref().map(|pixels| opaque(Raster { pixels: pixels.clone(), ink: item.ink, size: item.size, raster_size: item.raster_size }, item.key));
                    } else {
                        part.new = geometry;
                        if let Some((tid, is_bd)) = self.targets[offset] {
                            part.target = Some(tid);
                            part.target_is_backdrop = is_bd;
                            rasters[index].1 = live.remove(&(tid, is_bd)).map(|raster| opaque(raster, item.key));
                        }
                        part.containing_group = item.containing_group.clone();
                        if !item.children_border.is_empty() {
                            part.children_border = item.children_border.clone();
                            part.children_border_insets = item.children_border_insets;
                        }
                    }
                }
            }
            let mut old_styles = Vec::new();
            let mut old_classes = Vec::new();
            for item in frame.old.iter() {
                let effective = if item.name == "match-element" { format!("-ua-vt-{}", item.key) } else { item.name.clone() };
                if !item.group_styles.is_empty() {
                    old_styles.push((effective.clone(), item.group_styles.clone()));
                }
                if !item.group_classes.is_empty() {
                    old_classes.push((effective, item.group_classes.iter().map(|c| style::Atom::from(c.as_str())).collect()));
                }
            }
            if !old_styles.is_empty() {
                doc.set_transition_old_styles(origin, old_styles);
            }
            if !old_classes.is_empty() {
                doc.set_transition_old_classes(origin, old_classes);
            }
            if doc.create_transition_tree(origin, &groups).is_none() { return; }
            let images = groups.iter().zip(rasters).flat_map(|(group,(old,new))| [group.old.map(|_|old),group.new.map(|_|new)].into_iter().flatten()).collect();
            self.installed = doc.set_transition_samples(origin, &frame.samples)
                && doc.set_transition_scripted(origin, &frame.scripted)
                && doc.activate_transition_paint(origin, images);
            if !self.installed {doc.clear_transition_tree(origin);}
        });
    }

    pub(super) fn clear(&self, doc: &mut BaseDocument) {
        if self.installed { with_doc(doc,&self.path,|doc| {doc.transition_paint = None; doc.clear_transition_tree(self.origin);}); }
    }
}

/// Captures live `::view-transition-new(...)` rasters and installs transition pseudo-trees
/// deepest-frame-first so an ancestor frame's capture paints child iframes with their own active
/// view transitions already installed (CSS View Transitions 1).
pub(super) fn apply_transitions(
    doc: &mut BaseDocument,
    transitions: &mut [Resolved],
    recordings: &mut usize,
    threshold: Option<u8>,
) {
    if transitions.is_empty() {
        return;
    }
    let depths: Vec<(usize, usize)> = transitions.iter().map(|t| t.depth(doc)).collect();
    let mut levels = depths.clone();
    levels.sort_unstable();
    levels.dedup();
    for &level in levels.iter().rev() {
        for (transition, &d) in transitions.iter_mut().zip(&depths) {
            if d == level {
                transition.capture(doc, recordings, threshold);
            }
        }
        for (transition, &d) in transitions.iter_mut().zip(&depths) {
            if d == level {
                transition.install(doc);
            }
        }
    }
}

/// Same as [`apply_transitions`], charging child-frame live captures against an explicit
/// `allowance` (used during a parent document's old-state capture, which already holds the
/// page's transition quota lease).
pub(super) fn apply_transitions_with_allowance(
    doc: &mut BaseDocument,
    transitions: &mut [Resolved],
    allowance: &mut pyro_dom::geometry::TransitionAllowance,
    recordings: &mut usize,
    threshold: Option<u8>,
) {
    if transitions.is_empty() {
        return;
    }
    let depths: Vec<(usize, usize)> = transitions.iter().map(|t| t.depth(doc)).collect();
    let mut levels = depths.clone();
    levels.sort_unstable();
    levels.dedup();
    for &level in levels.iter().rev() {
        for (transition, &d) in transitions.iter_mut().zip(&depths) {
            if d == level {
                transition.capture_with_allowance(doc, allowance, recordings, threshold);
            }
        }
        for (transition, &d) in transitions.iter_mut().zip(&depths) {
            if d == level {
                transition.install(doc);
            }
        }
    }
}

/// Premultiplied RGBA8 `pixels` over the opaque colour `base`.
pub(crate) fn under_base(pixels: &std::sync::Arc<Vec<u8>>, base: [u8; 3]) -> std::sync::Arc<Vec<u8>> {
    let pixel_count = pixels.len() / 4;
    let out_len = pixel_count * 4;
    if out_len == 0 {
        return std::sync::Arc::new(Vec::new());
    }
    let mut out: Vec<u8> = Vec::with_capacity(out_len);
    let src = &pixels[..out_len];
    const PARALLEL_BYTES: usize = 2 * 1024 * 1024;
    if out_len >= PARALLEL_BYTES {
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(4);
        if threads >= 2 {
            // Split on 64-byte (16-pixel) boundaries for aligned SIMD bands.
            let chunk_bytes = ((out_len / threads + 63) & !63).max(64);
            let dst = &mut out.spare_capacity_mut()[..out_len];
            let tasks: Vec<_> = src
                .chunks(chunk_bytes)
                .zip(dst.chunks_mut(chunk_bytes))
                .map(|(s, d)| move || under_base_slice(s, d, base))
                .collect();
            crate::compare::run_parallel(tasks);
            // SAFETY: every byte in `0..out_len` was initialized by `under_base_slice`.
            unsafe {
                out.set_len(out_len);
            }
            return std::sync::Arc::new(out);
        }
    }
    under_base_slice(src, &mut out.spare_capacity_mut()[..out_len], base);
    // SAFETY: every byte in `0..out_len` was initialized by `under_base_slice`.
    unsafe {
        out.set_len(out_len);
    }
    std::sync::Arc::new(out)
}

#[inline]
fn under_base_slice(src: &[u8], dst: &mut [std::mem::MaybeUninit<u8>], base: [u8; 3]) {
    let pixels = src.len() / 4;
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::{
            uint8x16x4_t, vaddq_u16, vcombine_u8, vdup_n_u8, vdupq_n_u16, vdupq_n_u8, vget_high_u8,
            vget_low_u8, vld4q_u8, vmull_u8, vqaddq_u8, vshrn_n_u16, vshrq_n_u16, vst4q_u8,
            vsubq_u8,
        };
        let blocks = pixels / 16;
        // SAFETY: `blocks * 64 <= src.len() == dst.len()` and every byte is written.
        unsafe {
            let v255 = vdupq_n_u8(255);
            let v128 = vdupq_n_u16(128);
            let br = vdup_n_u8(base[0]);
            let bg = vdup_n_u8(base[1]);
            let bb = vdup_n_u8(base[2]);
            let mut sp = src.as_ptr();
            let mut dp = dst.as_mut_ptr() as *mut u8;
            for _ in 0..blocks {
                let px = vld4q_u8(sp);
                let behind = vsubq_u8(v255, px.3);
                let blo = vget_low_u8(behind);
                let bhi = vget_high_u8(behind);
                // Exact `(base * behind + 127) / 255`: for all 0..=255 x 0..=255,
                // `t = base * behind + 128; (t + (t >> 8)) >> 8 == (base * behind + 127) / 255`.
                let r_lo = vaddq_u16(vmull_u8(blo, br), v128);
                let r_hi = vaddq_u16(vmull_u8(bhi, br), v128);
                let r_add = vcombine_u8(
                    vshrn_n_u16(vaddq_u16(r_lo, vshrq_n_u16(r_lo, 8)), 8),
                    vshrn_n_u16(vaddq_u16(r_hi, vshrq_n_u16(r_hi, 8)), 8),
                );
                let g_lo = vaddq_u16(vmull_u8(blo, bg), v128);
                let g_hi = vaddq_u16(vmull_u8(bhi, bg), v128);
                let g_add = vcombine_u8(
                    vshrn_n_u16(vaddq_u16(g_lo, vshrq_n_u16(g_lo, 8)), 8),
                    vshrn_n_u16(vaddq_u16(g_hi, vshrq_n_u16(g_hi, 8)), 8),
                );
                let b_lo = vaddq_u16(vmull_u8(blo, bb), v128);
                let b_hi = vaddq_u16(vmull_u8(bhi, bb), v128);
                let b_add = vcombine_u8(
                    vshrn_n_u16(vaddq_u16(b_lo, vshrq_n_u16(b_lo, 8)), 8),
                    vshrn_n_u16(vaddq_u16(b_hi, vshrq_n_u16(b_hi, 8)), 8),
                );
                let out = uint8x16x4_t(
                    vqaddq_u8(px.0, r_add),
                    vqaddq_u8(px.1, g_add),
                    vqaddq_u8(px.2, b_add),
                    v255,
                );
                vst4q_u8(dp, out);
                sp = sp.add(64);
                dp = dp.add(64);
            }
            for i in (blocks * 16)..pixels {
                let off = i * 4;
                let behind = 255 - u32::from(src[off + 3]);
                for c in 0..3 {
                    let v = (u32::from(src[off + c]) + (u32::from(base[c]) * behind + 127) / 255).min(255) as u8;
                    dst[off + c].write(v);
                }
                dst[off + 3].write(255);
            }
        }
        return;
    }
    #[cfg(not(target_arch = "aarch64"))]
    for i in 0..pixels {
        let off = i * 4;
        let behind = 255 - u32::from(src[off + 3]);
        for c in 0..3 {
            let v = (u32::from(src[off + c]) + (u32::from(base[c]) * behind + 127) / 255).min(255) as u8;
            dst[off + c].write(v);
        }
        dst[off + 3].write(255);
    }
}

#[cfg(test)]
mod under_base_tests {
    use super::*;

    #[test]
    fn under_base_matches_scalar_exhaustively() {
        // Test every (base_c, alpha) combination across multiple pixel values and tail lengths.
        for base in [[0u8, 0, 0], [18, 18, 18], [127, 128, 200], [255, 255, 255]] {
            let mut src = Vec::with_capacity(256 * 17 * 4);
            for a in 0..=255u8 {
                for step in 0..17u8 {
                    let c = step.wrapping_mul(15);
                    src.extend_from_slice(&[c, c.wrapping_add(7), c.wrapping_add(13), a]);
                }
            }
            // Add odd tail (3 pixels) so both NEON blocks and scalar remainder run.
            src.extend_from_slice(&[10, 20, 30, 100, 200, 210, 220, 250, 0, 0, 0, 0]);
            let got = under_base(&std::sync::Arc::new(src.clone()), base);
            assert_eq!(got.len(), src.len());
            for (i, (sp, gp)) in src.chunks_exact(4).zip(got.chunks_exact(4)).enumerate() {
                let behind = 255 - u32::from(sp[3]);
                for c in 0..3 {
                    let want = (u32::from(sp[c]) + (u32::from(base[c]) * behind + 127) / 255).min(255) as u8;
                    assert_eq!(gp[c], want, "mismatch at pixel {i} ch {c} base={base:?} sp={sp:?}");
                }
                assert_eq!(gp[3], 255);
            }
        }
    }
}

fn record_live(doc: &mut BaseDocument, targets: &[Option<(NodeId, bool)>], phases:&[(f64,f64)], transforms:&[[f64;6]], budget: &mut pyro_dom::geometry::TransitionAllowance, recordings: &mut usize, threshold: Option<u8>) -> Option<FxHashMap<(NodeId, bool), blitz_dom::view_transition::Raster>> {
    use anyrender::{ImageRenderer, PaintScene};
    use blitz_dom::view_transition::Raster;
    use kurbo::{Affine, Rect};
    if budget.pixels == 0 || budget.work == 0 { return None; }
    let entries: Vec<(NodeId, bool)> = targets.iter().flatten().copied().collect();
    if entries.is_empty() { return Some(FxHashMap::default()); }
    let ids: Vec<NodeId> = entries.iter().map(|&(id, _)| id).collect();
    let is_backdrops: Vec<bool> = entries.iter().map(|&(_, bd)| bd).collect();
    let non_backdrop_ids: Vec<NodeId> = entries.iter().filter(|&&(_, bd)| !bd).map(|&(id, _)| id).collect();
    let initial = budget.clone();
    super::charge_transition_tree(doc, 1, &mut 16_384, &mut budget.work, &mut budget.pixels)?;
    let repeats = ids.len() as u64 - 1;
    budget.work = budget.work.checked_sub((initial.work-budget.work).checked_mul(repeats)?)?;
    budget.pixels = budget.pixels.checked_sub((initial.pixels-budget.pixels).checked_mul(repeats)?)?;
    let root = doc.try_root_element().map(|node|node.id);
    let scale = doc.viewport().scale_f64();
    let viewport = doc.viewport().window_size;
    let geom = super::geometry::Geometry::default();
    let mut sizes = FxHashMap::default();
    let mut inline_rects = Vec::with_capacity(ids.len());
    for &(id, is_bd) in &entries {
        let (size, inline_rect) = if is_bd {
            let (_, _, bw, bh) = doc.backdrop_css_rect(id).unwrap_or((0.0, 0.0, 0.0, 0.0));
            ((bw * scale, bh * scale), None)
        } else {
            let bounds = doc.get_node(id)?.final_layout().size;
            let inline_rect = geom.transition_inline_rect(doc, id, root);
            let size = if Some(id) == root {
                (viewport.0 as f64, viewport.1 as f64)
            } else if let Some((r, _)) = inline_rect {
                (r.width() * scale, r.height() * scale)
            } else {
                (bounds.width as f64 * scale, bounds.height as f64 * scale)
            };
            (size, inline_rect)
        };
        if !size.0.is_finite() || !size.1.is_finite() { return None; }
        let area = (size.0.ceil() as u64).checked_mul(size.1.ceil() as u64)?;
        budget.pixels = budget.pixels.checked_sub(area)?;
        sizes.insert((id, is_bd),(size,area));
        inline_rects.push(inline_rect);
    }
    let mut images = FxHashMap::default();
    let mut offsets = phases.iter().zip(transforms);
    let window = (viewport.0 as f64, viewport.1 as f64);
    doc.set_transition_participants_grouping(&non_backdrop_ids, true);
    let recorded = blitz_paint::record_transition_boxes(doc,&ids,&is_backdrops,phases,transforms,&inline_rects,recordings,&mut budget.work,|id,is_bd,scene,ink| {
        let (phase, transform) = offsets.next()?;
        let (size, reserved) = sizes.remove(&(id, is_bd))?;
        let ink = if !is_bd && Some(id) == root { Rect::new(0.,0.,size.0,size.1) } else { super::clamp_transition_ink(ink, *phase, *transform, window) };
        if !ink.is_finite() { return None; }
        let (ink_w, ink_h) = (ink.width(), ink.height());
        let (base_w, base_h) = (ink_w as u32, ink_h as u32);
        let [a, b, c, d, _, _] = *transform;
        let (sx, sy) = (a.hypot(b).clamp(1.0, 4.0), c.hypot(d).clamp(1.0, 4.0));
        let scaled = (sx - 1.0).abs() > 1e-3 || (sy - 1.0).abs() > 1e-3;
        let (mut width, mut height) = if scaled && base_w > 0 && base_h > 0 {
            ((ink_w * sx).round().max(1.0) as u32, (ink_h * sy).round().max(1.0) as u32)
        } else {
            (base_w, base_h)
        };
        let mut data = Vec::new();
        if base_w > 0 && base_h > 0 {
            let avail = budget.pixels + reserved;
            if !pyro_canvas::valid_size(width, height) || u64::from(width) * u64::from(height) > avail {
                (width, height) = (base_w, base_h);
            }
            if !pyro_canvas::valid_size(width, height) { return None; }
            budget.pixels = avail.checked_sub(u64::from(width) * u64::from(height))?;
            if !pyro_raster::capture::surface(width.into(), height.into(), 2) { return None; }
            let mut renderer = anyrender_vello_cpu::VelloCpuImageRenderer::with_threads(width, height, 0);
            renderer.set_text_aliasing_threshold(threshold);
            let raster_xform = if width != base_w || height != base_h {
                Affine::scale_non_uniform(f64::from(width) / ink_w, f64::from(height) / ink_h)
                    * Affine::translate((-ink.x0, -ink.y0))
            } else {
                Affine::translate((-ink.x0, -ink.y0))
            };
            renderer.render_to_vec(|out| out.append_scene(scene, raster_xform), &mut data);
        }
        images.insert((id, is_bd), Raster { pixels: std::sync::Arc::new(data), size, ink: [ink.x0 - phase.0, ink.y0 - phase.1, ink.x1 - phase.0, ink.y1 - phase.1], raster_size: (width, height) });
        Some(())
    });
    doc.set_transition_participants_grouping(&non_backdrop_ids, false);
    recorded?;
    Some(images)
}
