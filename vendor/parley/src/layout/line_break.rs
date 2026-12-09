// Copyright 2021 the Parley Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Greedy line breaking.

use alloc::vec::Vec;

#[cfg(feature = "libm")]
#[allow(unused_imports)]
use core_maths::CoreFloat;
use parlance::BidiLevel;

use crate::inline_box::LayoutInlineBox;
use crate::layout::data::{AlignedSubtreeOffset, TabStops, run_box_metrics};
use crate::layout::resume::{BreakInputs, LineStart};
use crate::layout::spacing::{EffectiveSpacing, Justification, is_word_separator};
use crate::layout::style_metrics::{
    BoxMetrics, InlineBoxPlacement, StyleMetrics, inline_box_placement,
};
use crate::layout::whitespace::atom_hanging_advance;
use crate::layout::{
    BreakReason, Layout, LayoutData, LayoutItem, LayoutItemKind, LineData, LineItemData,
    LineMetrics, Run,
};
use crate::style::Brush;
use crate::{
    BaselineShift, InlineBox, InlineBoxKind, OverflowWrap, TextWrapMode, VerticalAlign,
    WhiteSpaceCollapse,
};

use core::ops::Range;
use parley_engine::Atom;
use parley_engine::shape::{Character, Whitespace};
use smallvec::SmallVec;

/// How far past the line's end an atom still fits (device px). Blitz rounds a shrink-to-fit box's
/// width to a layout unit, leaving out float noise under 1/100 of a unit: text that wide must not wrap
/// in the box measured for it.
const FIT_TOLERANCE: f32 = 0.0005;

#[derive(Default)]
struct LineLayout {
    lines: Vec<LineData>,
    line_items: Vec<LineItemData>,
    aligned_subtree_offsets: Vec<AlignedSubtreeOffset>,
    line_starts: Vec<LineStart>,
}

impl LineLayout {
    fn swap<B: Brush>(&mut self, layout: &mut LayoutData<B>) {
        core::mem::swap(&mut self.lines, &mut layout.lines);
        core::mem::swap(&mut self.line_items, &mut layout.line_items);
        core::mem::swap(
            &mut self.aligned_subtree_offsets,
            &mut layout.aligned_subtree_offsets,
        );
        core::mem::swap(&mut self.line_starts, &mut layout.line_starts);
    }

    fn clear(&mut self) {
        self.lines.clear();
        self.line_items.clear();
        self.aligned_subtree_offsets.clear();
        self.line_starts.clear();
    }

    /// Drops the lines from `len` onwards, along with their aligned subtree offsets.
    fn truncate(&mut self, len: usize) {
        self.lines.truncate(len);
        let offsets = self
            .lines
            .last()
            .map_or(0, |line| line.aligned_subtree_offsets.end as usize);
        self.aligned_subtree_offsets.truncate(offsets);
    }
}

/// pyro: a soft hyphen a line may end at ([`LineState::shy`]).
#[derive(Clone, Copy, Debug)]
struct Shy {
    /// The shaped cluster that shows the hyphen.
    cluster: u32,
    /// The hyphen's glyphs and advances, the first `len` of them.
    glyph: Option<(u32, f32)>,
    /// The hyphen's advance.
    advance: f32,
    /// The cluster keeps its own glyphs (shaping merged the soft hyphen into it).
    keep: bool,
    rtl: bool,
    replacement: Option<usize>,
    form: Option<usize>,
}

#[derive(Clone, Default)]
struct LineState {
    x: f32,
    items: Range<usize>,
    /// The line's shaped clusters, as a range into [`parley_engine::ShapedText::shaped_clusters`].
    /// The bounds are atom-aligned.
    clusters: Range<u32>,
    box_metrics: LineBoxMetrics,
    /// This is set to true if we encounter something on the line (either a glyph or an inline box)
    /// that is taller than the `line_max_height`. When in this state `break_next` should yield control
    /// flow to the caller to handle the constraint violation.
    ///
    /// This never happens when calling `break_all_lines` as it never sets `line_max_height`, and it defaults to `f32::MAX`.
    max_height_exceeded: bool,

    /// We lag the text-wrap-mode by one cluster due to line-breaking boundaries only
    /// being triggered on the cluster after the linebreak.
    text_wrap_mode: TextWrapMode,

    /// The number of word separators appended to the line so far.
    ///
    /// These are the line's justification opportunities, before subtracting those that end up in
    /// the line's hanging whitespace.
    num_word_separators: u32,

    /// pyro: the last thing appended to the line is a span's start edge
    /// ([`InlineBoxKind::SpanStart`]). The content that follows stays on the edge's line: its
    /// wrap opportunity was marked before the edge.
    after_span_start: bool,

    /// pyro: the line's tabs that go to a tab stop: each one's shaped cluster and its advance.
    /// The shaped text takes them when the line is committed.
    tabs: SmallVec<[(u32, f32); 2]>,
    /// pyro: the shaped cluster after the line's last such tab: justification starts there.
    justify_from: u32,
    /// pyro: the last atom appended to the line when it ends with a soft hyphen, and the hyphen a
    /// line that ends there shows.
    shy: Option<Shy>,
    /// pyro: the last atom appended is a soft hyphen that no line ends at (`hyphens: none`).
    no_break_after: bool,
    /// pyro: text or an atomic inline was appended to the line: what comes next does not start
    /// it (CSS `text-spacing-trim` at a line's start).
    has_inline_content: bool,
    /// pyro: the first shaped cluster of the line's content (`Justification::content_start_cluster`).
    content_start: u32,
    /// pyro: the style of the last character appended to the line and whether it is white space,
    /// which decide whether the line may wrap before the next atom (`wraps_after`).
    last_char: Option<(u16, bool)>,
    /// pyro: the last thing appended to the line is an atomic inline: there is a soft wrap
    /// opportunity after it (whether the line may take it is `wraps_after`'s to decide).
    after_box: bool,
    /// pyro: the line's first atom is fullwidth opening punctuation set half-width at the line's
    /// start, or set back full-width there: its shaped cluster, and how far its glyph moves and
    /// its advance changes. The shaped text takes it when the line is committed.
    start_trim: Option<(u32, f32, f32)>,
    /// pyro: the last atom appended to the line (white space after it aside) is closing
    /// punctuation set half-width to end the line (CSS `text-spacing-trim`): its shaped cluster
    /// and the advance taken off it. Content appended after it gives the advance back.
    end_trim: Option<(u32, f32)>,
    /// pyro: the advance of the punctuation `hanging-punctuation` hangs at the line's end, if the
    /// line ends with it (`end_hang`).
    end_hang: f32,
    /// pyro: `box-decoration-break: clone` spans currently open across lines, as `(start_idx, end_idx)`
    /// indices into `layout.data.inline_boxes`. Survives line breaks until the span closes.
    cloned_spans: SmallVec<[(usize, usize); 4]>,
    /// pyro: `SpanStart` inline box indices cloned onto the start of the current line.
    cloned_starts: SmallVec<[usize; 4]>,
}

impl LineState {
    /// Reset the per-line running state in preparation for building a new line.
    fn reset(&mut self) {
        self.x = 0.0;
        self.box_metrics.reset();
        self.num_word_separators = 0;
        self.after_span_start = false;
        self.tabs.clear();
        self.justify_from = 0;
        self.shy = None;
        self.no_break_after = false;
        self.has_inline_content = false;
        self.content_start = 0;
        self.last_char = None;
        self.after_box = false;
        self.start_trim = None;
        self.end_trim = None;
        self.end_hang = 0.0;
        self.cloned_starts.clear();
    }

    fn cloned_end_reserve(&self, inline_boxes: &[LayoutInlineBox]) -> f32 {
        self.cloned_spans
            .iter()
            .map(|&(_, end_idx)| inline_boxes[end_idx].inline_box.width)
            .sum()
    }
}

