# parley 0.12.0, patched

The published `parley` 0.12.0 crate (crates.io; part of
[linebender/parley](https://github.com/linebender/parley)), used through `[patch.crates-io]` in the
workspace `Cargo.toml`. License: Apache-2.0 OR MIT, as upstream. `.cargo_vcs_info.json` and
`Cargo.toml.orig` were left out of the copy.

## The change

`UPSTREAM.patch` is the whole diff.

`layout/data.rs`, `layout/line_break.rs`: intrinsic widths and new line breaks restore displayed
soft-hyphen clusters as well as line-edge clusters before measuring. A hyphen shown at a previous line break must not inflate max-content
width or invalidate cached shaped-text widths. Covered by
`soft_hyphen_line_breaks_preserve_intrinsic_widths` in `crates/pyro-layout/tests/flow.rs`.

`build_cache.rs`, `builder.rs` and `context.rs`: a build cache in `LayoutContext`. Building a layout
(text analysis, shaping, style metrics) depends on the text, the resolved styles and style runs, the
scale and the base direction; the styles' brushes only matter when painting. `build_into_layout`
keys each build on those inputs (brushes left out; resolved families, variations and features by
value) and a build with the same inputs copies the cached `LayoutData` and swaps in its own styles.
Layouts with inline boxes or a builder's own line-break override are not cached (see
`set_line_break_override` below). Bounded at 4096 layouts, emptied when full; `LayoutContext::clear_build_cache` empties it, and blitz-dom calls it when fonts or the
scale change (`invalidate_inline_contexts`).

`layout/line_break.rs`: an in-flow inline box wider than the line at the start of a line is appended
and followed by a soft wrap opportunity, as for a box that fits. Content after it breaks there; a box
ending the paragraph ends its last line. Upstream broke the line right after the box, which left an
empty line below a box that ended the paragraph (Chromium has none). Covered by
`an_atomic_inline_wider_than_its_line_ends_it` and `flow_parity_text_align` in
`crates/pyro-layout/tests/flow.rs`.

`layout/line_break.rs`, `FIT_TOLERANCE`: an atom fits up to 0.0005 device px past the line's end. Blitz rounds a
shrink-to-fit box's width to a layout unit leaving out float noise under 1/100 of a unit, so text within that
noise of a unit wrapped its last word in the box measured for it (`16 - 18 + 20 + 23` in 10pt bold Inter, in any
writing mode). Alignment still uses the exact width. Covered by `shrink_to_fit_text_never_wraps` in
`crates/pyro-render/tests/vertical_writing_mode.rs`.

`layout/style_metrics.rs`, `from_font`: the half-leading of a quantized line is computed in layout units with a
truncating division, as in Chromium. A line height one unit short of the content area (`line-height: 1.2` of 13.33px
Inter, 16 px of ascent and descent) lost a whole pixel above the baseline, in any writing mode. Covered by
`a_line_a_layout_unit_short_keeps_its_baseline` in `crates/pyro-render/tests/vertical_writing_mode.rs`.

`style/mod.rs` (`LineHeight::resolve`, `round_to`), `layout/style_metrics.rs` (`BoxMetrics::from_font`,
`resolve_style_metrics`), `layout/data.rs` (`LayoutData::quantum`), `builder.rs`, `layout/line_break.rs`: a quantized
layout rounds the font's ascent, descent and line gap to whole CSS pixels (the layout's scale in layout units), not to
whole layout units, and floors the half-leading to whole CSS pixels, as Blink does at any device scale (`FontMetrics`
rounds them, `FontHeight::AddLeading` floors the leading). At deviceScaleFactor 3 a `line-height: normal` line of
14px system-ui was 16.33px tall (49 device px) where Chromium's is 17px, and a 13px Arial one 14.67px for 15px; text
under an explicit `line-height` sat up to a CSS pixel off Chromium's baseline. At scale 1 nothing changes. Covered by
`a_normal_line_is_whole_css_pixels_at_every_scale` in `crates/pyro-render/tests/line_height_normal.rs`; repro
`bench/fidelity/repros/system-ui-line-height.html`.

`style/mod.rs` (`LineHeight::resolve`): in a quantized layout a line height that is a length or a number is in
Blink's layout units (1/64 CSS px), as `ComputedStyle::ComputedLineHeightAsFixed` has it: a length rounded to a
unit, a number the font size (rounded to a unit) times the number as a percentage, cut to a unit, in single
precision. Lines of `19px/1.43` text were 27.17px apart where Chromium's are 27.15625px, so the fourth line's top
fell on the other side of a half pixel and its text, painted from a whole CSS pixel (blitz-paint), a pixel off.
Not matched: Stylo keeps font sizes in 1/60 px, so an `em` or `%` line height of a size that is not a multiple of
1/60 px (`11.11px`) can be a unit off. Covered by `a_number_line_height_is_cut_to_a_layout_unit` in
`crates/pyro-render/tests/text_line_tops.rs`; repro `bench/fidelity/repros/text-line-tops.html`.

Pagination scripts clone rows and paragraphs into pages, so the same text is built again and again
under new elements. On the `cmr-overflow` PDF case Blitz's inline construction went from 222 to 107
ms and pagination from about 597 to 485 ms per run; the PDF is byte-identical. pyro-render's
`identical_text_keeps_each_elements_colour` covers the brush swap.

