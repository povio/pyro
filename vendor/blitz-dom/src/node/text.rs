use blitz_traits::{
    events::{BlitzImeEvent, BlitzKeyEvent},
    node_id::NodeId,
    shell::ShellProvider,
};
use keyboard_types::{Key, Modifiers, NamedKey};
use parley::{FontContext, LayoutContext};

use crate::util::ACTION_MOD;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
/// Parley Brush type for Blitz which contains the Blitz node id
pub struct TextBrush {
    /// The node id for the span
    pub id: NodeId,
}

impl TextBrush {
    pub(crate) fn from_id(id: NodeId) -> Self {
        Self { id }
    }
}

/// pyro: see [`TextLayout::clamp`].
#[derive(Clone)]
pub struct LineClamp {
    pub lines: u32,
    /// "…" shaped in the root's style.
    pub ellipsis: Box<parley::layout::Layout<TextBrush>>,
    /// pyro: "-" and the ellipsis, for a clamp line that ends at a soft hyphen (shown before the
    /// ellipsis: WPT css-overflow `line-clamp/block-ellipsis-028`); empty with no ellipsis.
    pub hyphenated_ellipsis: Box<parley::layout::Layout<TextBrush>>,
    /// pyro: the clamp line keeps root text alone beside its ellipsis (or nothing): it is laid
    /// out again as a line of the ellipsis's height, the ellipsis at its top (Chromium; WPT
    /// css-overflow `line-clamp/block-ellipsis-036`).
    pub relaid: bool,
    /// pyro: the standard `line-clamp` (not `-webkit-line-clamp`): the ellipsis goes after the
    /// last soft wrap opportunity of the line that leaves room for it (CSS Overflow 4
    /// `block-ellipsis`), not after the last atom that fits.
    pub at_soft_wraps: bool,
}

#[derive(Clone, Default)]
pub struct TextLayout {
    pub text: String,
    pub layout: parley::layout::Layout<TextBrush>,
    /// Block-axis offset (in CSS px) of the line boxes from the top of the container's content
    /// box, as applied by `align-content`.
    pub block_offset: f32,
    /// pyro: block-end trim (in layout px) subtracted from the last formatted line by
    /// `text-box-trim` (`layout::text_box`).
    pub block_end_trim: f32,
    /// pyro: per-line block-axis shifts (layout px) already applied by multicol fragmentation.
    pub applied_line_shifts: Vec<f32>,
    /// The out-of-flow positions for which some inline span with an inline box below it is a
    /// containing block (as `SPAN_*_CB` flags). The inline root claims those boxes in its place.
    /// Set by each `RunMode::PerformLayout` run of inline layout.
    pub span_cb_flags: stylo_taffy::StyleFlags,
    /// Each text node laid out here and the byte range of `text` it produced
    /// (after white-space collapsing; trailing collapsible white space
    /// belongs to the next node, or is dropped).
    pub text_nodes: Vec<(NodeId, std::ops::Range<usize>)>,
    /// The inputs of the last line breaking that involved no floats (its
    /// width, text indent and inline box sizes, hashed): breaking with the
    /// same inputs again gives the same lines, so it is skipped. `None` when
    /// the layout was built again since.
    pub last_break: Option<u64>,
    /// pyro: when the last float-free break produced no wrapped lines (every
    /// line ended with `BreakReason::None` or `Explicit`, with no balance,
    /// `text-fit`, `::first-line` layout or initial letter), stores
    /// `(content_key_without_max_advance, required_max_advance)` so a width
    /// change that still satisfies `max_advance >= required_max_advance` skips
    /// Parley line breaking and only updates `inline_max_coord`.
    pub last_break_nowrap: Option<(u64, f32)>,
    /// pyro: where the root's last final layout (`RunMode::PerformLayout`) left its lines;
    /// `None` until one ran since the last build. A measuring run that leaves them elsewhere
    /// makes that layout run again: see `LayoutPassState::mark_final_layout_stale`.
    pub final_lines: Option<LaidOutLines>,
    /// Offset (in physical CSS px) of the unrounded content box origin from the rounded one in
    /// `final_layout`. Paint draws text from the unrounded origin so that it keeps its sub-pixel
    /// position while box edges stay snapped. Set by the `writing-mode` layout pass; zero otherwise.
    pub content_box_subpixel_offset: taffy::Point<f32>,
    /// pyro: the min-content and max-content widths of the shaped text, part of the
    /// build (`build_inline_layout_into`) when no in-flow inline box takes part in them (each
    /// layout sizes those). With no text indent they are the layout's content widths
    /// (`Layout::calculate_content_widths`, which walks every cluster): every width the text is
    /// measured or laid out at reads them instead.
    pub text_content_widths: Option<parley::layout::ContentWidths>,
    /// pyro: how far (device px) the content areas of the glyph runs
    /// reach outside their line boxes (see `BaseDocument::resolve_transforms`),
    /// measured by the first transform pass after the lines were last broken
    /// (or justified); `None` until then (breaking resets it).
    pub hit_reach: Option<f64>,
    /// pyro: the last alignment justified some lines.
    pub justified: bool,
    /// pyro: "…" shaped in the inline root's style, when the root clips its overflow and has
    /// `text-overflow: ellipsis` at the end of its lines: paint ends each line that overflows
    /// the content box with it.
    pub ellipsis: Option<Box<parley::layout::Layout<TextBrush>>>,
    /// pyro: the text of `ellipsis` ("…", or the string of `text-overflow: "<string>"`).
    pub ellipsis_text: String,
    /// pyro: where the line boxes start below the top of the root's border box (CSS px), and how
    /// many of them count as lines (none of a root without inline content; not the empty line
    /// after a final forced break). Set by each layout, for `layout::line_clamp`.
    pub line_box_top: f32,
    pub counted_lines: u32,
    /// pyro: a line clamp ends in this root (`layout::line_clamp`): paint draws its first
    /// `lines` lines and ends the last of them with the ellipsis. Reset by each layout of the
    /// root; set by the layout of the box that clamps.
    pub clamp: Option<LineClamp>,
    /// pyro: text drawn over or under stretches of this text (ruby annotations, emphasis marks).
    /// Empty for almost every inline root.
    pub annotations: Vec<TextAnnotation>,
    /// pyro: the first letter of the root's first line, styled by an element's
    /// `::first-letter` (`layout::first_letter`), set before each build.
    pub first_letter: Option<FirstLetterSplit>,
    /// pyro: the node holding the `::first-line` style of the root's first line
    /// (`layout::first_line`), set before each build: paint draws the line with it.
    pub first_line: Option<NodeId>,
    /// pyro: where the first line's text ended at the last layout (byte offset), for the
    /// `::first-line` styles that change layout (`first_line_layout`): the build gives the text
    /// before it those styles (all the text when `None`), and a layout whose first line ends
    /// elsewhere builds the text again (`layout::inline`).
    pub first_line_end: Option<usize>,
    /// pyro: the last build gave the first line `::first-line` styles that change layout (font
    /// size, line height, font family, weight or style, letter or word spacing).
    pub first_line_layout: bool,
    /// pyro: the styles of the root's inline elements on its first line (reparented onto the
    /// `::first-line` box, `BaseDocument::first_line_style`), when `::first-line` changes layout:
    /// their edges (`em` borders, padding, margins) take them there. Set before each build.
    pub first_line_styles: Vec<(NodeId, style::servo_arc::Arc<style::properties::ComputedValues>)>,
    /// pyro: when the root is an anonymous block holding a piece of inline boxes split around
    /// block-level content (`NodeFlags::IS_SPLIT_INLINE`), those boxes, innermost first, each
    /// with whether this piece holds its start and its end: only there do its fragments have
    /// their start and end sides. Set by each build.
    pub split_pieces: Vec<(NodeId, bool, bool)>,
    /// pyro: the build put the bidi formatting characters of inline boxes' `unicode-bidi`, or
    /// the struts of empty inline boxes (U+2061), in `text`: they are no content (see
    /// [`Self::has_no_text`]).
    pub bidi_controls: bool,
    /// pyro: some inline box (not atomic) laid out here is relatively positioned (or sticky):
    /// what it holds is painted moved (`BaseDocument::inline_span_relative_offset`). Set by each
    /// build.
    pub relative_spans: bool,
    /// pyro: some inline box's margin or padding at an edge is a percentage: each layout gives
    /// those edges their width (`span_edge_widths_in`).
    pub percent_span_edges: bool,
    /// pyro: some inline box has a border or padding over or under it: its box reaches out of
    /// its line, over what comes before or after the root (`NodeFlags::FLOW_CONTENT_OVERFLOWS`).
    pub span_block_edges: bool,
    /// pyro: the `<br>`s with `clear`, each with the offset in `text` of its newline: the line
    /// after it starts below the floats it clears (CSS 2.1 § 9.5.2). Set by each build.
    pub br_clears: Vec<(usize, NodeId)>,
    /// pyro: every `<br>` of the root, each with the offset in `text` of its newline: CSSOM View
    /// reports a `<br>`'s rect where its line ends (`Geometry::root_inline_items`). Set by each build.
    pub br_offsets: Vec<(usize, NodeId)>,
}