fn find_cloned_span_end(inline_boxes: &[LayoutInlineBox], start_idx: usize) -> Option<usize> {
    let start = &inline_boxes[start_idx];
    let mut depth = 0usize;
    for (idx, b) in inline_boxes.iter().enumerate().skip(start_idx + 1) {
        if !b.inline_box.clone {
            continue;
        }
        match b.inline_box.kind {
            InlineBoxKind::SpanStart => depth += 1,
            InlineBoxKind::SpanEnd => {
                if depth == 0 && b.inline_box.id == start.inline_box.id {
                    return Some(idx);
                }
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }
    None
}

/// The metrics of a line box.
///
/// Note a line box is distinct from an *inline* box. A line box is a single line within the layout,
/// and can hold multiple text runs and inline boxes.
///
/// Following CSS 2.2 § 10.8 (line height calculations in "Visual formatting model details"), line
/// boxes are sized to fit the line's inline content. Span boxes and inline boxes with a
/// parent-relative `vertical-align` are first aligned to each other relative to the baseline of
/// their parent span; the boxes aligned to each other in this way form an
/// [independent aligned subtree], rooted at the root span box or at a box with
/// `vertical-align: top | bottom`. Each subtree's extents are tracked relative to its own
/// baseline: the root aligned subtree's in [`Self::root`], those rooted at a `top`/`bottom` span
/// in [`SubtreeHistory`]. The subtrees are only positioned against each other once the line is
/// complete (see `BreakLines::finish_line`).
/// See <https://www.w3.org/TR/CSS22/visudet.html#line-height>.
///
/// [independent aligned subtree]: crate::layout::style_metrics#aligned-subtrees
#[derive(Clone, Copy, Debug)]
struct LineBoxMetrics {
    /// Extents of the root aligned subtree.
    root: SubtreeExtents,
    /// Height of the tallest aligned subtree rooted at a `top`/`bottom` span (see
    /// [`SubtreeHistory`]).
    non_root_height: f32,
    /// Height of the tallest `vertical-align: top` inline box, which is positioned against the
    /// line box rather than a baseline.
    line_relative_top_height: f32,
    /// Height of the tallest `vertical-align: bottom` inline box.
    line_relative_bottom_height: f32,
    /// pyro: over/under annotation room of `vertical-align: top` inline boxes on this line.
    line_relative_top_ann: [f32; 2],
    /// pyro: over/under annotation room of `vertical-align: bottom` inline boxes on this line.
    line_relative_bottom_ann: [f32; 2],
    /// Whether the line has any text or non-empty in-flow inline box. A line with only empty
    /// inline boxes is treated as having zero height (an "invisible" line box).
    has_content: bool,
    /// The layout item and style of the last text atom added, whose boxes are already on the line.
    last_text: (usize, u16),
}

/// Extents of one [independent aligned subtree] on the current line, measured from the subtree's
/// own baseline.
///
/// [independent aligned subtree]: crate::layout::style_metrics#aligned-subtrees
#[derive(Clone, Copy, Debug, PartialEq)]
struct SubtreeExtents {
    /// Style index of the subtree root: `0` for the root span box, otherwise a style with
    /// `vertical-align: top | bottom`.
    root: u16,
    /// The line-height expanded extents.
    ///
    /// The extents are in block flow direction; i.e., for horizontal text, these are vertical, and
    /// for vertical text, these are horizontal.
    line_box: Extents,
    /// The content extents.
    ///
    /// This covers, roughly, the glyphs and inline boxes. This does not take into account
    /// typographic leading, but only the typographic ascent and descent. In case of negative
    /// leading, this can be larger than [`Self::line_box`].
    ///
    /// Like [`Self::line_box`], these are in block flow direction.
    content_box: Extents,
    /// pyro: [`Self::line_box`] without the room annotations take.
    bare_box: Extents,
    /// pyro: the content extents with the annotations drawn beyond them.
    marks_box: Extents,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Extents {
    /// The space over the baseline.
    over: f32,
    /// The space under the baseline.
    under: f32,
}

impl Default for Extents {
    fn default() -> Self {
        // Content with small line heights and/or with inline boxes sitting entirely above or
        // below the baseline can cause the baseline to fall outside the line box; i.e., extents
        // can be negative. Hence, we initialize the space over and under the baseline to negative
        // infinity. Lines with no contributing content resolve to zero via [`Self::or_zero`],
        // keeping the sentinel internal.
        Self {
            over: f32::NEG_INFINITY,
            under: f32::NEG_INFINITY,
        }
    }
}

impl Extents {
    /// Resolve unset (default) extents to zero.
    fn or_zero(self) -> Self {
        if self.over == f32::NEG_INFINITY && self.under == f32::NEG_INFINITY {
            Self {
                over: 0.,
                under: 0.,
            }
        } else {
            self
        }
    }

    /// Grow to include a box extending `over` above and `under` below a baseline that is itself
    /// `baseline_offset` above the extents' baseline.
    #[inline(always)]
    fn add(&mut self, baseline_offset: f32, over: f32, under: f32) {
        self.over = self.over.max(baseline_offset + over);
        self.under = self.under.max(under - baseline_offset);
    }

    fn height(self) -> f32 {
        let this = self.or_zero();
        this.over + this.under
    }
}

impl SubtreeExtents {
    fn new(root: u16) -> Self {
        Self {
            root,
            line_box: Extents::default(),
            content_box: Extents::default(),
            bare_box: Extents::default(),
            marks_box: Extents::default(),
        }
    }

    /// Grow to include a box whose baseline is `baseline_offset` above the subtree's baseline.
    #[inline(always)]
    fn add(&mut self, baseline_offset: f32, metrics: BoxMetrics) {
        self.line_box
            .add(baseline_offset, metrics.over, metrics.under);
        self.content_box
            .add(baseline_offset, metrics.ascent, metrics.descent);
        self.bare_box
            .add(baseline_offset, metrics.bare[0], metrics.bare[1]);
        self.marks_box
            .add(baseline_offset, metrics.marks[0], metrics.marks[1]);
    }
}

/// The extents of every [independent aligned subtree] on the current line other than the root
/// one (which is in [`LineBoxMetrics::root`]), i.e. those rooted at a span with
/// `vertical-align: top | bottom`. Empty for lines without such spans.
///
/// Reverting to a saved line-breaking opportunity has to restore these extents to what they were
/// at that opportunity. So that saving an opportunity doesn't have to copy them, this is a
/// history: [saving](Self::save) freezes the entries pushed so far, and growing a subtree whose
/// entry is frozen pushes its new extents instead of overwriting the old ones. Hence:
///
/// - the current extents of a subtree are the *last* entry with its root, and
/// - [restoring](Self::restore) a save drops every entry pushed since, leaving the frozen
///   entries as they were at that save.
///
/// [independent aligned subtree]: crate::layout::style_metrics#aligned-subtrees
#[derive(Clone, Default)]
struct SubtreeHistory {
    entries: Vec<SubtreeExtents>,
    /// The first `frozen_count` entries may be needed by a save, so are never modified.
    frozen_count: usize,
}

impl SubtreeHistory {
    /// The current extents of every subtree with content on the line, in no particular order.
    fn current(&self) -> SmallVec<[SubtreeExtents; 4]> {
        let mut current = SmallVec::<[SubtreeExtents; 4]>::new();
        for entry in self.entries.iter().rev() {
            if current.iter().rev().all(|s| s.root != entry.root) {
                current.push(*entry);
            }
        }
        current
    }

    /// Grow the subtree rooted at `root` to include a box whose baseline is `baseline_offset`
    /// above the subtree's baseline. Returns the subtree's new extents.
    fn grow(&mut self, root: u16, baseline_offset: f32, metrics: BoxMetrics) -> SubtreeExtents {
        let index = self.entries.iter().rposition(|s| s.root == root);
        let old = index.map(|i| self.entries[i]);
        let mut new = old.unwrap_or(SubtreeExtents::new(root));
        new.add(baseline_offset, metrics);
        if old != Some(new) {
            match index {
                Some(i) if i >= self.frozen_count => self.entries[i] = new,
                _ => self.entries.push(new),
            }
        }
        new
    }

    /// Save the current extents of every subtree, returning the length of the history to pass
    /// to [`Self::restore`].
    fn save(&mut self) -> usize {
        self.frozen_count = self.entries.len();
        self.frozen_count
    }

    /// Restore the extents of every subtree to what they were at the save that returned `len`.
    /// Earlier saves can still be restored afterwards; later ones can't.
    fn restore(&mut self, len: usize) {
        self.entries.truncate(len);
        self.frozen_count = len;
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.frozen_count = 0;
    }
}

impl Default for LineBoxMetrics {
    /// An empty line containing only the root aligned subtree, without a strut.
    fn default() -> Self {
        Self {
            root: SubtreeExtents::new(0),
            non_root_height: 0.,
            line_relative_top_height: 0.,
            line_relative_bottom_height: 0.,
            line_relative_top_ann: [0.; 2],
            line_relative_bottom_ann: [0.; 2],
            has_content: false,
            last_text: (usize::MAX, 0),
        }
    }
}

impl LineBoxMetrics {
    /// Reset to an empty line.
    fn reset(&mut self) {
        *self = Self::default();
    }

    /// Add a box whose baseline is `baseline_offset` above the baseline of the aligned subtree
    /// rooted at `aligned_subtree_root`.
    #[inline]
    fn add_box(
        &mut self,
        aligned_subtree_root: u16,
        baseline_offset: f32,
        metrics: BoxMetrics,
        subtrees: &mut SubtreeHistory,
    ) {
        if aligned_subtree_root == 0 {
            self.root.add(baseline_offset, metrics);
        } else {
            let subtree = subtrees.grow(aligned_subtree_root, baseline_offset, metrics);
            self.non_root_height = self.non_root_height.max(subtree.line_box.height());
        }
    }

    /// The line height seen so far.
    #[inline]
    fn line_height(&self) -> f32 {
        self.root
            .line_box
            .height()
            .max(self.non_root_height)
            .max(self.line_relative_top_ann[0] + self.line_relative_top_height + self.line_relative_top_ann[1])
            .max(self.line_relative_bottom_ann[0] + self.line_relative_bottom_height + self.line_relative_bottom_ann[1])
    }

    /// Add the span box generated by `style_index`, and those of any of its ancestors that are
    /// not yet on the line.
    fn add_style(
        &mut self,
        style_index: u16,
        style_metrics: &[StyleMetrics],
        contributed: &mut SmallVec<[u16; 8]>,
        subtrees: &mut SubtreeHistory,
    ) {
        let mut index = style_index;
        while !contributed.contains(&index) {
            contributed.push(index);
            let Some(metrics) = style_metrics.get(usize::from(index)) else {
                return;
            };
            let span_box = BoxMetrics::span(metrics);
            self.add_box(
                metrics.aligned_subtree_root,
                metrics.baseline_offset,
                span_box,
                subtrees,
            );
            if index == 0 {
                return;
            }
            index = metrics.parent;
        }
    }

    /// Add the glyphs of a text atom of `style_index` in layout item `item_idx` and text run
    /// `run_idx`. The atom's characters are `characters`, the first of which has style
    /// `style_index`.
    ///
    /// This adds the span boxes of the atom's styles together with its ancestors. When the first
    /// style's line height is [`LineHeight::MetricsRelative`] (which corresponds to CSS
    /// `line-height: normal`), it also adds the run's box, which matters when the run was shaped
    /// with a fallback font whose metrics differ from the style's first available font, the font
    /// the span box is built from. See [`run_box_metrics`]
    ///
    /// [`LineHeight::MetricsRelative`]: crate::LineHeight::MetricsRelative
    #[inline]
    fn add_text<B: Brush>(
        &mut self,
        item_idx: usize,
        run_idx: usize,
        style_index: u16,
        characters: &[Character],
        data: &LayoutData<B>,
        contributed: &mut SmallVec<[u16; 8]>,
        subtrees: &mut SubtreeHistory,
    ) {
        // pyro: an empty inline box's strut alone is no content: its line stays invisible
        // (CSS Inline 3 § 4.1; WPT css-inline `empty-span-size-*`).
        if !matches!(characters, [character] if character.flags.is_empty_box_strut()) {
            self.has_content = true;
        }
        // Consecutive atoms almost always come from the same run and style, whose boxes are then
        // already on the line, so we can exit early. In case the run has atoms with mixed styles,
        // new boxes may still be added.
        if self.last_text == (item_idx, style_index) && !data.runs[run_idx].has_mixed_style_atoms {
            return;
        }
        self.add_text_boxes(
            item_idx,
            run_idx,
            style_index,
            characters,
            data,
            contributed,
            subtrees,
        );
    }

    /// The part of [`Self::add_text`] for atoms whose boxes may not be on the line yet.
    ///
    /// Note we mark this `inline(never)`, to keep the common case fast.
    #[inline(never)]
    fn add_text_boxes<B: Brush>(
        &mut self,
        item_idx: usize,
        run_idx: usize,
        style_index: u16,
        characters: &[Character],
        data: &LayoutData<B>,
        contributed: &mut SmallVec<[u16; 8]>,
        subtrees: &mut SubtreeHistory,
    ) {
        self.last_text = (item_idx, style_index);
        if data.line_height_quirk {
            // pyro: under the line height quirk text adds only the box of its own style: an
            // inline box without text of its own adds nothing (Quirks Mode §3.3, as in Blink),
            // except `display: contents` generates no box so its direct text activates its
            // enclosing box's strut too.
            let mut cur = Some(style_index);
            while let Some(idx) = cur {
                if !contributed.contains(&idx) {
                    contributed.push(idx);
                    if let Some(metrics) = data.style_metrics.get(usize::from(idx)) {
                        let span_box = BoxMetrics::span(metrics);
                        self.add_box(metrics.aligned_subtree_root, metrics.baseline_offset, span_box, subtrees);
                    }
                }
                cur = data
                    .style_metrics
                    .get(usize::from(idx))
                    .filter(|m| m.is_contents && m.parent < idx)
                    .map(|m| m.parent);
            }
        } else if contributed.last() != Some(&style_index) {
            self.add_style(style_index, &data.style_metrics, contributed, subtrees);
        }
        if data.runs[run_idx].has_mixed_style_atoms {
            // Add the spans of all the atom's other styles.
            for character in characters.iter().skip(1) {
                if character.style_index != style_index {
                    self.add_style(
                        character.style_index,
                        &data.style_metrics,
                        contributed,
                        subtrees,
                    );
                }
            }
        }
        let style = usize::from(style_index);
        let shaped_run = &data.shaped_text.runs()[run_idx];
        let Some(run_box) = data.runs[run_idx]
            .run_box
            .or_else(|| run_box_metrics(&data.styles[style], shaped_run, data.quantum()))
        else {
            return;
        };
        let (baseline_offset, aligned_subtree_root) = data
            .style_metrics
            .get(style)
            .map_or((0., 0), |m| (m.baseline_offset, m.aligned_subtree_root));
        self.add_box(aligned_subtree_root, baseline_offset, run_box, subtrees);
    }

    /// Add an inline box extending `ascent` above and `descent` below a baseline that is
    /// `baseline_offset` above the baseline of the aligned subtree rooted at
    /// `aligned_subtree_root`.
    fn add_inline_box(
        &mut self,
        aligned_subtree_root: u16,
        baseline_offset: f32,
        ascent: f32,
        descent: f32,
        annotation: [f32; 2],
        subtrees: &mut SubtreeHistory,
    ) {
        // Inline box extents are exact box sizes supplied by the caller, not font metrics;
        // rounding them would change the space the box reserves relative to its height.
        // Negative margins can make the reserved space negative; the box is still content.
        // Out-of-flow boxes have infinitely negative extents and are not.
        if (ascent != 0. || descent != 0.) && ascent.is_finite() && descent.is_finite() {
            self.has_content = true;
        }
        let over = ascent + annotation[0].max(0.);
        let under = descent + annotation[1].max(0.);
        let inline_box = BoxMetrics {
            ascent,
            descent,
            over,
            under,
            bare: [ascent, descent],
            marks: [over, under],
        };
        self.add_box(aligned_subtree_root, baseline_offset, inline_box, subtrees);
    }

    /// Add an inline box with `vertical-align: top | bottom`, which only constrains the line
    /// box's height.
    fn add_line_relative_inline_box(
        &mut self,
        align: VerticalAlign,
        height: f32,
        annotation: [f32; 2],
        quantize: bool,
    ) {
        let height = if quantize { height.round() } else { height };
        if height > 0. {
            self.has_content = true;
        }
        let (slot, ann_slot) = match align.shift {
            BaselineShift::Bottom => (&mut self.line_relative_bottom_height, &mut self.line_relative_bottom_ann),
            _ => (&mut self.line_relative_top_height, &mut self.line_relative_top_ann),
        };
        *slot = slot.max(height);
        ann_slot[0] = ann_slot[0].max(annotation[0].max(0.));
        ann_slot[1] = ann_slot[1].max(annotation[1].max(0.));
    }
}

#[derive(Clone)]
struct PrevBoundaryState {
    item_idx: usize,
    run_idx: usize,
    cluster_idx: u32,
    state: LineState,
    /// Length of [`BreakerState::contributed`] at this opportunity.
    contributed_len: usize,
    /// Length of [`BreakerState::subtrees`] at this opportunity, as [saved](SubtreeHistory::save).
    subtrees_len: usize,
}

/// Reason that the line breaker has yielded control flow
#[derive(Clone, Debug)]
pub enum YieldData {
    /// Control flow was yielded because a line break occurred.
    /// The `reason` field of the [`LineBreakData`] contains a specific reason about what caused a
    /// line break at this location.
    LineBreak(LineBreakData),
    /// Control flow was yielded because content on the line caused the line to exceed the max height
    ///
    /// The caller is responsible for finding a new location for the line with a greater available height
    /// adjusting the line geometry to the new position and resuming iteration.
    ///
    /// Note: that by default no max height is set (and one is not required for laying out text into
    /// rectangular regions), so you will only encounter this if you explicitly set a max height
    /// using [`BreakerState::set_line_max_height`].
    MaxHeightExceeded(MaxHeightBreakData),
    /// Control flow was yielded because an inline box with kind [`InlineBoxKind::CustomOutOfFlow`]
    /// was encountered.
    ///
    /// Parley does not position these boxes itself. The caller is responsible for
    /// placing the box (e.g. via a caller-owned algorithm), adjusting the line geometry through
    /// [`BreakerState`], and then resuming iteration.
    InlineBoxBreak(BoxBreakData),
}

#[derive(Clone, Debug)]
/// Information about a line break
pub struct LineBreakData {
    /// The reason for the line break (see [`BreakReason`] for details)
    pub reason: BreakReason,
    /// The metrics of the line.
    ///
    /// As the line isn't aligned yet, [`LineMetrics::offset`] is 0.
    pub metrics: LineMetrics,
    /// The position of the top of the line
    pub line_y_start: f64,
    /// The position of the bottom of the line
    pub line_y_end: f64,
    /// pyro: where the line's text ends (a byte offset; after the newline of a forced break).
    pub text_end: usize,
}

#[derive(Clone, Debug)]
/// Information about a "max height break" (where control flow has been yielded due to the
/// line's configured max height being exceeded by content by laid out into the line).
pub struct MaxHeightBreakData {
    /// The current advance of the in-progress line
    pub advance: f32,
    /// The current line height of the in-progress line
    pub line_height: f32,
}

#[derive(Clone, Debug)]
/// Information about a "box break" (where control flow has been yielded due to an inline box
/// with kind [`InlineBoxKind::CustomOutOfFlow`] being encountered during layout.
pub struct BoxBreakData {
    /// The user-supplied ID for the inline box
    pub inline_box_id: u64,
    /// The index of the inline box within `Layout::inline_boxes()`
    pub inline_box_index: usize,
    /// The current advance of the line (up to but *not* including the `CustomOutOfFlow` box)
    pub advance: f32,
}

#[derive(Clone)]
/// The mutable state of the line breaker.
///
/// This is exposed so that callers using [`BreakLines`] directly can inspect and
/// adjust line geometry between calls to [`BreakLines::break_next`].
///
/// A `BreakerState` can be cloned and later passed to [`BreakLines::revert_to`]
/// to retry layout from a saved checkpoint.
pub struct BreakerState {
    /// The number of items that have been processed (used to revert state)
    items: usize,
    /// The number of lines that have been processed (used to revert state)
    lines: usize,

    /// Iteration state: the current item (within the layout)
    item_idx: usize,
    /// Iteration state: the current run (within the layout)
    run_idx: usize,
    /// Iteration state: the current shaped cluster.
    ///
    /// This indexes into [`parley_engine::ShapedText::shaped_clusters`]. It's atom-aligned, pointing
    /// at the start of the next atom to consume.
    //
    // TODO: rename this `shaped_cluster_idx`
    cluster_idx: u32,

    /// The x coordinate of the left/start of the current line
    line_x: f32,
    /// The y coordinate of the top/start of the current line
    /// Use of f64 here is important. f32 causes test failures due to accumulated error
    line_y: f64,
    /// pyro: what the previous line leaves for the next line's annotations (Blink's
    /// `BlockStartAnnotationSpace`): positive, room under its content an annotation over the
    /// next line's text can take; negative, how far its annotations overflow its line box
    /// downwards, which room over the next line's content takes back.
    annotation_space: f32,

    /// The max advance of the entire layout.
    layout_max_advance: f32,
    /// The max advance (max width) of the current line. This must be <= the `layout_max_advance`.
    line_max_advance: f32,
    /// The max height available to the current line.
    line_max_height: f32,
    /// pyro: lines wrap where their content passes this advance, when it is less than the
    /// line's max advance; the line keeps its max advance for alignment (`text-wrap: balance`).
    wrap_limit: f32,
    /// pyro: what every line's room to wrap in is narrowed by, keeping its max advance for
    /// alignment (`text-wrap: balance` beside floats, whose lines differ in width).
    wrap_reduction: f32,

    /// The state of the current line
    line: LineState,
    /// Style indices whose span box has already been added to the current line (see
    /// [`LineBoxMetrics::add_style`]). Lives here rather than in [`LineState`] so that saving a
    /// line-breaking opportunity only records its length; reverting truncates it back.
    contributed: SmallVec<[u16; 8]>,
    /// Extents of the aligned subtrees rooted at `top`/`bottom` spans on the current line. Like
    /// [`Self::contributed`], saving a line-breaking opportunity only records its length.
    subtrees: SubtreeHistory,

    // Saved breaker states for reverting to a previously encountered line-breaking opportunity
    /// Saved breaker state for the last non-emergency line-breaking opportunity
    prev_boundary: Option<PrevBoundaryState>,
    /// Saved breaker state for the last emergency line-breaking opportunity
    emergency_boundary: Option<PrevBoundaryState>,
    /// pyro: saved breaker state for the last phrase fallback opportunity (`word-break:
    /// auto-phrase`), taken before an emergency one when the line has no regular opportunity.
    phrase_boundary: Option<PrevBoundaryState>,
    /// pyro: the last opportunities inside 1, 2 and 3 or more `wrap-inside: avoid` boxes, which
    /// a line takes only without one in fewer of them (`TextStyle::wrap_avoid_depth`).
    avoid_boundaries: [Option<PrevBoundaryState>; 3],
    /// pyro: consecutive lines that ended with a hyphenation break (`hyphenate-limit-lines`).
    consecutive_hyphens: u32,
}

impl Default for BreakerState {
    fn default() -> Self {
        Self {
            items: 0,
            lines: 0,
            item_idx: 0,
            run_idx: 0,
            cluster_idx: 0,
            line_x: 0.0,
            line_y: 0.0,
            annotation_space: 0.0,
            layout_max_advance: 0.0,
            line_max_advance: 0.0,
            line_max_height: f32::MAX,
            wrap_limit: f32::INFINITY,
            wrap_reduction: 0.0,
            consecutive_hyphens: 0,
            line: LineState::default(),
            contributed: SmallVec::new(),
            subtrees: SubtreeHistory::default(),
            prev_boundary: None,
            emergency_boundary: None,
            phrase_boundary: None,
            avoid_boundaries: [None, None, None],
        }
    }
}

impl BreakerState {
    /// Add the atom currently being evaluated to the current line.
    ///
    /// `style_index` is the style of the atom's first character. The span boxes of the atom's
    /// styles (and those of their ancestors) are added to the line too, as is the box of the atom's
    /// run, see [`LineBoxMetrics::add_text`]. `is_word_separator` is `true` iff the atom is a
    /// [word separator](`is_word_separator`), i.e., a justification opportunity.
    #[inline]
    fn append_atom_to_line<B: Brush>(
        &mut self,
        atom: &Atom<'_>,
        next_x: f32,
        style_index: u16,
        data: &LayoutData<B>,
        is_word_separator: bool,
    ) {
        self.line.items.end = self.item_idx + 1;
        self.line.clusters.end = atom.shaped_clusters_range().end;
        self.cluster_idx = atom.shaped_clusters_range().end;
        self.line.x = next_x;
        // pyro: the atom's justification opportunities (`text-justify`): a word separator's, and
        // those before and after its characters (none before the line's content).
        let first = atom.characters()[0].flags;
        let line_start = !self.line.has_inline_content;
        self.line.num_word_separators += u32::from(is_word_separator && !first.is_no_justify())
            + u32::from(first.expands_before() && !line_start)
            + u32::from(atom.characters().last().is_some_and(|last| last.flags.expands_after()));
        if line_start {
            self.line.content_start = atom.shaped_clusters_range().start;
        }
        if let Some(last) = atom.characters().last() {
            self.line.last_char = Some((last.style_index, last.whitespace != Whitespace::None));
            self.line.after_box = false;
        }
        self.line.shy = None;
        self.line.no_break_after = false;
        // pyro: an invisible formatting character (a bidi control, an empty inline box's strut)
        // is no content that starts the line.
        if atom.advance() != 0.0 || atom.characters()[0].whitespace != Whitespace::None {
            self.line.has_inline_content = true;
        }
        // pyro: a soft hyphen alone in its cluster, or one that shaping merged into the cluster
        // before it (a font without a space glyph: HarfRust deletes the default ignorable).
        let characters = atom.characters();
        let clusters = atom.shaped_clusters_range();
        let shy_at = match characters {
            [character] if character.flags.is_soft_hyphen() && clusters.len() == 1 => {
                Some((clusters.start, false, character.style_index))
            }
            [_, .., last] if last.flags.is_soft_hyphen() && !clusters.is_empty() => {
                Some((clusters.end - 1, true, last.style_index))
            }
            _ => None,
        };
        if let Some((cluster, keep, shy_style)) = shy_at {
            use crate::style::SoftHyphen;
            let limit_reached = data.styles[shy_style as usize]
                .hyphenate_limit_lines
                .is_some_and(|limit| self.consecutive_hyphens >= limit);
            let run = data.shaped_text.runs().get(self.run_idx);
            let font_hyphen = || run.and_then(|run| run.hyphen);
            let rtl = run.is_some_and(|run| run.bidi_level.is_rtl());
            let replacement = data.replacements.iter().position(|entry| (entry.0, entry.1) == (shy_style, rtl));
            let glyph = if limit_reached {
                self.line.no_break_after = true;
                None
            } else {
                match data.styles[shy_style as usize].soft_hyphen {
                    SoftHyphen::Auto => font_hyphen(),
                    SoftHyphen::Char(_) | SoftHyphen::Chars(_) => {
                        replacement.map(|index| (0, data.replacements[index].2.full_width()))
                    }
                    SoftHyphen::Hidden => None,
                    SoftHyphen::NoBreak => {
                        self.line.no_break_after = true;
                        None
                    }
                }
            };
            let form = data.broken_forms.iter().position(|part| {
                part.clusters.end == cluster + 1 && part.clusters.end < part.group_end
                    && part.clusters.start >= self.line.clusters.start
            });
            let delta = form.map_or(0., |index| {
                let part = &data.broken_forms[index];
                part.layout.full_width() - data.shaped_text.shaped_clusters()[part.clusters.start as usize].advance
            });
            self.line.shy = (glyph.is_some() || form.is_some() && !self.line.no_break_after).then(|| Shy {
                cluster,
                glyph,
                advance: glyph.map_or(0., |g| g.1) + delta,
                form,
                keep,
                rtl,
                replacement,
            });
        }
        // pyro: a tab that goes to a tab stop keeps what is before it where it is.
        if self.line.tabs.last().is_some_and(|tab| tab.0 == atom.shaped_clusters_range().start) {
            self.line.num_word_separators = 0;
            self.line.justify_from = atom.shaped_clusters_range().end;
        }
        // pyro: under the line height quirk a line break counts only on a line without other
        // content (a `<br>` alone sets its line's height; Blink's `PlaceControlItem`).
        if !(data.line_height_quirk
            && self.line.box_metrics.has_content
            && atom.characters()[0].whitespace == Whitespace::Newline)
        {
            self.line.box_metrics.add_text(
                self.item_idx,
                self.run_idx,
                style_index,
                atom.characters(),
                data,
                &mut self.contributed,
                &mut self.subtrees,
            );
        }
        self.update_max_height_exceeded();
    }

    /// Add an inline box to the line.
    ///
    /// `ascent` and `descent` are the distances the box extends above and below the line's root
    /// baseline respectively. A box with its bottom aligned to the baseline is simply one with a
    /// zero descent. The box grows the line only insofar as it extends beyond the text.
    pub fn append_inline_box_to_line(&mut self, next_x: f32, ascent: f32, descent: f32) {
        self.item_idx += 1;
        self.line.items.end += 1;
        self.line.x = next_x;
        self.line
            .box_metrics
            .add_inline_box(0, 0., ascent, descent, [0.; 2], &mut self.subtrees);
        self.update_max_height_exceeded();
    }

    /// Add an in-flow inline box to the line at its resolved `placement` (ignored for
    /// `vertical-align: top | bottom`, which only constrains the line box).
    fn append_aligned_inline_box_to_line(
        &mut self,
        next_x: f32,
        inline_box: &InlineBox,
        placement: InlineBoxPlacement,
        quantize: bool,
    ) {
        self.line.shy = None;
        self.line.no_break_after = false;
        self.line.has_inline_content = true;
        self.item_idx += 1;
        self.line.items.end += 1;
        self.line.x = next_x;
        // pyro: an atomic inline is in-flow content whatever its size: its line is no invisible
        // line box (CSS Inline 3 § 4.1), it has its strut (WPT CSS2 `floats-clear/floats-031`: an
        // empty `inline-block` alone on a line).
        self.line.box_metrics.has_content = true;
        if inline_box.vertical_align.is_line_relative() {
            self.line.box_metrics.add_line_relative_inline_box(
                inline_box.vertical_align,
                inline_box.height,
                placement.annotation,
                quantize,
            );
        } else {
            self.line.box_metrics.add_inline_box(
                placement.aligned_subtree_root,
                placement.baseline_offset,
                placement.ascent,
                placement.descent,
                placement.annotation,
                &mut self.subtrees,
            );
        }
        self.update_max_height_exceeded();
    }

    /// Store the current iteration state so that we can revert to it if we later want to take
    /// the line breaking opportunity at this point.
    fn mark_line_break_opportunity(&mut self) {
        self.prev_boundary = Some(PrevBoundaryState {
            item_idx: self.item_idx,
            run_idx: self.run_idx,
            cluster_idx: self.cluster_idx,
            state: self.line.clone(),
            contributed_len: self.contributed.len(),
            subtrees_len: self.subtrees.save(),
        });
    }

    /// Store the current iteration state so that we can revert to it if we later want to take
    /// an *emergency* line breaking opportunity at this point.
    fn mark_emergency_break_opportunity(&mut self) {
        self.emergency_boundary = Some(PrevBoundaryState {
            item_idx: self.item_idx,
            run_idx: self.run_idx,
            cluster_idx: self.cluster_idx,
            state: self.line.clone(),
            contributed_len: self.contributed.len(),
            subtrees_len: self.subtrees.save(),
        });
    }

    /// pyro: a soft wrap opportunity inside `depth` boxes with `wrap-inside: avoid`: a regular one
    /// outside them, else one taken only without an opportunity in fewer of them.
    fn mark_line_break_opportunity_at_depth(&mut self, depth: u8) {
        if depth == 0 {
            self.mark_line_break_opportunity();
            return;
        }
        self.avoid_boundaries[usize::from(depth.min(3)) - 1] = Some(PrevBoundaryState {
            item_idx: self.item_idx,
            run_idx: self.run_idx,
            cluster_idx: self.cluster_idx,
            state: self.line.clone(),
            contributed_len: self.contributed.len(),
            subtrees_len: self.subtrees.save(),
        });
    }

    /// pyro: store the current iteration state as a phrase fallback opportunity.
    fn mark_phrase_break_opportunity(&mut self) {
        self.phrase_boundary = Some(PrevBoundaryState {
            item_idx: self.item_idx,
            run_idx: self.run_idx,
            cluster_idx: self.cluster_idx,
            state: self.line.clone(),
            contributed_len: self.contributed.len(),
            subtrees_len: self.subtrees.save(),
        });
    }

    /// Revert boundary state to prev state
    fn reset_to(&mut self, prev_state: PrevBoundaryState) {
        self.item_idx = prev_state.item_idx;
        self.run_idx = prev_state.run_idx;
        self.cluster_idx = prev_state.cluster_idx;
        self.line = prev_state.state;
        self.contributed.truncate(prev_state.contributed_len);
        self.subtrees.restore(prev_state.subtrees_len);
    }

    /// The state at the start of the current line, for [`BreakLines::resume`].
    fn line_start(&self) -> LineStart {
        LineStart {
            item_idx: self.item_idx,
            run_idx: self.run_idx,
            cluster_idx: self.cluster_idx,
            items: self.line.items.clone(),
            clusters: self.line.clusters.clone(),
            text_wrap_mode: self.line.text_wrap_mode,
            line_x: self.line_x,
            line_y: self.line_y,
            annotation_space: self.annotation_space,
            layout_max_advance: self.layout_max_advance,
            line_max_advance: self.line_max_advance,
            line_max_height: self.line_max_height,
            read_end: 0,
            read_item_end: 0,
        }
    }

    /// Whether a line that started at `start` had the line geometry this state gives the
    /// current line (all but its block position).
    fn same_geometry(&self, start: &LineStart) -> bool {
        start.line_x.to_bits() == self.line_x.to_bits()
            && start.layout_max_advance.to_bits() == self.layout_max_advance.to_bits()
            && start.line_max_advance.to_bits() == self.line_max_advance.to_bits()
            && start.line_max_height.to_bits() == self.line_max_height.to_bits()
    }

    #[inline(always)]
    fn update_max_height_exceeded(&mut self) {
        self.line.max_height_exceeded = self.line_max_height != f32::MAX
            && self.line.box_metrics.line_height() > self.line_max_height;
    }

    /// Get the max-advance of the entire layout
    #[inline(always)]
    pub fn layout_max_advance(&self) -> f32 {
        self.layout_max_advance
    }
    /// Set the max-advance of the entire layout
    #[inline(always)]
    pub fn set_layout_max_advance(&mut self, advance: f32) {
        self.layout_max_advance = advance;
    }

    /// Get the max-advance of the current line
    #[inline(always)]
    pub fn line_max_advance(&self) -> f32 {
        self.line_max_advance
    }
    /// Set the max-advance of the current line
    #[inline(always)]
    pub fn set_line_max_advance(&mut self, advance: f32) {
        self.line_max_advance = advance;
    }

    /// pyro: makes lines wrap where their content passes `advance` (less than the line's max
    /// advance), while they keep their max advance for alignment. Infinite by default.
    #[inline(always)]
    pub fn set_wrap_limit(&mut self, advance: f32) {
        self.wrap_limit = advance;
    }

    /// pyro: makes every line wrap where its content passes its max advance less `reduction`,
    /// while it keeps its max advance for alignment. Zero by default.
    #[inline(always)]
    pub fn set_wrap_reduction(&mut self, reduction: f32) {
        self.wrap_reduction = reduction;
    }

    /// Get the max-height of the current line
    #[inline(always)]
    pub fn line_max_height(&self) -> f32 {
        self.line_max_height
    }
    /// Set the max-height of the current line.
    #[inline(always)]
    pub fn set_line_max_height(&mut self, height: f32) {
        self.line_max_height = height;
        self.update_max_height_exceeded();
    }

    /// Get the x-offset of the current line
    #[inline(always)]
    pub fn line_x(&self) -> f32 {
        self.line_x
    }
    /// Set the x-offset for the current line.
    #[inline(always)]
    pub fn set_line_x(&mut self, x: f32) {
        self.line_x = x;
    }

    /// Get the y-offset of the current line
    #[inline(always)]
    pub fn line_y(&self) -> f64 {
        self.line_y
    }
    /// Set the y-offset for the current line.
    #[inline(always)]
    pub fn set_line_y(&mut self, y: f64) {
        self.line_y = y;
    }

    /// pyro: room over the current line that an annotation over its text takes before the line
    /// moves down: the space an initial letter's raise leaves above the first line (Blink treats
    /// it as the line's `BlockStartAnnotationSpace`). See [`LineMetrics::annotation_shift`].
    #[inline(always)]
    pub fn set_annotation_space(&mut self, space: f32) {
        self.annotation_space = space;
    }

    /// pyro: the index of the layout item to be laid out next: after a line break, the first item
    /// of the next line (an item a line wrapped before is laid out again on the next line).
    #[inline(always)]
    pub fn item_index(&self) -> usize {
        self.item_idx
    }
}

/// Line breaking support for a paragraph.
pub struct BreakLines<'a, B: Brush> {
    layout: &'a mut Layout<B>,
    lines: LineLayout,
    state: BreakerState,
    prev_state: Option<BreakerState>,
    done: bool,
    /// The inputs of the break that produced the lines kept from the layout's previous build,
    /// which `lines` holds until [`Self::resume`] continues after them or breaking starts over.
    adopted: Option<BreakInputs>,
    /// Whether the current line's start has been recorded in `lines.line_starts`.
    line_open: bool,
    /// Whether this break can be repeated from its recorded line starts: the caller neither
    /// placed boxes nor reverted mid-line. When not, no line starts are kept.
    resumable: bool,
    /// The end of the shaped clusters the breaker has read so far (exclusive): every line ended
    /// so far was decided by clusters before it. Recorded in each [`LineStart`].
    read_end: u32,
    /// The end of `LayoutData::items` the breaker has read so far (exclusive). Recorded in each
    /// [`LineStart`].
    read_item_end: usize,
}

impl<'a, B: Brush> BreakLines<'a, B> {
    pub(crate) fn new(layout: &'a mut Layout<B>) -> Self {
        layout.data.width = 0.;
        layout.data.height = 0.;
        // pyro: line edges are decided again from the shaped clusters.
        layout.data.restore_edge_clusters();
        layout.data.restore_shown_hyphens();
        // pyro: and `text-fit` scales again.
        layout.data.line_style_metrics.clear();
        let mut lines = LineLayout::default();
        lines.swap(&mut layout.data);
        lines.clear();
        // Lines kept from the previous build stay until `resume` or the first line.
        let adopted = layout.data.adopted.inputs.take();
        if adopted.is_some() {
            let kept = &mut layout.data.adopted;
            core::mem::swap(&mut lines.lines, &mut kept.lines);
            core::mem::swap(&mut lines.line_items, &mut kept.line_items);
            core::mem::swap(
                &mut lines.aligned_subtree_offsets,
                &mut kept.aligned_subtree_offsets,
            );
            core::mem::swap(&mut lines.line_starts, &mut kept.line_starts);
        }
        let has_cloned_spans = layout
            .data
            .inline_boxes
            .iter()
            .any(|b| b.inline_box.clone);
        let mut this = Self {
            layout,
            lines,
            state: BreakerState::default(),
            prev_state: None,
            done: false,
            adopted,
            line_open: false,
            resumable: !has_cloned_spans,
            read_end: 0,
            read_item_end: 0,
        };
        this.reset_line();
        this
    }

    /// Continues breaking after the lines kept when the layout was built again from text with
    /// the same beginning (see [`crate::layout::resume`]), and returns how many lines were kept.
    ///
    /// Call it once the state is set up for the first line, before the first
    /// [`Self::break_next`], with the line x and max advance the caller gives every later line
    /// (it must give them all the same, as without floats). The kept lines are used only if the
    /// break that produced them had the layout max advance, text indent and max line height this
    /// one has, started the first line where the state now starts it, and gave the first line
    /// the geometry the state now gives it and every later line `line_x` and `line_max_advance`.
    /// Otherwise, and when nothing was kept, this returns 0 and breaking starts from the first
    /// line.
    pub fn resume(&mut self, line_x: f32, line_max_advance: f32) -> usize {
        let Some(inputs) = self.adopted.take() else {
            return 0;
        };
        let kept = self.lines.lines.len();
        let data = &self.layout.data;
        let starts = &self.lines.line_starts;
        // pyro: `text-fit` lines are not kept: their scales and span metrics are per break.
        let same_inputs = kept > 0
            && starts.len() == kept + 1
            && !self.line_open
            && data.text_fit.kind == crate::TextFitKind::None
            && self.lines.lines.iter().all(|line| line.text_fit.is_none())
            && inputs.layout_max_advance.to_bits() == self.state.layout_max_advance.to_bits()
            && inputs.indent_amount.to_bits() == data.indent_amount.to_bits()
            && inputs.indent_options == data.indent_options
            && starts[0].line_y.to_bits() == self.state.line_y.to_bits()
            && starts[0].annotation_space.to_bits() == self.state.annotation_space.to_bits()
            && self.state.same_geometry(&starts[0])
            && starts[1..].iter().all(|start| {
                start.line_x.to_bits() == line_x.to_bits()
                    && start.line_max_advance.to_bits() == line_max_advance.to_bits()
                    && start.layout_max_advance.to_bits()
                        == self.state.layout_max_advance.to_bits()
                    && start.line_max_height.to_bits() == self.state.line_max_height.to_bits()
            });
        if !same_inputs {
            self.lines.clear();
            return 0;
        }
        let start = self.lines.line_starts.pop().unwrap();
        let state = &mut self.state;
        state.item_idx = start.item_idx;
        state.run_idx = start.run_idx;
        state.cluster_idx = start.cluster_idx;
        state.line.items = start.items;
        state.line.clusters = start.clusters;
        state.line.text_wrap_mode = start.text_wrap_mode;
        state.line_x = start.line_x;
        state.line_y = start.line_y;
        state.annotation_space = start.annotation_space;
        state.line_max_advance = start.line_max_advance;
        state.items = self.lines.line_items.len();
        state.lines = kept;
        self.read_end = start.read_end;
        self.read_item_end = start.read_item_end;
        self.reset_line();
        kept
    }

    /// Drops the lines kept from the previous build unless [`Self::resume`] took them.
    #[inline(always)]
    fn discard_adopted(&mut self) {
        if self.adopted.take().is_some() {
            self.lines.clear();
        }
    }

    /// Reset the per-line running state in preparation for building a new line.
    ///
    /// The line starts out containing the root span box (the "strut", CSS 2 §10.8).
    fn reset_line(&mut self) {
        let state = &mut self.state;
        state.line.reset();
        state.contributed.clear();
        state.subtrees.clear();
        // pyro: under the line height quirk, text adds the strut with its own span boxes.
        if !self.layout.data.line_height_quirk {
            // pyro: the first line's strut is its `::first-line` root style's.
            let root = self.layout.data.first_line_root.filter(|_| self.lines.lines.is_empty()).unwrap_or(0);
            state.line.box_metrics.add_style(
                root,
                &self.layout.data.style_metrics,
                &mut state.contributed,
                &mut state.subtrees,
            );
        }
        state.update_max_height_exceeded();
    }

    /// pyro: whether the line may wrap before the content that starts at item `item_idx`: text
    /// with a soft wrap opportunity before its first cluster, or an in-flow box. Span start
    /// edges and out-of-flow boxes before that content are passed over.
    fn wraps_before_item(&mut self, item_idx: usize) -> bool {
        let data = &self.layout.data;
        let items = &data.items;
        for (offset, item) in items.get(item_idx..).unwrap_or_default().iter().enumerate() {
            let idx = item_idx + offset;
            self.read_item_end = self.read_item_end.max(idx + 1);
            match item.kind {
                LayoutItemKind::TextRun => {
                    let run = data.shaped_text.run_slice(item.index as u32);
                    let run_start = data.shaped_text.runs()[item.index].shaped_clusters_range.start;
                    if let Some(cluster) = run.shaped_clusters().first() {
                        self.read_end = self.read_end.max(run_start + 1);
                        return cluster.is_soft_wrap_opportunity_before();
                    }
                    return false;
                }
                LayoutItemKind::InlineBox => match data.inline_boxes[item.index].inline_box.kind {
                    InlineBoxKind::InFlow => return true,
                    InlineBoxKind::SpanEnd => return false,
                    _ => {}
                },
            }
        }
        self.read_item_end = self.read_item_end.max(items.len() + 1);
        false
    }

    /// pyro: whether the line may end after `atom` (in `self.state.item_idx`) so that
    /// `hanging-punctuation` can hang it: either the next cluster in the run has a soft wrap
    /// opportunity before it or is whitespace, or no non-zero span edge or non-wrapping in-flow
    /// box intervenes before such a cluster or the end of the layout.
    fn can_hang_after_atom(&self, atom: &Atom<'_>, run_end: u32) -> bool {
        let mut atom_end = atom.shaped_clusters_range().end;
        let data = &self.layout.data;
        while atom_end < run_end {
            let Some(next) = data.shaped_text.shaped_clusters().get(atom_end as usize) else {
                break;
            };
            if next.advance == 0.0
                && next.whitespace() == Whitespace::None
                && !next.is_soft_wrap_opportunity_before()
            {
                atom_end += 1;
                continue;
            }
            return next.is_soft_wrap_opportunity_before() || next.whitespace() != Whitespace::None;
        }
        let atom_wraps = atom.characters().last().is_some_and(|c| {
            data.styles[usize::from(c.style_index)].text_wrap_mode == TextWrapMode::Wrap
        });
        for item in data.items.get(self.state.item_idx + 1..).unwrap_or_default() {
            match item.kind {
                LayoutItemKind::InlineBox => {
                    let layout_box = &data.inline_boxes[item.index];
                    let ibox = &layout_box.inline_box;
                    match ibox.kind {
                        InlineBoxKind::InFlow => {
                            return atom_wraps
                                && data.styles[usize::from(layout_box.parent_style_index)]
                                    .text_wrap_mode
                                    == TextWrapMode::Wrap;
                        }
                        InlineBoxKind::SpanStart | InlineBoxKind::SpanEnd if ibox.width > 0.0 => {
                            return false;
                        }
                        _ => {}
                    }
                }
                LayoutItemKind::TextRun => {
                    let slice = data.shaped_text.run_slice(item.index as u32);
                    for next in slice.shaped_clusters() {
                        if next.advance == 0.0
                            && next.whitespace() == Whitespace::None
                            && !next.is_soft_wrap_opportunity_before()
                        {
                            continue;
                        }
                        return next.is_soft_wrap_opportunity_before()
                            || next.whitespace() != Whitespace::None;
                    }
                }
            }
        }
        true
    }

    /// Add the layout's inline box `index` to the current line. Out-of-flow boxes contribute
    /// nothing to the line's metrics.
    fn append_layout_inline_box(&mut self, index: usize, next_x: f32) {
        let quantize = self.layout.data.quantize;
        let layout_box = &mut self.layout.data.inline_boxes[index];
        let inline_box = &layout_box.inline_box;
        if inline_box.kind == InlineBoxKind::InFlow {
            let placement = inline_box_placement(
                inline_box,
                layout_box.parent_style_index,
                &self.layout.data.style_metrics,
                quantize,
                self.layout.data.central_baseline,
            );
            layout_box.baseline_offset = placement.baseline_offset;
            // pyro: the box counts as a character of the span around it (`wraps_after`).
            self.state.line.last_char = Some((layout_box.parent_style_index, false));
            self.state.line.after_box = true;
            self.state.line.end_hang = 0.0;
            self.state
                .append_aligned_inline_box_to_line(next_x, inline_box, placement, quantize);
        } else {
            self.state
                .append_inline_box_to_line(next_x, f32::NEG_INFINITY, f32::NEG_INFINITY);
        }
    }

    /// pyro: CSS `text-fit` (Blink's `LineFitter`): the factor the line just committed scales its
    /// text by, its advance and span boxes at that scale. With
    /// [`TextFitTarget::Consistent`](crate::TextFitTarget) every line takes the block's factor
    /// once measured; otherwise a line that is not within two pixels of its width grows (shrinks)
    /// so that its text fills what its boxes leave, bar the last line of `per-line`.
    fn fit_line(&mut self, reason: BreakReason) {
        use crate::{TextFitKind, TextFitTarget};
        let data = &self.layout.data;
        let fit = data.text_fit;
        if fit.kind == TextFitKind::None {
            return;
        }
        let line_index = self.lines.lines.len() - 1;
        let line = &self.lines.lines[line_index];
        let fixed = data.line_fixed_advance(&self.lines.line_items[line.item_range.clone()]);
        let scale = match data.text_fit_scale {
            Some(scale) => scale,
            None => {
                if fit.target == TextFitTarget::Consistent {
                    return;
                }
                let content = line.metrics.advance - line.metrics.hanging_advance;
                let diff = line.max_advance - content;
                if !diff.is_finite() || diff.abs() < 2.0 * data.scale {
                    return;
                }
                let applies = match fit.kind {
                    TextFitKind::Grow => diff > 0.0,
                    TextFitKind::Shrink => diff < 0.0,
                    TextFitKind::None => false,
                };
                if !applies
                    || fit.target == TextFitTarget::PerLine
                        && matches!(reason, BreakReason::Explicit | BreakReason::None)
                {
                    return;
                }
                let flexible = content - fixed;
                if flexible <= 0.0 {
                    return;
                }
                fit.restrict((line.max_advance - fixed) / flexible)
            }
        };
        if !scale.is_finite() || scale <= 0.0 || scale == 1.0 {
            return;
        }
        let quantum = data.quantum();
        let data = &mut self.layout.data;
        let start = data.line_style_metrics.len() as u32;
        crate::layout::style_metrics::scale_style_metrics(
            &data.styles,
            &data.style_metrics,
            scale,
            quantum,
            &mut data.line_style_metrics,
        );
        let style_metrics = start..data.line_style_metrics.len() as u32;
        let line = &mut self.lines.lines[line_index];
        let text = line.metrics.advance - fixed;
        line.metrics.advance = fixed + text * scale;
        line.metrics.hanging_advance *= scale;
        line.metrics.collapsed_advance *= scale;
        line.text_fit = Some(crate::layout::data::LineTextFit {
            scale,
            style_metrics: style_metrics.clone(),
        });
        self.rescale_box_metrics(line_index, style_metrics, scale);
    }

    /// pyro: the vertical metrics of line `line_index` again, from its span boxes at `scale`
    /// (`style_metrics`, into [`LayoutData::line_style_metrics`]): those the line was built with
    /// are for unscaled text.
    fn rescale_box_metrics(&mut self, line_index: usize, style_metrics: Range<u32>, scale: f32) {
        let data = &mut self.layout.data;
        let quantum = data.quantum();
        let quantize = data.quantize;
        let table = &data.line_style_metrics[style_metrics.start as usize..style_metrics.end as usize];
        let state = &mut self.state;
        let has_content = state.line.box_metrics.has_content;
        state.line.box_metrics.reset();
        state.contributed.clear();
        state.subtrees.clear();
        if !data.line_height_quirk {
            state
                .line
                .box_metrics
                .add_style(0, table, &mut state.contributed, &mut state.subtrees);
        }
        let line = &self.lines.lines[line_index];
        let mut placements = Vec::new();
        for item in &self.lines.line_items[line.item_range.clone()] {
            match item.kind {
                LayoutItemKind::TextRun => {
                    let shaped_run = &data.shaped_text.runs()[item.index];
                    let clusters = data.shaped_text.shaped_clusters();
                    let mut last = None;
                    for cluster in item.shaped_cluster_range.clone() {
                        let style = clusters[cluster as usize].style_index;
                        if last == Some(style) {
                            continue;
                        }
                        last = Some(style);
                        state.line.box_metrics.add_style(
                            style,
                            table,
                            &mut state.contributed,
                            &mut state.subtrees,
                        );
                        // The run's own box, for `line-height: normal` with a fallback font.
                        let line_height = data.styles[usize::from(style)].line_height;
                        if let crate::style::LineHeight::MetricsRelative(_) = line_height {
                            let font = shaped_run.font_metrics.scaled(scale);
                            let height = line_height.resolve(shaped_run.font_size * scale, &font, quantum);
                            let run_box = BoxMetrics::from_font(&font, height, quantum);
                            let (offset, root) = table
                                .get(usize::from(style))
                                .map_or((0., 0), |m| (m.baseline_offset, m.aligned_subtree_root));
                            state.line.box_metrics.add_box(root, offset, run_box, &mut state.subtrees);
                        }
                    }
                }
                LayoutItemKind::InlineBox => {
                    let layout_box = &data.inline_boxes[item.index];
                    let inline_box = &layout_box.inline_box;
                    if inline_box.kind != InlineBoxKind::InFlow {
                        continue;
                    }
                    let placement =
                        inline_box_placement(inline_box, layout_box.parent_style_index, table, quantize, data.central_baseline);
                    placements.push((item.index, placement.baseline_offset));
                    if inline_box.vertical_align.is_line_relative() {
                        state.line.box_metrics.add_line_relative_inline_box(
                            inline_box.vertical_align,
                            inline_box.height,
                            placement.annotation,
                            quantize,
                        );
                    } else {
                        state.line.box_metrics.add_inline_box(
                            placement.aligned_subtree_root,
                            placement.baseline_offset,
                            placement.ascent,
                            placement.descent,
                            placement.annotation,
                            &mut state.subtrees,
                        );
                    }
                }
            }
        }
        state.line.box_metrics.has_content = has_content;
        for (index, offset) in placements {
            data.inline_boxes[index].baseline_offset = offset;
        }
    }

    /// Reset state when a line has been committed
    fn start_new_line(
        &mut self,
        reason: BreakReason,
        max_advance: f32,
        line_indent: f32,
    ) -> Option<YieldData> {
        // pyro: a line that wraps after a soft hyphen shows the hyphen of the font there; the
        // line's other soft hyphens show nothing (an earlier break may have ended a line at one).
        let shy = self.state.line.shy.take().filter(|shy| {
            matches!(reason, BreakReason::Regular | BreakReason::Emergency)
                && shy.cluster + 1 == self.state.line.clusters.end
        });
        let clusters = self.state.line.clusters.clone();
        let data = &mut self.layout.data;
        let mut shown = false;
        data.shown_hyphens.retain(|&(cluster, saved, _)| {
            if shy.is_some_and(|shy| shy.cluster == cluster) {
                shown = true;
                true
            } else if clusters.contains(&cluster) {
                alloc::sync::Arc::make_mut(&mut data.shaped_text).restore_cluster(cluster, saved);
                false
            } else {
                true
            }
        });
        if let Some(shy) = shy {
            if !shown
                && let Some(left) = shy.form
            {
                let end = data.broken_forms[left].group_end;
                let right = data.broken_forms.iter().position(|part| part.clusters == (shy.cluster + 1..end));
                for index in core::iter::once(left).chain(right) {
                    let part = &data.broken_forms[index];
                    let cluster = part.clusters.start;
                    let width = part.layout.full_width();
                    let saved = data.shaped_text_mut().set_fragment_placeholder(cluster, width);
                    data.active_forms.push((shy.cluster, index, saved));
                }
            }
            if !shown
                && let Some(saved) = data.shaped_text_mut().show_hyphen(shy.cluster, shy.glyph.as_slice(), shy.keep, shy.rtl)
            {
                data.shown_hyphens.push((shy.cluster, saved, shy.replacement.map(|index| (index, shy.keep))));
                shown = true;
            }
            if shown {
                self.state.line.x += shy.advance;
            }
        }
        if shy.is_some() {
            self.state.consecutive_hyphens += 1;
        } else {
            self.state.consecutive_hyphens = 0;
        }
        // pyro: the line's tabs take the advances that reach their stops.
        if !self.state.line.tabs.is_empty() {
            let shaped = self.layout.data.shaped_text_mut();
            for (cluster, advance) in self.state.line.tabs.drain(..) {
                shaped.set_cluster_advance(cluster, advance);
            }
        }
        // pyro: and its edges their fullwidth punctuation trimming.
        if let Some((cluster, dx, d_advance)) = self.state.line.start_trim.take() {
            self.layout.data.shift_edge_cluster(cluster, dx, d_advance);
        }
        if let Some((cluster, removed)) = self.state.line.end_trim.take() {
            // Only where the line wraps after it: a paragraph's (or forced break's) last line
            // that fits only so overflows with the bracket full-width, as in Chromium.
            let always = self.layout.data.styles[self.layout.data.shaped_text.characters()[self
                .layout
                .data
                .shaped_text
                .shaped_clusters()[cluster as usize]
                .chars_range()
                .start as usize]
                .style_index as usize]
                .text_spacing_trim
                == crate::style::TextSpacingTrim::TrimBoth;
            if always || matches!(reason, BreakReason::Regular | BreakReason::Emergency) {
                self.layout.data.shift_edge_cluster(cluster, 0.0, -removed);
            } else {
                self.state.line.x += removed;
            }
        }
        // pyro: a line that wraps inside a run keeps no legacy `kern` pair across its end
        // (`ShapedText::legacy_kern_across`): the glyphs on both sides lose their parts of it.
        if matches!(reason, BreakReason::Regular | BreakReason::Emergency)
            && let Some(last) = self.state.line.clusters.end.checked_sub(1)
            && self.state.line.clusters.start <= last
        {
            let next = self.state.line.clusters.end;
            let shaped = &self.layout.data.shaped_text;
            let last = if shy.is_some_and(|shy| !shy.keep && shy.form.is_none()) {
                (self.state.line.clusters.start..last).rev().find(|&index| {
                    let chars = shaped.shaped_clusters()[index as usize].chars_range();
                    !shaped.characters()[chars.start as usize..chars.end as usize].iter().all(|ch| ch.flags.is_soft_hyphen())
                })
            } else if shy.is_none() { Some(last) } else { None };
            if let Some(last) = last
                && let (Some(rtl), Some(next_rtl)) = (shaped.cluster_is_rtl(last), shaped.cluster_is_rtl(next))
                && rtl == next_rtl
            {
                let (left, right) = if rtl { (next, last) } else { (last, next) };
                if let Some((k1, k2)) = shaped.legacy_kern_across(left, right) {
                    self.layout.data.shift_edge_cluster(left, 0.0, -k1);
                    self.layout.data.shift_edge_cluster(right, -k2, -k2);
                    self.state.line.x -= if rtl { k2 } else { k1 };
                }
            }
            let shaped = &self.layout.data.shaped_text;
            if shy.is_none()
                && let Some(last) = last
            {
                let is_ws = |index: u32| {
                    let chars = shaped.shaped_clusters()[index as usize].chars_range();
                    !chars.is_empty()
                        && shaped.characters()[chars.start as usize..chars.end as usize]
                            .iter()
                            .all(|ch| ch.whitespace != Whitespace::None)
                };
                if is_ws(last) {
                    let mut ws_first = last;
                    while ws_first > self.state.line.clusters.start && is_ws(ws_first - 1) {
                        ws_first -= 1;
                    }
                    if ws_first > self.state.line.clusters.start {
                        let content_last = ws_first - 1;
                        if let (Some(rtl), Some(ws_rtl)) =
                            (shaped.cluster_is_rtl(content_last), shaped.cluster_is_rtl(ws_first))
                            && rtl == ws_rtl
                        {
                            let (left, right) = if rtl {
                                (ws_first, content_last)
                            } else {
                                (content_last, ws_first)
                            };
                            if let Some((k1, k2)) = shaped.legacy_kern_across(left, right) {
                                self.layout.data.shift_edge_cluster(left, 0.0, -k1);
                                self.layout.data.shift_edge_cluster(right, -k2, -k2);
                                self.state.line.x -= k1 + k2;
                            }
                        }
                    }
                }
            }
        }
        // pyro: a line ending after an ideograph or a letter drops the space `text-autospace`
        // put after it.
        if let Some(last) = self.state.line.clusters.end.checked_sub(1)
            && self.state.line.clusters.start <= last
        {
            let space = self.layout.data.trailing_autospace(last);
            if space != 0.0 {
                self.layout.data.shift_edge_cluster(last, 0.0, -space);
                self.state.line.x -= space;
            }
        }
        commit_line(
            self.layout,
            &mut self.lines,
            &mut self.state.line,
            max_advance,
            reason,
            line_indent,
        );
        // pyro: CSS `text-fit` scales the line's text to fill it.
        self.fit_line(reason);

        // A line containing only empty inline boxes (and no text) is an invisible line box with
        // zero height; the strut only applies once the line has content. The trailing empty line
        // after a final newline has no items and keeps the strut so the cursor has a position.
        let invisible = !self.state.line.box_metrics.has_content
            && !self.lines.lines.last().unwrap().item_range.is_empty();
        let line_height = if invisible {
            0.
        } else {
            self.state.line.box_metrics.line_height()
        };
        self.state.items = self.lines.line_items.len();
        self.state.lines = self.lines.lines.len();
        self.line_open = false;
        self.state.prev_boundary = None;
        self.state.emergency_boundary = None;
        self.state.phrase_boundary = None;
        self.state.avoid_boundaries = [None, None, None];

        // `finish_line` reads the line's accumulated vertical metrics from `self.state.line`, so
        // it must run before we reset the per-line running state. It may grow the line (e.g. the
        // trailing line after a final newline), so use the returned height.
        let line_height = self.finish_line(self.lines.lines.len() - 1, line_height, invisible);
        // pyro: `finish_line` may move the line up or down for annotations.
        let line_y_start = self.state.line_y;
        self.reset_line();

        self.state.line_y += line_height as f64;

        Some(YieldData::LineBreak(
            self.last_line_data(reason, line_y_start),
        ))
    }

    #[inline(always)]
    fn last_line_data(&self, reason: BreakReason, line_y_start: f64) -> LineBreakData {
        LineBreakData {
            reason,
            metrics: self.lines.lines.last().unwrap().metrics,
            line_y_start,
            line_y_end: self.state.line_y,
            text_end: self.lines.lines.last().unwrap().text_range.end,
        }
    }

    #[inline(always)]
    fn max_height_break_data(&self, line_height: f32) -> Option<YieldData> {
        Some(YieldData::MaxHeightExceeded(MaxHeightBreakData {
            advance: self.state.line.x,
            line_height,
        }))
    }

    #[inline(always)]
    pub fn state(&self) -> &BreakerState {
        &self.state
    }

    #[inline(always)]
    pub fn state_mut(&mut self) -> &mut BreakerState {
        &mut self.state
    }

    /// Set the max-advance of the previous line.
    ///
    /// This is an escape-hatch for allowing a custom width for
    /// alignment on each line, which is different to the breaking width.
    ///
    /// Should be used in combination with [`AlignmentOptions`](crate::AlignmentOptions::align_when_overflowing).
    ///
    /// This method changes a line's reported [`inline_max_coord`](LineMetrics::inline_max_coord), so
    /// if you use this method and read that value, you should be cautious.
    // This escape hatch has not been carefully evaluated for unexpected consequences.
    // It's current motivation is cases where Parley gives different line breaking results
    // than blink, for reasons which haven't been fully understood.
    #[doc(hidden)]
    pub fn set_prior_line_width(&mut self, advance: f32) {
        self.resumable = false;
        if let Some(line) = self.lines.lines.last_mut() {
            line.metrics.inline_max_coord = line.metrics.inline_min_coord + advance;
        }
    }

    /// Reverts the to an externally saved state.
    pub fn revert_to(&mut self, state: BreakerState) {
        self.resumable = false;
        self.state = state;
        let data = &mut self.layout.data;
        data.shown_hyphens.retain(|&(cluster, saved, _)| {
            if cluster < self.state.cluster_idx {
                return true;
            }
            alloc::sync::Arc::make_mut(&mut data.shaped_text).restore_cluster(cluster, saved);
            false
        });
        while data.active_forms.last().is_some_and(|entry| entry.0 >= self.state.cluster_idx) {
            let (_, index, saved) = data.active_forms.pop().unwrap();
            let start = data.broken_forms[index].clusters.start;
            alloc::sync::Arc::make_mut(&mut data.shaped_text).restore_cluster(start, saved);
        }
        self.lines.truncate(self.state.lines);
        self.lines.line_items.truncate(self.state.items);
        self.done = false;
    }

    /// Reverts the last computed line, returning to the previous state.
    #[inline(always)]
    pub fn revert(&mut self) -> bool {
        if let Some(state) = self.prev_state.take() {
            self.revert_to(state);
            true
        } else {
            false
        }
    }

    /// Returns the y-coordinate of the top of the current line
    #[inline(always)]
    pub fn committed_y(&self) -> f64 {
        self.state.line_y
    }

    /// Returns true if all the text has been placed into lines.
    #[inline(always)]
    pub fn is_done(&self) -> bool {
        self.done
    }

    /// Computes the next line in the paragraph. Returns the advance and size
    /// (width and height for horizontal layouts) of the line.
    pub fn break_next(&mut self) -> Option<YieldData> {
        let yielded = self.break_next_inner();
        // A line the caller placed boxes on, or that went past its max height, cannot be
        // broken again from its start without the caller.
        if !matches!(yielded, None | Some(YieldData::LineBreak(_))) {
            self.resumable = false;
        }
        yielded
    }

    #[inline(always)]
    fn break_next_inner(&mut self) -> Option<YieldData> {
        self.discard_adopted();
        assert!(
            self.state.layout_max_advance == f32::INFINITY
                || self.state.line_max_advance - self.state.layout_max_advance < 1.0
        );

        // Maintain iterator state
        if self.done {
            return None;
        }
        if !self.line_open {
            self.line_open = true;
            if self.resumable {
                let mut start = self.state.line_start();
                start.read_end = self.read_end;
                start.read_item_end = self.read_item_end;
                self.lines.line_starts.push(start);
            }
            if !self.state.line.cloned_spans.is_empty()
                && self.state.line.cloned_starts.is_empty()
                && self.state.item_idx < self.layout.data.items.len()
            {
                let mut cloned_width = 0.0;
                for &(start_idx, _) in &self.state.line.cloned_spans {
                    self.state.line.cloned_starts.push(start_idx);
                    cloned_width += self.layout.data.inline_boxes[start_idx].inline_box.width;
                }
                self.state.line.x += cloned_width;
                self.state.line.after_span_start = true;
            }
        }
        match &mut self.prev_state {
            Some(prev_state) => prev_state.clone_from(&self.state),
            None => self.prev_state = Some(self.state.clone()),
        }

        // HACK: ignore max_advance for empty layouts
        // Prevents crash when width is too small (https://github.com/linebender/parley/issues/186)
        let max_advance =
            if self.layout.data.text_len == 0 && self.layout.data.inline_boxes.is_empty() {
                f32::MAX
            } else {
                self.state.line_max_advance
            };

        let line_indent = self.resolve_indent();

        let max_advance = max_advance - line_indent;
        // pyro: what fits is also bounded by the wrap limit (`BreakerState::set_wrap_limit`).
        let fit_advance = max_advance.min(self.state.wrap_limit - line_indent) - self.state.wrap_reduction;
        // pyro: where the first line ends at the latest (`Layout::set_first_line_limit`).
        let first_line_end = self.layout.data.first_line_limit.filter(|_| self.lines.lines.is_empty());

        // Iterate over remaining runs in the Layout
        let item_count = self.layout.data.items.len();
        while self.state.item_idx < item_count {
            self.read_item_end = self.read_item_end.max(self.state.item_idx + 1);
            let item = &self.layout.data.items[self.state.item_idx];

            match item.kind {
                LayoutItemKind::InlineBox => {
                    let inline_box = &self.layout.data.inline_boxes[item.index].inline_box;
                    if !inline_box.kind.is_span_edge() {
                        // Non-edge inline boxes are sized by the caller: no line is kept past one.
                        self.read_end = u32::MAX;
                        self.read_item_end = usize::MAX;
                    }

                    // In-flow boxes are aligned relative to their containing style's span box
                    // (see `append_aligned_inline_box_to_line`). Out-of-flow boxes are not in-flow
                    // content: unlike an atomic inline they neither contribute to the line's
                    // extents nor introduce a line break opportunity, so they are appended to the
                    // line and otherwise skipped.
                    let (width_contribution, height_contribution) = match inline_box.kind {
                        InlineBoxKind::InFlow => (inline_box.width, inline_box.height),
                        InlineBoxKind::OutOfFlow => {
                            let index = item.index;
                            if self.state.line.x != 0.0
                                && !self.state.line.after_span_start
                                && self.state.line.text_wrap_mode == TextWrapMode::Wrap
                                && self.wraps_before_item(self.state.item_idx + 1)
                            {
                                self.state.mark_line_break_opportunity();
                                self.state.line.after_span_start = true;
                            }
                            self.append_layout_inline_box(index, self.state.line.x);
                            continue;
                        }
                        // If the box is a `CustomOutOfFlow` box then we yield control flow back to the caller.
                        // It is then the caller's responsibility to handle placement of the box.
                        InlineBoxKind::CustomOutOfFlow => {
                            return Some(YieldData::InlineBoxBreak(BoxBreakData {
                                inline_box_id: inline_box.id,
                                inline_box_index: item.index,
                                advance: self.state.line.x,
                            }));
                        }
                        // pyro: a span's start edge takes its width and stays with the content
                        // after it: where the line may wrap before that content, it wraps before
                        // the edge.
                        InlineBoxKind::SpanStart => {
                            let (index, width) = (item.index, inline_box.width);
                            let end_idx = inline_box
                                .clone
                                .then(|| find_cloned_span_end(&self.layout.data.inline_boxes, index))
                                .flatten();
                            if self.state.line.x != 0.0
                                && !self.state.line.after_span_start
                                && self.state.line.text_wrap_mode == TextWrapMode::Wrap
                                && self.wraps_before_item(self.state.item_idx + 1)
                            {
                                self.state.mark_line_break_opportunity();
                            }
                            self.append_layout_inline_box(index, self.state.line.x + width);
                            if let Some(end_idx) = end_idx {
                                self.state.line.cloned_spans.push((index, end_idx));
                            }
                            self.state.line.after_span_start = true;
                            continue;
                        }
                        // pyro: a span's end edge stays with the content before it: if it does
                        // not fit, the line wraps at its last opportunity.
                        InlineBoxKind::SpanEnd => {
                            let (index, width) = (item.index, inline_box.width);
                            if inline_box.clone
                                && let Some(pos) = self
                                    .state
                                    .line
                                    .cloned_spans
                                    .iter()
                                    .rposition(|&(_, end)| end == index)
                            {
                                self.state.line.cloned_spans.remove(pos);
                            }
                            let clone_reserve = self
                                .state
                                .line
                                .cloned_end_reserve(&self.layout.data.inline_boxes);
                            let next_x = self.state.line.x + width;
                            let hang_deduct = if width == 0.0 { self.state.line.end_hang } else { 0.0 };
                            if next_x - hang_deduct > fit_advance - clone_reserve + FIT_TOLERANCE
                                && let Some(prev) = self.state.prev_boundary.take()
                            {
                                self.state.reset_to(prev);
                                return self.start_new_line(
                                    BreakReason::Regular,
                                    max_advance,
                                    line_indent,
                                );
                            }
                            self.append_layout_inline_box(index, next_x);
                            if width > 0.0 {
                                self.state.line.end_hang = 0.0;
                            }
                            self.state.line.after_span_start = false;
                            continue;
                        }
                    };
                    // pyro: a box after a span's start edge stays on the edge's line.
                    let after_span_start = core::mem::take(&mut self.state.line.after_span_start);

                    // Compute the x position of the content being currently processed
                    let next_x = self.state.line.x + width_contribution;
                    let clone_reserve = self
                        .state
                        .line
                        .cloned_end_reserve(&self.layout.data.inline_boxes);

                    let box_will_be_appended =
                        next_x <= fit_advance - clone_reserve || self.state.line.x == 0.0;
                    if height_contribution > self.state.line_max_height && box_will_be_appended {
                        return self.max_height_break_data(height_contribution);
                    }

                    // pyro: the box's style is that of the span around it: whether the line
                    // may wrap before it is decided as before text (`wraps_after`), so that two
                    // `nowrap` spans each holding an image wrap between them in a block that wraps.
                    let box_style = self.layout.data.inline_boxes[item.index].parent_style_index;
                    let wraps_before = wraps_after(
                        &self.layout.data.styles,
                        self.state.line.last_char,
                        box_style,
                        self.state.line.text_wrap_mode,
                    );
                    let box_wrap_mode = self.layout.data.styles[usize::from(box_style)].text_wrap_mode;

                    // pyro: a glued box (`InlineBox::glue`) is a letter of the text around it: the
                    // line wraps at the opportunity before it, if any, and none follows it.
                    let glue = inline_box.glue;
                    // pyro: glue characters next to the box (`LayoutInlineBox::glued_before`): one
                    // before it keeps it on the line of the text before it, one after it keeps the
                    // opportunity after it from being taken.
                    let glued_before = self.layout.data.inline_boxes[item.index].glued_before;
                    let glued_after = self.layout.data.inline_boxes[item.index].glued_after;
                    // If the box fits on the current line (or we are at the start of the current line)
                    // then simply move on to the next item
                    if next_x <= fit_advance - clone_reserve || !wraps_before
                    {
                        self.append_layout_inline_box(item.index, next_x);
                        self.state.line.text_wrap_mode = box_wrap_mode;

                        // There is a soft wrap opportunity after an inline box, unless wrapping
                        // is disabled
                        if glue || glued_after {
                            self.state.line.after_box = false;
                        } else if self.state.line.text_wrap_mode == TextWrapMode::Wrap {
                            self.state.mark_line_break_opportunity_at_depth(
                                self.layout.data.styles[usize::from(box_style)].wrap_avoid_depth,
                            );
                        }
                    } else if (glue || glued_before) && self.state.line.x != 0.0 && self.state.line.has_inline_content {
                        if let Some(prev) = self.state.prev_boundary.take() {
                            self.state.reset_to(prev);
                            return self.start_new_line(BreakReason::Regular, max_advance, line_indent);
                        }
                        self.append_layout_inline_box(item.index, next_x);
                        self.state.line.text_wrap_mode = box_wrap_mode;
                        if glue || glued_after {
                            self.state.line.after_box = false;
                        } else if self.state.line.text_wrap_mode == TextWrapMode::Wrap {
                            self.state.mark_line_break_opportunity_at_depth(
                                self.layout.data.styles[usize::from(box_style)].wrap_avoid_depth,
                            );
                        }
                    } else if self.state.line.x == 0.0 || !self.state.line.has_inline_content {
                        // pyro: at the start of the line (after nothing but span edges: a 200px
                        // start margin in a 200px block, WPT css-text `text-indent-overflow-ref`)
                        // this box will never fit, so
                        // consume it, accept the overflow and mark the soft wrap opportunity after
                        // it: content that follows breaks there, and a box ending the paragraph
                        // ends its last line (Chromium) rather than leaving an empty line behind.
                        // pyro: unless wrapping is disabled there (`white-space: pre`: the text after
                        // the box stays on its line; WPT css-overflow `text-overflow-009`).
                        self.append_layout_inline_box(item.index, next_x);
                        self.state.line.text_wrap_mode = box_wrap_mode;
                        if box_wrap_mode == TextWrapMode::Wrap {
                            self.state.mark_line_break_opportunity_at_depth(
                                self.layout.data.styles[usize::from(box_style)].wrap_avoid_depth,
                            );
                        }
                    } else if after_span_start {
                        // pyro: the line wraps before the start edges the box follows, or not
                        // at all when the line starts with them.
                        if let Some(prev) = self.state.prev_boundary.take() {
                            self.state.reset_to(prev);
                            return self.start_new_line(
                                BreakReason::Regular,
                                max_advance,
                                line_indent,
                            );
                        }
                        self.append_layout_inline_box(item.index, next_x);
                        self.state.mark_line_break_opportunity();
                    } else {
                        return self.start_new_line(BreakReason::Regular, max_advance, line_indent);
                    }
                }
                LayoutItemKind::TextRun => {
                    let run_idx = item.index;
                    let run = Run::new(self.layout, 0, 0, run_idx, None);
                    let slice = run.full_slice();

                    // Additional spacing to apply between atoms.
                    let spacing = EffectiveSpacing::new(run.data.spacing, Justification::NONE);

                    let line_height = run.data.line_height;
                    let clone_fit_advance = fit_advance
                        - self
                            .state
                            .line
                            .cloned_end_reserve(&self.layout.data.inline_boxes);

                    // Iterate over the remaining atoms in the Run
                    for atom in slice.atoms_from(self.state.cluster_idx) {
                        // The breaker reads the atom and, to find where it ends, the first
                        // cluster after it.
                        self.read_end = self.read_end.max(atom.shaped_clusters_range().end + 1);
                        // Retrieve metadata about the atom
                        let first_character = &atom.characters()[0];
                        let whitespace = first_character.whitespace;
                        let is_newline = whitespace == Whitespace::Newline;
                        // Whether this atom is a justification opportunity.
                        let is_separator = is_word_separator(whitespace);
                        let is_soft_wrap_opportunity =
                            first_character.flags.is_soft_wrap_opportunity();
                        let max_height_exceeded = self.state.line.max_height_exceeded;
                        let style_index = first_character.style_index;
                        let style = &self.layout.data.styles[style_index as usize];

                        // Lag text_wrap_mode style by one atom
                        let text_wrap_mode = self.state.line.text_wrap_mode;
                        self.state.line.text_wrap_mode = style.text_wrap_mode;

                        // Take mandatory line breaks before checking for line wrapping.
                        if is_newline {
                            if max_height_exceeded {
                                return self.max_height_break_data(line_height);
                            }

                            self.state.append_atom_to_line(
                                &atom,
                                self.state.line.x,
                                style_index,
                                &self.layout.data,
                                is_separator,
                            );

                            return self.start_new_line(
                                BreakReason::Explicit,
                                max_advance,
                                line_indent,
                            );
                        } else if (is_soft_wrap_opportunity || self.state.line.after_box)
                            && wraps_after(&self.layout.data.styles, self.state.line.last_char, style_index, text_wrap_mode)
                        {
                            // We don't record boundaries when the advance is 0. As we do not want overflowing content to cause extra consecutive
                            // line breaks. We should accept the overflowing fragment in that scenario.
                            // pyro: nor after a span's start edge, which the opportunity was
                            // marked before.
                            // pyro: nor after a soft hyphen whose hyphen would not fit, when
                            // the line can end earlier, nor after one that `hyphens: none` has.
                            let hyphen_fits = self.state.prev_boundary.is_none()
                                || self.state.line.shy.is_none_or(|shy| {
                                    self.state.line.x + shy.advance <= clone_fit_advance + FIT_TOLERANCE
                                });
                            if self.state.line.x != 0.0
                                && !self.state.line.after_span_start
                                && hyphen_fits
                                && !self.state.line.no_break_after
                            {
                                // pyro: inside the `wrap-inside: avoid` boxes around both sides.
                                let styles = &self.layout.data.styles;
                                let depth = self.state.line.last_char.map_or(0, |(last, _)| {
                                    styles[usize::from(last)].wrap_avoid_depth.min(styles[usize::from(style_index)].wrap_avoid_depth)
                                });
                                self.state.mark_line_break_opportunity_at_depth(depth);
                                // break_opportunity = true;
                            }
                        } else if first_character.flags.is_phrase_fallback()
                            && text_wrap_mode == TextWrapMode::Wrap
                            && self.state.line.x != 0.0
                            && !self.state.line.after_span_start
                        {
                            // pyro: `word-break: auto-phrase` breaks here only when the line's
                            // phrase does not fit.
                            self.state.mark_phrase_break_opportunity();
                        } else if
                        // This text can contribute "emergency" line breaks.
                        // pyro: the characters on either side of the opportunity give it, as in
                        // Blink (WPT css-text `overflow-wrap-anywhere-inline-003/004`).
                        (style.overflow_wrap != OverflowWrap::Normal
                            || self.state.line.last_char.is_some_and(|(last, _)| {
                                self.layout.data.styles[usize::from(last)].overflow_wrap != OverflowWrap::Normal
                            }))
                        && text_wrap_mode == TextWrapMode::Wrap
                        // If we're at the start of the line, this particular atom will never fit, so it's not a valid emergency break opportunity.
                        && self.state.line.x != 0.0
                        && !self.state.line.after_span_start
                        {
                            self.state.mark_emergency_break_opportunity();
                        }
                        self.state.line.after_span_start = false;

                        // Breaking an atom requires reshaping, which we don't do here, so it is
                        // consumed as a whole (this includes all clusters of a ligature).
                        let mut advance = spacing.atom_advance(&atom);
                        // pyro: a preserved tab reaches the next tab stop, counted from the
                        // start edge of the lines' container.
                        let tab = self.layout.data.tab_stops().filter(|_| {
                            TabStops::applies(whitespace, style) && atom.shaped_clusters_range().len() == 1
                        });
                        if let Some(tabs) = tab {
                            // A line next to a float starts away from that edge.
                            let line_start = if !self.state.layout_max_advance.is_finite() {
                                0.0
                            } else if self.layout.data.base_level.is_rtl() {
                                self.state.layout_max_advance
                                    - self.state.line_x
                                    - self.state.line_max_advance
                            } else {
                                self.state.line_x
                            };
                            let reach = tabs.advance(
                                style,
                                line_start.max(0.0) + self.state.line.x + line_indent,
                            );
                            advance = reach;
                            let cluster = atom.shaped_clusters_range().start;
                            self.state.line.tabs.retain(|&mut (index, _)| index != cluster);
                            self.state.line.tabs.push((cluster, reach));
                        }

                        // pyro: closing punctuation trimmed to end the line is not at its end
                        // when more than white space follows it.
                        if whitespace == Whitespace::None
                            && let Some((_, removed)) = self.state.line.end_trim.take()
                        {
                            self.state.line.x += removed;
                        }
                        // pyro: fullwidth opening punctuation at the line's start (CSS
                        // `text-spacing-trim`).
                        if !self.state.line.has_inline_content {
                            let start_trim = line_start_trim(
                                &self.layout.data,
                                &atom,
                                self.lines.lines.last().is_none_or(|line| line.break_reason == BreakReason::Explicit),
                            );
                            if let Some((_, _, d_advance)) = start_trim {
                                advance += d_advance;
                            }
                            self.state.line.start_trim = start_trim;
                        }
                        // pyro: and closing punctuation that may be set half-width to end it.
                        let end_trim = line_end_trim(&self.layout.data, &atom);
                        // pyro: and punctuation `hanging-punctuation` hangs at the line's end:
                        // always (`force-end`, `last`), or where it would not fit (`allow-end`).
                        let hang = end_hang(&self.layout.data, &atom);
                        let mut hang_now = hang.filter(|&(_, always)| always).map_or(0.0, |(advance, _)| advance);

                        // Compute the x position of the content being currently processed
                        let mut next_x = self.state.line.x + advance;
                        // pyro: `trim-both` sets every line's last closing punctuation
                        // half-width; content appended after it gives the advance back.
                        if let Some((cluster, removed, true)) = end_trim {
                            next_x -= removed;
                            self.state.line.end_trim = Some((cluster, removed));
                        }

                        // pyro: the space `text-autospace` puts after the atom goes if the line
                        // ends there.
                        let autospace = self
                            .layout
                            .data
                            .trailing_autospace(atom.shaped_clusters_range().end.saturating_sub(1));

                        // If the content fits (the x position does NOT exceed max_advance)
                        //
                        // We simply append the atom to the current line
                        let past_first_line = first_line_end.is_some_and(|end| {
                            self.state.line.has_inline_content
                                && atom.characters()[0].text_byte_start as usize >= end
                                && atom.characters()[0].whitespace == Whitespace::None
                        });
                        let trailing_letter = spacing.trailing_letter(&atom);
                        if next_x - autospace - trailing_letter <= clone_fit_advance + FIT_TOLERANCE
                            && !past_first_line
                        {
                            if max_height_exceeded {
                                return self.max_height_break_data(line_height);
                            }
                            self.state.append_atom_to_line(
                                &atom,
                                next_x,
                                style_index,
                                &self.layout.data,
                                is_separator,
                            );
                        }
                        // Else we attempt to line break:
                        //
                        // This will only succeed if there is an available line-break opportunity that has been marked earlier
                        // in the line. If there is no such line-breaking opportunity (such as if wrapping is disabled), then
                        // we fall back to appending the content to the line anyway.
                        else {
                            // Case: the atom fits once its hanging whitespace is excluded.
                            //
                            // We append it to the line, with the whitespace hanging past the end.
                            let (hanging, all_hang) = atom_hanging_advance(
                                slice,
                                &atom,
                                &self.layout.data.styles,
                                spacing,
                                item.bidi_level.is_rtl(),
                            );
                            // pyro: a run of ideographic spaces that may be wrapped before (after a
                            // space, not after an ideograph) goes to the next line, as in Blink,
                            // rather than hang after what the line holds; it hangs where it
                            // starts a line or follows what it may not be wrapped from (WPT
                            // css-text `hyphens-auto-004`, `trailing-ideographic-space-005`).
                            let wraps_before_ideographic_spaces = all_hang
                                && self.state.line.has_inline_content
                                && atom.characters().iter().all(|c| c.whitespace == Whitespace::IdeographicSpace)
                                && {
                                    // After spaces that follow the line's content: the white space
                                    // before it back to the content is spaces alone, at least one.
                                    let clusters = self.layout.data.shaped_text.shaped_clusters();
                                    let start = atom.shaped_clusters_range().start as usize;
                                    let mut index = start;
                                    while index > 0 && clusters[index - 1].whitespace() == Whitespace::Space {
                                        index -= 1;
                                    }
                                    clusters.get(start).is_some_and(|c| c.is_soft_wrap_opportunity_before())
                                        && index < start
                                        && index.checked_sub(1).is_some_and(|i| clusters[i].whitespace() == Whitespace::None)
                                };
                            if !wraps_before_ideographic_spaces
                                && !past_first_line
                                && (all_hang
                                    || (advance == 0.0 && atom.characters()[0].whitespace == Whitespace::None)
                                    || next_x - hanging - trailing_letter <= clone_fit_advance + FIT_TOLERANCE)
                            {
                                if max_height_exceeded {
                                    return self.max_height_break_data(line_height);
                                }
                                self.state.append_atom_to_line(
                                    &atom,
                                    next_x,
                                    style_index,
                                    &self.layout.data,
                                    is_separator,
                                );
                            }
                            // pyro: closing punctuation that does not fit is set half-width
                            // if the line then ends with it (CSS `text-spacing-trim`, not
                            // `space-all`).
                            else if let Some((cluster, removed, false)) = end_trim
                                && next_x - removed - trailing_letter <= clone_fit_advance + FIT_TOLERANCE
                            {
                                if max_height_exceeded {
                                    return self.max_height_break_data(line_height);
                                }
                                self.state.append_atom_to_line(
                                    &atom,
                                    next_x - removed,
                                    style_index,
                                    &self.layout.data,
                                    is_separator,
                                );
                                self.state.line.end_trim = Some((cluster, removed));
                            }
                            // pyro: punctuation that hangs at the line's end stays on it when
                            // what is before it fits and the line may end after it.
                            else if let Some((hanging, _)) = hang
                                && next_x - hanging <= clone_fit_advance + FIT_TOLERANCE
                                && self.can_hang_after_atom(
                                    &atom,
                                    self.layout.data.shaped_text.runs()[run_idx].shaped_clusters_range.end,
                                )
                            {
                                if max_height_exceeded {
                                    return self.max_height_break_data(line_height);
                                }
                                self.state.append_atom_to_line(
                                    &atom,
                                    next_x,
                                    style_index,
                                    &self.layout.data,
                                    is_separator,
                                );
                                hang_now = hanging;
                            }
                            // Case: we have previously encountered a REGULAR line-breaking opportunity in the current line
                            //
                            // We "take" the line-breaking opportunity by starting a new line and resetting our
                            // item/run/cluster iteration state back to how it was when the line-breaking opportunity was encountered
                            else if let Some(prev) = self.state.prev_boundary.take() {
                                self.state.reset_to(prev);
                                return self.start_new_line(
                                    BreakReason::Regular,
                                    max_advance,
                                    line_indent,
                                );
                            }
                            // Case: we have previously encountered an EMERGENCY line-breaking opportunity in the current line
                            //
                            // We "take" the line-breaking opportunity by starting a new line and resetting our
                            // item/run/cluster iteration state back to how it was when the line-breaking opportunity was encountered
                            // pyro: a line whose phrase does not fit breaks as under `word-break:
                            // normal`.
                            // pyro: else one inside the fewest `wrap-inside: avoid` boxes.
                            else if let Some(prev) =
                                self.state.avoid_boundaries.iter_mut().find_map(|boundary| boundary.take())
                            {
                                self.state.reset_to(prev);
                                return self.start_new_line(
                                    BreakReason::Regular,
                                    max_advance,
                                    line_indent,
                                );
                            }
                            else if let Some(prev_phrase) = self.state.phrase_boundary.take() {
                                self.state.reset_to(prev_phrase);
                                return self.start_new_line(
                                    BreakReason::Regular,
                                    max_advance,
                                    line_indent,
                                );
                            }
                            else if let Some(prev_emergency) =
                                self.state.emergency_boundary.take()
                            {
                                self.state.reset_to(prev_emergency);
                                return self.start_new_line(
                                    BreakReason::Emergency,
                                    max_advance,
                                    line_indent,
                                );
                            }
                            // Case: no line-breaking opportunities available
                            //
                            // This can happen when wrapping is disabled (TextWrapMode::NoWrap) or when no wrapping opportunities
                            // (according to our `OverflowWrap` and `WordBreak` styles) have yet been encountered.
                            //
                            // We fall back to appending the content to the line.
                            else {
                                if max_height_exceeded {
                                    return self.max_height_break_data(line_height);
                                }
                                self.state.append_atom_to_line(
                                    &atom,
                                    next_x,
                                    style_index,
                                    &self.layout.data,
                                    is_separator,
                                );
                            }
                        }
                        // pyro: the line ends with hanging punctuation until more content follows.
                        if whitespace == Whitespace::None {
                            self.state.line.end_hang = hang_now;
                        }
                    }
                    self.state.run_idx += 1;
                    self.state.item_idx += 1;
                }
            }
        }

        if self.state.line.items.end == 0 {
            self.state.line.items.end = 1;
        }
        // The end of the content was read.
        self.read_end = u32::MAX;
        self.read_item_end = usize::MAX;
        self.done = true;
        self.start_new_line(BreakReason::None, max_advance, line_indent)
    }

    /// Computes the next line in the paragraph by character count.
    ///
    /// This method breaks lines based on the number of characters rather than advance width.
    /// Each character of text (including whitespace and newlines) counts as 1.
    /// Each inline box also counts as 1 character.
    ///
    /// Unlike `break_next`, this method does not respect normal line break opportunities and
    /// will break when the character limit is reached. It does not break on newlines, for example.
    ///
    /// Breaks do fall on atom boundaries, however: when the limit is reached inside an atom (e.g. a
    /// ligature or a multi-character grapheme), the whole atom is placed on the line before
    /// breaking.
    pub fn break_next_with_length(&mut self, max_chars: u32) -> Option<()> {
        self.discard_adopted();
        self.resumable = false;
        if self.done {
            return None;
        }

        let line_indent = self.resolve_indent();

        // Track cluster count for this line
        let mut char_count: u32 = 0;

        let item_count = self.layout.data.items.len();
        while self.state.item_idx < item_count {
            let item = &self.layout.data.items[self.state.item_idx];

            match item.kind {
                LayoutItemKind::InlineBox => {
                    let inline_box = &self.layout.data.inline_boxes[item.index].inline_box;

                    if inline_box.kind != InlineBoxKind::InFlow {
                        // pyro: a span's edge takes its width.
                        let width = if inline_box.kind.is_span_edge() {
                            inline_box.width
                        } else {
                            0.0
                        };
                        self.append_layout_inline_box(item.index, self.state.line.x + width);
                        continue;
                    }

                    // Check if adding this box would exceed the limit
                    if char_count >= max_chars && max_chars != 0 {
                        // Break before this box
                        self.start_new_line(BreakReason::Regular, f32::MAX, line_indent);
                        return Some(());
                    }

                    // Compute the x position for the line width tracking
                    let next_x = self.state.line.x + inline_box.width;
                    self.append_layout_inline_box(item.index, next_x);
                    char_count += 1;

                    // Check if we've reached the limit after adding this box
                    if char_count >= max_chars {
                        // Check if we've consumed all content (this is the last line).
                        let is_last_item = self.state.item_idx >= self.layout.data.items.len();
                        let break_reason = if is_last_item {
                            BreakReason::None
                        } else {
                            BreakReason::Regular
                        };

                        if break_reason == BreakReason::None {
                            self.done = true;
                        }
                        self.start_new_line(break_reason, f32::MAX, line_indent);
                        return Some(());
                    }
                }
                LayoutItemKind::TextRun => {
                    let run_idx = item.index;
                    let shaped_run = &self.layout.data.shaped_text.runs()[run_idx];
                    let run = Run::new(self.layout, 0, 0, run_idx, None);
                    let slice = run.full_slice();
                    let spacing = run.line_spacing();
                    let cluster_end = shaped_run.shaped_clusters_range.end;

                    for atom in slice.atoms_from(self.state.cluster_idx) {
                        // Check if we should break before this atom
                        if char_count >= max_chars && max_chars != 0 {
                            self.start_new_line(BreakReason::Regular, f32::MAX, line_indent);
                            return Some(());
                        }

                        let first_character = &atom.characters()[0];
                        let whitespace = first_character.whitespace;
                        let is_newline = whitespace == Whitespace::Newline;
                        let is_separator = is_word_separator(whitespace);
                        let advance = spacing.atom_advance(&atom);

                        // Compute the x position.
                        // Newlines don't contribute to line width (matching break_next behavior).
                        let next_x = if is_newline {
                            self.state.line.x
                        } else {
                            self.state.line.x + advance
                        };
                        self.state.append_atom_to_line(
                            &atom,
                            next_x,
                            first_character.style_index,
                            &self.layout.data,
                            is_separator,
                        );
                        char_count += atom.char_range().len() as u32;

                        // Check if we've reached the limit after adding this atom
                        if char_count >= max_chars {
                            // Determine the break reason:
                            // - BreakReason::None for the last line (end of content)
                            // - BreakReason::Explicit if this line ends with a newline
                            // - BreakReason::Regular for soft wraps
                            let is_last_cluster_of_run = self.state.cluster_idx >= cluster_end;
                            let is_last_item =
                                self.state.item_idx + 1 >= self.layout.data.items.len();
                            let break_reason = if is_last_cluster_of_run && is_last_item {
                                BreakReason::None
                            } else if is_newline {
                                BreakReason::Explicit
                            } else {
                                BreakReason::Regular
                            };

                            if break_reason == BreakReason::None {
                                self.done = true;
                            }
                            self.start_new_line(break_reason, f32::MAX, line_indent);
                            return Some(());
                        }
                    }
                    self.state.run_idx += 1;
                    self.state.item_idx += 1;
                }
            }
        }

        // Commit the final line (only reached if content remains after all break_next_with_length calls)
        if self.state.line.items.end == 0 {
            self.state.line.items.end = 1;
        }
        self.done = true;
        self.start_new_line(BreakReason::None, f32::MAX, line_indent);
        Some(())
    }

    /// Breaks all remaining lines with the specified maximum advance. This
    /// consumes the line breaker.
    pub fn break_remaining(mut self, max_advance: f32) {
        self.state.layout_max_advance = max_advance;
        self.state.line_max_advance = max_advance;
        while let Some(yield_data) = self.break_next() {
            // When `break_next` encounters a `CustomOutOfFlow`, it yields a `YieldData::InlineBoxBreak`
            // without advancing the item iteration past the box. This allows embedders to implement custom
            // placement logic to place the box. However, it means that we must also handle placing the box
            // and advancing the iteration here to avoid an infinite loop.
            //
            // So we place the box as a zero-sized out-of-flow box to guarantee progress.
            if let YieldData::InlineBoxBreak(_) = yield_data {
                self.state
                    .append_inline_box_to_line(self.state.line.x, 0.0, 0.0);
            }
        }
        self.finish();
    }

    /// Consumes the line breaker and finalizes all line computations.
    pub fn finish(mut self) {
        if self.layout.data.text_len == 0
            && let Some(line) = self.lines.line_items.first_mut()
        {
            line.text_range = 0..0;
            line.shaped_cluster_range = 0..0;
        }
    }

    #[inline]
    fn resolve_indent(&self) -> f32 {
        let options = self.layout.data.indent_options;
        let amount = self.layout.data.indent_amount;
        match self.lines.lines.last().map(|line| line.break_reason) {
            None => options.indent_for_first_line(amount),
            Some(BreakReason::Explicit) => options.indent_following_forced_line_break(amount),
            Some(_) => options.indent_following_soft_wrap_break(amount),
        }
    }

    fn finish_line(&mut self, line_idx: usize, line_height: f32, invisible: bool) -> f32 {
        // pyro: an atomic inline (even an empty one) makes the line no invisible line box for
        // painting (its boxes' fragments paint), whatever height it has here.
        let has_atomic = self.state.line.has_inline_content;
        let line = &mut self.lines.lines[line_idx];

        // Reset metrics for line
        line.metrics.offset = 0.;

        line.metrics.line_height = line_height;
        line.metrics.invisible = invisible && !has_atomic;

        if line.item_range.is_empty() {
            line.text_range = self.layout.data.text_len..self.layout.data.text_len;
        }

        // Whether metrics should be quantized to pixel boundaries
        let quantize = self.layout.data.quantize;

        if line.item_range.is_empty() && line_idx > 0 {
            // If we have no items on this line, it must be the last (empty)
            // line in a layout following a newline. Commit an empty run so
            // that consumers, such as accessibility integrations, have
            // something with which to identify the visual cursor position.
            if let Some((index, run)) = self
                .layout
                .data
                .shaped_text
                .runs()
                .iter()
                .enumerate()
                .rfind(|(_, run)| !run.range.byte_range.is_empty())
            {
                let run_index = self.lines.line_items.len();
                let cluster = run.shaped_clusters_range.end;
                let text = run.range.byte_range.end;
                // The empty run carries the style of the newline that produced this line, so the
                // line is sized by that style's span box (and its ancestors), not just the strut.
                let style_index = self.layout.data.shaped_text.shaped_clusters()
                    [cluster as usize - 1]
                    .style_index;
                self.state.line.box_metrics.add_text(
                    index,
                    index,
                    style_index,
                    &[],
                    &self.layout.data,
                    &mut self.state.contributed,
                    &mut self.state.subtrees,
                );
                line.metrics.line_height = self.state.line.box_metrics.line_height();
                self.lines.line_items.push(LineItemData {
                    kind: LayoutItemKind::TextRun,
                    index,
                    bidi_level: BidiLevel::new(0),
                    shaped_cluster_range: cluster..cluster,
                    text_range: text..text,
                    trailing_letter_trim: 0.0,
                    gap_after: 0.0,
                });
                line.item_range = run_index..run_index + 1;
            }
        }

        // Position the independent aligned subtrees against each other (CSS 2.2 §10.8.1).
        //
        // The root aligned subtree determines the line's baseline. Those rooted at a `top`/`bottom`
        // span sit flush with the line box's top/bottom edge. If taller than the root aligned
        // subtree then top-aligned subtrees grow the line box downwards and bottom-aligned subtrees
        // grow it upwards.
        let box_metrics = &self.state.line.box_metrics;
        let (mut line_box_extents, mut content_box_extents) = if invisible {
            (Extents::default().or_zero(), Extents::default().or_zero())
        } else {
            (
                box_metrics.root.line_box.or_zero(),
                box_metrics.root.content_box.or_zero(),
            )
        };
        line.metrics.baseline_content_over = content_box_extents.over;
        line.metrics.baseline_content_under = content_box_extents.under;

        let subtrees = self.state.subtrees.current();
        let mut top_height = box_metrics.line_relative_top_ann[0]
            + box_metrics.line_relative_top_height
            + box_metrics.line_relative_top_ann[1];
        let mut bottom_height = box_metrics.line_relative_bottom_ann[0]
            + box_metrics.line_relative_bottom_height
            + box_metrics.line_relative_bottom_ann[1];
        for subtree in &subtrees {
            let height = subtree.line_box.height();
            match self.layout.data.styles[usize::from(subtree.root)]
                .vertical_align
                .shift
            {
                BaselineShift::Bottom => bottom_height = bottom_height.max(height),
                _ => top_height = top_height.max(height),
            }
        }
        let root_height = line_box_extents.over + line_box_extents.under;
        if top_height > root_height {
            line_box_extents.under += top_height - root_height;
        }
        let root_height = line_box_extents.over + line_box_extents.under;
        if bottom_height > root_height {
            line_box_extents.over += bottom_height - root_height;
        }

        let offsets = &mut self.lines.aligned_subtree_offsets;
        line.aligned_subtree_offsets.start = offsets.len() as u32;
        for subtree in &subtrees {
            let extents = subtree.line_box.or_zero();
            let offset = match self.layout.data.styles[usize::from(subtree.root)]
                .vertical_align
                .shift
            {
                BaselineShift::Bottom => extents.under - line_box_extents.under,
                _ => line_box_extents.over - extents.over,
            };
            let offset = if quantize { offset.round() } else { offset };
            offsets.push(AlignedSubtreeOffset {
                root: subtree.root,
                baseline_offset: offset,
            });
            let content = subtree.content_box.or_zero();
            content_box_extents.add(offset, content.over, content.under);
        }
        line.aligned_subtree_offsets.end = offsets.len() as u32;
        if box_metrics.line_relative_top_height > 0. {
            content_box_extents.add(
                0.,
                line_box_extents.over,
                box_metrics.line_relative_top_height - line_box_extents.over,
            );
        }
        if box_metrics.line_relative_bottom_height > 0. {
            content_box_extents.add(
                0.,
                box_metrics.line_relative_bottom_height - line_box_extents.under,
                line_box_extents.under,
            );
        }

        // pyro: annotations that overflow the line box (CSS Ruby 1 § 4.4) take the room the
        // neighbouring line leaves free beyond its content on that side, as Blink's
        // `InlineLayoutAlgorithm` does with `BlockStartAnnotationSpace`: an annotation under the
        // previous line's text takes the half-leading over this line's, and one over this line's
        // text the half-leading under the previous line's (or the room an initial letter's raise
        // leaves, `BreakerState::set_annotation_space`). The line box still holds its annotations.
        if !invisible {
            let root = self.state.line.box_metrics.root;
            let (line_over, line_under) = (root.line_box.or_zero().over, root.line_box.or_zero().under);
            let bare = root.bare_box.or_zero();
            let marks = root.marks_box.or_zero();
            let mut overflow = [(line_over - bare.over).max(0.), (line_under - bare.under).max(0.)];
            let mut free = [
                (line_box_extents.over - marks.over).max(0.),
                (line_box_extents.under - marks.under).max(0.),
            ];
            let line_h = line_box_extents.over + line_box_extents.under;
            if box_metrics.line_relative_top_height > 0. {
                let ann = box_metrics.line_relative_top_ann;
                overflow[0] = overflow[0].max(ann[0]);
                overflow[1] = overflow[1].max(ann[1]);
                free[0] = 0.;
                free[1] = free[1].min((line_h - (ann[0] + box_metrics.line_relative_top_height + ann[1])).max(0.));
            }
            if box_metrics.line_relative_bottom_height > 0. {
                let ann = box_metrics.line_relative_bottom_ann;
                overflow[0] = overflow[0].max(ann[0]);
                overflow[1] = overflow[1].max(ann[1]);
                free[0] = free[0].min((line_h - (ann[0] + box_metrics.line_relative_bottom_height + ann[1])).max(0.));
                free[1] = 0.;
            }
            let space = self.state.annotation_space;
            let mut shift = if space < 0. { (-space).min(free[0]) } else { overflow[0].min(space) };
            if quantize {
                shift = shift.round();
            }
            self.state.line_y -= f64::from(shift);
            self.state.annotation_space = if overflow[1] > 0. { -overflow[1] } else { free[1] };
            line.metrics.annotation_overflow = overflow;
            line.metrics.annotation_shift = shift;
            line.metrics.line_relative_annotation = [
                box_metrics.line_relative_top_ann[0],
                box_metrics.line_relative_bottom_ann[1],
            ];
        }

        let top = if quantize {
            self.state.line_y.round() as f32
        } else {
            self.state.line_y as f32
        };
        line.metrics.baseline = top + line_box_extents.over;
        line.metrics.block_min_coord = top;
        line.metrics.block_max_coord = if quantize {
            // TODO: perhaps this should be something like the following, to ensure quantized line
            // boxes tile exactly without gaps or overlap. However, that would cause some
            // line height asserts to fail in the tests.
            // ```
            // (self.state.line_y as f32 + self.state.line.box_metrics.line_height()).round()
            // ```
            (line.metrics.baseline + line_box_extents.under).round()
        } else {
            line.metrics.baseline + line_box_extents.under
        };
        line.metrics.unquantized_block_min_coord = self.state.line_y as f32;
        line.metrics.unquantized_block_max_coord =
            self.state.line_y as f32 + line_box_extents.over + line_box_extents.under;
        line.metrics.content_block_min_coord = line.metrics.baseline - content_box_extents.over;
        line.metrics.content_block_max_coord = line.metrics.baseline + content_box_extents.under;

        line.metrics.inline_min_coord = self.state.line_x;
        line.metrics.inline_max_coord = self.state.line_x + self.state.line_max_advance;
        line.metrics.line_height
    }
}

impl<B: Brush> Drop for BreakLines<'_, B> {
    fn drop(&mut self) {
        self.discard_adopted();
        if !self.resumable || self.lines.line_starts.len() != self.lines.lines.len() {
            self.lines.line_starts.clear();
        }
        // Compute the overall width and height of the entire layout
        // The "width" excludes hanging whitespace. The "full_width" includes it.
        let mut layout_width = 0_f32;
        let mut layout_full_width = 0_f32;
        let mut height = 0_f64; // f32 causes test failures due to accumulated error
        for line in &self.lines.lines {
            let indent_extra = line.metrics.indent.max(0.0);
            let line_max = line.metrics.inline_min_coord + line.metrics.advance + indent_extra;
            layout_full_width = layout_full_width.max(line_max);
            layout_width = layout_width.max(line_max - line.metrics.hanging_advance);
            height += line.metrics.line_height as f64;
            // pyro: a line moved up for annotations overlaps the previous line's box by as much.
            height -= line.metrics.annotation_shift as f64;
        }

        // If laying out with infinite width constraint, then set all lines' "max_width"
        // to the measured width of the longest line.
        if self.state.layout_max_advance >= f32::MAX {
            for line in &mut self.lines.lines {
                if line.metrics.inline_max_coord >= f32::MAX {
                    line.metrics.inline_max_coord = layout_width;
                }
            }
        }

        // Don't include the last line's line_height in the layout's height if the last line is empty
        if let Some(last_line) = self.lines.lines.last()
            && last_line.item_range.is_empty()
        {
            height -= last_line.metrics.line_height as f64;
        }

        // Save the computed widths/height to the layout
        self.layout.data.width = layout_width;
        self.layout.data.full_width = layout_full_width;
        self.layout.data.height = height as f32;
        self.layout.data.layout_max_advance = self.state.layout_max_advance;

        // Save the computed lines to the layout
        self.lines.swap(&mut self.layout.data);
    }
}

#[expect(clippy::cast_possible_truncation, reason = "deferred")]
fn commit_line<B: Brush>(
    layout: &Layout<B>,
    lines: &mut LineLayout,
    state: &mut LineState,
    max_advance: f32,
    break_reason: BreakReason,
    line_indent: f32,
) {
    let shaped_text = &layout.data.shaped_text;
    let shaped_clusters = shaped_text.shaped_clusters();

    // Ensure that the cluster and item endpoints are within range
    state.clusters.end = state.clusters.end.min(shaped_clusters.len() as u32);
    state.items.end = state.items.end.min(layout.data.items.len());

    let start_item_idx = lines.line_items.len();

    let items_to_commit = &layout.data.items[state.items.clone()];

    // Compute first and last run index
    let is_text_run = |item: &LayoutItem| item.kind == LayoutItemKind::TextRun;
    let first_run_pos = items_to_commit.iter().position(is_text_run).unwrap_or(0);
    let last_run_pos = items_to_commit.iter().rposition(is_text_run).unwrap_or(0);

    // Iterate over the items to commit
    let mut last_item_kind = LayoutItemKind::TextRun;
    let mut committed_text_run = false;
    // The line's source text range, as the union of the ranges of the text runs committed to it.
    let mut text_start = usize::MAX;
    let mut text_end = 0;
    // Mark line as needing bidi re-ordering if it contains any runs with non-zero bidi level
    // (zero is the default level, so this is equivalent to marking lines that have multiple levels)
    let mut needs_reorder = false;
    for &start_idx in &state.cloned_starts {
        lines.line_items.push(LineItemData {
            kind: LayoutItemKind::InlineBox,
            index: start_idx,
            bidi_level: layout.data.base_level,
            shaped_cluster_range: 0..0,
            text_range: 0..0,
            trailing_letter_trim: 0.0,
            gap_after: 0.0,
        });
        needs_reorder |= layout.data.base_level != BidiLevel::new(0);
    }
    for (i, item) in items_to_commit.iter().enumerate() {
        match item.kind {
            LayoutItemKind::InlineBox => {
                lines.line_items.push(LineItemData {
                    kind: LayoutItemKind::InlineBox,
                    index: item.index,
                    bidi_level: item.bidi_level,

                    // These properties are ignored for inline boxes. So we just put a dummy value.
                    shaped_cluster_range: 0..0,
                    text_range: 0..0,
                    trailing_letter_trim: 0.0,
                    gap_after: 0.0,
                });
                // pyro: a line of atomic inlines alone at a right-to-left level is reordered too
                // (the second line of right-to-left images kept their logical order).
                needs_reorder |= item.bidi_level != BidiLevel::new(0);

                last_item_kind = item.kind;
            }
            LayoutItemKind::TextRun => {
                let shaped_run = &shaped_text.runs()[item.index];

                // Compute cluster range
                // The first and last ranges have overrides to account for line-breaks within runs
                let mut cluster_range = shaped_run.shaped_clusters_range.clone();
                if i == first_run_pos {
                    cluster_range.start = state.clusters.start;
                }
                if i == last_run_pos {
                    cluster_range.end = state.clusters.end;
                }

                if cluster_range.start >= shaped_run.shaped_clusters_range.end {
                    continue;
                }

                last_item_kind = item.kind;
                committed_text_run = true;

                // Map the cluster range to the source-text range. Line boundaries are always
                // aligned to `Atom`s, i.e., line bounds are always grapheme bounds.
                let slice = shaped_text.run_slice(item.index as u32);
                let item_text_range = if cluster_range.is_empty() {
                    let char_pos = shaped_clusters[cluster_range.start as usize]
                        .chars_range()
                        .start;
                    let text_pos = slice.text_byte_at(char_pos);
                    text_pos..text_pos
                } else {
                    let char_range = shaped_clusters[cluster_range.start as usize]
                        .chars_range()
                        .start
                        ..shaped_clusters[cluster_range.end as usize - 1]
                            .chars_range()
                            .end;
                    slice.text_byte_range(char_range)
                };

                // Compute the text range for the line
                // Q: Can we not simplify this computation by assuming that items are in order?
                text_start = text_start.min(item_text_range.start);
                text_end = text_end.max(item_text_range.end);
                needs_reorder |= shaped_run.bidi_level != BidiLevel::new(0);

                let mut cur_cluster = cluster_range.start;
                if !layout.data.in_run_oof_boxes.is_empty() {
                    let run_idx = item.index as u32;
                    let start_pos = layout.data.in_run_oof_boxes.partition_point(|e| e.0 < run_idx);
                    for &(r, box_idx, box_level) in &layout.data.in_run_oof_boxes[start_pos..] {
                        if r != run_idx {
                            break;
                        }
                        let box_byte = layout.data.inline_boxes[box_idx].inline_box.index;
                        if box_byte < item_text_range.start || box_byte >= item_text_range.end {
                            continue;
                        }
                        let split_cluster = (cur_cluster..cluster_range.end)
                            .find(|&c| {
                                let char_start = shaped_clusters[c as usize].chars_range().start;
                                slice.text_byte_at(char_start) >= box_byte
                            })
                            .unwrap_or(cluster_range.end);
                        if split_cluster > cur_cluster {
                            let sub_char_range = shaped_clusters[cur_cluster as usize].chars_range().start
                                ..shaped_clusters[split_cluster as usize - 1].chars_range().end;
                            let sub_text_range = slice.text_byte_range(sub_char_range);
                            lines.line_items.push(LineItemData {
                                kind: LayoutItemKind::TextRun,
                                index: item.index,
                                bidi_level: shaped_run.bidi_level,
                                shaped_cluster_range: cur_cluster..split_cluster,
                                text_range: sub_text_range,
                                trailing_letter_trim: 0.0,
                                gap_after: 0.0,
                            });
                            cur_cluster = split_cluster;
                        }
                        lines.line_items.push(LineItemData {
                            kind: LayoutItemKind::InlineBox,
                            index: box_idx,
                            bidi_level: box_level,
                            shaped_cluster_range: 0..0,
                            text_range: 0..0,
                            trailing_letter_trim: 0.0,
                            gap_after: 0.0,
                        });
                        needs_reorder |= box_level != BidiLevel::new(0);
                    }
                }
                if cur_cluster < cluster_range.end || (cur_cluster == cluster_range.start && cluster_range.is_empty()) {
                    let rem_range = cur_cluster..cluster_range.end;
                    let rem_text_range = if cur_cluster == cluster_range.start {
                        item_text_range
                    } else {
                        let sub_char_range = shaped_clusters[cur_cluster as usize].chars_range().start
                            ..shaped_clusters[cluster_range.end as usize - 1].chars_range().end;
                        slice.text_byte_range(sub_char_range)
                    };
                    lines.line_items.push(LineItemData {
                        kind: LayoutItemKind::TextRun,
                        index: item.index,
                        bidi_level: shaped_run.bidi_level,
                        shaped_cluster_range: rem_range,
                        text_range: rem_text_range,
                        trailing_letter_trim: 0.0,
                        gap_after: 0.0,
                    });
                }
            }
        }
    }
    // pyro: UAX #9 rule L1: the white space and the zero-width formatting characters (bidi
    // controls) that end the line take the paragraph's level, so that reordering puts them at
    // the line's end edge, where they hang.
    if needs_reorder {
        reset_trailing_whitespace_level(layout, &mut lines.line_items, start_item_idx);
    }
    // let end_run_idx = lines.line_items.last().map(|item| item.index).unwrap_or(0);
    let end_item_idx = lines.line_items.len();

    // Trailing whitespace under `WhiteSpaceCollapse::Preserve` directly preceding a forced break
    // hangs conditionally (CSS Text 4 § 4.3.2): only the part that doesn't fit hangs. Whitespace
    // that fits, stays inside the line box, and counts towards alignment and the layout width. The
    // end of the layout is considered to be a forced line break as well (CSS Text 4 § 5). Other
    // trailing whitespace hangs unconditionally.
    //
    // When a line wrapped (i.e., not because of a forced line break), whitespace always hangs
    // unconditionally. That's equivalent to considering that whitespace to be overflowing fully.
    // Hence an `overflow` of `f32::INFINITY` can be used to model that case.
    let overflow = match break_reason {
        BreakReason::Regular | BreakReason::Emergency => f32::INFINITY,
        BreakReason::Explicit | BreakReason::None => state.x - max_advance,
    };
    let (hanging_advance, mut justification_end_cluster, mut hanging_opportunities, collapsed_advance) = hanging_whitespace(
        layout,
        &lines.line_items[start_item_idx..end_item_idx],
        overflow,
    );
    // pyro: no `text-justify` space after the line's last atom, also where the hanging white space
    // logic stopped before it (a run at another bidi level ends the line).
    if justification_end_cluster == u32::MAX
        && let Some(item) = lines.line_items[start_item_idx..end_item_idx].last()
        && item.kind == LayoutItemKind::TextRun
        && !item.shaped_cluster_range.is_empty()
        && let Some(atom) = layout
            .data
            .shaped_text
            .run_slice(item.index as u32)
            .narrow(item.shaped_cluster_range.clone())
            .atoms_end()
            .rev()
            .next()
        && atom.characters().last().is_some_and(|last| last.flags.expands_after())
    {
        hanging_opportunities += 1;
        justification_end_cluster = atom.shaped_clusters_range().start;
    }
    let mut cloned_end_width = 0.0;
    if break_reason != BreakReason::None && !state.cloned_spans.is_empty() {
        for &(_, end_idx) in state.cloned_spans.iter().rev() {
            lines.line_items.push(LineItemData {
                kind: LayoutItemKind::InlineBox,
                index: end_idx,
                bidi_level: layout.data.base_level,
                shaped_cluster_range: 0..0,
                text_range: 0..0,
                trailing_letter_trim: 0.0,
                gap_after: 0.0,
            });
            cloned_end_width += layout.data.inline_boxes[end_idx].inline_box.width;
            needs_reorder |= layout.data.base_level != BidiLevel::new(0);
        }
    }
    let end_item_idx = lines.line_items.len();
    // The word separators counted as the line was built include the line's hanging whitespace, and
    // hanging whitespace is not stretched by justification.
    // pyro: saturating, as the separators before a tab stop are not counted while those of
    // them that hang still are.
    let num_justification_opportunities =
        state.num_word_separators.saturating_sub(hanging_opportunities);

    // Reorder the items within the line (if required). Reordering is required if the line contains
    // a mix of bidi levels (a mix of LTR and RTL text)
    if needs_reorder && end_item_idx - start_item_idx > 1 {
        reorder_line_items(&mut lines.line_items[start_item_idx..end_item_idx]);
        place_span_edges(layout, &mut lines.line_items[start_item_idx..end_item_idx]);
    } else if end_item_idx - start_item_idx > 1
        && lines.line_items[start_item_idx..end_item_idx].iter().any(|item| {
            item.kind == LayoutItemKind::InlineBox && {
                let inline_box = &layout.data.inline_boxes[item.index].inline_box;
                inline_box.kind.is_span_edge() && inline_box.rtl
            }
        })
    {
        // pyro: a right-to-left span in a line that needs no reordering still has its start
        // edge on the right of its content and its end edge on the left.
        place_span_edges(layout, &mut lines.line_items[start_item_idx..end_item_idx]);
    }

    let mut line_advance = state.x + cloned_end_width;
    let mut hanging_advance = hanging_advance;
    let mut collapsed_advance = collapsed_advance;
    apply_line_letter_spacing(
        layout,
        &mut lines.line_items[start_item_idx..end_item_idx],
        &mut line_advance,
        &mut hanging_advance,
        &mut collapsed_advance,
    );

    lines.lines.push(LineData {
        item_range: start_item_idx..end_item_idx,
        text_range: text_start..text_end,
        max_advance,
        break_reason,
        num_justification_opportunities,
        justification: Justification {
            justification_end_cluster,
            justification_start_cluster: state.justify_from,
            content_start_cluster: state.content_start,
            ..Justification::NONE
        },
        metrics: LineMetrics {
            indent: line_indent,
            advance: line_advance,
            hanging_advance: hanging_advance + state.end_hang,
            hanging_punctuation: state.end_hang,
            collapsed_advance,
            ..Default::default()
        },
        aligned_subtree_offsets: 0..0,
        text_fit: None,
    });

    // Reset state for the new line
    if committed_text_run {
        state.clusters.start = state.clusters.end;
    }

    state.items.start = match last_item_kind {
        // For text runs, the first item of line N+1 needs to be the SAME as
        // the last item for line N. This is because the item (if it a text run
        // may be split across the two lines with some clusters in line N and some
        // in line N+1). The item is later filtered out (see `continue` in loop above)
        // if there are not actually any clusters in line N+1.
        LayoutItemKind::TextRun => state.items.end.saturating_sub(1),
        // Inline boxes cannot be spread across multiple lines, so we should set
        // the first item of line N+1 to be the item AFTER the last item in line N.
        LayoutItemKind::InlineBox => state.items.end,
    };
}

/// pyro: returns the paragraph-level UAX #9 visual order of content items (`(kind, index, bidi_level, lca_style)`)
/// when `layout.data.items` has mixed bidi levels; empty otherwise. Used to detect inline boxes
/// separated by paragraph bidi reordering even when line breaking places fragments next to each other.
fn paragraph_visual_order<B: Brush>(
    layout: &Layout<B>,
) -> SmallVec<[(LayoutItemKind, usize, u8, u16); 32]> {
    let items = &layout.data.items;
    if items.len() <= 1 {
        return SmallVec::new();
    }
    let first_level = items[0].bidi_level;
    if items.iter().all(|item| item.bidi_level == first_level) {
        return SmallVec::new();
    }
    let styles = &layout.data.styles;
    let mut out: SmallVec<[(LayoutItemKind, usize, u8, u16); 32]> = SmallVec::with_capacity(items.len());
    let mut seg_start = 0;
    for item in items {
        match item.kind {
            LayoutItemKind::InlineBox => {
                let ibox = &layout.data.inline_boxes[item.index];
                if ibox.inline_box.kind == InlineBoxKind::InFlow {
                    let style = u16::try_from(ibox.parent_style_index).unwrap_or(0);
                    out.push((item.kind, item.index, item.bidi_level.to_u8(), style));
                }
            }
            LayoutItemKind::TextRun => {
                let slice = layout.data.shaped_text.run_slice(item.index as u32);
                let chars = slice.characters();
                if chars.is_empty() {
                    continue;
                }
                let has_newline = chars.iter().any(|c| c.whitespace == Whitespace::Newline);
                let has_content = slice.atoms_start().any(|a| {
                    a.shaped_clusters().iter().any(|c| c.glyph_len() != 0)
                        && (a.advance() != 0.0 || a.characters()[0].whitespace != Whitespace::None)
                });
                if has_content {
                    let mut run_lca = chars
                        .iter()
                        .find(|c| c.whitespace != Whitespace::Newline)
                        .unwrap_or(&chars[0])
                        .style_index;
                    for c in chars {
                        if c.whitespace != Whitespace::Newline {
                            run_lca = crate::layout::spacing::lca_style(styles, run_lca, c.style_index);
                        }
                    }
                    out.push((item.kind, item.index, item.bidi_level.to_u8(), run_lca));
                }
                if has_newline {
                    reorder_bidi_levels(&mut out[seg_start..], |e| e.2);
                    seg_start = out.len();
                }
            }
        }
    }
    reorder_bidi_levels(&mut out[seg_start..], |e| e.2);
    out
}

/// pyro: applies CSS `letter-spacing` between visually adjacent items on a line (using their
/// lowest common ancestor style, never at the start or end of a line, and never between two
/// atomic inline boxes) and trims the trailing `letter-spacing` of each text run's last atom.
fn apply_line_letter_spacing<B: Brush>(
    layout: &Layout<B>,
    line_items: &mut [LineItemData],
    line_advance: &mut f32,
    hanging_advance: &mut f32,
    collapsed_advance: &mut f32,
) {
    let styles = &layout.data.styles;
    let fast_skip = styles.iter().all(|s| s.letter_spacing == 0.0)
        && layout.data.runs.iter().all(|r| r.spacing.letter == 0.0);
    if fast_skip || line_items.is_empty() {
        return;
    }
    let para_visual = paragraph_visual_order(layout);

    // Helper: first and last visual atom with glyphs in a `TextRun` item.
    let run_endpoints = |item: &LineItemData| -> Option<(u16, u16, bool, bool, f32, bool, bool)> {
        if item.kind != LayoutItemKind::TextRun || item.shaped_cluster_range.is_empty() {
            return None;
        }
        let run_data = &layout.data.runs[item.index];
        let slice = layout
            .data
            .shaped_text
            .run_slice(item.index as u32)
            .narrow(item.shaped_cluster_range.clone());
        let rtl = item.is_rtl();
        let has_glyphs = |atom: &parley_engine::Atom<'_>| {
            atom.shaped_clusters().iter().any(|c| c.glyph_len() != 0)
                && (atom.advance() != 0.0 || atom.characters()[0].whitespace != Whitespace::None)
        };
        let (first, last) = if rtl {
            let mut it = slice.atoms_end().rev();
            let first = it.find(has_glyphs)?;
            let mut last = first;
            for a in it {
                if has_glyphs(&a) {
                    last = a;
                }
            }
            (first, last)
        } else {
            let mut it = slice.atoms_start();
            let first = it.find(has_glyphs)?;
            let mut last = first;
            for a in it {
                if has_glyphs(&a) {
                    last = a;
                }
            }
            (first, last)
        };
        let first_ws = first.characters()[0].whitespace;
        let last_ws = last.characters()[0].whitespace;
        let first_style = first.characters()[0].style_index;
        let last_style = last.characters()[0].style_index;
        let spacing = EffectiveSpacing::new(run_data.spacing, Justification::NONE);
        let trim = spacing.trailing_letter(&last);
        let first_is_newline = first_ws == Whitespace::Newline;
        let last_is_break_or_tab = matches!(last_ws, Whitespace::Newline | Whitespace::Tab);
        let first_cursive = first_ws == Whitespace::None
            && run_data.spacing.letter == 0.0
            && styles[usize::from(first_style)].letter_spacing != 0.0;
        let last_cursive = last_ws == Whitespace::None
            && run_data.spacing.letter == 0.0
            && styles[usize::from(last_style)].letter_spacing != 0.0;
        Some((first_style, last_style, first_is_newline, last_is_break_or_tab, trim, first_cursive, last_cursive))
    };

    // Collect visual content items: (item_idx, first_style, last_style, is_inflow, first_nl, last_bt, first_cursive, last_cursive)
    let mut content: SmallVec<[(usize, u16, u16, bool, bool, bool, bool, bool); 16]> = SmallVec::new();
    for (idx, item) in line_items.iter_mut().enumerate() {
        match item.kind {
            LayoutItemKind::InlineBox => {
                let ibox = &layout.data.inline_boxes[item.index];
                if ibox.inline_box.kind == InlineBoxKind::InFlow {
                    let s = u16::try_from(ibox.parent_style_index).unwrap_or(0);
                    content.push((idx, s, s, true, false, false, false, false));
                }
            }
            LayoutItemKind::TextRun => {
                if let Some((fs, ls, first_nl, last_bt, trim, first_cursive, last_cursive)) = run_endpoints(item) {
                    if trim != 0.0 {
                        item.trailing_letter_trim = trim;
                        *line_advance -= trim;
                    }
                    content.push((idx, fs, ls, false, first_nl, last_bt, first_cursive, last_cursive));
                }
            }
        }
    }

    if *hanging_advance > 0.0 {
        if let Some(&(idx, _, _, is_inflow, _, _, _, _)) = content.last() {
            if !is_inflow {
                let trim = line_items[idx].trailing_letter_trim;
                if trim > 0.0 {
                    *hanging_advance = (*hanging_advance - trim).max(0.0);
                    if *collapsed_advance > 0.0 {
                        *collapsed_advance = (*collapsed_advance - trim).max(0.0);
                    }
                }
            }
        }
    }

    'pairs: for pair in content.windows(2) {
        let (l_idx, _, l_style, l_inflow, _, l_bt, _, l_cursive) = pair[0];
        let (r_idx, r_style, _, r_inflow, r_nl, _, _, _) = pair[1];
        if (l_inflow && r_inflow) || l_bt || r_nl || l_cursive {
            continue;
        }
        let mut lca = crate::layout::spacing::lca_style(styles, l_style, r_style);
        if !para_visual.is_empty() {
            let l_item = &line_items[l_idx];
            let r_item = &line_items[r_idx];
            if let (Some(p_l), Some(p_r)) = (
                para_visual.iter().position(|e| e.0 == l_item.kind && e.1 == l_item.index),
                para_visual.iter().position(|e| e.0 == r_item.kind && e.1 == r_item.index),
            ) {
                let (lo, hi) = if p_l <= p_r { (p_l, p_r) } else { (p_r, p_l) };
                if lo + 1 < hi {
                    for &(_, _, _, m_lca) in &para_visual[lo + 1..hi] {
                        lca = crate::layout::spacing::lca_style(styles, lca, m_lca);
                    }
                }
            }
        }
        let gap = styles[usize::from(lca)].letter_spacing;
        if gap == 0.0 {
            continue;
        }
        let mut place = l_idx;
        for (k, item) in line_items.iter().enumerate().take(r_idx).skip(l_idx + 1) {
            if item.kind == LayoutItemKind::InlineBox {
                let ibox = &layout.data.inline_boxes[item.index];
                if ibox.inline_box.kind == InlineBoxKind::SpanEnd {
                    if ibox.inline_box.id == u64::MAX {
                        continue 'pairs;
                    }
                    let box_style = u16::try_from(ibox.parent_style_index).unwrap_or(0);
                    if box_style != lca && crate::layout::spacing::lca_style(styles, box_style, lca) == lca {
                        place = k;
                    }
                }
            }
        }
        line_items[place].gap_after += gap;
        *line_advance += gap;
    }
}

