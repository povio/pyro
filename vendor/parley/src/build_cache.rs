// Copyright 2026 the Parley Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Built layouts by their inputs.
//!
//! Building a layout (text analysis, shaping, style metrics) depends on the
//! text, the resolved styles and runs, the scale and the base direction. The
//! styles' brushes only matter when painting: a layout built from the same
//! inputs with other brushes is the same layout with those brushes swapped
//! in. Embedders building the same text again (content cloned into another
//! element, a paragraph rebuilt after a sibling changed) reuse it.

use alloc::string::String;
use alloc::vec::Vec;
use core::hash::{BuildHasher, Hash, Hasher};
use core::ops::Range;

use fontique::FamilyId;
use parlance::{BaseDirection, FontFeature, FontVariation};

use crate::inline_box::{InlineBoxKind, LayoutInlineBox};
use crate::layout::data::LayoutData;
use crate::resolve::{ResolveContext, ResolvedStyle, StyleRun};
use crate::style::Brush;

/// Compact key for a span edge (`SpanStart` / `SpanEnd`), leaving out `InlineBox::id`
/// (which is swapped back in from the caller's `inline_boxes` on a cache hit, just like brushes).
#[derive(PartialEq, Eq, Hash)]
struct SpanEdgeKey {
    is_start: bool,
    index: usize,
    width_bits: u32,
    rtl: bool,
    clone: bool,
    parent_style_index: u16,
}

/// One style as layout building sees it: its brushes left out and its
/// resolved families, variations and features by value (their handles index
/// tables rebuilt for every layout).
#[derive(PartialEq)]
struct StyleKey<B: Brush> {
    style: ResolvedStyle<B>,
    families: Vec<FamilyId>,
    variations: Vec<FontVariation>,
    features: Vec<FontFeature>,
}

/// The inputs of building one layout.
pub(crate) struct BuildKey<B: Brush> {
    text: String,
    scale: u32,
    quantize: bool,
    base_direction: BaseDirection,
    plaintext_fallback_rtl: bool,
    /// The address of the context's `'static` line-break override, 0 without one.
    line_break_override: usize,
    runs: Vec<(u16, Range<usize>)>,
    span_edges: Vec<SpanEdgeKey>,
    styles: Vec<StyleKey<B>>,
}

impl<B: Brush> BuildKey<B> {
    pub(crate) fn new(
        rcx: &ResolveContext,
        style_table: &[ResolvedStyle<B>],
        style_runs: &[StyleRun],
        inline_boxes: &[LayoutInlineBox],
        text: &str,
        scale: f32,
        quantize: bool,
        base_direction: BaseDirection,
        plaintext_fallback_rtl: bool,
        line_break_override: usize,
    ) -> Self {
        let styles = style_table
            .iter()
            .map(|s| {
                let mut style = s.clone();
                style.brush = B::default();
                style.underline.brush = None;
                style.strikethrough.brush = None;
                style.font_family = Default::default();
                style.font_variations = Default::default();
                style.font_features = Default::default();
                StyleKey {
                    families: rcx.stack(s.font_family).unwrap_or_default().to_vec(),
                    variations: rcx.variations(s.font_variations).unwrap_or_default().to_vec(),
                    features: rcx.features(s.font_features).unwrap_or_default().to_vec(),
                    style,
                }
            })
            .collect();
        let span_edges = inline_boxes
            .iter()
            .map(|b| SpanEdgeKey {
                is_start: b.inline_box.kind == InlineBoxKind::SpanStart,
                index: b.inline_box.index,
                width_bits: b.inline_box.width.to_bits(),
                rtl: b.inline_box.rtl,
                clone: b.inline_box.clone,
                parent_style_index: b.parent_style_index,
            })
            .collect();
        Self {
            text: text.into(),
            scale: scale.to_bits(),
            quantize,
            base_direction,
            plaintext_fallback_rtl,
            line_break_override,
            runs: style_runs.iter().map(|r| (r.style_index, r.range.clone())).collect(),
            span_edges,
            styles,
        }
    }

    fn hash(&self, hasher: &hashbrown::DefaultHashBuilder) -> u64 {
        let mut h = hasher.build_hasher();
        self.text.hash(&mut h);
        self.scale.hash(&mut h);
        self.runs.len().hash(&mut h);
        for r in &self.runs {
            r.hash(&mut h);
        }
        self.span_edges.len().hash(&mut h);
        for e in &self.span_edges {
            e.hash(&mut h);
        }
        self.styles.len().hash(&mut h);
        for s in &self.styles {
            s.style.font_size.to_bits().hash(&mut h);
            s.families.as_slice().hash(&mut h);
        }
        h.finish()
    }

    fn hash_borrowed(
        hasher: &hashbrown::DefaultHashBuilder,
        rcx: &ResolveContext,
        style_table: &[ResolvedStyle<B>],
        style_runs: &[StyleRun],
        inline_boxes: &[LayoutInlineBox],
        text: &str,
        scale: f32,
    ) -> u64 {
        let mut h = hasher.build_hasher();
        text.hash(&mut h);
        scale.to_bits().hash(&mut h);
        style_runs.len().hash(&mut h);
        for r in style_runs {
            (r.style_index, r.range.clone()).hash(&mut h);
        }
        inline_boxes.len().hash(&mut h);
        for b in inline_boxes {
            SpanEdgeKey {
                is_start: b.inline_box.kind == InlineBoxKind::SpanStart,
                index: b.inline_box.index,
                width_bits: b.inline_box.width.to_bits(),
                rtl: b.inline_box.rtl,
                clone: b.inline_box.clone,
                parent_style_index: b.parent_style_index,
            }
            .hash(&mut h);
        }
        style_table.len().hash(&mut h);
        for s in style_table {
            s.font_size.to_bits().hash(&mut h);
            rcx.stack(s.font_family).unwrap_or_default().hash(&mut h);
        }
        h.finish()
    }