/// pyro: where an inline layout run left the lines of its root (see [`TextLayout::final_lines`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LaidOutLines {
    /// The run's [`TextLayout::last_break`]: the same inputs broke the same lines.
    pub last_break: Option<u64>,
    /// The bits of the run's [`TextLayout::block_offset`] and [`TextLayout::line_box_top`].
    pub block_offset: u32,
    pub line_box_top: u32,
    /// [`TextLayout::inline_box_sizes`] after the run.
    pub inline_box_sizes: u64,
    /// [`TextLayout::line_geometry`] of its lines, taken when a measuring run is about to break
    /// them again (`None` until then: most lines are never broken again before the next final
    /// layout).
    pub geometry: Option<u64>,
}

/// pyro: Fx hashing (rustc-hash's `FxHasher`) of a few words: cheap enough to run on each layout.
#[derive(Default)]
struct FxMix(u64);

impl FxMix {
    fn add(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
}

/// pyro: where an inline layout's first letter is: the bytes of a text node's content that an
/// element's `::first-letter` styles, with the node that holds that style (the brush of the
/// span the build wraps them in).
#[derive(Clone, Debug, PartialEq)]
pub struct FirstLetterSplit {
    pub text: NodeId,
    pub range: std::ops::Range<usize>,
    /// pyro: leading punctuation-only text nodes before `text` that belong to the same `::first-letter`.
    pub prefix: Vec<(NodeId, std::ops::Range<usize>)>,
    pub style_node: NodeId,
    /// pyro: the `::first-letter` has an `initial-letter` (CSS Inline 3 § 7): the style node is
    /// the initial letter box, a float-like box of the letter (its child text), laid out by the
    /// first line it starts (`layout::first_letter::InitialLetter`). The root's text leaves the
    /// letter out.
    pub initial: Option<InitialLetter>,
    /// pyro: a floated `::first-letter` (a drop cap): the style node is a floated block box of
    /// the letter, as an initial letter's, placed as any float of the first line.
    pub floated: bool,
}

impl FirstLetterSplit {
    pub fn range_for(&self, node_id: NodeId) -> Option<std::ops::Range<usize>> {
        if self.text == node_id {
            Some(self.range.clone())
        } else {
            self.prefix.iter().find(|(id, _)| *id == node_id).map(|(_, r)| r.clone())
        }
    }
}

/// pyro: what the first line needs to place an initial letter box (Blink's legacy initial
/// letter positioning, `ComputeInitialLetterBoxBlockOffset`), in CSS px.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InitialLetter {
    /// The `initial-letter` size (the lines its cap height spans).
    pub size: f32,
    /// The lines it sinks: the given integer, 1 for `raise`, the size rounded up otherwise.
    pub sink: i32,
    /// The paragraph's line height.
    pub line_height: f32,
    /// The descent of the paragraph's first available font with the half-leading under it.
    pub descent: f32,
    /// The lines are vertical and the glyphs not sideways (`vertical-rl` or `vertical-lr`, not
    /// `text-orientation: sideways`): the box is centred on the lines it spans.
    pub centered: bool,
}