/// Returns the advance of the whitespace hanging past the end of the line made up of `line_items`,
/// the index one past its logically last shaped cluster that's eligible for justification (see
/// [`Justification::justification_end_cluster`]), and the number of justification opportunities
/// that are no longer eligible, as they are at or beyond that cluster.
///
/// `line_items` must be in logical order.
///
/// `overflow` is the advance by which the line's content overflows the available width (including
/// all of its trailing whitespace). Following CSS Text 4 § 9.2, conditionally hanging whitespace
/// only hangs as far as it overflows the available width. Pass [`f32::INFINITY`] to hang
/// conditional whitespace in full.
///
/// See the module-level docs of [`crate::layout::whitespace`] for an explanation of how
/// conditionally and unconditionally hanging whitespace are determined; in short, we can treat the
/// trailing whitespace as being a suffix of conditionally hanging whitespace preceded by
/// unconditionally hanging whitespace (and either can be empty). If the conditionally hanging
/// suffix hangs in full, the unconditionally hanging whitespace hangs in full.
//
// Note: This runs once per line, but it called in the line breaker's per-atom loop. The compiler
// sometimes decides to inline it, which (as of writing) makes the line breaker 5-10% slower.
#[inline(never)]
fn hanging_whitespace<B: Brush>(
    layout: &Layout<B>,
    line_items: &[LineItemData],
    overflow: f32,
) -> (f32, u32, u32, f32) {
    let mut hanging_whitespace_advance = 0.;
    // pyro: the collapsible white space at the very end (`LineMetrics::collapsed_advance`).
    let mut collapsed_advance = 0.;
    let mut in_collapsed_suffix = true;
    // Atoms with shaped clusters before this index may be stretched by justification.
    let mut justification_end_cluster = u32::MAX;
    let mut hanging_opportunities = 0;
    // Following CSS Text 4 § 4.3.2, a sequence of whitespace with `WhiteSpaceCollapse::Preserve`
    // directly preceding a forced line break hangs conditionally. All other whitespace hangs
    // unconditionally. Note that, in particular, a sequence of `WhiteSpaceCollapse::Preserve`
    // preceding a sequence of unconditionally hanging whitespace, also hangs unconditionally.
    //
    // Conditionally hanging whitespace hangs only as far as it overflows.
    //
    // Following CSS Text 4 § 9.2, unconditionally hanging whitespace before conditionally hanging
    // whitespace, hangs only if the conditionally hanging whitespace hangs in full.
    let mut in_conditional_suffix = true;
    let mut conditional_advance: Option<f32> = None;

    'items: for line_item in line_items.iter().rev() {
        match line_item.kind {
            LayoutItemKind::InlineBox => {
                let item = &layout.data.inline_boxes[line_item.index].inline_box;

                // Inline boxes don't hang. pyro: nor does white space before a span's edge.
                if item.kind.takes_inline_space() {
                    break;
                }
            }
            LayoutItemKind::TextRun => {
                // Trailing whitespace can only hang if it ends up at the line's end edge after bidi
                // reordering. We don't currently apply UAX #9 L1 (resetting trailing whitespace to
                // paragraph level), so only logically-last items that match the paragraph level are
                // guaranteed to be at that edge.
                if line_item.bidi_level != layout.data.level_at(line_item.text_range.start) {
                    break;
                }

                let effective_spacing = EffectiveSpacing::new(
                    layout.data.runs[line_item.index].spacing,
                    Justification::NONE,
                );
                let slice = layout
                    .data
                    .shaped_text
                    .run_slice(line_item.index as u32)
                    .narrow(line_item.shaped_cluster_range.clone());

                for atom in slice.atoms_end().rev() {
                    let whitespace = atom.characters()[0].whitespace;
                    // pyro: an invisible character with no advance (the U+200B of a `<wbr>`)
                    // after the white space leaves it at the line's end (WPT css-text
                    // `trailing-other-space-separators-002`).
                    if whitespace == Whitespace::None
                        && atom.advance() == 0.
                        && effective_spacing.gaps(&atom).total() == 0.
                    {
                        continue;
                    }
                    let (hanging, all_hang) = atom_hanging_advance(
                        slice,
                        &atom,
                        &layout.data.styles,
                        effective_spacing,
                        line_item.is_rtl(),
                    );
                    if in_conditional_suffix && whitespace != Whitespace::Newline {
                        // The atom hangs from its logical end, so use the last cluster's style to
                        // decide whether it hangs conditionally.
                        let last_cluster = atom.shaped_clusters().last().unwrap();
                        if layout.data.styles[last_cluster.style_index as usize]
                            .white_space_collapse
                            == WhiteSpaceCollapse::Preserve
                        {
                            *conditional_advance.get_or_insert(0.) += hanging;
                        } else {
                            in_conditional_suffix = false;
                            // A conditionally hanging atom that fits (including one with a
                            // non-positive advance) doesn't hang, and so whitespace before it isn't
                            // at the line's end.
                            if conditional_advance
                                .is_some_and(|advance| advance <= 0. || advance > overflow)
                            {
                                break 'items;
                            }
                        }
                    }
                    hanging_whitespace_advance += hanging;
                    if in_collapsed_suffix {
                        let last_cluster = atom.shaped_clusters().last().unwrap();
                        let collapses = matches!(
                            layout.data.styles[last_cluster.style_index as usize].white_space_collapse,
                            WhiteSpaceCollapse::Collapse | WhiteSpaceCollapse::PreserveBreaks
                        );
                        if all_hang
                            && collapses
                            && matches!(whitespace, Whitespace::Space | Whitespace::Tab | Whitespace::Newline)
                        {
                            collapsed_advance += hanging;
                        } else {
                            in_collapsed_suffix = false;
                        }
                    }
                    // Justification can't stretch within an atom, so it stops at the start of the
                    // last atom that hangs in its entirety or only partially.
                    justification_end_cluster = atom.shaped_clusters_range().start;
                    if is_word_separator(whitespace) && !atom.characters()[0].flags.is_no_justify() {
                        hanging_opportunities += 1;
                    }
                    // pyro: and the `text-justify` opportunities after it (justification does
                    // not reach past its start), and before it where it hangs entirely.
                    hanging_opportunities += u32::from(
                        atom.characters().last().is_some_and(|last| last.flags.expands_after()),
                    ) + u32::from(all_hang && atom.characters()[0].flags.expands_before());
                    if !all_hang {
                        break 'items;
                    }
                }
            }
        }
    }

    if let Some(advance) = conditional_advance {
        hanging_whitespace_advance -= advance - advance.min(overflow).max(0.);
    }

    (
        hanging_whitespace_advance,
        justification_end_cluster,
        hanging_opportunities,
        collapsed_advance.min(hanging_whitespace_advance).max(0.),
    )
}