`LineMetrics::unquantized_block_min_coord` and `unquantized_block_max_coord` (`src/layout/line.rs`,
`layout/line_break.rs`) keep a line box's position before quantization: pyro-render decides page cuts on
it, as Chrome does, while painting stays on the quantized coordinates. Quantized line boxes overlap by
up to 1 px, and rounding their tops loses what decides whether a line fits. Covered by
`fractional_line_heights_break_as_in_chrome` in `crates/pyro-render/tests/pdf_fidelity.rs`.

`GlyphRun::atom_texts` (`src/layout/line.rs`) gives each atom's source text range and glyph count
in glyph order, so PDF output can map a ligature glyph to all the characters it stands for.

`layout/resume.rs`, `TreeBuilder::build_into_keeping_lines` and `BreakLines::resume`: resumed line
breaking. The breaker records its state at the start of each line (`LayoutData::line_starts`; none
when the caller placed boxes, hit a max height or reverted mid-break). Building a layout again with
`build_into_keeping_lines` compares the new shaped data with the old (styles, style metrics, runs,
items, clusters, characters and glyphs, from the start) and keeps the old lines whose break the
breaker decided entirely inside the equal prefix: each line start also records how far the breaker
had read before it (`LineStart::read_end`), and lines are kept up to the last start reached reading
only the equal prefix. (The atom that overflowed a line can lie many lines on, when a word broken at
emergency opportunities runs over lines narrower than the first: a hanging or negative
`text-indent`, or `each-line` after a forced break.) `resume`, called with
the geometry the caller gives lines after the first, continues breaking after the kept lines when
the old break had the same layout max advance, text indent and line geometry; otherwise it starts
over. LTR text without inline boxes only. Blitz builds every inline root this way and resumes
when no floats are involved and the text is not justified, so a paragraph that pagination grows
word by word is broken from its last lines. On `cmr-overflow` the bytes going through the breaker
went from about 240 to 40 per break, with identical PDFs. Covered by the differential tests in
`crates/pyro-render/tests/line_break_resume.rs`.

`shape/mod.rs`, `FontSelector` and `layout/style_metrics.rs`, `resolve_style_metrics`: the style
metrics of every style ran a fontique query per layout for the style's first available font, after
the font selector had queried the same families and attributes while shaping. The selector's
charmap probe (`query_yields_font`) visits the fonts in the query's order, so the first font it
visits whose `unicode-range` includes U+0020 is the first available font when it comes from the
style's own families (not the script fallbacks or the emoji family, which the query yields after
them); the probe goes on past the first font with a charmap until it has found that font or left
the style's families. The selector records it per style (`LayoutContext::style_first_fonts`)
and `resolve_style_metrics` takes a style's font from there, querying only a style without one
(its families yield no such font, or it shaped no text). The font is the same `QueryFont` the
query (`Query::first_available_font`) would yield, so the metrics are unchanged. The fonts'
`unicode-range` comes from fontique (`vendor/fontique/README.pyro.md`), whose charmaps
the selector's coverage check reads limited to it.

`shape/mod.rs`, `shape_text`: each item is shaped with `ShapeOptions::point_size`, its font size
divided by the layout's scale, so that size-specific tracking (the `trak` table) follows the CSS size
and not the device size (see `vendor/parley_engine/README.pyro.md`, "Tracking at the unscaled size").

`LayoutContext::set_line_break_override` (`context.rs`, `builder.rs`, `build_cache.rs`): a `'static`
line-break override every builder of the context starts with (a builder's own
`set_line_break_override` still replaces it). Layouts built with it stay in the build cache: its
address is part of the build key (0 without an override), so a context whose override changes never
gets a layout broken under the other. An override given only to a builder still bypasses the cache.
blitz-dom sets it from `DocumentConfig::line_break_override`. Covered by
`the_override_is_part_of_the_build_cache_key` in `crates/pyro-render/tests/hyphen_digit_breaks.rs`.