/// pyro: text drawn over (or under) a stretch of an inline root's text, as a ruby annotation is
/// drawn over its base: its own layout of one line, whose content area (ascent to descent) is
/// drawn against the base's content area, centred over the base. A ruby annotation (`<rt>`) and the
/// emphasis marks of `text-emphasis` (which CSS draws "exactly as if each character was assigned
/// the mark as its ruby annotation text") are both drawn this way, by blitz-paint's
/// `draw_text_annotations`. The annotation does not take part in the root's lines: it adds no
/// width to its base nor height to its line.
#[derive(Clone)]
pub struct TextAnnotation {
    /// The `<rt>` element, or the element whose own text the marks emphasize.
    pub node_id: NodeId,
    pub kind: TextAnnotationKind,
    /// Under the base (the line-under side: `ruby-position: under`, `text-emphasis-position:
    /// under`, or `left` in a vertical writing mode), not over it.
    pub under: bool,
    /// The annotation's text on one line: the `<rt>`'s content in its style, or one emphasis mark
    /// in the element's font at half its size.
    pub layout: Box<parley::layout::Layout<TextBrush>>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TextAnnotationKind {
    /// A ruby annotation of the root's text in `base` (a byte range of [`TextLayout::text`]).
    Ruby { base: std::ops::Range<usize> },
    /// `text-emphasis`: the layout (one mark) is drawn over each character of the element's own
    /// glyph runs that takes a mark ([`can_take_emphasis_mark`]).
    Emphasis,
}

/// pyro: whether `text-emphasis` draws a mark over a character (CSS Text Decoration 3, 3.1):
/// not over word separators, white space (Unicode `Z*`), control and format characters and
/// unassigned code points (`Cc`, `Cf`, `Cn`), nor punctuation (`P*`).
pub fn can_take_emphasis_mark(c: char) -> bool {
    use icu_properties::props::{GeneralCategory, GeneralCategoryGroup};
    use icu_properties::CodePointMapData;
    if matches!(c, '\u{1361}' | '\u{10100}' | '\u{10101}' | '\u{1039F}' | '\u{1091F}') {
        return false;
    }
    // pyro: CSS Text Decor 3 § 3.1: these punctuation characters (and their NFKD equivalents)
    // do take emphasis marks (WPT css-text-decor `text-emphasis-punctuation-3`).
    if matches!(
        c,
        '#' | '%' | '&' | '@' | '\u{00A7}' | '\u{00B6}'
            | '\u{0609}' | '\u{060A}' | '\u{066A}'
            | '\u{2030}' | '\u{2031}' | '\u{204A}' | '\u{204B}' | '\u{2053}' | '\u{303D}'
            | '\u{FE5F}' | '\u{FE60}' | '\u{FE6A}' | '\u{FE6B}'
            | '\u{FF03}' | '\u{FF05}' | '\u{FF06}' | '\u{FF20}'
    ) {
        return true;
    }
    let category = CodePointMapData::<GeneralCategory>::new().get(c);
    !(GeneralCategoryGroup::Separator.contains(category)
        || GeneralCategoryGroup::Punctuation.contains(category)
        || matches!(
            category,
            GeneralCategory::Control | GeneralCategory::Format | GeneralCategory::Unassigned
        ))
}

impl TextLayout {
    pub fn new() -> Self {
        Default::default()
    }

    /// pyro: whether the text is empty, the bidi formatting characters of `unicode-bidi` aside.
    pub fn has_no_text(&self) -> bool {
        self.text.is_empty()
            || (self.bidi_controls
                && self.text.chars().all(|c| matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{2061}')))
    }

    /// pyro: a hash of what paint and the inline boxes' places read of the lines: each line's
    /// text, alignment offset, start, advance and block extent. A line's end (its available width)
    /// only counts where it places something: in right-to-left text and justified lines. Breaking
    /// start-aligned text again at another width that keeps the same lines leaves the same hash.
    pub fn line_geometry(&self) -> u64 {
        let mut hash = FxMix::default();
        let line_end_counts = self.justified || self.layout.is_rtl();
        for line in self.layout.lines() {
            let range = line.text_range();
            hash.add(range.start as u64);
            hash.add(range.end as u64);
            let metrics = line.metrics();
            for value in [
                metrics.offset,
                metrics.inline_min_coord,
                metrics.advance,
                metrics.baseline,
                metrics.line_height,
                metrics.block_min_coord,
                metrics.block_max_coord,
            ] {
                hash.add(u64::from(value.to_bits()));
            }
            if line_end_counts {
                hash.add(u64::from(metrics.inline_max_coord.to_bits()));
            }
        }
        hash.0
    }

    /// pyro: a hash of the sizes and baselines of the inline boxes (atomic inlines and span
    /// edges) the lines are broken with; 0 without any.
    pub fn inline_box_sizes(&self) -> u64 {
        let mut hash = FxMix::default();
        for inline_box in self.layout.inline_boxes() {
            hash.add(inline_box.id);
            hash.add(u64::from(inline_box.width.to_bits()) << 32 | u64::from(inline_box.height.to_bits()));
            hash.add(inline_box.baseline.map_or(u64::MAX, |baseline| u64::from(baseline.to_bits())));
        }
        hash.0
    }

    /// The layout's content widths with a text indent of `indent` set on it.
    pub fn content_widths(&self, indent: f32) -> parley::layout::ContentWidths {
        match self.text_content_widths {
            Some(widths) if indent == 0.0 => {
                // What the layout computes must be what the build kept.
                #[cfg(debug_assertions)]
                {
                    let same = |a: f32, b: f32| a == b || (a.is_nan() && b.is_nan());
                    let now = self.layout.calculate_content_widths();
                    debug_assert!(
                        same(widths.min, now.min) && same(widths.max, now.max),
                        "content widths kept with the shaped text ({widths:?}) differ from the layout's ({now:?})"
                    );
                }
                widths
            }
            _ => self.layout.calculate_content_widths(),
        }
    }
}

impl std::fmt::Debug for TextLayout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "TextLayout")
    }
}

// TODO: support keypress events
pub enum GeneratedTextInputEvent {
    Input,
    Select,
    PreEditChange,
    Submit,
}