/// pyro: whether a line may wrap at a soft wrap opportunity after the last character on it (its
/// style and whether it is white space, `last`) and before an atom of style `next`, as Chromium
/// decides it where `white-space` changes: after white space by its own style; after anything
/// else by its own style or, where the elements around it end there, by the style of the element
/// around both (`<span nowrap>国</span>国` and `<span nowrap>国</span><span nowrap>国</span>` wrap
/// between the two in a block that wraps, `国<span>国</span>` in a `nowrap` block does not).
/// `lagged`: the wrap mode the breaker had for the previous atom, used without a last character.
fn wraps_after<B: Brush>(styles: &[crate::layout::Style<B>], last: Option<(u16, bool)>, next: u16, lagged: TextWrapMode) -> bool {
    let Some((last, space)) = last else {
        return lagged == TextWrapMode::Wrap;
    };
    let wraps = |index: u16| styles[usize::from(index)].text_wrap_mode == TextWrapMode::Wrap;
    if wraps(last) || space || last == next {
        return wraps(last);
    }
    // The nearest style that is `last`'s or an ancestor of it and an ancestor of `next`.
    let is_ancestor_of_next = |ancestor: u16| {
        let mut index = next;
        loop {
            if index == ancestor {
                return true;
            }
            let parent = styles[usize::from(index)].parent;
            if parent == index {
                return false;
            }
            index = parent;
        }
    };
    let mut index = last;
    loop {
        if is_ancestor_of_next(index) {
            return index != last && wraps(index);
        }
        let parent = styles[usize::from(index)].parent;
        if parent == index {
            return false;
        }
        index = parent;
    }
}