Span edges (`inline_box.rs`, `resolve/tree.rs`, `builder.rs`, `layout/line_break.rs`, `layout/data.rs`,
`layout/line.rs`, `layout/layout.rs`): the margin, border and padding of a CSS inline box that is not
atomic (a `<span>`) take room in its line. `InlineBoxKind::SpanStart` and `SpanEnd` are an edge of such a
box: its `width` is the side's margin, border and padding, it adds nothing to the line's height, and its
positioned box is as tall as the span's content area on the line (`Line::span_content_area`, the ascent
and descent of the style's first font; `PositionedInlineBox::style_index`, `Layout::style_parent`). An
edge is no content of its own. The start edge stays on the line of the content after it (a wrap
opportunity before that content is one before the edge, `LineState::after_span_start`,
`wraps_before_item`; the content widths follow, `wraps_before`), the end edge on the line of the content
before it. White space collapses through an edge as if it were not there (`tree.rs`,
`collapse_after_edge`): space before a start edge is outside the span and the space after the edge
collapses into it; space kept before an end edge is inside the span, so the edge moves behind it
(`deferred_edges`, `edge_moves`, `TreeBuilder::finish_tree`); white space before an edge does not hang.
`TreeBuilder::scale` gives the builder's scale to the caller. blitz-dom pushes the edges
(see its README). The build cache includes compact `SpanEdgeKey` descriptors (`build_cache.rs`,
leaving out `InlineBox::id` and swapping the caller's sorted `inline_boxes` back in on a hit) and
line-break resume tracks `LineStart::read_item_end` (`layout/resume.rs`, `layout/line_break.rs`),
so paragraphs whose only inline boxes are span edges get full build-cache hits and (for LTR spans)
line-break resume. On a reordered line
the edges are put on their sides (`place_span_edges`, below). Covered by
`crates/pyro-render/tests/inline_box_decorations.rs`.

`style/mod.rs` (`TextStyle::annotation_space`, `AnnotationSpace`), `resolve/mod.rs`, `layout/style_metrics.rs`: room a
span needs beyond its content area, over and under it, for what is drawn there (ruby annotations, emphasis marks;
blitz-dom measures it). A span box's line-height-expanded extents grow to the content area plus that room where they
are smaller (CSS Ruby 1, 4.4), so the line box holds the annotations. It is part of the resolved style, and so of the
build cache's key. Zero by default: nothing else changes. Covered by
`emphasis_marks_and_annotations_take_room_in_the_line` in `crates/pyro-render/tests/text_emphasis_ruby.rs`.

`layout/line_break.rs` (`BreakerState::annotation_space`, `set_annotation_space`, `SubtreeExtents::{bare_box,
marks_box}`, `finish_line`), `layout/style_metrics.rs` (`StyleMetrics::bare`, `BoxMetrics::{bare, marks, new, span}`),
`layout/line.rs` (`LineMetrics::{annotation_overflow, annotation_shift}`), `layout/resume.rs`
(`LineStart::annotation_space`): an annotation that overflows its line box takes the room the neighbouring line leaves
beyond its content (with the annotations drawn there) on that side, as Blink's `InlineLayoutAlgorithm` does with
`BlockStartAnnotationSpace`: one under a line's text takes the half-leading over the next line's, one over a line's
text the half-leading under the previous line's, and the line moves up by that much (`annotation_shift`; the layout's
height takes it off). The caller can give the first line such room (`set_annotation_space`: blitz-dom gives it an
initial letter's raise). Lines without annotations do not move. Covered by
`crates/pyro-render/tests/ruby_annotation_space.rs` and the raised-letter test in `initial_letter.rs`.

`resolve/tree.rs` (`push_bidi_control`, `push_empty_box_strut`, `deferred_controls`, `resolve_unspaced_style_id`),
`builder.rs`: blitz-dom pushes the bidi formatting characters an inline element's `unicode-bidi` stands for (U+202A to
U+202E, U+2066 to U+2069) and the strut of an empty inline box (U+2061) as text of the current span, in its style
without letter or word spacing. They are no content to white space processing: white space collapses across them,
white space pending before a control goes before it when kept, and white space pending at the end of the text is
dropped (`finish`). `inline_box.rs` (`InlineBox::rtl`): a span edge says whether its span is right-to-left.

`analysis.rs`, `shape/mod.rs` (`inline_box_levels`): atomic and out-of-flow inline boxes take part in bidi resolution
as U+FFFC (`AnalysisOptions::objects`, parley_engine) and get the level they resolve to there (each had the level of
the text before it); a span's start edge takes the level of what follows it and its end edge that of what precedes
it.