pub struct TextInputData {
    /// A parley TextEditor instance
    pub editor: Box<parley::PlainEditor<TextBrush>>,
    /// Whether the input is a singleline or multiline input
    pub is_multiline: bool,
    /// The scroll offset of the text content within the input, in CSS (unscaled) pixels.
    ///
    /// For single-line inputs this is a horizontal offset; for multi-line inputs it is a
    /// vertical offset. It is kept up to date so that the caret remains visible within the
    /// input's content box.
    pub scroll_offset: f32,
    /// Offset (in physical CSS px) of the unrounded content box origin from the rounded one in
    /// `final_layout`. Paint draws text from the unrounded origin so that it keeps its sub-pixel
    /// position while box edges stay snapped. Set by the `writing-mode` layout pass; zero otherwise.
    pub content_box_subpixel_offset: taffy::Point<f32>,
    /// pyro: the `placeholder` attribute laid out in the element's `::placeholder` style
    /// (`None` without one); paint shows it while the value is empty.
    pub placeholder: Option<Box<InputPlaceholder>>,
    /// pyro: what `text-overflow` ends the control's overflowing lines with while it is not
    /// focused ("…" or the property's string, shaped in the control's style) and its text;
    /// `None` for `clip`. Built with the editor.
    pub ellipsis: Option<(Box<parley::layout::Layout<TextBrush>>, String)>,
    /// pyro: emphasis marks (`text-emphasis`) for the control's text, if any.
    pub emphasis: Option<crate::node::TextAnnotation>,
    /// pyro: `value` updated lazily without re-shaping `editor` until painted/measured.
    pub layout_dirty: bool,
}

/// pyro: the placeholder text of an `<input>` or `<textarea>`, laid out in its
/// `::placeholder` style.
pub struct InputPlaceholder {
    /// The text (a single-line input's without its line breaks).
    pub text: String,
    /// The style it was laid out in, kept to lay it out again at another scale.
    pub style: parley::TextStyle<'static, 'static, TextBrush>,
    pub layout: parley::Layout<TextBrush>,
    /// Its colour (`opacity` folded into the alpha).
    pub color: style::color::AbsoluteColor,
    /// `text-align` and the base direction (`direction`, `unicode-bidi`) it resolves against.
    pub alignment: parley::Alignment,
    pub base_direction: parley::BaseDirection,
}

impl InputPlaceholder {
    /// Shapes the text again (at a new `scale`) and breaks it into lines at
    /// `width` (device px; `None`: at its line breaks only).
    pub fn relayout(
        &mut self,
        font_ctx: &mut FontContext,
        layout_ctx: &mut LayoutContext<TextBrush>,
        scale: f32,
        width: Option<f32>,
    ) {
        let mut builder = layout_ctx.tree_builder(font_ctx, scale, true, &self.style);
        builder.set_base_direction(self.base_direction);
        builder.push_text(&self.text);
        self.layout = builder.build().0;
        self.break_lines(width);
    }

    /// Breaks the shaped text into lines at `width` (device px), aligned in it.
    pub fn break_lines(&mut self, width: Option<f32>) {
        self.layout.break_all_lines(width);
        if width.is_some() {
            self.layout
                .align(self.alignment, parley::AlignmentOptions::default());
        }
    }

    /// Where a line `line_width` wide starts in a content box `box_width` wide
    /// (both device px): `text-align`, and start-aligned when it overflows (CSS Text 3).
    pub fn line_start(&self, line_width: f32, box_width: f32) -> f32 {
        use parley::Alignment;
        let rtl = self.base_direction == parley::BaseDirection::Rtl
            || self.base_direction == parley::BaseDirection::Auto && self.layout.is_rtl();
        let free = box_width - line_width;
        if free < 0.0 {
            // Start-aligned: it overflows its end edge.
            return if rtl { free } else { 0.0 };
        }
        match self.alignment {
            Alignment::Left => 0.0,
            Alignment::Right => free,
            Alignment::Center => free / 2.0,
            Alignment::End if !rtl => free,
            Alignment::Start | Alignment::Justify if rtl => free,
            _ => 0.0,
        }
    }
}

// FIXME: Implement Clone for PlainEditor
impl Clone for TextInputData {
    fn clone(&self) -> Self {
        TextInputData::new(self.is_multiline)
    }
}

impl TextInputData {
    pub fn new(is_multiline: bool) -> Self {
        let editor = Box::new(parley::PlainEditor::new(16.0));
        Self {
            editor,
            is_multiline,
            scroll_offset: 0.0,
            content_box_subpixel_offset: taffy::Point::ZERO,
            placeholder: None,
            ellipsis: None,
            emphasis: None,
            layout_dirty: false,
        }
    }

    /// pyro: the placeholder to paint now: the element has one and its value is empty.
    pub fn shown_placeholder(&self) -> Option<&InputPlaceholder> {
        self.placeholder
            .as_deref()
            .filter(|_| self.editor.raw_text().is_empty())
    }

    pub fn set_text(
        &mut self,
        font_ctx: &mut FontContext,
        layout_ctx: &mut LayoutContext<TextBrush>,
        text: &str,
    ) {
        if self.editor.text() != text {
            self.editor.set_text(text);
            self.editor.driver(font_ctx, layout_ctx).refresh_layout();
            self.layout_dirty = false;
        } else if self.layout_dirty {
            self.editor.driver(font_ctx, layout_ctx).refresh_layout();
            self.layout_dirty = false;
        }
    }

    /// pyro: updates the editor's raw text without running Parley shaping/layout yet.
    /// Returns `true` if the text changed and `layout_dirty` was set.
    pub fn set_text_deferred(&mut self, text: &str) -> bool {
        if self.editor.text() != text {
            self.editor.set_text(text);
            self.layout_dirty = true;
            true
        } else {
            false
        }
    }

    /// pyro: shapes the editor layout if a deferred text update left it dirty.
    pub fn ensure_layout(
        &mut self,
        font_ctx: &mut FontContext,
        layout_ctx: &mut LayoutContext<TextBrush>,
    ) {
        if self.layout_dirty {
            self.editor.driver(font_ctx, layout_ctx).refresh_layout();
            self.layout_dirty = false;
        }
    }