/// pyro: fullwidth opening punctuation starting a line (CSS `text-spacing-trim`): the shaped
/// cluster of `atom`, its glyph's move and its advance's change, if the line's start sets it
/// otherwise than shaping did (half-width after punctuation). `first`: the line is a block's
/// first or follows a forced break.
fn line_start_trim<B: Brush>(data: &LayoutData<B>, atom: &Atom<'_>, first: bool) -> Option<(u32, f32, f32)> {
    use crate::style::TextSpacingTrim;
    let character = atom.characters().first()?;
    if !character.flags.is_trim_open() || atom.shaped_clusters_range().len() != 1 {
        return None;
    }
    let trimmed = match data.styles[character.style_index as usize].text_spacing_trim {
        TextSpacingTrim::SpaceAll | TextSpacingTrim::Normal => false,
        TextSpacingTrim::SpaceFirst => !first,
        TextSpacingTrim::TrimStart | TextSpacingTrim::TrimBoth | TextSpacingTrim::TrimAll => true,
    };
    let cluster = atom.shaped_clusters_range().start;
    let advance = atom.shaped_clusters().first()?.advance;
    match (trimmed, character.flags.is_trimmed()) {
        // Its ink is in the end half of its em box: the glyph moves back by the half taken off.
        (true, false) => Some((cluster, -advance / 2.0, -advance / 2.0)),
        (false, true) => Some((cluster, advance, advance)),
        _ => None,
    }
}