    #[allow(clippy::too_many_arguments)]
    fn matches_borrowed(
        &self,
        rcx: &ResolveContext,
        style_table: &[ResolvedStyle<B>],
        style_runs: &[StyleRun],
        inline_boxes: &[LayoutInlineBox],
        text: &str,
        scale: f32,
        quantize: bool,
        base_direction: BaseDirection,
        plaintext_fallback_rtl: bool,
        line_break_override: usize,
    ) -> bool {
        if self.text != text
            || self.scale != scale.to_bits()
            || self.quantize != quantize
            || self.base_direction != base_direction
            || self.plaintext_fallback_rtl != plaintext_fallback_rtl
            || self.line_break_override != line_break_override
            || self.runs.len() != style_runs.len()
            || self.span_edges.len() != inline_boxes.len()
            || self.styles.len() != style_table.len()
        {
            return false;
        }
        for ((si, range), r) in self.runs.iter().zip(style_runs.iter()) {
            if *si != r.style_index || *range != r.range {
                return false;
            }
        }
        for (edge, b) in self.span_edges.iter().zip(inline_boxes.iter()) {
            let is_start = b.inline_box.kind == InlineBoxKind::SpanStart;
            if edge.is_start != is_start
                || edge.index != b.inline_box.index
                || edge.width_bits != b.inline_box.width.to_bits()
                || edge.rtl != b.inline_box.rtl
                || edge.parent_style_index != b.parent_style_index
            {
                return false;
            }
        }
        for (sk, s) in self.styles.iter().zip(style_table.iter()) {
            if sk.style.font_size != s.font_size
                || sk.families.as_slice() != rcx.stack(s.font_family).unwrap_or_default()
                || sk.variations.as_slice() != rcx.variations(s.font_variations).unwrap_or_default()
                || sk.features.as_slice() != rcx.features(s.font_features).unwrap_or_default()
            {
                return false;
            }
            let mut normalized = s.clone();
            normalized.brush = B::default();
            normalized.underline.brush = None;
            normalized.strikethrough.brush = None;
            normalized.font_family = Default::default();
            normalized.font_variations = Default::default();
            normalized.font_features = Default::default();
            if sk.style != normalized {
                return false;
            }
        }
        true
    }
}

/// Built layouts (before line breaking) by their [`BuildKey`]. Bounded:
/// emptied when it holds [`BuildCache::MAX_ENTRIES`] layouts.
pub(crate) struct BuildCache<B: Brush> {
    entries: hashbrown::HashMap<u64, Vec<(BuildKey<B>, LayoutData<B>)>>,
    len: usize,
    /// One hasher for every key (each `DefaultHashBuilder` is seeded anew).
    hasher: hashbrown::DefaultHashBuilder,
}

impl<B: Brush> Default for BuildCache<B> {
    fn default() -> Self {
        Self { entries: Default::default(), len: 0, hasher: Default::default() }
    }
}

impl<B: Brush> BuildCache<B> {
    const MAX_ENTRIES: usize = 1024;

    /// Zero-allocation lookup using borrowed slices; avoids constructing `BuildKey`
    /// (and its heap-allocated `String` / `Vec`s) on cache hits.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn get_borrowed(
        &self,
        rcx: &ResolveContext,
        style_table: &[ResolvedStyle<B>],
        style_runs: &[StyleRun],
        inline_boxes: &[LayoutInlineBox],
        text: &str,
        scale: f32,
        quantize: bool,
        base_direction: BaseDirection,
        plaintext_fallback_rtl: bool,
        line_break_override: usize,
    ) -> Option<&LayoutData<B>> {
        if self.len == 0 {
            return None;
        }
        let hash = BuildKey::hash_borrowed(
            &self.hasher,
            rcx,
            style_table,
            style_runs,
            inline_boxes,
            text,
            scale,
        );
        self.entries
            .get(&hash)?
            .iter()
            .find(|(k, _)| {
                k.matches_borrowed(
                    rcx,
                    style_table,
                    style_runs,
                    inline_boxes,
                    text,
                    scale,
                    quantize,
                    base_direction,
                    plaintext_fallback_rtl,
                    line_break_override,
                )
            })
            .map(|(_, data)| data)
    }

    pub(crate) fn insert(&mut self, key: BuildKey<B>, data: &LayoutData<B>) {
        if self.len >= Self::MAX_ENTRIES {
            self.clear();
        }
        self.len += 1;
        let hash = key.hash(&self.hasher);
        self.entries.entry(hash).or_default().push((key, data.clone()));
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.len = 0;
        if self.entries.capacity() > Self::MAX_ENTRIES {
            self.entries.shrink_to(Self::MAX_ENTRIES);
        }
    }
}