    /// Recompute [`Self::scroll_offset`] so that the caret stays visible within the input's
    /// content box.
    ///
    /// `content_box_width` and `content_box_height` are the dimensions of the input's content
    /// box in CSS (unscaled) pixels.
    pub fn clamp_scroll_offset(&mut self, content_box_width: f32, content_box_height: f32) {
        let Some(layout) = self.editor.try_layout() else {
            return;
        };
        // Parley lays out at the editor's scale, so its geometry is in scaled (device) pixels.
        // We convert into CSS (unscaled) pixels to match `scroll_offset` and the content box.
        let scale = layout.scale();

        // The caret geometry relative to the start of the text content.
        let Some(caret) = self.editor.cursor_geometry(1.5) else {
            return;
        };

        // Caret bounds and content/viewport extents along the scrolling axis (CSS pixels).
        let (caret_start, caret_end, content, viewport) = if self.is_multiline {
            (
                caret.y0 as f32 / scale,
                caret.y1 as f32 / scale,
                layout.height() / scale,
                content_box_height,
            )
        } else {
            (
                caret.x0 as f32 / scale,
                caret.x1 as f32 / scale,
                layout.full_width() / scale,
                content_box_width,
            )
        };

        let mut offset = self.scroll_offset;

        // Scroll so that both edges of the caret are within the visible region.
        if caret_end > offset + viewport {
            offset = caret_end - viewport;
        }
        if caret_start < offset {
            offset = caret_start;
        }

        // Never scroll past the content, and never scroll into negative space. pyro: the
        // content's own extent, not the caret's: text that fits is not scrolled by the caret's
        // width at its end, as in Chromium (WPT css-pseudo `selection-input-011`).
        let max_offset = (content - viewport).max(0.0);
        self.scroll_offset = offset.clamp(0.0, max_offset);
    }

    /// The maximum valid value of [`Self::scroll_offset`] (in CSS pixels) given the input's
    /// content box, i.e. the extent by which the text content overflows the content box along
    /// the input's scroll axis.
    ///
    /// `content_box_width` and `content_box_height` are the dimensions of the input's content
    /// box in CSS (unscaled) pixels.
    pub fn max_scroll_offset(&self, content_box_width: f32, content_box_height: f32) -> f32 {
        let Some(layout) = self.editor.try_layout() else {
            return 0.0;
        };
        let scale = layout.scale();
        let (content, viewport) = if self.is_multiline {
            (layout.height() / scale, content_box_height)
        } else {
            (layout.full_width() / scale, content_box_width)
        };
        (content - viewport).max(0.0)
    }

    /// Scroll the input's text content by `delta` CSS pixels along its scroll axis (horizontal
    /// for single-line inputs, vertical for multi-line inputs), clamping to the scrollable
    /// range.
    ///
    /// Returns the portion of `delta` that could not be consumed (because the input was already
    /// scrolled to its limit), so the caller can bubble it up to an ancestor scroller.
    pub fn scroll_by(
        &mut self,
        delta: f32,
        content_box_width: f32,
        content_box_height: f32,
    ) -> f32 {
        let max_offset = self.max_scroll_offset(content_box_width, content_box_height);
        if max_offset <= 0.0 {
            return delta;
        }

        // Match the sign convention used for block scrolling: a positive delta decreases the
        // scroll offset.
        let new_offset = (self.scroll_offset - delta).clamp(0.0, max_offset);
        let consumed = self.scroll_offset - new_offset;
        self.scroll_offset = new_offset;
        delta - consumed
    }

    pub(crate) fn apply_keypress_event(
        &mut self,
        font_ctx: &mut FontContext,
        layout_ctx: &mut LayoutContext<TextBrush>,
        shell_provider: &dyn ShellProvider,
        event: BlitzKeyEvent,
    ) -> Option<GeneratedTextInputEvent> {
        // Do nothing if it is a keyup event
        if !event.state.is_pressed() {
            return None;
        }

        let mods = event.modifiers;
        let shift = mods.contains(Modifiers::SHIFT);
        let action_mod = mods.contains(ACTION_MOD);

        let is_multiline = self.is_multiline;
        let editor = &mut self.editor;
        let mut driver = editor.driver(font_ctx, layout_ctx);
        match event.key {
            Key::Character(c) if action_mod && matches!(c.as_str(), "c" | "x" | "v") => {
                match c.to_lowercase().as_str() {
                    // Copying leaves the value as it was: no `input` event.
                    "c" => {
                        if let Some(text) = driver.editor.selected_text() {
                            let _ = shell_provider.set_clipboard_text(text.to_owned());
                        }
                        return None;
                    }
                    // A cut is an edit only when it removed something.
                    "x" => {
                        let text = driver.editor.selected_text()?;
                        let _ = shell_provider.set_clipboard_text(text.to_owned());
                        driver.delete_selection()
                    }
                    "v" => {
                        let _ = shell_provider.request_clipboard_text();
                        return None;
                    }
                    _ => unreachable!(),
                }

                return Some(GeneratedTextInputEvent::Input);
            }
            Key::Character(c) if action_mod && matches!(c.to_lowercase().as_str(), "a") => {
                if shift {
                    driver.collapse_selection()
                } else {
                    driver.select_all()
                }
                return Some(GeneratedTextInputEvent::Select);
            }
            Key::Named(NamedKey::ArrowLeft) => {
                if action_mod {
                    if shift {
                        driver.select_word_left()
                    } else {
                        driver.move_word_left()
                    }
                } else if shift {
                    driver.select_left()
                } else {
                    driver.move_left()
                }
                return Some(GeneratedTextInputEvent::Select);
            }
            Key::Named(NamedKey::ArrowRight) => {
                if action_mod {
                    if shift {
                        driver.select_word_right()
                    } else {
                        driver.move_word_right()
                    }
                } else if shift {
                    driver.select_right()
                } else {
                    driver.move_right()
                }
                return Some(GeneratedTextInputEvent::Select);
            }
            Key::Named(NamedKey::ArrowUp) => {
                if shift {
                    driver.select_up()
                } else {
                    driver.move_up()
                }
                return Some(GeneratedTextInputEvent::Select);
            }
            Key::Named(NamedKey::ArrowDown) => {
                if shift {
                    driver.select_down()
                } else {
                    driver.move_down()
                }
                return Some(GeneratedTextInputEvent::Select);
            }
            Key::Named(NamedKey::Home) => {
                if action_mod {
                    if shift {
                        driver.select_to_text_start()
                    } else {
                        driver.move_to_text_start()
                    }
                } else if shift {
                    driver.select_to_line_start()
                } else {
                    driver.move_to_line_start()
                }
                return Some(GeneratedTextInputEvent::Select);
            }
            Key::Named(NamedKey::End) => {
                if action_mod {
                    if shift {
                        driver.select_to_text_end()
                    } else {
                        driver.move_to_text_end()
                    }
                } else if shift {
                    driver.select_to_line_end()
                } else {
                    driver.move_to_line_end()
                }
                return Some(GeneratedTextInputEvent::Select);
            }
            Key::Named(NamedKey::Delete) => {
                if action_mod {
                    driver.delete_word()
                } else {
                    driver.delete()
                }
                return Some(GeneratedTextInputEvent::Input);
            }

            // On macOS this is handled by the apple standard keybindings
            #[cfg(not(target_os = "macos"))]
            Key::Named(NamedKey::Backspace) => {
                if action_mod {
                    driver.backdelete_word()
                } else {
                    driver.backdelete()
                }
                return Some(GeneratedTextInputEvent::Input);
            }

            Key::Character(c) if c == "\n" => {
                if is_multiline {
                    driver.insert_or_replace_selection("\n");
                    return Some(GeneratedTextInputEvent::Input);
                } else {
                    return Some(GeneratedTextInputEvent::Submit);
                }
            }
            Key::Named(NamedKey::Enter) => {
                if is_multiline {
                    driver.insert_or_replace_selection("\n");
                    return Some(GeneratedTextInputEvent::Input);
                } else {
                    return Some(GeneratedTextInputEvent::Submit);
                }
            }
            Key::Character(s)
                if !mods.contains(Modifiers::CONTROL) && !mods.contains(Modifiers::META) =>
            {
                driver.insert_or_replace_selection(&s);
                return Some(GeneratedTextInputEvent::Input);
            }
            _ => {}
        };

        None
    }