/// pyro: a fullwidth closing bracket that may be set half-width to end a line (CSS
/// `text-spacing-trim`; Chromium trims no full stop or comma there): the shaped cluster of `atom`,
/// the advance taken off, and whether every line's last such bracket is (`trim-both`) rather than
/// only one that does not fit.
/// pyro: the advance of `atom` if CSS `hanging-punctuation` may hang it at a line's end, and
/// whether it hangs there always: a stop or comma (`force-end` always, `allow-end` where it would
/// not fit), or the closing punctuation that ends the paragraph (`last`, always).
fn end_hang<B: Brush>(data: &LayoutData<B>, atom: &Atom<'_>) -> Option<(f32, bool)> {
    if data.hang_classes.is_empty() || atom.shaped_clusters_range().len() != 1 {
        return None;
    }
    let character = atom.characters().first()?;
    let bits = data.styles[usize::from(character.style_index)].hanging_punctuation;
    let class = *data.hang_classes.get(atom.char_range().start as usize)?;
    let advance = atom.shaped_clusters().first()?.advance;
    if class & 4 != 0 && bits & (2 | 4) != 0 {
        return Some((advance, bits & 2 != 0));
    }
    if class & 2 != 0 && bits & 8 != 0 {
        // The last content of the paragraph: nothing but white space after it.
        if atom.shaped_clusters_range().start >= data.last_content_cluster {
            return Some((advance, true));
        }
    }
    None
}

