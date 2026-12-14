// Copyright 2021 the Parley Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use crate::inline_box::{InlineBox, LayoutInlineBox};
use crate::layout::spacing::{Justification, Spacing};
use crate::layout::style_metrics::{BoxMetrics, StyleMetrics};
use crate::layout::resume::{AdoptedLines, LineStart};
use crate::layout::whitespace::whitespace_hangs;
use crate::layout::{ContentWidths, LineMetrics, Style};
use crate::resolve::ResolvedStyle;
use crate::style::Brush;
use crate::{
    IndentOptions, InlineBoxKind, LineHeight, OverflowWrap, TextWrapMode, WhiteSpaceCollapse,
};
use core::ops::Range;

use alloc::sync::Arc;
use alloc::vec::Vec;
use parlance::BidiLevel;
use parley_engine::shape::Whitespace;
use parley_engine::{ShapedRun, ShapedSlice, ShapedText};

/// `HarfRust`-based run data
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RunData {
    /// Font attributes, needed for accessibility.
    pub(crate) font_attrs: fontique::Attributes,
    /// Synthesis for rendering (contains variation settings)
    pub(crate) synthesis: fontique::Synthesis,
    /// The line height
    pub line_height: f32,
    /// Additional spacing inserted between this run's atoms.
    ///
    /// TODO: Letter spacing in the form of gaps should not be applied between cursive scripts, see
    /// [CSS Text 4 § 8.2.1][css-spacing-cursive]. Currently we erroneously *do* apply it.
    ///
    /// [css-spacing-cursive]: https://www.w3.org/TR/css-text-4/#cursive-tracking
    pub(crate) spacing: Spacing,
    /// The box metrics this run adds to the line box, if this run has uniform box metrics.
    ///
    /// If the metrics change within the run, this is `None`. The run's boxes should then be
    /// resolved per style.
    pub(crate) run_box: Option<BoxMetrics>,
    /// Whether this run has atoms with styles changing mid-atom.
    ///
    /// This can happen when ligatures span across styles, or (awkwardly) if a style changes within
    /// a grapheme.
    pub(crate) has_mixed_style_atoms: bool,
}

/// The metrics of a run's box. This differs from the style-derived box by taking into account any
/// fallback fonts (rather than just using the first available font).
///
/// Per [CSS Inline 3 § 4.1], glyphs from fonts other than the first available font only
/// contribute to the line when the `line-height` is `normal` ([`LineHeight::MetricsRelative`]);
/// otherwise the style's span box alone sizes the line and this returns `None`.
///
/// [CSS Inline 3 § 4.1]: https://drafts.csswg.org/css-inline-3/#inline-height
#[inline]
pub(crate) fn run_box_metrics<B: Brush>(
    style: &Style<B>,
    shaped_run: &ShapedRun,
    quantum: f32,
) -> Option<BoxMetrics> {
    match style.line_height {
        LineHeight::MetricsRelative(_) => {
            let (size, metrics) = (shaped_run.font_size, &shaped_run.font_metrics);
            let line_height = style.line_height.resolve(size, metrics, quantum);
            Some(BoxMetrics::from_font(metrics, line_height, quantum))
        }
        LineHeight::FontSizeRelative(_) | LineHeight::Absolute(_) => None,
    }
}

#[derive(Copy, Clone, Default, PartialEq, Debug)]
pub enum BreakReason {
    #[default]
    None,
    Regular,
    Explicit,
    Emergency,
}

#[derive(Clone, Default, Debug, PartialEq)]
pub(crate) struct LineData {
    /// Range of the source text.
    pub(crate) text_range: Range<usize>,
    /// Range of line items.
    pub(crate) item_range: Range<usize>,
    /// Metrics for the line.
    pub(crate) metrics: LineMetrics,
    /// The cause of the line break.
    pub(crate) break_reason: BreakReason,
    /// Maximum advance for the line.
    pub(crate) max_advance: f32,
    /// The number of justification opportunities on the line.
    pub(crate) num_justification_opportunities: u32,
    pub(crate) justification: Justification,
    /// This line's entries in [`LayoutData::aligned_subtree_offsets`].
    ///
    /// Empty for lines with only baseline-relative content because the root aligned subtree
    /// for each line trivially has an offset of 0
    pub(crate) aligned_subtree_offsets: Range<u32>,
    /// pyro: the line's `text-fit` scale, if it has one ([`crate::TextFit`]).
    pub(crate) text_fit: Option<LineTextFit>,
}

/// pyro: the `text-fit` scale of a line and its span box metrics at that scale.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LineTextFit {
    /// The factor the line's text is scaled by.
    pub(crate) scale: f32,
    /// The line's entries in [`LayoutData::line_style_metrics`], one per style.
    pub(crate) style_metrics: Range<u32>,
}

/// Position of an [independent aligned subtree] rooted at a span with
/// `vertical-align: top | bottom` on a line. Computed for each such subtree on the line in
/// `BreakLines::finish_line`.
///
/// [independent aligned subtree]: crate::layout::style_metrics#aligned-subtrees
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct AlignedSubtreeOffset {
    /// Style index of the subtree root (a span with `vertical-align: top | bottom`)
    pub(crate) root: u16,
    /// Offset from the line's baseline to the subtree's baseline (positive upwards).
    pub(crate) baseline_offset: f32,
}

impl LineData {
    /// pyro: the factor `text-fit` scales the line's text by (1 for none).
    #[inline]
    pub(crate) fn text_fit_scale(&self) -> f32 {
        self.text_fit.as_ref().map_or(1.0, |fit| fit.scale)
    }

    /// Offset from the line's baseline to the baseline of the aligned subtree rooted at style
    /// `root` (positive upwards). `offsets` is [`LayoutData::aligned_subtree_offsets`].
    pub(crate) fn aligned_subtree_offset(
        &self,
        offsets: &[AlignedSubtreeOffset],
        root: u16,
    ) -> f32 {
        if root == 0 {
            return 0.;
        }
        let range =
            self.aligned_subtree_offsets.start as usize..self.aligned_subtree_offsets.end as usize;
        offsets[range]
            .iter()
            .find(|subtree| subtree.root == root)
            .map_or(0., |subtree| subtree.baseline_offset)
    }