    pub(crate) fn apply_apple_standard_keybinding(
        &mut self,
        font_ctx: &mut FontContext,
        layout_ctx: &mut LayoutContext<TextBrush>,
        shell_provider: &dyn ShellProvider,
        command: &str,
    ) -> Option<GeneratedTextInputEvent> {
        let editor = &mut self.editor;
        let mut driver = editor.driver(font_ctx, layout_ctx);
        let is_multiline = self.is_multiline;

        match command {
            // Inserting Content

            // Inserts a backtab character.
            "insertBacktab:" => {}
            // Inserts a container break, such as a new page break.
            "insertContainerBreak:" => {}
            // Inserts a double quotation mark without substituting a curly quotation mark.
            "insertDoubleQuoteIgnoringSubstitution:" => {
                driver.insert_or_replace_selection("\"");
                return Some(GeneratedTextInputEvent::Input);
            }
            // Inserts a line break character.
            "insertLineBreak:" => {
                driver.insert_or_replace_selection("\n");
                return Some(GeneratedTextInputEvent::Input);
            }
            // Inserts a newline character.
            "insertNewline:" => {
                if is_multiline {
                    driver.insert_or_replace_selection("\n");
                    return Some(GeneratedTextInputEvent::Input);
                } else {
                    return Some(GeneratedTextInputEvent::Submit);
                }
            }
            // Inserts a newline character without invoking the field editor’s normal handling to end editing.
            "insertNewlineIgnoringFieldEditor:" => {
                driver.insert_or_replace_selection("\n");
                return Some(GeneratedTextInputEvent::Input);
            }
            // Inserts a paragraph separator.
            "insertParagraphSeparator:" => {
                driver.insert_or_replace_selection("\n");
                return Some(GeneratedTextInputEvent::Input);
            }
            "insertSingleQuoteIgnoringSubstitution:" => {
                driver.insert_or_replace_selection("'");
                return Some(GeneratedTextInputEvent::Input);
            }
            // Inserts a tab character.
            "insertTab:" | "insertTabIgnoringFieldEditor:" => {
                // Ignore for now seeing as parley has poor support for laying out tabs
            }
            // Inserts the text you specify.
            "insertText:" => {}

            // Deleting Content

            // Deletes content moving backward from the current insertion point.
            // TODO: handle deleteBackwardByDecomposingPreviousCharacter separately
            "deleteBackward:" | "deleteBackwardByDecomposingPreviousCharacter:" => {
                driver.backdelete();
                return Some(GeneratedTextInputEvent::Input);
            }
            "deleteForward:" => {
                driver.delete();
                return Some(GeneratedTextInputEvent::Input);
            }
            // Deletes content from the insertion point to the beginning of the current line.
            "deleteToBeginningOfLine:" => {
                if driver.editor.raw_selection().is_collapsed() {
                    driver.select_to_line_start();
                }
                driver.delete_selection();
                return Some(GeneratedTextInputEvent::Input);
            }
            // Deletes content from the insertion point to the beginning of the current paragraph.
            "deleteToEndOfLine:" => {
                if driver.editor.raw_selection().is_collapsed() {
                    driver.select_to_line_end();
                }
                driver.delete_selection();
                return Some(GeneratedTextInputEvent::Input);
            }
            "deleteToBeginningOfParagraph:" => {
                if driver.editor.raw_selection().is_collapsed() {
                    driver.select_to_hard_line_start();
                }
                driver.delete_selection();
                return Some(GeneratedTextInputEvent::Input);
            }

            // Deletes content from the insertion point to the end of the current line.
            "deleteToEndOfParagraph:" => {
                if driver.editor.raw_selection().is_collapsed() {
                    driver.select_to_hard_line_end();
                }
                driver.delete_selection();
                return Some(GeneratedTextInputEvent::Input);
            }
            // Deletes content from the insertion point to the end of the current paragraph.
            "deleteWordBackward:" => {
                driver.backdelete_word();
                return Some(GeneratedTextInputEvent::Input);
            }
            // Deletes the word preceding the current insertion point.
            "deleteWordForward:" => {
                driver.delete_word();
                return Some(GeneratedTextInputEvent::Input);
            }
            // Deletes the current selection, placing it in a temporary buffer, such as the Clipboard.
            "yank:" => {
                if let Some(text) = driver.editor.selected_text() {
                    let _ = shell_provider.set_clipboard_text(text.to_owned());
                    driver.delete_selection();
                    return Some(GeneratedTextInputEvent::Input);
                }
            }

            // Moving the Insertion Pointer

            // Moves the insertion pointer backward in the current content.
            "moveBackward:" => {
                driver.move_left(); // TODO: Bidi-aware
                return Some(GeneratedTextInputEvent::Select);
            }

            // Moves the insertion pointer down in the current content.
            "moveDown:" => {
                driver.move_down();
                return Some(GeneratedTextInputEvent::Select);
            }
            // Moves the insertion pointer forward in the current content.
            "moveForward:" => {
                driver.move_right();
                return Some(GeneratedTextInputEvent::Select);
            } // TODO: Bidi-aware

            // Moves the insertion pointer left in the current content.
            "moveLeft:" => {
                driver.move_left();
                return Some(GeneratedTextInputEvent::Select);
            }
            // Moves the insertion pointer right in the current content.
            "moveRight:" => {
                driver.move_right();
                return Some(GeneratedTextInputEvent::Select);
            }
            // Moves the insertion pointer up in the current content.
            "moveUp:" => {
                driver.move_up();
                return Some(GeneratedTextInputEvent::Select);
            }

            // Modifying the Selection

            // Extends the selection to include the content before the current selection.
            "moveBackwardAndModifySelection:" => {
                driver.select_left(); // TODO: Bidi-aware
                return Some(GeneratedTextInputEvent::Select);
            }
            // Extends the selection to include the content below the current selection.
            "moveDownAndModifySelection:" => {
                driver.select_down();
                return Some(GeneratedTextInputEvent::Select);
            }
            // Extends the selection to include the content after the current selection.
            "moveForwardAndModifySelection:" => {
                driver.select_right(); // TODO: Bidi-aware
                return Some(GeneratedTextInputEvent::Select);
            }
            // Extends the selection to include the content to the left of the current selection.
            "moveLeftAndModifySelection:" => {
                driver.select_left();
                return Some(GeneratedTextInputEvent::Select);
            }
            // Extends the selection to include the content to the right of the current selection.
            "moveRightAndModifySelection:" => {
                driver.select_right();
                return Some(GeneratedTextInputEvent::Select);
            }
            // Extends the selection to include the content above the current selection.
            "moveUpAndModifySelection:" => {
                driver.select_up();
                return Some(GeneratedTextInputEvent::Select);
            }

            // Changing the Selection
            "selectAll:" => {
                driver.select_all();
                return Some(GeneratedTextInputEvent::Select);
            }
            "selectLine:" => {
                driver.move_to_line_start();
                driver.select_to_line_end();
                return Some(GeneratedTextInputEvent::Select);
            }
            "selectParagraph:" => {
                driver.move_to_hard_line_start();
                driver.select_to_hard_line_end();
                return Some(GeneratedTextInputEvent::Select);
            }
            "selectWord:" => {
                // TODO
            }

            // Moving the Selection in Documents
            "moveToBeginningOfDocument:" => {
                driver.move_to_text_start();
                return Some(GeneratedTextInputEvent::Select);
            }
            "moveToBeginningOfDocumentAndModifySelection:" => {
                driver.select_to_text_start();
                return Some(GeneratedTextInputEvent::Select);
            }
            "moveToEndOfDocument:" => {
                driver.move_to_text_end();
                return Some(GeneratedTextInputEvent::Select);
            }
            "moveToEndOfDocumentAndModifySelection:" => {
                driver.move_to_text_end();
                return Some(GeneratedTextInputEvent::Select);
            }

            // Moving the Selection in Paragraphs
            "moveParagraphBackwardAndModifySelection:" => {}
            "moveParagraphForwardAndModifySelection:" => {}
            "moveToBeginningOfParagraph:" => {
                driver.move_to_hard_line_start();
                return Some(GeneratedTextInputEvent::Select);
            }
            "moveToBeginningOfParagraphAndModifySelection:" => {
                driver.select_to_hard_line_start();
                return Some(GeneratedTextInputEvent::Select);
            }
            "moveToEndOfParagraph:" => {
                driver.move_to_hard_line_end();
                return Some(GeneratedTextInputEvent::Select);
            }
            "moveToEndOfParagraphAndModifySelection:" => {
                driver.select_to_hard_line_end();
                return Some(GeneratedTextInputEvent::Select);
            }

            // Moving the Selection in Lines of Text
            "moveToBeginningOfLine:" => {
                driver.move_to_line_start();
                return Some(GeneratedTextInputEvent::Select);
            }
            "moveToBeginningOfLineAndModifySelection:" => {
                driver.select_to_line_start();
                return Some(GeneratedTextInputEvent::Select);
            }
            "moveToEndOfLine:" => {
                driver.move_to_line_end();
                return Some(GeneratedTextInputEvent::Select);
            }
            "moveToEndOfLineAndModifySelection:" => {
                driver.select_to_line_end();
                return Some(GeneratedTextInputEvent::Select);
            }
            "moveToLeftEndOfLine:" => {
                driver.move_to_text_start();
                return Some(GeneratedTextInputEvent::Select);
            }
            "moveToLeftEndOfLineAndModifySelection:" => {
                driver.select_to_line_start();
                return Some(GeneratedTextInputEvent::Select);
            }
            "moveToRightEndOfLine:" => {
                driver.move_to_line_end();
                return Some(GeneratedTextInputEvent::Select);
            }
            "moveToRightEndOfLineAndModifySelection:" => {
                driver.select_to_line_end();
                return Some(GeneratedTextInputEvent::Select);
            }

            // Moving the Selection by Word Boundaries
            "moveWordBackward:" => {
                driver.move_word_left();
                return Some(GeneratedTextInputEvent::Select);
            }
            "moveWordBackwardAndModifySelection:" => {
                driver.select_word_left();
                return Some(GeneratedTextInputEvent::Select);
            }
            "moveWordForward:" => {
                driver.move_word_right();
                return Some(GeneratedTextInputEvent::Select);
            }
            "moveWordForwardAndModifySelection:" => {
                driver.select_word_right();
                return Some(GeneratedTextInputEvent::Select);
            }
            "moveWordLeft:" => {
                driver.move_word_left();
                return Some(GeneratedTextInputEvent::Select);
            }
            "moveWordLeftAndModifySelection:" => {
                driver.select_word_left();
                return Some(GeneratedTextInputEvent::Select);
            }
            "moveWordRight:" => {
                driver.move_word_right();
                return Some(GeneratedTextInputEvent::Select);
            }
            "moveWordRightAndModifySelection:" => {
                driver.select_word_right();
                return Some(GeneratedTextInputEvent::Select);
            }

            // Scrolling Content

            // Scrolls the content down by a page.
            "scrollPageDown:" => {}
            // Scrolls the content up by a page.
            "scrollPageUp:" => {}
            // Scrolls the content down by a line.
            "scrollLineDown:" => {}
            // Scrolls the content up by a line.
            "scrollLineUp:" => {}
            // Scrolls the content to the beginning of the document.
            "scrollToBeginningOfDocument:" => {}
            // Scrolls the content to the end of the document.
            "scrollToEndOfDocument:" => {}
            // Moves the visible content region down by a page.
            "pageDown:" => {}
            // Moves the visible content region up by a page.
            "pageUp:" => {}
            // Moves the visible content region down by a page, and extends the current selection.
            "pageDownAndModifySelection:" => {}
            // Moves the visible content region up by a page, and extends the current selection.
            "pageUpAndModifySelection:" => {}
            // Moves the visible content region so the current selection is visually centered.
            "centerSelectionInVisibleArea:" => {}

            // Transposing Elements

            // Transposes the content around the current selection.
            "transpose:" => {}
            // Transposes the words around the current selection.
            "transposeWords:" => {}

            // Indenting Content
            // Indents the content at the current selection.
            "indent:" => {}

            // Canceling Operations
            // Cancels the current operation.
            "cancelOperation:" => {}

            // Supporting QuickLook
            // Invokes QuickLook to preview the current selection.
            "quickLookPreviewItems:" => {}

            // Supporting Writing Directions
            "makeBaseWritingDirectionLeftToRight:" => {}
            "makeBaseWritingDirectionNatural:" => {}
            "makeBaseWritingDirectionRightToLeft:" => {}
            "makeTextWritingDirectionLeftToRight:" => {}
            "makeTextWritingDirectionNatural:" => {}
            "makeTextWritingDirectionRightToLeft:" => {}

            // Changing Capitalization
            "capitalizeWord:" => {}
            "changeCaseOfLetter:" => {}
            "lowercaseWord:" => {}
            "uppercaseWord:" => {}

            // Supporting Marked Selections
            "setMark:" => {}
            "selectToMark:" => {}
            "deleteToMark:" => {}
            "swapWithMark:" => {}

            // Supporting Autocomplete
            "complete:" => {}

            // Instance Methods
            "showContextMenuForSelection:" => {}

            // Unknown command
            _ => {}
        };

        None
    }