fn line_end_trim<B: Brush>(data: &LayoutData<B>, atom: &Atom<'_>) -> Option<(u32, f32, bool)> {
    use crate::style::TextSpacingTrim;
    let character = atom.characters().last()?;
    if !character.flags.is_trim_close() || character.flags.is_trimmed() || atom.shaped_clusters_range().len() != 1 {
        return None;
    }
    let always = match data.styles[character.style_index as usize].text_spacing_trim {
        TextSpacingTrim::SpaceAll | TextSpacingTrim::TrimAll => return None,
        TextSpacingTrim::Normal | TextSpacingTrim::SpaceFirst | TextSpacingTrim::TrimStart => false,
        TextSpacingTrim::TrimBoth => true,
    };
    let advance = atom.shaped_clusters().first()?.advance;
    Some((atom.shaped_clusters_range().start, advance / 2.0, always))
}

/// pyro: UAX #9 rule L1 for a line whose items are `line_items[start..]` (logical order): its
/// trailing white space (spaces, tabs, a segment break) and zero-width formatting characters
/// get the paragraph's level. A text item ending in some is split in two at their start.
fn reset_trailing_whitespace_level<B: Brush>(layout: &Layout<B>, line_items: &mut Vec<LineItemData>, start: usize) {
    let base_level = line_items
        .get(start)
        .map_or(layout.data.base_level, |item| layout.data.level_at(item.text_range.start));
    let shaped_text = &layout.data.shaped_text;
    let shaped_clusters = shaped_text.shaped_clusters();
    let mut index = line_items.len();
    while index > start {
        index -= 1;
        let item = line_items[index].clone();
        match item.kind {
            LayoutItemKind::InlineBox => {
                if layout.data.inline_boxes[item.index].inline_box.kind.takes_inline_space() {
                    return;
                }
            }
            LayoutItemKind::TextRun => {
                let slice = shaped_text.run_slice(item.index as u32);
                let range = item.shaped_cluster_range.clone();
                let mut whitespace_start = range.end;
                while whitespace_start > range.start {
                    let cluster = &shaped_clusters[whitespace_start as usize - 1];
                    let characters = slice.characters_in(cluster.chars_range());
                    // White space preserved by `white-space-collapse: break-spaces` does not
                    // hang (CSS Text 3 § 4.1.3): it keeps its level, as in Blink and Gecko (WPT
                    // css-text `trailing-space-and-text-alignment-rtl-004`).
                    let breaks_spaces = |character: &Character| {
                        layout.data.styles[character.style_index as usize].white_space_collapse
                            == WhiteSpaceCollapse::BreakSpaces
                    };
                    let resets = characters.iter().all(|character| match character.whitespace {
                        Whitespace::Space
                        | Whitespace::IdeographicSpace
                        | Whitespace::OtherSpaceSeparator
                        | Whitespace::Tab => !breaks_spaces(character),
                        Whitespace::Newline => true,
                        Whitespace::None => cluster.advance == 0.0,
                        _ => false,
                    });
                    if !resets {
                        break;
                    }
                    whitespace_start -= 1;
                }
                if whitespace_start == range.end {
                    return;
                }
                if whitespace_start > range.start {
                    if item.bidi_level != base_level {
                        let char_range = |clusters: Range<u32>| {
                            shaped_clusters[clusters.start as usize].chars_range().start
                                ..shaped_clusters[clusters.end as usize - 1].chars_range().end
                        };
                        let mut tail = item.clone();
                        tail.bidi_level = base_level;
                        tail.shaped_cluster_range = whitespace_start..range.end;
                        tail.text_range = slice.text_byte_range(char_range(whitespace_start..range.end));
                        let head = &mut line_items[index];
                        head.shaped_cluster_range = range.start..whitespace_start;
                        head.text_range = slice.text_byte_range(char_range(range.start..whitespace_start));
                        line_items.insert(index + 1, tail);
                    }
                    return;
                }
                line_items[index].bidi_level = base_level;
            }
        }
    }
}