`layout/line_break.rs` (`reset_trailing_whitespace_level`): UAX #9 rule L1 on each line: its trailing white space
and zero-width formatting characters get the paragraph's level (a text item is split at their start), so a
right-to-left line's trailing space is not reordered into the line. `place_span_edges`: on a reordered line, and on a
line with a right-to-left span's edges, each span edge goes beside its span's content there, on the side CSS 2.1
§ 8.6 gives it (a right-to-left span's start edge on its right); reordering had moved each edge with the level it
resolved to.

`layout/spacing.rs`, `layout/data.rs`: letter spacing adds no gap after an atom with no advance that is not white
space (a bidi formatting character, a zero-width joiner), as in browsers.

All covered by `crates/pyro-render/tests/unicode_bidi.rs` (and `block_in_inline.rs` for the strut).

`resolve/tree.rs` (`push_style`): a full style table (style ids are `u16`) gives the span its parent's style (or a
variant its span's) instead of panicking with "too many styles"; each empty inline box's strut materialises its style,
so a paragraph of 66,000 empty spans overflowed. Test: `first_line::more_inline_spans_than_style_ids_paint` in
pyro-render.

`layout/line_break.rs` (`BreakerState::item_index`): the index of the layout item to be laid out next, so that
blitz-dom can tell a float it left for below a line from one past the point where that line wrapped (met again on
the next line; WPT `floats-line-wrap-shifted-001`). Covered by `crates/pyro-render/tests/floats.rs`.

`resolve/tree.rs` (`flush_pending_whitespace`): collapsible white space after an inline box that follows a
preserved segment break is kept (the box is content of the new line): the spaces between inline-blocks after a
`<br>` were dropped (WPT `vertical-align-122`; `crates/pyro-render/tests/inline_leftovers.rs`).

`layout/line_break.rs` (`place_span_edges`): a text item without an advance (a bidi formatting character written
in the text, which keeps the level before it) is no content an edge goes beside: a span starting with U+202E had
its start edge left at that character, away from the content the override reordered (WPT `bidi-011`).

## `text-box-trim` (WPT round 3, lane I)

- `src/style/mod.rs`, `src/resolve/mod.rs`: `TextStyle::text_box_trim` (`TextBoxTrim`, `TextEdge`): the font
  metric each side of a span box's content area is trimmed to.
- `src/layout/style_metrics.rs`: `StyleMetrics` keeps the cap height, the ideographic em box and character face
  (the font's `BASE` table through `parley_engine::IdeographicBaselines`, else derived from the em box) and the
  trimmed content edges (`content_over`, `content_under`); `StyleMetrics::text_edge`.
- `src/layout/line.rs`: `Line::span_box_area` (the content area as the span's box has it, trimmed) next to
  `span_content_area` (the font's, which text decorations go by), and `Line::span_text_edge` (a metric edge of a
  span box on the line: what a block's `text-box-trim` trims its first and last lines to).
- `src/layout/line_break.rs`: `LineBreakData::text_end`, by which the inline layout finds the `<br>` that ended a
  line (its `clear`).

Covered by `crates/pyro-render/tests/text_box_trim.rs`.
Tab stops (CSS Text 3 § 4.2). `Layout::set_tab_stops(space, min_advance)` (`layout/layout.rs`, `LayoutData::tab_space`
/ `tab_min_advance`, `TabStops` in `layout/data.rs`) makes preserved tabs (white space not collapsed) reach tab stops,
counted from the start edge of the lines' container: the line's offset from it (a float beside the line, from
`line_x` and the two max advances), its indent and the advance so far. The interval is the tab's own style's
`TabSize` (`style/mod.rs`, `StyleProperty::TabSize`, resolved into `ResolvedStyle` and the layout `Style`): a number
of `space`s, or a length; a tab closer than `min_advance` to its stop goes to the next (Blink's `Font::TabWidth`
with the spec's 0.5ch); a size of 0 leaves no advance. The breaker (`break_next_inner`) records each line's tabs in
`LineState::tabs` and the shaped text takes them when the line is committed (`ShapedText::set_cluster_advance`),
so painting, hit testing and alignment read a tab as any other cluster; nothing reads a tab's advance before its
line is broken (`ContentWidthsMeasurer` computes it the same way, from the widest line for the max-content width
and from the last break for the min-content one). A tab has no letter or word spacing gap (`Spacing::gaps`).
A justified line keeps what is before its last tab in place (CSS Text 4 § 6.1): `Justification::
justification_start_cluster`, and the separators before the tab are not counted. Upstream gave a tab its glyph's
advance. Covered by `crates/pyro-render/tests/tab_stops.rs`; WPT css-text `tab-size/*`, `white-space/*tab*`,
`text-align-justify-tabs-*`.

Soft hyphens (CSS Text 3 § 5.4). A line that wraps right after U+00AD shows a hyphen there: the breaker keeps the
last atom appended when it ends with a soft hyphen (`LineState::shy`, a `Shy` with the glyphs and advance to show), and
`start_new_line` reserves the replacement's advance in its shaped cluster (`ShapedText::show_hyphen`); an explicit
`hyphenate-character` is painted from the entire shaped string, after the cluster's own glyphs when HarfRust merged the soft hyphen
into the cluster before it. When an opportunity divides a ligature, the broken lines use separately shaped fragments
with their own fonts and source offsets, leaving the unbroken ligature intact. The
glyph is the font's hyphen (`ShapedRun::hyphen`: U+2010, else U+002D) or what the style's `SoftHyphen`
(`style/mod.rs`, `StyleProperty::SoftHyphen`) names: a character of the run's font (`ShapedText::glyph_of`), nothing
(`Hidden`), or no break at all (`NoBreak`: the opportunity after the soft hyphen is not marked). The opportunity is
not marked either when the hyphen would not fit and the line can end earlier. `LayoutData::shown_hyphens` remembers
the clusters changed, with what they were shaped as: a soft hyphen that a later break leaves inside a line gets its
own glyph back when that line is committed (`ShapedText::restore_cluster`). Upstream ended the line there and showed
nothing. Not done: the hyphen in min-content widths. Covered by `crates/pyro-render/tests/soft_hyphens.rs`; WPT css-text `hyphens/*`.

`LineMetrics::collapsed_advance` (`layout/line.rs`, `hanging_whitespace` in `layout/line_break.rs`): the part of a
line's hanging advance that is collapsible white space at its very end (spaces, tabs and segment breaks of a
collapsing `white-space`). Browsers remove that, so it is in no box; preserved white space and ideographic spaces
(U+3000, never collapsed) that hang stay content of their inline boxes. blitz-paint and pyro-render cut boxes by it
where they cut by the whole hanging advance before: a span around a hanging U+3000 or around `pre-wrap` spaces at a
line's end had no width and no background (WPT `trailing-ideographic-space-*`). Covered by
`crates/pyro-render/tests/hanging_spaces.rs`.

`BreakerState::set_wrap_limit` (`layout/line_break.rs`): lines wrap where their content passes the limit while
they keep their max advance (alignment, hanging white space). blitz-dom sets it for `text-wrap-style: balance`.

`TextStyle::dictionary_breaks` (`style/mod.rs`, `StyleProperty::DictionaryBreaks`, `resolve/mod.rs`, `analysis.rs`):
`false` asks parley_engine for no dictionary breaks in the style's text (CSS `word-break: manual`).

## `@font-face` `size-adjust` and metrics overrides (WPT css-fonts, round 3 lane F)

`TextStyle::font_size_adjusted` (`style/mod.rs`, `StyleProperty::FontSizeAdjusted`, `resolve/mod.rs`,
`shape/mod.rs`): `true` where CSS `font-size-adjust` sets the size; items split on it and tell parley_engine
(`ShapeOptions::face_size_adjust`) not to apply a face's `size-adjust`, which `font-size-adjust` cancels (it fixes
a metric of every font). `layout/style_metrics.rs`: the strut's first available font has its `@font-face`
metrics (`FontMetrics::from_font_instance` applies them), without `size-adjust` under `font-size-adjust`.

## Automatic `opsz`, `font-language-override` (WPT css-fonts, round 3 lane F)

`TextStyle::auto_optical_size` and `TextStyle::language_override` (`style/mod.rs`, `StyleProperty`,
`resolve/mod.rs`, `shape/mod.rs`): whether the first of the style's font variations is the automatic `opsz` (CSS
`font-optical-sizing: auto`), and the OpenType language system tag to shape with; items split on both and pass them
to parley_engine (`ShapeOptions::auto_opsz`, `ShapeOptions::language_override`).

## Updating or dropping the patch

Copy the published crate from `~/.cargo/registry/src/*/parley-<version>` and re-apply
`UPSTREAM.patch`, or delete this directory and the `[patch.crates-io]` entry when upstream caches
builds itself.

## `text-spacing-trim` and `text-autospace` (WPT round 3, lane TS)

- `style/mod.rs` (`TextSpacingTrim`, `TextAutospace`, `StyleProperty::{TextSpacingTrim, TextAutospace}`),
  `resolve/mod.rs`, `layout/mod.rs` (`Style::text_spacing_trim`): the two CSS Text 4 properties per style.
- `shape/mod.rs`: items split where a style's trimming changes; each item tells parley_engine how its fullwidth
  punctuation is trimmed (`ShapeOptions::spacing_trim`) and whether an atomic inline sits before or after it
  (`isolated_before`/`isolated_after`: no punctuation pair across it). parley_engine applies the font's `halt` where
  punctuation meets punctuation (its README).
- `layout/line_break.rs` (`line_start_trim`, `line_end_trim`, `LineState::{start_trim, end_trim,
  has_inline_content}`), `layout/data.rs` (`LayoutData::edge_clusters`): a line's first atom, when it is fullwidth
  opening punctuation, is set half-width (`trim-start`, `trim-both`, `trim-all`; `space-first` except on a block's
  first line and after a forced break) or back full-width (`normal`, after punctuation that shaping trimmed it
  against): the line measures it so and, when committed, moves its glyph and changes its advance
  (`ShapedText::shift_cluster`). Closing punctuation that does not fit is set half-width when the line then fits and
  ends with it (Blink's allow-end; `trim-both` always at a line's end); content appended after it gives the advance
  back. Only closing brackets (`TRIM_CLOSE`: Pe, not full stops, commas or colons) and only where the line wraps after
  them: a paragraph's or forced break's last line that fits only so overflows with the bracket full-width, as in
  Chromium. Each line break starts from the shaped clusters (`restore_edge_clusters`); content widths are measured
  on them too. An invisible formatting character (a bidi control, an empty inline box's strut U+2061) does not start
  a line's content.
- `shape/autospace.rs`, `layout/data.rs` (`LayoutData::autospace`, `trailing_autospace`): `text-autospace` adds 1/8 of
  the style's font size between Wide characters (ideographs, kana, Hangul) and Narrow ones (letters, marks, numerals;
  Conditional punctuation such as `!` and `#` when the block's language is Chinese), by UTR #59's East_Asian_Spacing
  (parley_engine's `east_asian_spacing`); marks take their base's class, atomic inlines and out-of-flow boxes
  separate. The space goes after the cluster before the pair's second character, or to the right edge of
  right-to-left text before left-to-right text (Blink's `TextAutoSpace` and `ApplyTextAutoSpacing`). A line that
  ends after such a cluster drops its space (it fits if it would without the space).

Not done: trimming in `ContentWidthsMeasurer` (min/max-content widths count the shaped widths), vertical
`vhal`/`vchw` (pyro shapes vertical text horizontally, so `halt` serves), `text-spacing` (the shorthand Chromium does
not ship either). Covered by `crates/pyro-render/tests/text_spacing.rs`.

## `text-justify` (WPT round 3, lane TS)

- `style/mod.rs` (`TextJustify`, `StyleProperty::TextJustify`), `resolve/mod.rs`: CSS `text-justify` per style.
- `shape/justify.rs`: each character's justification opportunities, as Blink's `ShapeResultSpacing` finds them:
  `auto` before and after each CJK character (once between two of them, none twice after a space), `inter-character`
  (`distribute`) between all characters, `none` none at all (a word separator under it is none either);
  parley_engine's `CharacterFlags::{is_no_justify, expands_before, expands_after}`.
- `layout/line_break.rs` (`append_atom_to_line`, `hanging_whitespace`, `LineState::content_start`),
  `layout/spacing.rs` (`Justification::content_start_cluster`, `EffectiveSpacing::gaps`): a line counts them with its
  word separators and leaves out the one before its first character and those after its last atom (justification
  stops at that atom's start, as for word separators); justification adds its space there. Invisible formatting
  characters (bidi controls) are passed over; cursive scripts (Arabic) get no `inter-character` space between letters. Upstream justified only at word separators, so CJK lines (no spaces) stayed
  start-aligned. Covered by `justified_cjk_text_spreads_between_characters` in
  `crates/pyro-render/tests/text_spacing.rs`.

## Wrapping where `white-space` changes (WPT round 3, lane TS)

`layout/line_break.rs` (`wraps_after`, `LineState::last_char`): whether a soft wrap opportunity between two atoms of
different `text-wrap-mode` is taken follows Chromium: after white space by the white space's own style; after
anything else by its own style or, where elements around it end at the opportunity, by the style of the element
around both (`<span nowrap>国</span>国` and `<span nowrap>国</span><span nowrap>国</span>` wrap between the two in a
block that wraps; `国<span>国</span>` in a `nowrap` block does not). The breaker used the previous atom's mode alone.
Covered by `white_space_changes_wrap_as_in_chromium` in `crates/pyro-render/tests/text_spacing.rs`; WPT
`white-space-wrap-after-nowrap-001`.
## `text-fit` (WPT round 3, lane TS)

- `style/mod.rs` (`TextFit`, `TextFitKind`, `TextFitTarget`), `layout/layout.rs` (`Layout::set_text_fit`,
  `Layout::text_fit_block_scale`): CSS Text 5 `text-fit` for a layout, as Blink does it by default (paint-time
  scaling): lines are broken at the text's own size, then each line's text is scaled to fill it. `per-line` and
  `per-line-all` scale a line by its own factor (Blink's `LineFitter`: what its inline boxes leave over its text;
  lines within two pixels of their width, and with `per-line` a block's last line and lines before a forced break,
  are left alone); `consistent` scales every line by the block's factor, which blitz-dom measures with
  `text_fit_block_scale` on the lines broken without one (Blink's `MeasurePerBlockScale`) and sets before breaking
  again. The `<percentage>` limit bounds the factor.
- `layout/line_break.rs` (`fit_line`, `rescale_box_metrics`), `layout/style_metrics.rs` (`scale_style_metrics`,
  `StyleMetrics::{font, annotation}`), `layout/data.rs` (`LineData::text_fit`, `LayoutData::line_style_metrics`):
  a committed line takes the scaled advance (inline boxes, span edges and letter or word spacing given as lengths
  keep their size) and span boxes at the scale (font metrics scaled, line heights resolved again unless lengths,
  emphasis-mark space scaled), which `Line`'s span accessors read.
- `layout/run.rs`, `layout/cluster.rs`, `layout/line.rs`, `layout/spacing.rs` (`Spacing::{fit, fixed}`,
  `SpacingScales`, `StyleProperty::SpacingScales`): a run's font size, font metrics (`Run::font_metrics` returns
  them by value now), advance, glyphs and clusters are at its line's scale (`Run::text_fit_scale`); letter and word
  spacing that are percentages scale too. A break with `text-fit` lines is not resumed.

Covered by `text_fit_scales_lines_to_their_width` in `crates/pyro-render/tests/text_spacing.rs`; WPT
`css-text/text-fit`.

## Bidi side of out-of-flow boxes (WPT css-position, round 3 lane P)

`PositionedInlineBox::is_rtl` (`layout/line.rs`): whether the level the box resolved to (as U+FFFC) is right-to-left.
blitz-dom puts an inline-level absolutely positioned box on the start side of its place in that direction (Blink's
`InlineItem::Direction()`): Latin text in a right-to-left paragraph runs left to right, and so does the box after it
(WPT `static-position/htb-rtl-*`, `vlr-rtl-*`, `vrl-rtl-*`).
- `src/layout/data.rs` (`ContentWidthsMeasurer`): zero-advance clusters at the start of a line (an empty text item
  before an atomic inline) are no content, so the wrap opportunity before the box after them is not taken and the
  first line's text indent adds to the box (WPT `css/CSS2/text/text-indent-intrinsic-001`); a line kept from wrapping
  while its running width is negative counts its content only, not a negative text indent (`line_indent`; WPT
  `text-indent-intrinsic-003/004`). Covered by `crates/pyro-render/tests/css2_intrinsic_and_hints.rs`.
- `src/layout/line_break.rs` (`wraps_after`, `LineState::after_box`): an atomic inline counts as a character of the
  span around it (`parent_style_index`): whether the line may wrap before it is decided as before text, and there is
  a soft wrap opportunity after it that the next atom's `wraps_after` takes, so images in two adjacent `nowrap` spans
  wrap between them in a block that wraps (WPT css-text `line-breaking-030/031`).
- `src/resolve/tree.rs` (`PendingWhitespace::segment_break`): a collapsible white space sequence holding a segment
  break next to U+200B ZERO WIDTH SPACE is removed (CSS Text 4 § 4.1.3), across inline box boundaries and
  out-of-flow boxes (WPT `seg-break-transformation-018/019`). Both covered by
  `crates/pyro-render/tests/text_breaks_bidi_paragraphs.rs`.
- `src/layout/line_break.rs` (inline boxes): a box after nothing but span start edges (`!has_inline_content`) is
  at the line's start: it overflows instead of wrapping to leave an empty line (WPT css-text
  `text-indent-overflow-ref`, a 200px start margin in a 200px block).
- `src/layout/whitespace.rs` (`is_collapsible`): collapsible white space is spaces, tabs and segment breaks; a form
  feed is a control character (WPT `control-chars-00C`).
- `src/resolve/tree.rs` (`pushed_span_edge`, `push_empty_box_strut`), `src/builder.rs`: white space pending before a
  span's start edge is no longer committed there: it collapses with the white space after the edge, and goes before
  the edge (and an empty box's strut) only if content follows; at a line's or paragraph's end it is removed and the
  edges stay next to the content before it (WPT css-text `line-edge-white-space-collapse-001`). An empty box without
  edges keeps its strut next to the content before it (`line-break-anywhere-and-white-space-004`). Covered by
  `white_space_ending_a_line_leaves_the_span_edges_after_it_at_the_content`.
- `src/shape/mod.rs` (`shifted_span`): text is shaped apart on either side of the edge of a span that `vertical-align`
  shifts, nested spans included (CSS Text 3 § 7.3; WPT css-text `boundary-shaping-002/006`: no `ffi` ligature across a
  raised `f`).

A lone word joiner committed as text (the strut blitz-dom pushes for a line of atomic inlines) is no content for
white space processing: a collapsible space after it at the start of the paragraph is still removed (it was kept
after an inline box's start margin; WPT css-flexbox `grandchild-span-height`).

An inline box that does not fit at the start of a line marks a wrap opportunity after it only where wrapping is
enabled: under `white-space: pre` the text after it stays on its line (WPT css-overflow `text-overflow-009`).
- `style/mod.rs`, `layout/style_metrics.rs` (`shift_from_parent`, lane IT, round 3): `AlignmentBaseline::TextOver`,
  `TextUnder` and `XMiddle` align a span's text-over / text-under / x-middle baseline (its font's ascent, descent,
  half x-height) with its parent's (css-inline-3 `alignment-baseline` / `dominant-baseline`); inline boxes align
  with the first two as with `TextTop` / `TextBottom`, and stay on the baseline for `XMiddle`.
- `layout/line_break.rs` (`reset_line`, `rescale_box_metrics`; lane SP): `Layout::set_line_height_quirk` (Quirks
  Mode §3.3): the root span box counts on a line only once text adds it; a line of inline boxes alone is their height.

## Round 4 lane A (css-text, css-inline)

- `word-break: auto-phrase` (`StyleProperty::PhraseBreaks`, `TextStyle::phrase_breaks` with `WordBreak::KeepAll`;
  `analysis.rs` passes `LineBreakConfig::phrases`): parley_engine marks phrase breaks and `normal`'s other
  opportunities as phrase fallbacks (`CharacterFlags::is_phrase_fallback`). `layout/line_break.rs`
  (`BreakerState::phrase_boundary`): a line with no regular opportunity that fits breaks at its last phrase fallback
  before any emergency break, so a phrase that does not fit breaks as under `normal` (Blink's retry of the line).
  Min-content widths see only the phrase breaks. Soft hyphens under `auto-phrase` are phrase fallbacks too.
- `analysis.rs` (`no_soft_hyphen_breaks`): a `SoftHyphen::NoBreak` style (`hyphens: none`) is no soft wrap
  opportunity after its soft hyphens, so min-content widths keep the word whole.
- `layout/line_break.rs` (`add_text_boxes`, `append_atom_to_line`): under the line height quirk text adds only the box
  of its own style (an inline box without text of its own adds nothing, as in Blink), and a line break counts only on
  a line without other content: blitz-dom gives a quirks-mode `<br>` its own line height, so a `<br>` alone sets its
  line's height and one after text adds nothing (WPT css-inline `br-line-height-*-quirks`).
- `builder.rs`, `layout/data.rs` (`paragraph_levels`, `level_at`), `layout/alignment.rs`, `layout/line_break.rs`
  (`reset_trailing_whitespace_level`, `hanging_whitespace`): each paragraph of an `Auto` base direction (CSS
  `unicode-bidi: plaintext`) aligns and hangs its lines in its own direction (WPT css-text `text-align-start-016`,
  `-end-016`, `bidi-lines-001`). `Layout::is_rtl` stays the first paragraph's.

- `layout/line_break.rs` (`add_text`), `layout/line.rs` (`LineMetrics::invisible`): an empty inline box's strut
  (U+2061, `CharacterFlags::is_empty_box_strut`) adds the box's metrics but is no content, so a line of empty inline
  boxes alone is an invisible line box (height 0; blitz-paint paints none of its boxes). `Layout::tab_stops` reads
  back what `set_tab_stops` set.
- `::first-line` in layout (`builder.rs` `TreeBuilder::set_first_line`, `resolve/tree.rs` `apply_first_line`,
  `LayoutData::first_line_root`, `Line::root_style`): every style gets a first-line copy (appended, parents first)
  whose font size scales by the first line's over the root's and whose line height, family, weight, style and
  letter/word spacing take the first line's where they are the root's; text before the given byte end takes the
  copies. The root's copy is its own parent and a root span box in `resolve_style_metrics` (the first line's
  strut, `reset_line`); `Line::root_style` names it on line 0 for trim edges and struts.

Covered by `crates/pyro-render/tests/text_inline_round4.rs` and `soft_hyphens.rs`.
- `layout/alignment.rs` (`align`, round 4 lane D): right-, end- and centre-aligned lines take their content width rounded
  up to a layout unit (1/64 CSS px), as Blink's snapped text item widths: such a line starts where a shrink-to-fit box
  of the same text does (WPT CSS2 `positioning-float-002`, `float-applies-to-008`). Fallback font runs share a snapped
  width within their source style and shaping segment; script or bidi segment boundaries start a new width.
- `layout/layout.rs` `Layout::set_central_baseline`, `layout/style_metrics.rs` `inline_box_placement`, `layout/line.rs`
  `inline_box_top` (round 4 lane F): lines of vertical writing modes whose text is not sideways align on the central
  baseline (Blink's `kCentralBaseline`). An in-flow box marked `InlineBox::central` (a new field) has its central baseline
  in `baseline`: baseline alignment puts it on the middle of the parent span's content area (half of its ascent minus
  descent over its alphabetic baseline, added after the quantized offset: where a zero line height's strut and the line's
  dominant baseline are); other alignments take the box's synthesized alphabetic baseline (its under edge), as before.
  Boxes not marked keep their alphabetic baseline. Text keeps its
  alphabetic geometry (the strut's line-height box is the same around both). WPT css-inline
  `initial-letter-raise-initial-vlr/-vrl`, `initial-letter-sunk-initial-vlr`; `crates/pyro-render/tests/vertical_lines_and_controls.rs`.
- `layout/line_break.rs` (round 4 lane F): a line that wraps inside a run keeps no legacy `kern` pair across its end:
  HarfBuzz splits a pair between the two glyphs (half on the first's advance, half on the second's offset and advance;
  parley_engine `ShapedText::legacy_kern_across` recovers both from the `hmtx` advance, for fonts with a `kern` table and
  no `GPOS`), and both glyphs lose their parts (`shift_edge_cluster`, restored before the next break). Blink shapes line
  edges again where shaping was not safe to break, so its wrapped lines start at the content edge (macOS Times and
  Helvetica). WPT CSS2 `bidi-002` (RLO run broken after a space), css-text `hyphens-auto-001` (space|W pairs).
- Round 4 lane F, `shape/upright.rs` + `StyleProperty::Upright`: upright glyphs (CSS `text-orientation: upright`) of a font without vertical metrics advance by the font's height (ascent + descent, HarfBuzz's default vertical advance), their hyphens too (WPT css-values `ch-unit-002`, `-011`).
- Round 4 lane S4, `layout/line.rs` `GlyphRun::vertical_align` and `GlyphRun::edge_aligned`: a run's own
  `vertical-align`, and whether its span or one around it is aligned by an edge of its box (`top`, `bottom`,
  `text-top`, `text-bottom`), for blitz-paint's runs on a central baseline. WPT css-writing-modes `vertical-alignment-*`.

## Font selection: characters HarfBuzz shapes in a font without them (WPT round 4, lane S1)

`shape/mod.rs` (the coverage closure of font selection, `hidden_default_ignorable`): a font covers U+2011 NON-BREAKING
HYPHEN when it has U+2010 HYPHEN, and covers the default-ignorable code points HarfBuzz hides, so they keep the font
as in Blink (harfrust draws U+2011 as the font's U+2010 and hides the ignorables). Variation selectors, ZWJ, the
Mongolian variation selectors and U+00AD are left out: they choose glyphs and fonts. WPT css-text
`line-break-anywhere-overrides-uax-behavior-011/013/014`. Covered by `crates/pyro-render/tests/font_coverage_hidden.rs`.

## Baseline offsets round halves up (WPT round 4, lane S1)

`layout/style_metrics.rs` (`round_half_up`): quantized baseline offsets of span boxes and inline boxes round halves up
(towards positive infinity), as Blink snaps a layout position to a pixel, not away from zero: an empty inline-block
with `vertical-align: -7.5px` and `margin-bottom: 7.5px` sits on the baseline (WPT CSS2
`visudet/inline-block-baseline-011`, `-014`). Covered by `a_negative_half_pixel_shift_rounds_up` in
`crates/pyro-render/tests/alignment_baseline.rs`.

`layout/layout.rs` (`Layout::set_unwrapped_max_advance`): updates `layout_max_advance`, each line's `inline_max_coord`, and recorded `line_starts` when blitz-dom skips line breaking because no line wrapped and every line still fits within the new `max_advance`.

`build_cache.rs` (`BuildCache::get_borrowed`), `builder.rs` (`build_into_layout`): zero-allocation borrowed lookup in `BuildCache` before constructing `BuildKey`, avoiding `String` and `Vec` heap allocations on cache hits; skips the `in_flow` inline-box glue scan when all inline boxes are span edges.

`layout/data.rs` (`LayoutData::shaped_text`, `LayoutData::clone_from_cached`), `builder.rs` (`build_into_layout`), `shape/`, `layout/line_break.rs`: wrap `LayoutData::shaped_text` in `Arc<ShapedText>` with copy-on-write `shaped_text_mut()` at rare mutation sites, and add `clone_from_cached()` so `BuildCache` hits share immutable shaped text in O(1) and skip cloning `styles`, `inline_boxes`, and empty line vectors.
