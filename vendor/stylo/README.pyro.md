# stylo 0.24.0, patched

This is the published `stylo` 0.24.0 crate (crates.io, servo/stylo commit
`32359dc3f17780ee269980cb7a3a7f8597a1dc0e`; Blitz main still pins 0.23.0), used through `[patch.crates-io]` in the
workspace `Cargo.toml`. License: MPL-2.0, as upstream. Only `.cargo_vcs_info.json`, `.cargo-ok` and
`Cargo.toml.orig` were left out of the copy. `UPSTREAM.patch` is the whole diff against the published
crate (`diff -ruN`).

## The change

- Container-relative lengths, including those inside math functions, are invalid in computationally independent typed initial values. Ordinary declarations can still use them; viewport units keep their existing behavior.

- Servo exposes the `page` property and the `size` and `page-orientation` descriptors through the style system. The latter two remain restricted to `@page`. This does not implement named-page pagination or rotated print output.

- The six standard system-font shorthands resolve through the Servo device font provider for both cascade and interpolation. Internal Gecko keywords remain Gecko-only.

- Gap decoration inset offsets are signed length-percentages or `overlap-join`. Row and column cap and junction offsets participate in the cascade and animation. The inset shorthands expand into those same eight longhands. This is style-system support, not gap-decoration painting.

- `values/specified/counters.rs`: `counter()` and `counters()` parse after the `/` of `content` (the
  alternative text, CSS Content 3 § 2.1), as in Chrome. Upstream dropped the whole declaration
  (`content: "" / counter(x)` computed to `none`, so no box and no alternative text). blitz-dom
  evaluates them next to the content (`layout::counters::Walk::alt_content`) for the accessible name.

- `rule_cache.rs`, `properties/helpers.mako.rs`: a style that inherits a reset property explicitly
  (`inherit` on a non-inherited property) stays in the rule cache when the property is one of
  `box-sizing`, `baseline-shift`, `baseline-source` and `alignment-baseline`: the parent's value is
  recorded as a cache condition (`InheritedReset`), as font-size and writing-mode already are, and a
  cached style serves an element whose parent has the same value. Upstream made such styles
  uncacheable. `*, ::before, ::after { box-sizing: inherit }` (MUI's CssBaseline and many resets) is
  on every element, and the UA's `td, th, tr { vertical-align: inherit }` on every table cell, so the
  rule cache was nearly dead on such pages: 195 hits of 46218 lookups on a ToS invoice (80% after),
  5.5% on a long ToS CMR (71% after). The computed values are the same (44 ToS PDFs byte-identical).

- `properties/longhands.toml`, `properties/shorthands.toml`: `break-before`, `break-after` and
  `break-inside` (and the legacy `page-break-*` shorthands) are parsed and computed for servo too
  (upstream: gecko only). pyro-render's PDF output reads them to place page cuts of paper-cut
  documents. Nothing else reads them; computed values of other properties are unchanged.

- `properties/longhands.toml`, `properties/shorthands.toml`, `properties/shorthands.rs`, `values/*/animation.rs`:
  the interest invokers' `interest-delay-start` and `interest-delay-end` longhands (`normal | <time [0s,∞]>`,
  initial `normal`, interpolated as times and clamped at 0s, `normal` against a time discrete) and the
  `interest-delay` shorthand (one or two values, the end copying the start), as Chrome ships them
  (WPT html/semantics/interestfor). Upstream stylo has none.
- `servo/selector_parser.rs`: the `:interest-source` and `:interest-target` pseudo-classes (own block next to
  `TARGET_CURRENT`: the Servo-unused media bits `BUFFERING` and `STALLED` stand for them), and `:granted` (a
  permission element whose permission is granted: `SEEKING`).

- `properties/longhands.toml`: `margin-trim` is parsed and computed for servo too (upstream: gecko
  only), with `rebuild_box` restyle damage. Taffy's block layout reads it through stylo_taffy
  (vendor/taffy/README.pyro.md).

- `properties/longhands.toml`, `properties/shorthands.toml`: `scroll-margin-top`, `-right`, `-bottom`, `-left`,
  `-block-start`, `-block-end`, `-inline-start`, `-inline-end` and the `scroll-margin`, `scroll-margin-block` and
  `scroll-margin-inline` shorthands are parsed and computed for servo too (upstream: gecko only, so the declarations
  were dropped and `getComputedStyle(el).scrollMarginBottom` read `""`). They are not inherited and make no
  restyle damage beyond a repaint. pyro-dom's `getComputedStyle` answers them from Stylo (lengths in px, `var()`,
  `em`/`rem`, `@media`, logical sides by writing mode); nothing reads them for scrolling yet. `scroll-padding-*` is
  still gecko only.

- `properties/longhands.toml`, `properties/shorthands.toml`: `contain-intrinsic-width`, `-height`,
  `-inline-size`, `-block-size` and the `contain-intrinsic-size` shorthand are parsed and computed for servo
  too (upstream: gecko only), with `rebuild_box` restyle damage. blitz-dom's layout reads them for boxes
  with size containment (vendor/blitz-dom/README.pyro.md).

- `values/specified/box.rs`: `break-before` and `break-after` also take `avoid-page` and
  `avoid-column`, as the spec has them (upstream has only `avoid`, and drops the declaration).
  `page-break-*` still rejects them.

- `properties/longhands.toml`, `properties/counted_unknown_properties.py`: `orphans` and `widows`
  are added (upstream has neither; both were counted unknown properties), inherited, in
  `inherited_text`. Both interpolate as positive integers. pyro-render's PDF output reads them to place page cuts of paper-cut documents.