    pub(crate) fn apply_ime_event(
        &mut self,
        font_ctx: &mut FontContext,
        layout_ctx: &mut LayoutContext<TextBrush>,
        event: BlitzImeEvent,
    ) -> Option<GeneratedTextInputEvent> {
        let editor = &mut self.editor;
        let mut driver = editor.driver(font_ctx, layout_ctx);

        match event {
            BlitzImeEvent::Enabled => {
                // Do nothing
                None
            }
            BlitzImeEvent::Disabled => {
                driver.clear_compose();
                Some(GeneratedTextInputEvent::PreEditChange)
            }
            BlitzImeEvent::Commit(text) => {
                driver.clear_compose();
                driver.insert_or_replace_selection(&text);
                Some(GeneratedTextInputEvent::Input)
            }
            BlitzImeEvent::Preedit(text, cursor) => {
                if text.is_empty() {
                    driver.clear_compose();
                } else {
                    driver.set_compose(&text, cursor);
                }
                Some(GeneratedTextInputEvent::PreEditChange)
            }
            BlitzImeEvent::DeleteSurrounding {
                before_bytes,
                after_bytes,
            } => {
                let _ = before_bytes;
                let _ = after_bytes;
                // TODO
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ime_commit_replaces_preedit() {
        for committed in ["完成", ""] {
            for cursor in [Some((3, 3)), None] {
                let mut input = TextInputData::new(false);
                let mut font_ctx = FontContext::new();
                let mut layout_ctx = LayoutContext::new();
                input.apply_ime_event(
                    &mut font_ctx,
                    &mut layout_ctx,
                    BlitzImeEvent::Preedit("仮".into(), cursor),
                );
                input.apply_ime_event(
                    &mut font_ctx,
                    &mut layout_ctx,
                    BlitzImeEvent::Commit(committed.into()),
                );
                assert_eq!(input.editor.text(), committed);
                input.apply_ime_event(&mut font_ctx, &mut layout_ctx, BlitzImeEvent::Disabled);
                assert_eq!(input.editor.text(), committed);
            }
        }
    }

    #[test]
    fn ime_commit_without_preedit() {
        let mut input = TextInputData::new(false);
        input.apply_ime_event(
            &mut FontContext::new(),
            &mut LayoutContext::new(),
            BlitzImeEvent::Commit("text".into()),
        );
        assert_eq!(input.editor.text(), "text");
    }

    #[test]
    fn deferred_text_update_shapes_on_ensure_layout() {
        let mut font_ctx = FontContext::new();
        let mut layout_ctx = LayoutContext::new();
        let mut input = TextInputData::new(false);
        assert!(!input.layout_dirty);
        assert!(!input.set_text_deferred(""));
        assert!(!input.layout_dirty);
        assert!(input.set_text_deferred("hello"));
        assert!(input.layout_dirty);
        assert_eq!(input.editor.raw_text(), "hello");
        assert!(input.editor.try_layout().is_none());
        input.ensure_layout(&mut font_ctx, &mut layout_ctx);
        assert!(!input.layout_dirty);
        assert!(input.editor.try_layout().is_some());
    }
}