    /// Absolute block-axis coordinate (offset from the top of the layout) of the baseline of the given style's span box.
    // `offsets` is [`LayoutData::aligned_subtree_offsets`].
    pub(crate) fn style_baseline(
        &self,
        offsets: &[AlignedSubtreeOffset],
        metrics: &StyleMetrics,
    ) -> f32 {
        self.metrics.baseline
            - self.aligned_subtree_offset(offsets, metrics.aligned_subtree_root)
            - metrics.baseline_offset
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct LineItemData {
    /// Whether the item is a run or an inline box
    pub(crate) kind: LayoutItemKind,
    /// The index of the run or inline box in the runs or `inline_boxes` vec
    pub(crate) index: usize,
    /// Bidi level for the item (used for reordering)
    pub(crate) bidi_level: BidiLevel,

    // Fields that only apply to text runs (Ignored for boxes)
    // TODO: factor this out?
    /// Range of the source text.
    pub(crate) text_range: Range<usize>,
    /// This run's shaped clusters on this line, as a range into [`ShapedText::shaped_clusters`].
    ///
    /// The bounds are atom-aligned.
    pub(crate) shaped_cluster_range: Range<u32>,
    /// pyro: letter-spacing to trim from the visually last non-zero-advance atom of this run.
    pub(crate) trailing_letter_trim: f32,
    /// pyro: extra letter-spacing gap to insert visually after this item.
    pub(crate) gap_after: f32,
}

impl LineItemData {
    #[inline(always)]
    pub(crate) fn is_rtl(&self) -> bool {
        self.bidi_level.is_rtl()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LayoutItemKind {
    TextRun,
    InlineBox,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct LayoutItem {
    /// Whether the item is a run or an inline box
    pub(crate) kind: LayoutItemKind,
    /// The index of the run or inline box in the runs or `inline_boxes` vec
    pub(crate) index: usize,
    /// Bidi level for the item (used for reordering)
    pub(crate) bidi_level: BidiLevel,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DiscretionaryFragment<B: Brush> {
    pub clusters: Range<u32>,
    pub group_end: u32,
    pub byte_start: usize,
    pub layout: crate::Layout<B>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LayoutData<B: Brush> {
    // General settings (directly from the "builder")
    /// The display scale factor
    pub(crate) scale: f32,
    /// Whether metrics should be quantized to pixel boundaries
    pub(crate) quantize: bool,
    /// The `BiDi` base level
    pub(crate) base_level: BidiLevel,
    /// pyro: the byte offset and base level of each later paragraph whose level differs (CSS
    /// `unicode-bidi: plaintext`); empty when every paragraph has `base_level`.
    pub(crate) paragraph_levels: Vec<(usize, BidiLevel)>,
    /// pyro: the style of the first line's root span box (CSS `::first-line` in layout,
    /// `TreeBuilder::set_first_line`): the first line's strut.
    pub(crate) first_line_root: Option<u16>,
    /// The length of the text in the layout
    pub(crate) text_len: usize,

    // Output of style resolution (input to line breaking)
    pub(crate) styles: Vec<Style<B>>,
    pub(crate) style_metrics: Vec<StyleMetrics>,
    /// pyro: the span box metrics of the lines `text-fit` scales ([`LineTextFit::style_metrics`]).
    pub(crate) line_style_metrics: Vec<StyleMetrics>,
    /// pyro: CSS `text-fit` ([`crate::Layout::set_text_fit`]).
    pub(crate) text_fit: crate::style::TextFit,
    /// pyro: the scale of every line with `text-fit: ... consistent`, once measured.
    pub(crate) text_fit_scale: Option<f32>,
    pub(crate) inline_boxes: Vec<LayoutInlineBox>,

    // Output of shaping (input to line breaking).
    // pyro: stored in an `Arc` so `BuildCache` hits share immutable shaped text in O(1)
    // instead of cloning 8 heap-allocated `Vec`s per hit; rare mutation sites use `shaped_text_mut`.
    pub(crate) shaped_text: Arc<ShapedText>,
    pub(crate) runs: Vec<RunData>,
    pub(crate) items: Vec<LayoutItem>,

    // Output of line breaking
    /// The lines in the
    pub(crate) lines: Vec<LineData>,
    /// Items within each line
    pub(crate) line_items: Vec<LineItemData>,
    /// Position of each aligned subtree rooted at a `vertical-align: top | bottom` style on each line.
    /// The root aligned subtree of each line doesn't have an entry as its offset is trivially zero.
    ///
    /// Each line owns a contiguous slice ([`LineData::aligned_subtree_offsets`]).
    pub(crate) aligned_subtree_offsets: Vec<AlignedSubtreeOffset>,
    /// The line breaker's state at the start of each line, or empty when the break cannot be
    /// repeated from it (see [`crate::layout::resume`]).
    pub(crate) line_starts: Vec<LineStart>,
    /// Lines of the previous build kept for the next break to continue after.
    pub(crate) adopted: AdoptedLines,
    /// The width constraint that was used to line break the layout
    pub(crate) layout_max_advance: f32,
    /// The computed width of the layout excluding hanging whitespace
    pub(crate) width: f32,
    /// The computed width of the layout including hanging whitespace
    pub(crate) full_width: f32,
    /// The computed height of the layout
    pub(crate) height: f32,

    // Output of alignment
    /// The alignment that was applied to the layout, if any.
    pub(crate) alignment: Option<super::Alignment>,
    /// The text-indent amount in layout units.
    pub(crate) indent_amount: f32,
    /// pyro: the text index the first line ends at the latest, when set
    /// ([`Layout::set_first_line_limit`]).
    pub(crate) first_line_limit: Option<usize>,
    /// Options controlling text-indent behavior (each-line, hanging).
    pub(crate) indent_options: IndentOptions,
    /// pyro: the advance of a space that `tab-size` counts in (the root style's space with its
    /// letter and word spacing), in layout units; negative while tabs keep their shaped advance.
    pub(crate) tab_space: f32,
    /// pyro: per character, what CSS `hanging-punctuation` may hang of it: 1 opening, 2 closing
    /// punctuation, 4 a stop or comma (empty where no style hangs punctuation).
    pub(crate) hang_classes: Vec<u8>,
    /// pyro: the index of the last shaped cluster that is not white space, with `hang_classes`.
    pub(crate) last_content_cluster: u32,
    /// pyro: the least advance of a tab (0.5ch of the root style): a tab closer than this to its
    /// stop goes on to the next one.
    pub(crate) tab_min_advance: f32,
    /// pyro: [`crate::Layout::set_line_height_quirk`].
    pub(crate) line_height_quirk: bool,
    /// pyro: [`crate::Layout::set_central_baseline`].
    pub(crate) central_baseline: bool,
    /// pyro: the soft hyphens that show a hyphen (their lines end at them): each one's shaped
    /// cluster with the glyphs it was shaped with.
    pub(crate) shown_hyphens: Vec<(u32, parley_engine::ClusterGlyphs, Option<(usize, bool)>)>,
    pub(crate) replacements: Vec<(u16, bool, crate::Layout<B>)>,
    pub(crate) broken_forms: Vec<DiscretionaryFragment<B>>,
    pub(crate) active_forms: Vec<(u32, usize, parley_engine::ClusterGlyphs)>,
    /// pyro: the shaped clusters a line's edge changed (fullwidth punctuation set half-width at
    /// a line's start or end, `text-spacing-trim`; the space after an ideograph that ends a line,
    /// `text-autospace`): each one with its glyph's x offset and its advance as shaped. Each line
    /// break starts from the shaped clusters ([`Self::restore_edge_clusters`]).
    pub(crate) edge_clusters: Vec<(u32, f32, f32)>,
    /// pyro: the shaped clusters that `text-autospace` added a space after, by index, with the
    /// space: the line breaker drops it where a line ends there.
    pub(crate) autospace: Vec<(u32, f32)>,
    /// pyro: out-of-flow inline boxes strictly inside a shaped run (`(shaped_run_idx, box_idx, bidi_level)`),
    /// kept out of shaping item splitting so kerning/ligatures across out-of-flow boxes are preserved.
    pub(crate) in_run_oof_boxes: Vec<(u32, usize, BidiLevel)>,
}

impl<B: Brush> Default for LayoutData<B> {
    fn default() -> Self {
        Self {
            scale: 1.,
            quantize: true,
            base_level: BidiLevel::new(0),
            paragraph_levels: Vec::new(),
            first_line_root: None,
            text_len: 0,
            width: 0.,
            full_width: 0.,
            height: 0.,
            styles: Vec::new(),
            style_metrics: Vec::new(),
            line_style_metrics: Vec::new(),
            text_fit: crate::style::TextFit::default(),
            text_fit_scale: None,
            inline_boxes: Vec::new(),
            shaped_text: Arc::new(ShapedText::new()),
            runs: Vec::new(),
            items: Vec::new(),
            lines: Vec::new(),
            line_items: Vec::new(),
            aligned_subtree_offsets: Vec::new(),
            line_starts: Vec::new(),
            adopted: AdoptedLines::default(),
            alignment: None,
            layout_max_advance: 0.0,
            indent_amount: 0.0,
            first_line_limit: None,
            indent_options: IndentOptions::default(),
            tab_space: -1.0,
            hang_classes: Vec::new(),
            last_content_cluster: 0,
            tab_min_advance: 0.0,
            line_height_quirk: false,
            central_baseline: false,
            shown_hyphens: Vec::new(),
            replacements: Vec::new(),
            broken_forms: Vec::new(),
            active_forms: Vec::new(),
            edge_clusters: Vec::new(),
            autospace: Vec::new(),
            in_run_oof_boxes: Vec::new(),
        }
    }
}

impl<B: Brush> LayoutData<B> {
    /// pyro: the advance of what keeps its size on a line `text-fit` scales (Blink's static
    /// parts): its inline boxes and span edges, and letter and word spacing given as lengths
    /// (Blink reshapes text with such spacing at the scaled font size). The rest of the line's
    /// advance is text, which scales.
    pub(crate) fn line_fixed_advance(&self, items: &[LineItemData]) -> f32 {
        use crate::layout::spacing::{EffectiveSpacing, Justification};
        let mut fixed = 0.0;
        for item in items {
            match item.kind {
                LayoutItemKind::InlineBox => {
                    let inline_box = &self.inline_boxes[item.index].inline_box;
                    if inline_box.kind.takes_inline_space() {
                        fixed += inline_box.width;
                    }
                }
                LayoutItemKind::TextRun => {
                    let spacing = self.runs[item.index].spacing.fixed();
                    if !spacing.is_zero() {
                        let slice = self
                            .shaped_text
                            .run_slice(item.index as u32)
                            .narrow(item.shaped_cluster_range.clone());
                        fixed += EffectiveSpacing::new(spacing, Justification::NONE).slice_advance(slice)
                            - EffectiveSpacing::ZERO.slice_advance(slice);
                    }
                }
            }
        }
        fixed
    }

    /// pyro: the layout units of a CSS pixel when metrics are quantized (the scale), else 0:
    /// what [`LineHeight::resolve`] and [`BoxMetrics::from_font`] round font metrics to.
    pub(crate) fn quantum(&self) -> f32 {
        if self.quantize { self.scale } else { 0. }
    }

    /// pyro: the base level of the paragraph the text at byte `offset` is in.
    pub(crate) fn level_at(&self, offset: usize) -> BidiLevel {
        if self.paragraph_levels.is_empty() {
            return self.base_level;
        }
        let at = self.paragraph_levels.partition_point(|&(start, _)| start <= offset);
        at.checked_sub(1).map_or(self.base_level, |at| self.paragraph_levels[at].1)
    }

    pub(crate) fn clear(&mut self) {
        self.scale = 1.;
        self.quantize = true;
        self.base_level = BidiLevel::new(0);
        self.paragraph_levels.clear();
        self.first_line_root = None;
        self.text_len = 0;
        self.width = 0.;
        self.full_width = 0.;
        self.height = 0.;
        self.layout_max_advance = 0.0;
        self.indent_amount = 0.0;
        self.indent_options = IndentOptions::default();
        self.tab_space = -1.0;
        self.hang_classes.clear();
        self.tab_min_advance = 0.0;
        self.line_height_quirk = false;
        self.central_baseline = false;
        self.shown_hyphens.clear();
        self.replacements.clear();
        self.broken_forms.clear();
        self.active_forms.clear();
        self.edge_clusters.clear();
        self.autospace.clear();
        self.in_run_oof_boxes.clear();
        self.styles.clear();
        self.style_metrics.clear();
        self.line_style_metrics.clear();
        self.text_fit = crate::style::TextFit::default();
        self.text_fit_scale = None;
        self.inline_boxes.clear();
        if let Some(shaped) = Arc::get_mut(&mut self.shaped_text) {
            shaped.clear();
        } else {
            self.shaped_text = Arc::new(ShapedText::new());
        }
        self.runs.clear();
        self.items.clear();
        self.lines.clear();
        self.line_items.clear();
        self.aligned_subtree_offsets.clear();
        self.line_starts.clear();
        self.adopted.clear();
        self.alignment = None;
    }

    /// pyro: the space `text-autospace` added after the shaped cluster at `cluster`, or 0.
    #[inline]
    pub(crate) fn trailing_autospace(&self, cluster: u32) -> f32 {
        trailing_autospace_in(&self.autospace, cluster)
    }

    /// pyro: mutable access to `shaped_text` (copy-on-write when shared with `BuildCache`).
    #[inline]
    pub(crate) fn shaped_text_mut(&mut self) -> &mut ShapedText {
        Arc::make_mut(&mut self.shaped_text)
    }

    /// pyro: fast `BuildCache` hit copy. Shares `shaped_text` via `Arc::clone`, skips
    /// `styles` and `inline_boxes` (immediately overwritten by the caller), and clears
    /// line-breaking outputs without cloning empty vectors.
    pub(crate) fn clone_from_cached(&mut self, cached: &Self) {
        self.scale = cached.scale;
        self.quantize = cached.quantize;
        self.base_level = cached.base_level;
        if cached.paragraph_levels.is_empty() {
            self.paragraph_levels.clear();
        } else {
            self.paragraph_levels.clone_from(&cached.paragraph_levels);
        }
        self.first_line_root = cached.first_line_root;
        self.text_len = cached.text_len;
        self.style_metrics.clone_from(&cached.style_metrics);
        self.line_style_metrics.clear();
        self.text_fit = cached.text_fit;
        self.text_fit_scale = None;
        self.shaped_text = Arc::clone(&cached.shaped_text);
        self.runs.clone_from(&cached.runs);
        self.items.clone_from(&cached.items);
        self.lines.clear();
        self.line_items.clear();
        self.aligned_subtree_offsets.clear();
        self.line_starts.clear();
        self.adopted.clear();
        self.layout_max_advance = 0.0;
        self.width = 0.0;
        self.full_width = 0.0;
        self.height = 0.0;
        self.alignment = None;
        self.indent_amount = cached.indent_amount;
        self.first_line_limit = cached.first_line_limit;
        self.indent_options = cached.indent_options;
        self.tab_space = cached.tab_space;
        if cached.hang_classes.is_empty() {
            self.hang_classes.clear();
        } else {
            self.hang_classes.clone_from(&cached.hang_classes);
        }
        self.last_content_cluster = cached.last_content_cluster;
        self.tab_min_advance = cached.tab_min_advance;
        self.line_height_quirk = cached.line_height_quirk;
        self.central_baseline = cached.central_baseline;
        self.shown_hyphens.clear();
        if cached.replacements.is_empty() {
            self.replacements.clear();
        } else {
            self.replacements.clone_from(&cached.replacements);
        }
        if cached.broken_forms.is_empty() {
            self.broken_forms.clear();
        } else {
            self.broken_forms.clone_from(&cached.broken_forms);
        }
        self.active_forms.clear();
        self.edge_clusters.clear();
        if cached.autospace.is_empty() {
            self.autospace.clear();
        } else {
            self.autospace.clone_from(&cached.autospace);
        }
        self.in_run_oof_boxes.clear();
    }

    /// pyro: gives the clusters that lines' edges changed back what they were shaped with.
    pub(crate) fn restore_edge_clusters(&mut self) {
        if self.edge_clusters.is_empty() {
            return;
        }
        let shaped = Arc::make_mut(&mut self.shaped_text);
        for (cluster, x, advance) in self.edge_clusters.drain(..) {
            shaped.unshift_cluster(cluster, x, advance);
        }
    }

    /// pyro: changes a line's edge cluster (see [`Self::edge_clusters`]).
    pub(crate) fn shift_edge_cluster(&mut self, cluster: u32, dx: f32, d_advance: f32) {
        if let Some((x, advance)) = Arc::make_mut(&mut self.shaped_text).shift_cluster(cluster, dx, d_advance) {
            self.edge_clusters.push((cluster, x, advance));
        }
    }

    /// Push an inline box to the list of items
    pub(crate) fn push_inline_box(&mut self, index: usize, bidi_level: BidiLevel) {
        self.items.push(LayoutItem {
            kind: LayoutItemKind::InlineBox,
            index,
            bidi_level,
        });
    }
    /// Processes a shaped run into [`RunData`] and a [`LayoutItem`].
    ///
    /// `char_styles` are the style indices of the text's characters.
    #[expect(clippy::cast_possible_truncation, reason = "deferred")]
    pub(crate) fn process_shaped_run(
        &mut self,
        shaped_run_idx: usize,
        run_style: &ResolvedStyle<B>,
        spacing: Spacing,
        char_styles: &[u16],
    ) {
        let shaped_run = &self.shaped_text.runs()[shaped_run_idx];
        debug_assert!(
            !shaped_run.shaped_clusters_range.is_empty(),
            "Shaped runs returned by `parley_engine` must be non-empty"
        );
        let style_index =
            self.shaped_text.characters()[shaped_run.characters_range.start as usize].style_index;

        let line_height = self.styles[style_index as usize].line_height.resolve(
            shaped_run.font_size,
            &shaped_run.font_metrics,
            self.quantum(),
        );

        // The run's box metrics, if it's uniform across all the styles within the run. A run's box
        // can change mid-run if the line height changes.
        let run_box = {
            let chars = shaped_run.range.char_range.clone();
            let first_style = char_styles[chars.start];
            let line_height = self.styles[usize::from(first_style)].line_height;

            let uniform_line_height = char_styles[chars].iter().all(|&s| {
                s == first_style || self.styles[usize::from(s)].line_height == line_height
            });

            if uniform_line_height {
                run_box_metrics(
                    &self.styles[usize::from(first_style)],
                    shaped_run,
                    self.quantum(),
                )
            } else {
                None
            }
        };

        // An atom has mixed styles iff a style changes at one of its characters other than its
        // first.
        let has_mixed_style_atoms = {
            let chars = shaped_run.range.char_range.clone();
            let slice = self.shaped_text.run_slice(shaped_run_idx as u32);
            (chars.start + 1..chars.end).any(|char_idx| {
                char_styles[char_idx - 1] != char_styles[char_idx]
                    && slice
                        .atom_at_char(char_idx as u32)
                        .is_some_and(|atom| atom.char_range().start != char_idx as u32)
            })
        };

        let font = &self.shaped_text.fonts()[shaped_run.font_index];
        let run = RunData {
            font_attrs: fontique::Attributes {
                width: run_style.font_width,
                weight: run_style.font_weight,
                style: run_style.font_style,
            },
            synthesis: font.synthesis,
            line_height,
            spacing,
            run_box,
            has_mixed_style_atoms,
        };

        self.runs.push(run);
        self.items.push(LayoutItem {
            kind: LayoutItemKind::TextRun,
            index: self.runs.len() - 1,
            bidi_level: shaped_run.bidi_level,
        });
    }

    /// Calculates the min- and max-content widths of the layout.
    ///
    /// The max-content width is the widest line when breaking only at forced breaks. The
    /// min-content width is the widest line when breaking at every opportunity.
    ///
    /// This should mirror the line breaker in terms of layout decisions like hanging whitespace (if
    /// it doesn't, one of the calculations is buggy).
    ///
    /// Hanging whitespace is not considered when measuring the line's content for fit, but some
    /// whitespace hangs *conditionally*. See the module-level docs of [`crate::layout::whitespace`]
    /// for an explanation of how conditionally and unconditionally hanging whitespace are
    /// determined. For the content widths this means:
    ///
    /// - max-content width: if there's a conditionally-hanging suffix of whitespace, it fits, so
    ///   nothing hangs; without one, the unconditionally hanging whitespace hangs in full.
    /// - min-content width: any conditionally-hanging suffix hangs in full, so all hanging
    ///   whitespace hangs in full.
    pub(crate) fn calculate_content_widths(&self) -> ContentWidths {
        // pyro: the shaped clusters, not what the last break's line edges made of them.
        if !self.edge_clusters.is_empty() || !self.shown_hyphens.is_empty() {
            let mut data = self.clone();
            data.restore_edge_clusters();
            data.restore_shown_hyphens();
            return data.calculate_content_widths();
        }
        let mut measurer = ContentWidthsMeasurer::new(self.indent_amount, self.indent_options);
        measurer.tabs = self.tab_stops();
        measurer.measure(self)
    }

    /// Start measurements and new line breaks from the original shaped clusters.
    pub(crate) fn restore_shown_hyphens(&mut self) {
        if !self.shown_hyphens.is_empty() {
            let shaped = Arc::make_mut(&mut self.shaped_text);
            for (cluster, saved, _) in self.shown_hyphens.drain(..) {
                shaped.restore_cluster(cluster, saved);
            }
        }
        if !self.active_forms.is_empty() {
            let shaped = Arc::make_mut(&mut self.shaped_text);
            for (_, index, saved) in self.active_forms.drain(..).rev() {
                shaped.restore_cluster(self.broken_forms[index].clusters.start, saved);
            }
        }
    }

    /// pyro: the layout's tab stops, if tabs go to stops.
    #[inline(always)]
    pub(crate) fn tab_stops(&self) -> Option<TabStops> {
        (self.tab_space >= 0.0).then_some(TabStops {
            space: self.tab_space,
            min_advance: self.tab_min_advance,
        })
    }
}

/// pyro: tab stops from the start edge of the lines' container, one every `tab-size` of the
/// tab's style.
#[derive(Copy, Clone, Debug)]
pub(crate) struct TabStops {
    space: f32,
    min_advance: f32,
}

impl TabStops {
    /// The advance of a preserved tab of `style` that starts at `position` (Blink's
    /// `Font::TabWidth`): to the next stop, or to the one after it when that is closer than the
    /// least advance. A tab size of zero leaves the tab no advance.
    #[inline]
    pub(crate) fn advance<B: Brush>(self, style: &Style<B>, position: f32) -> f32 {
        let interval = match style.tab_size {
            crate::style::TabSize::Spaces(spaces) => spaces * self.space,
            crate::style::TabSize::Length(length) => length,
        };
        if !(interval > 0.0) || !interval.is_finite() {
            return 0.0;
        }
        let distance = interval - position.rem_euclid(interval);
        if distance < self.min_advance { distance + interval } else { distance }
    }

    /// Whether a cluster is a tab that goes to a stop: a tab whose white space is preserved
    /// (collapsed tabs are spaces before they get here).
    #[inline(always)]
    pub(crate) fn applies<B: Brush>(whitespace: Whitespace, style: &Style<B>) -> bool {
        whitespace == Whitespace::Tab
            && !matches!(
                style.white_space_collapse,
                WhiteSpaceCollapse::Collapse | WhiteSpaceCollapse::PreserveBreaks
            )
    }
}

struct ContentWidthsMeasurer {
    min_width: f32,
    max_width: f32,

    running_min_width: f32,
    running_max_width: f32,

    /// Whether anything has been placed on the current line yet. If not, a soft wrap opportunity
    /// doesn't end it, and if the layout ends there (e.g., directly after a forced break), the line
    /// box is not included in the layout.
    line_has_content: bool,
    /// pyro: whether the current hard line has any content (not cleared by `soft_break` or
    /// `SpanStart`, so `hard_break` at the end still flushes `running_max_width`).
    hard_line_has_content: bool,

    /// The running advance of whitespace that would hang if a line ended here. Can exceed
    /// `running_min_width` when the hanging whitespace started before the last break
    /// opportunity, in which case the line consists entirely of hanging whitespace.
    running_hanging_whitespace: f32,
    /// pyro: advance of trailing `hanging-punctuation` (`force-end` or `last`) at the current end.
    running_end_hang: f32,

    /// Whether that running whitespace hangs conditionally before a forced break (following CSS
    /// Text 4 § 4.3.2, that's the case for `WhiteSpaceCollapse::Preserve`). Conditionally hanging
    /// whitespace only hangs if it doesn't fit, which here means it counts towards the max-content
    /// width, but not the min-content width.
    hangs_conditionally: bool,

    text_wrap_mode: TextWrapMode,

    /// Indents for lines following a soft/hard wrap.
    soft_indent: f32,
    hard_indent: f32,

    /// pyro: the layout's tab stops.
    tabs: Option<TabStops>,

    /// pyro: the indent the current line started with: only its content (not a negative indent)
    /// keeps a soft wrap opportunity from being taken while its running width is negative.
    line_indent: f32,

    /// pyro: the last item measured is a span's start edge ([`InlineBoxKind::SpanStart`]): the
    /// soft wrap opportunity before the content that follows was taken before the edge.
    after_span_start: bool,

    /// pyro: the last atom measured has `overflow-wrap: anywhere`: there is an opportunity after
    /// it (the characters on either side of an opportunity give it, as in Blink).
    after_anywhere: bool,

    /// pyro: last content item on the line for letter-spacing: `(style_index, trailing_letter, is_inflow, hangs, cursive)`.
    last_letter: Option<(u16, f32, bool, bool, bool)>,
    /// pyro: trailing letter-spacing of the current min-content fragment (cleared on `soft_break`).
    min_last_letter: Option<(f32, bool)>,
    /// pyro: `text-autospace` after the last cluster of the current min-content fragment.
    min_last_autospace: f32,
}

#[inline]
fn trailing_autospace_in(autospace: &[(u32, f32)], cluster: u32) -> f32 {
    if autospace.is_empty() {
        return 0.0;
    }
    autospace
        .binary_search_by_key(&cluster, |&(index, _)| index)
        .map_or(0.0, |found| autospace[found].1)
}

/// pyro: whether a line may wrap before the content that `items` starts with: text with a soft
/// wrap opportunity before its first cluster, or an in-flow box. Span start edges and out-of-flow
/// boxes before that content are passed over.
fn wraps_before<B: Brush>(layout_data: &LayoutData<B>, items: &[LayoutItem]) -> bool {
    for item in items {
        match item.kind {
            LayoutItemKind::TextRun => {
                return layout_data
                    .shaped_text
                    .run_slice(item.index as u32)
                    .shaped_clusters()
                    .first()
                    .is_some_and(|cluster| cluster.is_soft_wrap_opportunity_before());
            }
            LayoutItemKind::InlineBox => {
                match layout_data.inline_boxes[item.index].inline_box.kind {
                    InlineBoxKind::InFlow => return true,
                    InlineBoxKind::SpanEnd => return false,
                    _ => {}
                }
            }
        }
    }
    false
}

impl ContentWidthsMeasurer {
    #[inline(always)]
    fn new(indent_amount: f32, indent_options: IndentOptions) -> Self {
        let first_line_indent = indent_options.indent_for_first_line(indent_amount);
        Self {
            min_width: 0.,
            max_width: 0.,
            running_min_width: first_line_indent,
            running_max_width: first_line_indent,
            running_hanging_whitespace: 0.,
            running_end_hang: 0.,
            hangs_conditionally: false,
            text_wrap_mode: TextWrapMode::Wrap,
            soft_indent: indent_options.indent_following_soft_wrap_break(indent_amount),
            hard_indent: indent_options.indent_following_forced_line_break(indent_amount),
            tabs: None,
            line_indent: first_line_indent,
            line_has_content: false,
            hard_line_has_content: false,
            after_span_start: false,
            after_anywhere: false,
            last_letter: None,
            min_last_letter: None,
            min_last_autospace: 0.0,
        }
    }

    #[inline(always)]
    fn push_letter_boundary<B: Brush>(
        &mut self,
        styles: &[Style<B>],
        style_index: u16,
        is_inflow: bool,
        same_run: bool,
        cursive: bool,
    ) {
        if let Some((prev_style, prev_letter, prev_inflow, _, prev_cursive)) = self.last_letter {
            if !same_run || is_inflow || prev_inflow {
                let target = if (is_inflow && prev_inflow) || prev_cursive {
                    0.0
                } else {
                    let lca = crate::layout::spacing::lca_style(styles, prev_style, style_index);
                    styles[usize::from(lca)].letter_spacing
                };
                let delta = target - prev_letter;
                if delta != 0.0 {
                    if self.min_last_letter.is_some() {
                        self.running_min_width += delta;
                    }
                    self.running_max_width += delta;
                }
            }
        }
    }

    /// Ends the current min-content fragment at a soft wrap opportunity.
    ///
    /// Under a min-content constraint, every soft wrap opportunity is taken, unless the line has no
    /// content yet or its running width is still negative (due to a negative indent or inline box).
    /// The next fragment then starts a line after a soft wrap break, which will be indented iff the
    /// indent is "hanging" (see [`IndentOptions::hanging`]).
    #[inline(always)]
    fn soft_break(&mut self, line_has_content: bool) {
        if !line_has_content || self.running_min_width - self.line_indent.min(0.0) < 0.0 {
            return;
        }
        let trim = match self.min_last_letter.take() {
            Some((letter, false)) => letter,
            _ => 0.0,
        };
        let autospace = core::mem::take(&mut self.min_last_autospace);
        self.min_width = self
            .min_width
            .max(self.running_min_width - self.running_hanging_whitespace - trim - autospace);
        self.running_min_width = self.soft_indent;
        self.line_indent = self.soft_indent;
    }

    /// Ends the current line at a forced break.
    ///
    /// Note that a line that ends in a forced break is laid out even if it holds nothing else
    /// ([CSS 2.2 § 9.4.2][css-inline-formatting]).
    ///
    /// [css-inline-formatting]: https://www.w3.org/TR/CSS22/visuren.html#inline-formatting
    #[inline(always)]
    fn hard_break(&mut self) {
        let min_trim = match self.min_last_letter.take() {
            Some((letter, false)) => letter,
            _ => 0.0,
        };
        let autospace = core::mem::take(&mut self.min_last_autospace);
        let max_trim = match self.last_letter.take() {
            Some((_, letter, _, hangs, _)) if !hangs || self.hangs_conditionally => letter,
            _ => 0.0,
        };
        self.min_width = self
            .min_width
            .max(self.running_min_width - self.running_hanging_whitespace - self.running_end_hang - min_trim - autospace);
        if !self.hangs_conditionally {
            self.running_max_width -= self.running_hanging_whitespace;
        }
        self.running_max_width -= self.running_end_hang;
        self.max_width = self.max_width.max(self.running_max_width - max_trim);
        self.running_hanging_whitespace = 0.0;
        self.running_end_hang = 0.0;
        self.line_has_content = false;
        self.hard_line_has_content = false;
        self.running_min_width = self.hard_indent;
        self.running_max_width = self.hard_indent;
        self.line_indent = self.hard_indent;
    }

    #[inline(always)]
    fn measure<B: Brush>(mut self, layout_data: &LayoutData<B>) -> ContentWidths {
        let mut items = layout_data.items.iter();
        while let Some(item) = items.next() {
            match item.kind {
                LayoutItemKind::TextRun => {
                    let slice = layout_data.shaped_text.run_slice(item.index as u32);
                    let run_spacing = layout_data.runs[item.index].spacing;
                    // Trailing whitespace can only hang if it ends up at the line's end edge after
                    // bidi reordering. We don't currently apply UAX #9 L1 (resetting trailing
                    // whitespace to paragraph level), so only logically-last items that match the
                    // paragraph level are guaranteed to be at that edge.
                    let can_hang = item.bidi_level == layout_data.level_at(slice.characters().first().map_or(0, |c| c.text_byte_range().start));
                    let is_rtl = item.bidi_level.is_rtl();

                    if run_spacing.is_zero() {
                        self.measure_text_run::<B, false>(
                            &layout_data.styles,
                            slice,
                            run_spacing,
                            can_hang,
                            is_rtl,
                            &layout_data.hang_classes,
                            layout_data.last_content_cluster,
                            layout_data.shaped_text.runs()[item.index].shaped_clusters_range.start,
                            &layout_data.autospace,
                        );
                    } else {
                        self.measure_text_run::<B, true>(
                            &layout_data.styles,
                            slice,
                            run_spacing,
                            can_hang,
                            is_rtl,
                            &layout_data.hang_classes,
                            layout_data.last_content_cluster,
                            layout_data.shaped_text.runs()[item.index].shaped_clusters_range.start,
                            &layout_data.autospace,
                        );
                    }
                }
                LayoutItemKind::InlineBox => {
                    let inline_box = &layout_data.inline_boxes[item.index].inline_box;
                    // pyro: a span's edge takes its width; white space before it does not hang.
                    // The edges take wrap opportunities as the line breaker does.
                    if inline_box.kind.is_span_edge() {
                        if inline_box.kind == InlineBoxKind::SpanStart {
                            if !self.after_span_start
                                && self.text_wrap_mode == TextWrapMode::Wrap
                                && wraps_before(layout_data, items.as_slice())
                                && self.line_has_content
                                && self.running_min_width - self.line_indent.min(0.0) >= 0.0
                            {
                                self.soft_break(true);
                                self.line_has_content = false;
                            }
                            self.after_span_start = true;
                            self.running_hanging_whitespace = 0.0;
        self.running_end_hang = 0.0;
                        } else {
                            // pyro: white space before an end edge still hangs at the line's end: the
                            // line breaker puts the edge before it (`reorder_span_ends_before_trailing_space`).
                            self.after_span_start = false;
                            if inline_box.id == u64::MAX {
                                if let Some((_, letter, _, hangs, _)) = self.last_letter.take() {
                                    if !hangs || self.hangs_conditionally {
                                        self.running_max_width -= letter;
                                    }
                                }
                                if let Some((letter, false)) = self.min_last_letter.take() {
                                    self.running_min_width -= letter;
                                }
                            }
                        }
                        self.running_min_width += inline_box.width;
                        self.running_max_width += inline_box.width;
                        if inline_box.width != 0.0 {
                            self.hard_line_has_content = true;
                            self.running_end_hang = 0.0;
                        }
                    }
                    if inline_box.kind == InlineBoxKind::InFlow {
                        let next = items.as_slice().iter().find(|next| {
                            next.kind == LayoutItemKind::TextRun
                                || layout_data.inline_boxes[next.index].inline_box.kind
                                    == InlineBoxKind::InFlow
                        });
                        // A forced break right after a box suppresses the box's soft wrap
                        // opportunity.
                        let followed_by_inline_content = match next {
                            Some(next) if next.kind == LayoutItemKind::TextRun => {
                                let slice = layout_data.shaped_text.run_slice(next.index as u32);
                                slice.shaped_clusters()[0].whitespace() != Whitespace::Newline
                            }
                            Some(_) => true,
                            None => false,
                        };
                        self.measure_inline_box(
                            &layout_data.styles,
                            inline_box,
                            u16::try_from(layout_data.inline_boxes[item.index].parent_style_index).unwrap_or(0),
                            followed_by_inline_content,
                        );
                    }
                }
            }
        }

        // The end of a layout is considered to be a forced line break as per CSS Text 4 § 5, so
        // whitespace can hang conditionally.
        if self.line_has_content || self.hard_line_has_content {
            self.hard_break();
        }

        // Negative-width inline boxes (e.g. negative margins) can make the max-content width
        // smaller than the min-content width. CSS Sizing 3 § 2.1 requires the max-content size to
        // be floored by the min-content size.
        self.max_width = self.max_width.max(self.min_width);

        ContentWidths {
            min: self.min_width,
            max: self.max_width,
        }
    }

    /// Measures a text run.
    ///
    /// The run is scanned one shaped cluster at a time. break opportunities are only considered at
    /// grapheme starts, and the hanging-whitespace accumulator is updated per cluster (a cluster
    /// that doesn't hang resets it, one that does extends it), which is equivalent to the per-atom
    /// "hangs entirely / hangs partially from the logical end" rule of
    /// [`atom_hanging_advance`](crate::layout::whitespace::atom_hanging_advance).
    ///
    /// With `SPACED`, each atom's spacing gap is added to the cluster on its visual end, i.e., its
    /// logically last cluster for LTR and its logically first cluster for RTL. The gap then hangs
    /// with that cluster, as in `atom_hanging_advance`. Without `SPACED`, `spacing` is ignored.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn measure_text_run<B: Brush, const SPACED: bool>(
        &mut self,
        styles: &[Style<B>],
        slice: ShapedSlice<'_>,
        spacing: Spacing,
        can_hang: bool,
        is_rtl: bool,
        hang_classes: &[u8],
        last_content_cluster: u32,
        run_cluster_start: u32,
        autospace: &[(u32, f32)],
    ) {
        let clusters = slice.shaped_clusters();
        // The cluster index at which nothing has been placed on the current line yet, if any.
        let mut empty_at = if self.line_has_content { usize::MAX } else { 0 };

        // The spacing gap of the current atom.
        let mut gap = 0.;
        let mut atom_letter = 0.;
        let mut atom_zero_width = false;
        let mut atom_cursive = false;
        let mut skip_atom = false;
        let mut first_atom_in_run = true;
        for (i, cluster) in clusters.iter().enumerate() {
            let whitespace = cluster.whitespace();
            let style = &styles[cluster.style_index as usize];
            let is_atom_start = i == 0 || cluster.is_grapheme_start();
            if is_atom_start {
                skip_atom = false;
                let prev_text_wrap_mode = self.text_wrap_mode;
                self.text_wrap_mode = style.text_wrap_mode;
                // pyro: the opportunity before text after a span's start edge was taken before
                // the edge.
                let after_span_start = core::mem::take(&mut self.after_span_start);
                let after_anywhere =
                    core::mem::replace(&mut self.after_anywhere, style.overflow_wrap == OverflowWrap::Anywhere);
                if prev_text_wrap_mode == TextWrapMode::Wrap
                    && !after_span_start
                    && (cluster.is_soft_wrap_opportunity_before()
                        || after_anywhere
                        || style.overflow_wrap == OverflowWrap::Anywhere)
                {
                    self.soft_break(i != empty_at);
                }
                // `Whitespace::Newline` are forced breaks. Note newlines have no advance.
                if whitespace == Whitespace::Newline {
                    // Newlines hang, so whitespace before them keeps hanging.
                    self.hard_break();
                    empty_at = i + 1;
                    skip_atom = true;
                    continue;
                }
                let zero_width = whitespace == Whitespace::None
                    && clusters[i..]
                        .iter()
                        .enumerate()
                        .take_while(|&(j, next)| j == 0 || !next.is_grapheme_start())
                        .all(|(_, next)| next.advance == 0.);
                atom_zero_width = zero_width;
                atom_cursive = !zero_width
                    && whitespace == Whitespace::None
                    && spacing.letter == 0.0
                    && style.letter_spacing != 0.0;
                if SPACED {
                    // pyro: as `EffectiveSpacing::gaps`, no gap after a zero-width atom that is no
                    // white space.
                    gap = if zero_width { 0. } else { spacing.gaps(whitespace).after };
                    atom_letter = if zero_width || matches!(whitespace, Whitespace::Newline | Whitespace::Tab) {
                        0.
                    } else {
                        spacing.letter
                    };
                } else {
                    atom_letter = 0.;
                }
                if !zero_width {
                    self.push_letter_boundary(styles, cluster.style_index, false, !first_atom_in_run, atom_cursive);
                    first_atom_in_run = false;
                }
            } else if skip_atom {
                // The next line starts after the whole newline atom.
                empty_at = i + 1;
                continue;
            }

            let mut advance = cluster.advance;
            // pyro: a preserved tab reaches its stop from where its line would have it: the
            // widest line for the max-content width, the line since the last break for the other.
            let mut min_advance = None;
            if let Some(tabs) = self.tabs
                && TabStops::applies(whitespace, style)
            {
                advance = tabs.advance(style, self.running_max_width);
                min_advance = Some(tabs.advance(style, self.running_min_width));
            }
            if SPACED {
                let owns_gap = if is_rtl {
                    is_atom_start
                } else {
                    clusters
                        .get(i + 1)
                        .is_none_or(|next| next.is_grapheme_start())
                };
                if owns_gap {
                    advance += gap;
                    min_advance = min_advance.map(|min| min + gap);
                }
            }
            self.running_min_width += min_advance.unwrap_or(advance);
            self.running_max_width += advance;

            // A cluster hangs if all of its characters hang. Its first character is checked via the
            // cached flags so the common case never touches `characters`.
            let hangs = can_hang
                && whitespace_hangs(whitespace, style)
                && (cluster.char_len() == 1
                    || slice
                        .characters_in(cluster.chars_range())
                        .iter()
                        .all(|character| {
                            whitespace_hangs(
                                character.whitespace,
                                &styles[character.style_index as usize],
                            )
                        }));
            if hangs {
                self.running_hanging_whitespace += advance;
                self.hangs_conditionally =
                    style.white_space_collapse == WhiteSpaceCollapse::Preserve;
            } else {
                self.running_hanging_whitespace = 0.0;
        self.running_end_hang = 0.0;
                if whitespace == Whitespace::None && advance > 0.0 {
                    self.running_end_hang = 0.0;
                    if !hang_classes.is_empty()
                        && is_atom_start
                        && clusters.get(i + 1).is_none_or(|next| next.is_grapheme_start())
                    {
                        if let Some(character) = slice.characters_in(cluster.chars_range()).first() {
                            let bits = styles[usize::from(character.style_index)].hanging_punctuation;
                            let class = hang_classes.get(cluster.chars_range().start as usize).copied().unwrap_or(0);
                            let force_end = class & 4 != 0 && bits & 2 != 0;
                            let last = class & 2 != 0
                                && bits & 8 != 0
                                && run_cluster_start + i as u32 >= last_content_cluster;
                            if force_end || last {
                                self.running_end_hang = advance;
                            }
                        }
                    }
                }
            }
            if !atom_zero_width && clusters.get(i + 1).is_none_or(|next| next.is_grapheme_start()) {
                self.last_letter = Some((cluster.style_index, atom_letter, false, hangs, atom_cursive));
                self.min_last_letter = Some((atom_letter, hangs));
                self.min_last_autospace = trailing_autospace_in(autospace, run_cluster_start + i as u32);
            }
        }
        // pyro: zero-advance clusters at the start of a line (an empty text item before an atomic
        // inline) place nothing on it: the wrap opportunity before a box after them and the
        // text indent is not taken (WPT `css/CSS2/text/text-indent-intrinsic-001`).
        self.line_has_content = empty_at != clusters.len()
            && (empty_at == usize::MAX || clusters[empty_at..].iter().any(|cluster| cluster.advance != 0.));
        self.hard_line_has_content |= self.line_has_content;
    }

    fn measure_inline_box<B: Brush>(
        &mut self,
        styles: &[Style<B>],
        inline_box: &InlineBox,
        style_index: u16,
        followed_by_inline_content: bool,
    ) {
        // Inline boxes have soft wrap opportunities on both sides.
        let wraps = self.text_wrap_mode == TextWrapMode::Wrap;
        // pyro: the one before a box after a span's start edge was taken before the edge.
        let after_span_start = core::mem::take(&mut self.after_span_start);
        if wraps && !after_span_start {
            self.soft_break(self.line_has_content);
        }
        self.push_letter_boundary(styles, style_index, true, false, false);
        // Inline boxes don't hang.
        self.running_hanging_whitespace = 0.0;
        self.running_end_hang = 0.0;
        self.running_min_width += inline_box.width;
        self.running_max_width += inline_box.width;
        self.last_letter = Some((style_index, 0.0, true, false, false));
        self.min_last_letter = Some((0.0, false));
        self.min_last_autospace = 0.0;
        self.line_has_content = true;
        self.hard_line_has_content = true;
        if wraps && followed_by_inline_content {
            self.soft_break(true);
            // Nothing has been placed on the new line yet.
            self.line_has_content = false;
        }
    }
}