- `stylist.rs`, `style_resolver.rs`: each origin's `CascadeData` also files its single-level
  `::before`/`::after` rules that declare `content`, `display` or `animation-name` (on the
  block's longhand set, so `all`, `var()` and CSS-wide keywords count; `content: normal | none`
  and `animation-name: none` do not, so pyro's UA
  `*::before, *::after { animation: none !important }` stays out) in a second pair of
  `SelectorMap`s, filled by `add_styles` next to `normal_rules` and cleared with it.
  `match_pseudo` (unvisited pass, not `PseudoElementResolution::Force`) matches only those first
  and returns `None` when none matches: every other rule leaves `content` at `normal` without
  setting `DISPLAY_OR_CONTENT_DEPEND_ON_INHERITED_STYLE`, so the matched and cascaded style was
  dropped by `eager_pseudo_is_definitely_not_generated` anyway. Universal resets
  (`*, ::before, ::after { box-sizing: ... }`, Tailwind's `--tw-*` block) made every element
  match and cascade both pseudo-elements. Elements that shadow-tree, `::slotted()`, `:host` or
  `::part()` rules for the pseudo-element can reach take the full path. A CSSOM declaration
  edit rebuilds the index with the rules (`RuleChangeKind::StyleRuleDeclarations` is
  `FullyInvalid`); debug builds check, on every skip, that no matched rule could generate a box.

- `invalidation/element/invalidation_map.rs`: `AdditionalRelativeSelectorInvalidationMap::state_dependencies`
  is the union of the element states the relative selector map depends on (every `:has()` argument's
  pseudo-classes), kept as dependencies are added and reset by `clear`. Blitz reads it to tell with one
  flag test that a state change cannot change any `:has()` match before it runs the relative selector
  invalidation (`vendor/blitz-dom/src/has_invalidation.rs`).

- `properties/data.py`: a longhand without an explicit `servo_restyle_damage` gets the damage its `affects` implies
  (`layout` → `rebuild_box`, `overflow` → `recalculate_overflow`, `paint` and `""` → `repaint`). Upstream gave every
  such property `rebuild_box`, so a change of `border-top-color`, `visibility`, `box-shadow`, a border radius, a mask
  or `scrollbar-color` was relayout damage (`RELAYOUT`), and Blitz relaid out and rebuilt boxes for it. Explicit
  annotations are unchanged. `servo/restyle_damage.rs`: `backdrop-filter` (now `recalculate_overflow`) makes a
  containing block for fixed boxes as `filter` does, so a change between none and some stays `RELAYOUT`
  (`augmented_restyle_damage_rebuild_box`). A `mask-image` (now `repaint`) makes a stacking context in Blitz's paint tree
  (`applies_atomic_paint_effect`), so a change between none and some is `REBUILD_STACKING_CONTEXT`
  (`augmented_restyle_damage_rebuild_stacking_context`, `has_mask_image`). Blitz's `compute_layout_damage` runs only on `RELAYOUT`, so this is what
  lets a paint-only restyle of a table cell run no layout (`vendor/blitz-dom/README.pyro.md`, "Paint-only
  restyles run no layout and shape no text").

- `values/specified/effects.rs`, `values/computed/effects.rs`, `values/animated/effects.rs`: `filter` and
  `backdrop-filter` take `url()` for servo too (upstream: gecko only; servo's value type was `Impossible`, so a
  `filter: url(#f)` declaration was dropped). blitz-paint resolves it to an SVG `<filter>` of the document.

- `properties/longhands.toml`, `values/specified/transform.rs`: `transform-box` is parsed and computed for servo too
  (upstream: gecko only), with all five boxes (upstream's servo parser took `border-box`, `fill-box` and
  `view-box`). blitz-dom resolves SVG elements' transforms in it (`vendor/blitz-dom/README.pyro.md`, "The page's
  CSS on inline SVG"), and a CSS box's transform, `transform-origin` and `perspective-origin` against the box it
  names (`Node::transform_reference_box`: the content box for `content-box` and `fill-box`, the border box
  otherwise; "3D transforms flattened").

## Multi-column layout

- `properties/longhands.toml`, `properties/shorthands.toml`, `properties/shorthands.rs`: `column-rule-color`,
  `column-rule-style`, `column-rule-width`, the `column-rule` shorthand and `column-fill` are parsed and computed for
  servo too (upstream: gecko only, so the declarations were dropped). blitz-dom balances columns or fills them by
  `column-fill` (`layout::multicol`), and blitz-paint paints the column rules. `column-rule-width` is not zeroed for a
  `none` or `hidden` style (Gecko does that outside Stylo); blitz-paint draws no rule then.
- `properties/longhands.toml`, `properties/counted_unknown_properties.py`: `-webkit-box-decoration-break` is an alias
  of `box-decoration-break` (`extra_prefixes = ["webkit"]`; it was a counted unknown property, so the declaration was
  dropped), as in Chromium, which supports both. blitz-paint reads the value for `text-decoration-inset` and for the
  shadows and backgrounds of inline boxes broken across lines (`vendor/blitz-paint/README.pyro.md`, "Inline
  fragments and text painting").

## Text decorations and emphasis

- `properties/longhands.toml`: `text-decoration-skip-ink` is parsed and computed for Servo too (upstream: Gecko only);
  blitz-paint skips ink by it. `text-emphasis-style` gives `rebuild_box` damage under Servo (its `affects` is
  `overflow`): Blitz lays its marks out with the text, and they take room in their lines.

## The `filter()` image function

- `values/generics/image.rs` (`GenericImage::Filter`, `GenericFilterImage`, a sixth type parameter for the filter
  function type), `values/specified/image.rs` (`Image::parse_filter_args`), `values/computed/image.rs`:
  `filter(<image> | <string>, <filter-value-list>)` is an `<image>` (Filter Effects 1, "The filter() function";
  upstream has no such image, so the declaration was dropped). It computes its image and filters as each computes
  elsewhere, and serializes as `filter(<image>, <filters>)`. blitz-dom loads the image it filters and blitz-paint
  draws it with the filters. It is accepted in `background-image`, `border-image-source` (and their shorthands) and
  in registered custom properties of `<image>` syntax. `parse_with_cors_anonymous` (`mask-image`, `shape-outside`),
  the new `parse_without_filter` (`list-style-image`, given as its `parse_method` in `properties/longhands.toml`, so
  `list-style` too) and the new `parse_for_content` (`content`; `parse_forbid_none` is unchanged) still reject it, as
  Chromium and Gecko do (neither has `filter()`): blitz-paint draws it in background and border image layers only. A
  marker draws its image as it is, so a `filter()` marker would draw the image unfiltered; a mask of a smoothly scaled
  filtered image seams where the image's edges meet its shadow, so WPT `filter-function-008` (which WebKit, the one
  engine with `filter()`, fails) would stop passing.

## Container queries, typed values

- `stylesheets/rule_parser.rs`, `properties/shorthands.rs`, `properties/shorthands.toml`: `@container` rules
  and the `container` shorthand are parsed for servo too (upstream: gecko only). The shorthand's
  `servo_pref` is `layout.css.container-queries.enabled`: upstream names a pref that no longer exists in
  0.23 (`layout.container-queries.enabled`), which only compiles while the shorthand is gecko-only.
- `stylist.rs`: `Stylist::has_container_queries` tells blitz-dom whether a restyle has container
  conditions to evaluate.
- `values/generics/mod.rs`: `GreaterThanOrEqualToOne` derives `ToTyped` (for `orphans`/`widows`).
- `values/specified/background.rs`: `background-attachment: local` is parsed and computed for servo too
  (upstream: gecko only, so the declaration was dropped). blitz-paint positions and clips such a layer against a
  scroll container's scrolled content.
- `values/specified/background.rs`, `properties/shorthands.rs`: `mask-clip` takes `fill-box`, `stroke-box`,
  `view-box` and `no-clip`, and `mask-origin` the three SVG boxes, for servo too (upstream: gecko only, so the
  declaration was dropped); `background-clip` and `background-origin` still reject them. The `mask` shorthand
  serializes them as Gecko's does. blitz-paint clips and positions mask layers with them.
- `device/servo.rs` (`Device::system_color`): the deprecated system colours `ThreeDHighlight` and
  `ThreeDLightShadow` are `ButtonBorder`, as CSS Color 4 §6.2 maps them (upstream: `ButtonFace`; WPT
  `css-color/deprecated-sameas-018`/`-019`). Test: `deprecated_three_d_colours_are_button_border` in
  `crates/pyro-render/tests/background_images_and_edges.rs`.
- `servo/selector_parser.rs`: `:dir()` is parsed for servo too (`NonTSPseudoClass::Dir`, its identifier
  ASCII-lowercased; upstream servo had no `:dir()`, so a rule using it was dropped). It has no element state flag
  (as `:lang()`), so style sharing revalidates it. blitz-dom matches `ltr` and `rtl` by the element's
  directionality (`vendor/blitz-dom/src/direction.rs`), pyro-dom by its own; any other identifier matches nothing.
  Test: `dir_matches_the_directionality_of_elements` in `crates/pyro-render/tests/direction_text.rs`.

## Moving from 0.22 to 0.23

The patch applied to 0.23.0 with offsets only. Two adjustments: 0.23 names the by-value getters of
non-`Copy` values `slow_clone_*`, so the rule cache's inherited resets (`rule_cache.rs`,
`properties/helpers.mako.rs`) call `slow_clone_box_sizing` and friends; and the `container` shorthand's
pref name above. The `::before`/`::after` index (`stylist.rs`, `style_resolver.rs`) was written
on 0.22 and ported onto 0.23's `stylist.rs` as is.

## Moving from 0.23 to 0.24

The patch applied to 0.24.0 but for one hunk: `:in-range` parses upstream now, so that change is gone.
0.24 lends applicable declarations instead of cloning them (`ApplicableDeclarationBlock<'a>`,
`ApplicableDeclarationList<'a>`), which the `::before`/`::after` index follows:
`Stylist::may_generate_box_for_pseudo` borrows the stylist for the scratch list's lifetime, and the
debug check in `style_resolver.rs` passes its `AnimationDeclarations` by reference. blitz-dom's side of
the move (presentational hints the element owns) is in `vendor/blitz-dom/README.pyro.md`.

`invalidation/viewport_units.rs`: the walk that invalidates styles using viewport units skips an element
that has no primary style yet (blitz-dom gives every element its data up front, so one inserted since the
last cascade, or below `display: none`, has data and no style). The 0.23 copy here had this check;
0.24.0 as published unwraps the primary style (`ElementStyles::viewport_unit_usage`) and panics on a
viewport resize. Test: `a_viewport_resize_with_elements_not_styled_yet` in pyro-render.

`values/specified/box.rs` (`DisplayKeyword::Math`): `display` accepts the `math` inside keyword (`math`,
`inline math`, `block math`; CSS Display 4). On an element that is not MathML it computes to `flow`, which is
how it is kept (pyro lays no MathML out); alone it is inline-level. The declaration was dropped as invalid, so
`display: block math` left a `::before` inline (WPT `display-math-on-pseudo-elements-002`, whose reference a
block-level `::before` in an inline box now renders as a block). Test: `display_math_computes_to_flow` in
`crates/pyro-render/tests/inline_leftovers.rs`.

`values/specified/box.rs` (`Display::RUBY_MASK`, `RUBY_TEXT_MASK`, `DisplayKeyword::Ruby`), `style_adjuster.rs`:
`display` accepts `ruby` (`inline ruby`, `ruby inline`), `block ruby` (`ruby block`) and `ruby-text` in the
servo engine too, as Blink (Chrome 158) does; `ruby-base`, `ruby-base-container`, `ruby-text-container`,
`run-in ruby` and `ruby list-item` stay invalid, as there. Upstream's ruby display values are gecko-only, so the
declarations (and the UA sheet's `ruby { display: ruby }`, `rt { display: ruby-text }`) were dropped. They are
`inline flow` / `block flow` with a pyro bit that only parsing and serialization read: layout sees the inline
or block box (blitz-dom finds `<ruby>` by tag name), and `Display::without_ruby` strips the bit where a
computed value is compared with `Display::Inline` (the writing-mode and text-combine-upright fixups here,
blitz-dom's `wrap-inside` walk, pyro-dom). Blockified, `ruby` is `block ruby` and `ruby-text` is `block`, as in
Chrome. Tests: `crates/pyro-dom/tests/css_display.rs`, `ruby_display_values_compute_as_chrome` in
`crates/pyro-webapi/tests/dom_js.rs`, WPT `css/css-display/parsing/display-{valid,computed}.html`.

`values/specified/box.rs` (`DisplayInside::WebkitBox`, `Display::WebkitBox`, `WebkitInlineBox`, `FlowRoot`),
`properties/longhands.toml` (`-webkit-box-orient`, servo only), `properties/shorthands.toml`
(`-webkit-line-clamp`), `style_adjuster.rs` (`adjust_for_webkit_box`), `properties/computed_value_flags.rs`
(`WEBKIT_LINE_CLAMP_APPLIES`): the legacy line clamp in the servo engine. `display: -webkit-box` and
`-webkit-inline-box`, `-webkit-box-orient` and the `-webkit-line-clamp` shorthand were gecko-only, so their
declarations were dropped and `-webkit-line-clamp` never applied. The servo engine has no legacy box layout:
the adjuster turns the display, before any other fixup, into `flow-root`/`inline-block` for a vertical box (as
Gecko and Blink do for one that clamps) and `flex`/`inline-flex` for a horizontal one, and flags the style when
the box is vertical and has a line clamp; blitz-dom's `layout::line_clamp` clamps the lines of flagged boxes
only. `-webkit-box` is never a computed value. Tests: `crates/pyro-render/tests/line_clamp.rs`, WPT
`css/css-overflow/line-clamp/webkit-line-clamp-*`.

`values/specified/box.rs`, `values/computed/box.rs` (`OverflowClipMargin`): the length of `overflow-clip-margin`
may be negative, as Blink takes it (the clip edge moves inwards; WPT `css-overflow/overflow-clip-margin-016`,
`-017`), where the specification and upstream have a non-negative length. Test:
`crates/pyro-render/tests/overflow_clip.rs`. `properties/longhands.toml`: `overflow-clip-margin` animates
discretely (upstream interpolates its length), as Blink does and as the WPT expects
(it cites csswg-drafts#4441); WPT `css/css-overflow/overflow-no-interpolation.html`.
- `values/specified/text.rs` (`WordBreak::Manual`): `word-break: manual` (CSS Text 4) is parsed for the servo engine.
  blitz-dom lays it out as `normal` without dictionary breaks in Southeast Asian scripts (its README.pyro.md).
  `WordBreak::AutoPhrase`: `word-break: auto-phrase` (CSS Text 4), parsed under the same condition; parley lays it
  out as `keep-all` with phrase breaks (`parley_engine` README.pyro.md).
`values/specified/image.rs` (`Color::has_modern_syntax`): a colour with a missing component
(`rgb(none 255 0)`) is modern syntax, so a gradient with one interpolates in Oklab by default, as in
Chromium (WPT `gradient-eval-004`, `gradient-analogous-missing-components-*`). Stylo's legacy flag says
how the colour serializes. Test: `a_colour_with_a_missing_component_makes_the_gradient_oklab` in
`crates/pyro-render/tests/gradient_stops_image_set.rs`.

`properties/longhands.toml`, `values/specified/basic_shape.rs` (`ClipPath::parse_object_view_box`): the
`object-view-box` longhand (CSS Images 5; `none | inset() | rect() | xywh()`), kept as a `clip-path` value of
`none` or one rectangle, animated discretely. blitz-dom reads it (`util::object_view_box`). Tests:
`crates/pyro-render/tests/object_view_box_embed.rs`.

## `::before::marker`, `::after::marker` (WPT round 3, lane I)

`servo/selector_parser.rs`: `PseudoElement::valid_after_before_or_after` (`::marker`) and `is_before_or_after`,
so the selectors parse (CSS Pseudo-Elements 4 § 4.1); the stylist already keeps such rules by pseudo-element
chain. blitz-dom answers `implemented_pseudo_element` for the boxes (its README).

## `initial-letter: <number> drop | raise` (WPT round 3, lane I)

`values/generics/text.rs` (`GenericInitialLetter::keyword`, `InitialLetterKeyword`), `values/specified/text.rs`:
`initial-letter` takes `drop` or `raise` before or after its size (CSS Inline 3 § 7.2, as Blink); the keyword is
kept for serialization (`1.23 drop`) and `sink` stays 0 then. pyro turns the property on with its pref
(`layout.css.initial-letter.enabled`); blitz-dom lays initial letters out (its README).
## `font-palette`, `palette-mix()`, `@font-palette-values` (WPT css-fonts, round 3 lane F)

- `properties/longhands.toml`: `font-palette` is parsed and computed for servo too, behind
  `layout.css.font-palette.enabled` (upstream: gecko only). blitz-paint draws COLR glyphs in the palette it selects.
- `values/specified/font.rs`: `FontPalette` is an enum: a name (`normal`, `light`, `dark`, `<dashed-ident>`) or
  `palette-mix()` of one or more weighted palettes, including nested mixes. The interpolation space defaults to
  Oklab. Omitted percentages share the remainder; specified math expressions serialize as math until computed.
  Animation mixes unequal endpoints in Oklab, clamping progress to the endpoints. Equal endpoints retain their value.
  `color/mix.rs`: `ColorInterpolationMethod`
  and `HueInterpolationMethod` derive serde, as servo's font style struct needs.
- `values/specified/number.rs` (`Integer::resolve_with_font_size`), `stylesheets/font_palette_values_rule.rs`:
  an `<integer>` of `base-palette` or `override-colors` whose calc() has font-relative lengths
  (`calc(2 + sign(100em - 1px))`) resolves at the initial font size, 16px (CSS Values 4 §6.1.1: a descriptor has
  no element); upstream dropped the declaration. `FontPaletteOverrideColor`'s fields are public, with
  `resolved_index` there and on `FontPaletteBase`.

## Container units for servo (WPT css-images, round 3 lane F)

`values/specified/length.rs` (`LengthUnit::parse_dimension`): `cqw`, `cqh`, `cqi`, `cqb`, `cqmin` and `cqmax` parse
for servo too (upstream: gecko only, so any declaration using them was dropped). They compute against the nearest
size container through `TElement::query_container_size`, as `@container` conditions do (Blitz answers it with
the container's laid-out content box, see blitz-dom's README); without one, against the small viewport.

## `text-spacing-trim` (WPT round 3, lane TS)

`properties/longhands.toml`, `properties/data.py`, `values/specified/text.rs` (`TextSpacingTrim`), `values/specified/mod.rs`,
`values/computed/{mod,text}.rs`: the `text-spacing-trim` longhand (CSS Text 4 § 9.2.1; `normal | space-all |
space-first | trim-start | trim-both | trim-all | auto`), inherited, for the servo engine. blitz-dom passes it to parley,
which trims fullwidth punctuation while shaping and at line edges (their READMEs). `text-autospace` was already there;
pyro turns it on with its pref (`layout.css.text-autospace.enabled`); its initial value stays `no-autospace`, as in
Chromium (whose default is not the spec's `normal`).
## `border-shape` (WPT round 3, lane CB)

`properties/longhands.toml`, `values/generics/basic_shape.rs` (`BorderShapeBox`, `GenericBorderShapeItem`,
`GenericBorderShape`), `values/specified/basic_shape.rs`, `values/computed/basic_shape.rs`: `border-shape: none |
[ <basic-shape> <geometry-box>? ]{1,2}` (CSS Borders 4 § 11) is parsed and computed for servo (upstream has no such
property), boxed, not animated, in the border struct. A shape's box may also be `half-border-box`; an omitted box is
kept as `Default` (serialized as nothing) for blitz-paint to resolve: `half-border-box` for a single shape, the border
and padding boxes for two.

`stylesheets/rule_parser.rs`: `@counter-style` rules are parsed for servo too (upstream: gecko only). blitz-dom reads
their `system: extends` for list markers (its README).
## Pseudo-elements after `::slotted()` (WPT round 3, lane D)

`servo/selector_parser.rs`: `PseudoElement::valid_after_slotted`: `::slotted()` can be followed by `::before`,
`::after`, `::marker` (tree-abiding, CSS Scoping 1 § 3.2.2) and, as in Blink, `::placeholder`,
`::file-selector-button` and `::details-content`; the trait's default (servo's until now) dropped such rules
(WPT css-shadow `slotted-with-pseudo-element`, `slotted-placeholder`). The rule collector already collects the
slotted rules of a pseudo-element. blitz-dom keeps shadow trees' styles (its README).
## Scroll markers and scroll buttons, `content-visibility: auto` (WPT round 3, lane SM)

- `properties/longhands.toml`, `values/specified/box.rs` (`ScrollMarkerGroup`, `ScrollTargetGroup`),
  `properties/data.py`: `scroll-marker-group` (`none | [ before | after ] || [ links | tabs ]`, rebuilds boxes) and
  `scroll-target-group` (`none | auto`) for servo (CSS Overflow 5 § 3.1).
- `servo/selector_parser.rs`: the lazy pseudo-elements `::scroll-marker-group`, `::scroll-marker`, `::column` and
  `::scroll-button(<direction> | *)` (functional: one variant per argument). `::column::scroll-marker` parses
  (`::column` lets `::scroll-marker` follow it as `::before` lets `::marker`). `:target-current` is a state
  pseudo-class (`TARGET_CURRENT`, the Gecko-only `STYLEEDITOR_TRANSITIONING` bit, never set by servo otherwise), so
  are `:target-before` and `:target-after` (`TARGET_BEFORE`, `TARGET_AFTER`: the Gecko-only `DEVTOOLS_HIGHLIGHTED`
  and `REVEALED` bits); `::scroll-marker` and `::scroll-button()` accept state pseudo-classes after them
  (`:target-current`, `:target-before`, `:target-after`, `:enabled`, `:disabled` count as user action states for
  that). A button is element-backed (the UA's `button` rules apply to it).
  `PSEUDO_COUNT` passed 32: `pseudo_none_array` builds its array with `array::from_fn`.
- `stylist.rs`: every `::scroll-button()` rule is filed under `::scroll-button(*)` (`PseudoElement::rule_map_key`)
  and its bucket never matches alone (`has_argument`): the button's node matches the argument against its direction.
  `Stylist::compute_pseudo_node_style` styles a node that is a pseudo-element's box in normal matching mode, so state
  pseudo-classes after the pseudo-element match the node's own state (lazy matching on the originating element
  rejects every selector with one).
- `style_adjuster.rs`: a `::scroll-marker-group` always has layout containment, and size containment unless it is
  absolutely positioned (CSS Overflow 5's recommended `contain: size !important`; Chromium contains its layout too).
  `content-visibility` is parsed for servo; `auto` adds layout, style and paint containment to the computed `contain`
  (every element is taken as relevant to the user: no size containment); `hidden` adds size containment as well
  (round 4 lane S4; blitz-dom skips its contents).
- `style_adjuster.rs` (`adjust_for_author_styled_button`): a button (`button`, `input` of type `button`, `submit`
  or `reset`, `::scroll-button()`) whose border or background an author or user styles has square corners unless
  one rounds them: pyro's UA sheet rounds buttons by 1px for Chromium's native look, which Chromium drops then
  (appearance devolves).
- `style_adjuster.rs` (`adjust_for_backface_in_3d_context`): `backface-visibility: hidden` on an element whose
  layout parent is `preserve-3d` sets `WillChangeBits::FIXPOS_CB_NON_SVG`, so it is the containing block of its
  absolutely and fixed positioned descendants, as in Chromium (round 6 lane paint).
- `servo/selector_parser.rs`: `:has-slotted` and `:has-slotted(<selector-list>)` (CSS Scoping 1 § 3.2.5),
  `NonTSPseudoClass::HasSlotted`, matched by blitz-dom on a slot's flattened slottables (round 6 lane paint).
- `servo/selector_parser.rs`: `:active-view-transition` and `:active-view-transition-type(<custom-ident>#)`
  (css-view-transitions-2), `NonTSPseudoClass::ActiveViewTransition`/`ActiveViewTransitionType`; the state is the
  Servo-unused `DRAGOVER` bit (`ACTIVE_VIEW_TRANSITION_ROOT`), the types a `vt-types=` token pyro-dom writes
  (WPT `css/css-view-transitions` `view-transition-types-*`, `active-view-transition-pseudo-class-match`).
- `servo/selector_parser.rs`: `:lang()` and `:dir()` may follow `::part()` (upstream rejected them after a
  part-like pseudo-element); they are not tree-structural, and Chrome accepts and matches them on the part
  (WPT `css/selectors/invalidation/part-dir`, `part-lang`, `parsing/parse-part`).
- `values/specified/align.rs` (`AlignFlags::FLOW_START`/`FLOW_END`): the `flow-start` and `flow-end` keywords
  (css-align-3) in `<content-position>` and `<self-position>`, serialized, flipped and listed like the others;
  stylo_taffy maps them to `flex-start`/`flex-end` (WPT `css/css-flexbox/alignment/flow-start-flow-end-*`).

blitz-dom generates and lays out the boxes (its README).

## `flow-root list-item` for servo (WPT round 3, lane ID)

`values/specified/box.rs` (`DisplayInside::is_valid_for_list_item`): `flow-root` with `list-item` parses in servo too
(upstream only with the gecko feature), as in Blink: `display: flow-root list-item` is a list item that establishes a
block formatting context (WPT css-display `display-flow-root-list-item-001`).
## `text-fit` (WPT round 3, lane TS)

`properties/longhands.toml`, `values/generics/text.rs` (`GenericTextFit`, `TextFitKind`, `TextFitTarget`),
`values/specified/text.rs`, `values/computed/text.rs`: CSS Text 5 `text-fit`
(`[none | grow | shrink] [consistent | per-line | per-line-all]? <percentage>?`, inherited as in Blink) for servo.
blitz-dom passes it to parley, which scales the lines (their READMEs).

## `::highlight()` and `::target-text` (WPT round 3, lane PX)

- `servo/selector_parser.rs`: the lazy pseudo-elements `::target-text` and `::highlight(<custom-ident>)`. A
  highlight's name is a process-wide id (`highlight_name_id`, `highlight_name`), so `PseudoElement` stays `Copy`:
  `Highlight(u16)` makes the enum carry data, so `index()`/`eager_index()` read the `#[repr(u8)]` tag
  (`discriminant()`) and `from_eager_index` matches instead of transmuting. Every `::highlight()` rule is filed under
  `Highlight(ANY_HIGHLIGHT)` (`rule_map_key`, `has_argument()`); a style for one name is computed lazily with a
  `matching_fn` that compares the name (blitz-dom `BaseDocument::highlight_pseudo_style`). Both apply
  `APPLIES_TO_HIGHLIGHT` properties only.

## `overflow: clip` beside `hidden` (WPT round 3, lane FO)

`StyleAdjuster::adjust_for_overflow` keeps `clip` when the other axis is `hidden` (Blink): that axis neither scrolls
nor keeps a scroll offset. Other mixes still turn `visible` into `auto` and `clip` into `hidden` (WPT css-overflow
`single-axis-overflow-scroll-to-clip`).
## `calc-size()` (WPT round 3, lane LT)

- `values/generics/length.rs` (`GenericSize::CalcSizeAuto`, `CalcSizeFitContent`, `CalcSizeMinContent`,
  `CalcSizeMaxContent`), `values/specified/length.rs` (`Size::parse_calc_size`), `values/specified/calc.rs`
  (`AdditionalFunctions::CALC_SIZE`, `CalcNode::parse_calc_size_calculation`), `values/computed/length.rs`:
  `calc-size(auto | fit-content | min-content | max-content | stretch, <calculation>)` in the `Size` properties (`width`,
  `height`, their logical and min forms). The calculation is kept as a length-percentage whose `size` keyword is
  `100%` (other percentages are rejected), so its percentage basis is the size of the basis: layout resolves it
  against that size (stylo_taffy, blitz-dom). Animation combines calculations with a common intrinsic basis,
  including its bare keyword (the identity calculation) and absolute lengths (basis-independent calculations).
  A `<length-percentage>` or `calc-size()` basis, `any`, `max-*` and ordinary percentages in the calculation
  are not supported. The serializer retains the basis and writes the internal percentage as a multiple of
  `size`, so a CSSOM declaration can be parsed again without changing its meaning.

## Legacy `-webkit-box` alignment and flexing for servo (WPT round 3, lane FO)

`-webkit-box-align`, `-webkit-box-pack`, `-webkit-box-direction` and `-webkit-box-flex` parse for servo.
`adjust_for_webkit_box` makes a horizontal box a single-line flex row (`flex-wrap: nowrap`) aligned by them and sets
`ComputedValueFlags::IS_WEBKIT_BOX`; `adjust_for_webkit_box_child` gives its children `-webkit-box-flex` as flex-grow
and flex-shrink and `align-self: auto` (Blink's `LayoutDeprecatedFlexibleBox`; WPT css-flexbox
`flexbox-safe-overflow-position-006`, `balance/webkit-box-no-balance`).

`values/specified/align.rs`: `anchor-center` parses whatever the anchor-positioning pref says (servo has no
anchor positioning; stylo_taffy lays it out as `center`, which is what it is without a default anchor; WPT css-align
`abspos/align-self-static-position-008`, `justify-self-static-position-001`).

## Updating or dropping the patch

- When upstream has the change: delete this directory and the `[patch.crates-io]` entry.
- To move to a newer stylo: copy the published crate over this directory and apply `UPSTREAM.patch`.

- `values/specified/box.rs`, `properties/shorthands.rs` (lane IT, round 3): servo-only `AlignmentBaseline` variants
  `VerticalAlignTextTop` / `VerticalAlignMiddle` / `VerticalAlignTextBottom`, which the `vertical-align` shorthand
  sets for its `text-top` / `middle` / `text-bottom` (`AlignmentBaseline::from_vertical_align`), so layout can keep
  CSS 2.1's alignments for `vertical-align` and give the `alignment-baseline` longhand css-inline-3's (as Blink
  does). They are never parsed and serialize as the longhand's keywords (`AlignmentBaseline::keyword`, manual
  `ToCss`).
- `properties/data.py` (`PropertyRestrictions.marker`): `::marker` also takes `letter-spacing`, `word-spacing`,
  `line-break`, `word-break`, `overflow-wrap`, `tab-size` and `text-decoration-skip-ink` (CSS Pseudo 4, Blink; WPT
  css-pseudo `marker-word-spacing`, `marker-word-break`, ...).
- `properties/longhands.toml`, `shorthands.toml`, `shorthands.rs`: `-webkit-text-stroke`, `-webkit-text-stroke-width`
  and `-webkit-text-stroke-color` are parsed for servo too (blitz-paint strokes the glyphs).
- `servo/media_features.rs`: servo evaluates the Media Queries 4/5 features it lacked, with Blink's headless answers:
  `color` (8), `color-index`/`monochrome` (0), `grid` (false), `-webkit-transform-3d`, `device-aspect-ratio`,
  `color-gamut` and `(video-)dynamic-range` (sRGB, standard), `prefers-reduced-motion/-transparency/-data` and
  `prefers-contrast` (no preference), `forced-colors`, `inverted-colors`, `overflow-block/-inline` and `update`
  (paged/none under `print`), `display-mode` (browser), `scripting` (enabled). The new names are not static atoms, so
  `MEDIA_FEATURES` is a `LazyLock` (`queries/feature_expression.rs` derefs it).
- `stylesheets/supports_rule.rs`, `font_face.rs`: `font-format()` matches collection/opentype/truetype/woff/woff2 and
  `font-tech()` matches `FontFaceSourceTechFlags::SERVO_SUPPORTED` (features-opentype, COLRv0/v1, variations,
  palettes) for servo (the pref `layout.css.font-tech.enabled` is set by the embedder).
- `stylist.rs`: `CascadeData::counter_style(name)` (embedders resolve counter style names in shadow trees).

Round 4 lane B: `frame-sizing` (css-sizing-4 responsive iframes) for the servo engine: `properties/longhands.toml`,
`values/specified/position.rs` `FrameSizing` (`auto | content-width | content-height | content-block-size |
content-inline-size`, re-exported in the specified and computed value modules, a Copy type in `properties/data.py`).
blitz-dom reads it for iframes.

Round 4 lane G: `overlay` (css-position-4) for the servo engine in `properties/longhands.toml`, of the existing
`TopLayer` type (`none | auto`), discrete. blitz-dom renders a top-layer element there only while it is `auto`.

Round 4 lane G: `AnimationValue::set_longhand_in_style` (helpers/animated_properties.mako.rs), `set_in_style_for_servo`
without a style context (custom properties left as they are): pyro serializes a transitioning element's
`getComputedStyle` from its after-change style with the transition's value in it.
- Custom property changes (`data.rs` `ElementDataFlags::CUSTOM_PROPERTIES_ONLY_CHANGED`, `matching.rs`
  `finish_restyle`, `traversal.rs` `custom_properties_only_recascade`, `properties.mako.rs` helpers): an element whose
  restyle changed its custom properties and no other inherited value marks itself; its children that declare no custom
  property, use no `var()`/`env()`, and have no eager pseudo-elements, visited style, `attr()` references or
  `display: contents` take their old style with the new inherited custom properties instead of cascading again.
  `servo/restyle_damage.rs`: identical style structs compute no damage, and a custom-property-only change adds no
  REPAINT (no paint worklets here; a `var()` whose value changes damages through the computed value). A custom property
  written on a scroller over a 3,000-cell table: 820 → 495 ms per 200 writes (Chromium 472).
- `invalidation/element/relative_selector.rs`: `RelativeSelectorDependencyCollector::insert_invalidation` looks up
  the invalidations it may collapse with through an index by (relative invalidation kind, `SelectorKey`), the two
  things `invalidation_can_collapse` requires equal, instead of scanning every collected invalidation for every
  dependency of every element of an inserted subtree. Same first match (the index keeps insertion order; an update
  keeps the entry's kind and selector). Mounting a 1,089-element lab canvas tile 20 times: 23,950 → 22,008 M
  instructions.
- Round 4 lane F, `values/specified/calc.rs` `parse_angle_percentage_of_turn` + `specified::AngleOrPercentage`: a math function mixing angles and percentages in a conic gradient stop resolves each percentage as that fraction of a full turn (`calc(0deg + 100%)` = 360deg), instead of failing (which dropped the background). WPT css-images `conic-gradient-calc-angle-percentage`.
- Round 4 lane F, `specified::BackgroundClip::BorderAreaText`: `background-clip: border-area text` (either order) parses as one value, the union of the two areas (backgrounds-4), which blitz-paint paints as a text-clip run whose mask also takes in the border area. WPT css-backgrounds `clip-border-area-text`.
- Lane F2 (scroll-driven animations), `properties/longhands.toml` + `shorthands.toml` + `shorthands.rs`: `scroll-timeline-name`/`-axis`, `view-timeline-name`/`-axis`/`-inset`, `timeline-scope` and the `scroll-timeline`, `view-timeline` and `animation-range` shorthands are enabled for the servo engine behind `layout.css.scroll-driven-animations.enabled` (on in pyro), as `animation-timeline` and `animation-range-start`/`-end` were: they parse, cascade and compute (WPT scroll-animations/css parsing and computed-value pages).
- Lane F1 (pyro-wide properties), `properties/longhands.toml` + `shorthands.toml` + `shorthands.rs`: properties that were `engine = "gecko"` now parse, cascade and compute for the servo engine too. They are:
  - scroll snapping and padding: `scroll-padding-*` (and its shorthands), `scroll-snap-type`/`-align`/`-stop`, `scrollbar-gutter`, `overflow-anchor`;
  - UI: `accent-color`, `resize`;
  - motion path: `offset-position`/`-distance`/`-rotate`/`-anchor` and the `offset` shorthand;
  - shapes: `shape-outside`/`-margin`/`-image-threshold`;
  - SVG paint: `paint-order`, `stop-color`/`-opacity`, `flood-color`/`-opacity`, `lighting-color`, `marker-start`/`-mid`/`-end` and the `marker` shorthand, `text-anchor`, `vector-effect`, `clip-rule`, `color-interpolation`(`-filters`), `shape-rendering`.

  The `offset` shorthand serializes nothing while the servo-pref'd `offset-path` is off (pyro turns `layout.css.motion-path.enabled` on). Rendering does not read them yet; `pyro-dom`'s `gecko_only` module still answers `overflow-anchor` and `text-anchor` itself. WPT: css-scroll-snap, css-shapes, css-ui, motion, svg/painting, svg/pservers and css-typed-om parsing and computed-value pages.
- Lane F2, `properties/shorthands.rs` `animation` serialization: a `0s` duration is written (the initial value is `auto`, css-animations-2), so `animation: 0s linear a` round-trips through CSSOM instead of coming back as `auto` (WPT scroll-animations `progress-based-animation-animation-longhand-properties` "animation-duration: 0s").
- Lane F1 (CSS Shapes), `values/specified/basic_shape.rs`: `shape-outside` accepts `path()` (`AllowedBasicShapes::SHAPE_OUTSIDE` gets `PATH`), as Chromium; blitz-dom lays floats out around it. `shape()` stays out until it is laid out too.
- Lane S2 (css-color), `color/mix.rs` `mix_many`: `color-mix()` percentages that sum to zero mix the colors equally into a fully transparent result (css-color-5 "normalize mix percentages": the alpha multiplier is the sum) instead of returning transparent black, as Chromium (WPT css-color `color-computed-color-mix-function`, `color-valid-color-mix-function`).
- Lane F1 (visited styles for servo): `StyleBuilder::pyro_take_visited_dependent` (properties.mako.rs) copies the visited-dependent longhands from the visited style, and records the unvisited ones in `ComputedValuesInner::pyro_unvisited` (inherited values from the parent's, so a link's contents report its unvisited colour); `ComputedValues::pyro_unvisited_view` is the style `getComputedStyle` reports. `StyleAdjuster` calls it after `adjust_for_links` when `IS_RELEVANT_LINK_VISITED` is set. `ComputedValues` grows by 8 bytes (232 → 240). `style_resolver.rs`: only a visited link (`is_visited_link`) or its contents get a visited style. `Stylist::lazy_pseudo_rules`: a probe whose rules match only as visited still gets a style.
- Round 4 lane S4, `style_adjuster.rs` (`adjust_for_text_combine_upright`): `text-combine-upright: all` on an inline
  box in a vertical, not sideways, line becomes an inline-block of `horizontal-tb` writing (so its descendants combine
  with it), 1em by 1em with `line-height` 1em, one centred line (`text-wrap-mode: nowrap`, `text-align: center`);
  blitz-paint compresses text wider than 1em. Not where `text-emphasis-style` is set (the marks of combined text go
  beside it in the vertical line; left upright as before). WPT css-writing-modes `text-combine-upright-*` (+12).
- Round 4 lane S4, css-multicol-2 `column-height` (`auto | <length>`, `values::specified::column` `NonNegativeLengthOrAuto`)
  and `column-wrap` (`auto | nowrap | wrap`, `ColumnWrap`, a `Copy` type in `data.py`) longhands, servo only, behind
  `layout.css.columns.enabled`; `columns` takes `[ / <'column-height'> ]` (serialized when not `auto`); a
  `column-height` other than `auto` makes a multi-column container (`is_multicol`). blitz-dom lays them out.
- Lane S2 (css-color), relative colors and `none`: `color/component.rs` `ColorComponent::to_computed_value`: a channel keyword whose origin component is missing (`none`, or powerless after the conversion into the function's color space) resolves to `none` instead of 0, as Chromium; calc() still reads it as zero. `color/to_css.rs`: legacy sRGB with a missing component serializes as `color(srgb ...)` (which can say `none`) instead of `rgb()` with zeros. `color/color_function.rs` `to_computed_value`: an achromatic legacy sRGB origin read into `hsl()`/`hwb()` keeps hue 0 rather than a missing hue, because pyro's CSSOM keeps inline styles as text and an `hsl()`/`hwb()` origin comes back serialized as `rgb()` (its authored hue would be lost). WPT css-color +241 (`color-computed-none`, `-relative-color`, `-powerless`, `-rgb`, `color-valid-rgb`, ...).
- Lane F1: `appearance` is `affects = "layout"`, servo damage `rebuild_box` (a checkbox or radio of `appearance: none` has no natural size in blitz-dom).
- Lane F1 (keywords, as Chrome): `touch-action` takes `pan-left`, `pan-right`, `pan-up` and `pan-down` (one keyword per axis, `validate_mixed_flags`; `TouchAction` is u16), and `pointer-events` the SVG values (`visiblePainted` ... `all`) and Chromium's `bounding-box` for servo. Hit testing treats them as `auto`, as Chrome does for HTML boxes. `text-wrap-style: pretty` is enabled by pref (blitz-dom and pyro-dom) and laid out as `auto`. `white-space-collapse: preserve-spaces` stays off because Chrome rejects it.
- Lane F2, `mask-border` (css-masking-1 §8): `mask-border-source`, `-slice` (initial `0`), `-width` (initial `auto`),
  `-outset`, `-repeat` and `-mode` (`MaskType`, initial `alpha`) longhands in the svg struct behind
  `layout.css.masking.enabled`, with border-image's types and interpolation; the `mask-border` shorthand
  (`shorthands.rs` `mask_border`: border-image's grammar plus the mode). `BorderImageSlice::zero` and
  `BorderImageSideWidth::auto` in `values/computed/border.rs`. blitz-paint renders it.
- Round 5 (css-color, specified values): `color/parsing.rs` `parse_color_with`, `color/color_function.rs`
  `has_calc_component`, `normalize_plain_components`: a color function without an origin color that has a `calc()`
  component keeps its function form as its specified value, the `calc()`s as they simplify and every other component
  as the number the function resolves it to (percentage against its reference range, angle in degrees, clamped as the
  function clamps), as css-color-4 § 15 and Chromium: `lab(200 calc(50%) 50%)` is `lab(100 calc(50%) 62.5)`. Upstream
  resolved the function in the parser whenever it could (`lab(100 62.5 62.5)`). The legacy `rgb()`, `hsl()` and `hwb()`
  still resolve when their `calc()`s are numbers. `values/specified/color.rs` `Color::to_computed_color`: a function
  that resolves at computed-value time gets the NaN adjustment absolute colors get (it was only done for colors the
  parser had resolved), and a NaN hue of `lch()`/`oklch()` computes to 0. WPT css-color `parsing/color-valid-*`,
  `color-computed-lab`; test `color_functions_keep_calc_in_their_specified_value` (pyro-webapi).

- `properties/cascade.rs` `did_apply_prioritary_property`: a select (`-moz-default-appearance` `menulist` or
  `listbox`) whose appearance is not base leaves the `@appearance-base` subtree it inherited: a select of auto
  appearance nested in one of `appearance: base-select` keeps its auto look, as do its options (Chromium). WPT html
  `customizable-select/base-appearance-inheritance`.
- Round 7 (css-conditional C2): `queries/condition.rs` `QueryCondition::contains_unknown`, `stylesheets/container_rule.rs`
  `ContainerCondition::has_unknown`: a container query with a `<general-enclosed>` (an unknown feature or function)
  selects no query container and never matches (CSS Conditional 5 § 7.1, as Chrome: `(width > 0px) or (foo: bar)` is
  false). Enclosed text with substitution references (`var()`, `attr()`, `env()`) is exempt: it is parsed again at
  match time (`matches_general`). WPT css-conditional `container-queries/query-evaluation`,
  `container-selection-unknown-features`.
- Round 7 (css-conditional C3): `matching.rs` `finish_restyle` (servo): any change of `container-type` (also into a
  size container, or between types) or of `container-name` restyles the element's subtree. Upstream left changes into
  size containment to Gecko's post-layout `UpdateContainerQueryStyles` and gave a name change only
  `RESTYLE_IF_AFFECTED_BY_NAMED_STYLE_CONTAINER`, which size and name-only queries ignore; servo has neither, and
  blitz-dom's post-layout refresh revisits only containers already queried. WPT css-conditional container-queries
  `container-type-invalidation`, `container-name-invalidation`, `comma-separated-invalidation`,
  `query-container-name-dynamic`.
- Round 7 (scroll-state container queries, `scrollable`): `queries/condition.rs` parses
  `scroll-state( <scroll-state-query> )` in `@container` (`QueryCondition::ScrollState`: a condition of
  scroll-state features, or a bare feature, which serializes without parentheses, as Chrome) behind
  `layout.css.scroll-state.enabled` (blitz-dom and pyro-dom turn it on, which also enables
  `container-type: scroll-state`). Its features come from `FeatureType::ScrollState`
  (`container_rule.rs` `SCROLL_STATE_FEATURES`: `scrollable`, keyword `queries/values.rs` `Scrollable`). It
  needs a `scroll-state` container (`FeatureFlags::SCROLL_STATE`) and evaluates against the edges
  `TElement::query_scrollable_edges` gives (`ScrollableEdges`), logical values by the container's writing mode;
  blitz-dom records them per container after layout. `queries/feature_expression.rs` `to_css_unparenthesized`.
- Round 8 (scroll-state `scrolled`, `snapped`, `stuck`): `SCROLL_STATE_FEATURES` grows to four keyword features
  (`scrolled` shares `Scrollable`'s value set, `snapped` is `Snapped`, `stuck` is `Stuck` in `queries/values.rs`; a bare
  feature means not `none`). `ContainerInfo` carries `scrolled` / `stuck` (`ScrollableEdges`) and `snapped`
  (`SnappedAxes`), read through `TElement::query_scrolled_edges` / `query_snapped_axes` / `query_stuck_edges`, whose
  defaults are empty (so `none` matches until the embedder feeds them). WPT css-conditional
  `container-queries/scroll-state/at-container-{scrolled,snapped,stuck}-{parsing,serialization}`.
  `stuck` is fed by blitz-dom (`BaseDocument::set_stuck`, from pyro-dom `Layout::push_stuck`: the sign of each sticky
  offset says which edge holds the box).
- Round 8 (`scrolled` evaluation): blitz-dom's `scroll_state_queries` entry (`tree.rs` `ScrollStateEntry`) holds `scrollable`
  and `scrolled` per container; `scrolled` comes from `BaseDocument::set_scroll_directions` (pyro-dom `Layout` records the
  last direction per axis at each scroll write and pushes it with `push_scroll`), and `scrollable` reads the offsets of
  `set_timeline_scroll` when it has them (a geometry document's nodes carry none). WPT css-conditional
  `scroll-state-scrolled-{hv,wm,multiple-scrollers,programmatic-*}`, `scroll-state-scrollable-change`.
- Round 8 (`snapped` evaluation): `Layout::snapped_keys` (the elements the scroll containers last snapped to, with their x/y
  axes) goes to the geometry source with `push_scroll` (also when only the snap targets changed) and to
  `BaseDocument::set_snapped`; `query_snapped_axes` feeds `ContainerInfo::snapped`. WPT css-conditional
  `scroll-state-snapped-*`, `scroll-state-initially-snapped`. WPT css-conditional
  `container-queries/scroll-state/*scrollable*`, `container-type-scroll-state-*`.
- Round 7 (R-HTML-16r): `queries/feature_expression.rs` `QueryExpressionValue::parse`: a length media feature takes a
  math function that resolves to the number 0 (`calc(0)`) as a zero length, as Blink does. WPT html
  `the-img-element/sizes/parse-a-sizes-attribute-*` (`(min-width:calc(0)) 1px`).
- Round 7 (CSS Color 4 §7): absolute HSL floors negative saturation without clipping extended
  saturation or lightness before serialization. HSL ↔ HWB uses their common sRGB representation
  directly rather than an XYZ round trip. Mix finalization and CSSOM operand storage are unchanged.
- Round 7 (reparse precision): `values/mod.rs` `serialize_specified_dimension`, in `serialize_for_reparse` mode, writes
  a `cubic-bezier()` number (no unit, outside a calc() expression, whose numbers can be f32 simplification results)
  that six significant digits do not give back at its shortest exact `f32` form and flags it as it flags a negative
  zero, so `css_for_reparse` gives the inline style's backing text the easing script set (`cubic-bezier(0, 1.8333334,
  …)`; `cssText` still shows six digits). `generics/easing.rs` `TimingFunction` serializes by hand (as its derive
  did) to hold `EasingSerialization` around the bezier's numbers; `generics/calc.rs` `write_calculation` holds
  `CalculationSerialization`. Chromium samples the curve it parsed. WPT css-transforms
  `animation/transform-composition` (CSS Animations at 1.5).
- Round 7 (margin rules in the CSSOM): `properties/properties.mako.rs` `NonCustomPropertyId::allowed_in_rule`: a
  margin rule parsed on its own, outside its `@page` (Pyro's CSSOM reparses a `CSSMarginRule`'s declarations with the
  rule type `Margin` alone), takes every property, as Chrome's margin rules do (WPT css-page `cssom/margin-002`,
  `parsing/margin-rules-002`). Upstream gives the same answer through an empty intersection with
  `DECLARATION_ALLOWED_TYPES`, but only in release builds: debug builds fail its assertion.
- Round 7 (color mix weights at f64): `color/mix.rs` `ColorMixItem::weight` is f64 (`new` takes any `Into<f64>`), and
  `mix_many` folds, alpha and premultiplied components are computed in f64 from it; `values/animated/color.rs`
  `Color::animate` mixes two absolute colors directly (as `from_color_mix` did, in the animation space). An
  animation's weights `(1 - p, p)` at a huge extrapolated progress (2^31) were (-2^31, 2^31) in f32, summed to 0, and
  the fold skipped the end color. WPT css/filter-effects `animation/filter-interpolation-002` (drop-shadow color at
  2147483648).
- Round 8 lane csslayoutA, small property fixes, as Chrome: `text-orientation` takes `sideways-right` for servo too (an alias of `sideways`, `values/specified/box.rs`); the `columns` shorthand also resets `column-wrap` (to `auto`; not serialized when `column-wrap` is not `auto`); `ruby-overhang` (`auto | spaces`, `none` as an alias of `spaces`; `RubyOverhang`, parsed and computed, nothing lays it out); the computed `resize` keeps `inline` and `block` (`values/computed/box.rs`, no layout reads `resize`); `allowed_in_rule` takes every property in an `@page` rule (`properties.mako.rs`), so `column-count` and `display` stay in its declarations as Chrome's CSSOM keeps them (WPT css-page `cssom/margin-001`).
- Lane animC (animation triggers), `properties/longhands.toml` + `shorthands.toml` + `shorthands.rs`, `values/{specified,generics,computed}/animation.rs`: `animation-trigger` (`none | <dashed-ident> <animation-action>{1,2}`, `AnimationTrigger`), `timeline-trigger-name`/`-source`/`-activation-range-start`/`-end`/`-active-range-start`/`-end` (reusing `TimelineName`, `AnimationTimeline`, `AnimationRangeStart`/`End`; the active range adds `auto` through `TimelineRangeName::Auto`: `TriggerActiveRangeStart`/`End`), `trigger-scope` (a `ScopedName`) and the `timeline-trigger`, `timeline-trigger-activation-range`, `timeline-trigger-active-range` shorthands, behind `layout.css.scroll-driven-animations.enabled`. They parse, cascade and compute; the trigger engine reads them from the computed style.
- Round 9 lane pip, `servo/selector_parser.rs`: `:picture-in-picture` (`NonTSPseudoClass::PictureInPicture`, state `ElementState::PICTURE_IN_PICTURE`, as Chrome's `:picture-in-picture` for the video in Picture-in-Picture; upstream: gecko only). WPT picture-in-picture `css-selector`, `shadow-dom`.