/// pyro: after reordering a line (`items` in visual order), puts each span edge beside its span's
/// content on the line, on the side CSS 2.1 § 8.6 gives it: a left-to-right span's start edge (its
/// left side) left of its left-most item there and its end edge right of its right-most; a
/// right-to-left span's the other way round. Reordering moved each edge with the level it resolved
/// to, which need not be its side's (an end edge after a right-to-left override in the span).
/// Inner spans' edges are placed first.
fn place_span_edges<B: Brush>(layout: &Layout<B>, items: &mut [LineItemData]) {
    let boxes = &layout.data.inline_boxes;
    let is_edge = |item: &LineItemData| {
        item.kind == LayoutItemKind::InlineBox && boxes[item.index].inline_box.kind.is_span_edge()
    };
    if !items.iter().any(is_edge) {
        return;
    }
    let styles = &layout.data.styles;
    let shaped_text = &layout.data.shaped_text;
    let style_of = |item: &LineItemData| -> u16 {
        match item.kind {
            LayoutItemKind::InlineBox => boxes[item.index].parent_style_index,
            LayoutItemKind::TextRun => {
                let slice = shaped_text.run_slice(item.index as u32);
                let cluster = &shaped_text.shaped_clusters()[item.shaped_cluster_range.start as usize];
                slice
                    .characters_in(cluster.chars_range())
                    .first()
                    .map_or(0, |character| character.style_index)
            }
        }
    };
    let depth = |mut style: u16| {
        let mut depth = 0;
        while style != 0 && depth < 4096 {
            style = styles[usize::from(style)].parent;
            depth += 1;
        }
        depth
    };
    let in_span = |mut style: u16, span: u16| loop {
        if style == span {
            return true;
        }
        if style == 0 {
            return false;
        }
        style = styles[usize::from(style)].parent;
    };
    // pyro: a text item without an advance (a bidi formatting character written in the text, at
    // the level before it) is no content an edge goes beside: a span starting with U+202E had its
    // start edge left where that character was, away from the content the override reordered.
    let has_advance = |item: &LineItemData| match item.kind {
        LayoutItemKind::InlineBox => true,
        LayoutItemKind::TextRun => shaped_text.shaped_clusters()
            [item.shaped_cluster_range.start as usize..item.shaped_cluster_range.end as usize]
            .iter()
            .any(|cluster| cluster.advance != 0.0),
    };
    // The edges by box index, deepest span first.
    let mut edges: Vec<usize> = items.iter().filter(|item| is_edge(item)).map(|item| item.index).collect();
    edges.sort_by_key(|&index| core::cmp::Reverse(depth(boxes[index].parent_style_index)));
    for box_index in edges {
        let Some(from) = items.iter().position(|item| is_edge(item) && item.index == box_index) else {
            continue;
        };
        let layout_box = &boxes[box_index];
        let span = layout_box.parent_style_index;
        let left = (layout_box.inline_box.kind == InlineBoxKind::SpanStart) != layout_box.inline_box.rtl;
        // The span's content on the line: its items but its own edges.
        let mut first = None;
        let mut last = None;
        for (index, item) in items.iter().enumerate() {
            let own_edge = is_edge(item) && boxes[item.index].parent_style_index == span;
            if index != from && !own_edge && has_advance(item) && in_span(style_of(item), span) {
                first.get_or_insert(index);
                last = Some(index);
            }
        }
        let (Some(first), Some(last)) = (first, last) else {
            continue;
        };
        let to = if left { first } else { last + 1 };
        let edge = items[from].clone();
        if from < to {
            items[from..to].rotate_left(1);
            items[to - 1] = edge;
        } else if from > to {
            items[to..=from].rotate_right(1);
            items[to] = edge;
        }
    }
}

/// Reorder items within line according to the bidi levels of the items
fn reorder_bidi_levels<T>(items: &mut [T], level_of: impl Fn(&T) -> u8) {
    let count = items.len();

    // Find the max level and the min *odd* level
    let mut max_level = 0;
    let mut lowest_odd_level = 255;
    for item in items.iter() {
        let level = level_of(item);
        let is_odd = level & 1 != 0;

        // Update max level
        if level > max_level {
            max_level = level;
        }

        // Update min odd level
        if is_odd && level < lowest_odd_level {
            lowest_odd_level = level;
        }
    }

    // Iterate over bidi levels
    for level in (lowest_odd_level..=max_level).rev() {
        let mut i = 0;
        while i < count {
            if level_of(&items[i]) >= level {
                let mut end = i + 1;
                while end < count && level_of(&items[end]) >= level {
                    end += 1;
                }

                items[i..end].reverse();
                i = end;
            }
            i += 1;
        }
    }
}

fn reorder_line_items(runs: &mut [LineItemData]) {
    reorder_bidi_levels(runs, |r| r.bidi_level.to_u8());
}

#[cfg(test)]
mod tests {
    use super::{BoxMetrics, BreakerState};

    #[test]
    fn subtree_extents_restored_at_break_opportunities() {
        let metrics = BoxMetrics::new(6., 2., 6., 2.);
        for emergency in [false, true] {
            let mut state = BreakerState::default();
            let add_box = |state: &mut BreakerState, baseline_offset| {
                state
                    .line
                    .box_metrics
                    .add_box(1, baseline_offset, metrics, &mut state.subtrees);
            };
            let subtree_height =
                |state: &BreakerState| state.subtrees.current()[0].line_box.height();

            add_box(&mut state, 0.);
            add_box(&mut state, 1.);
            state.mark_line_break_opportunity();
            add_box(&mut state, 4.);
            state.mark_emergency_break_opportunity();
            add_box(&mut state, -4.);
            assert_eq!(state.line.box_metrics.line_height(), 16.);
            assert_eq!(subtree_height(&state), 16.);
            assert_eq!(state.subtrees.current().len(), 1);

            let boundary = if emergency {
                state.emergency_boundary.take().unwrap()
            } else {
                state.prev_boundary.take().unwrap()
            };
            state.reset_to(boundary);
            let expected = if emergency { 12. } else { 9. };
            assert_eq!(state.line.box_metrics.line_height(), expected);
            assert_eq!(subtree_height(&state), expected);
            assert_eq!(state.subtrees.current().len(), 1);
        }
    }
}
