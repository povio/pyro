use blitz_traits::node_id::NodeId;
use markup5ever::local_name;
use parley::FontFamily;
use style::computed_values::list_style_type::T as ListStyleType;
use style::{
    computed_values::list_style_position::T as ListStylePosition, counter_style::CounterStyle,
};
use stylo_taffy::CopyStyleGetters;

use crate::{
    BaseDocument,
    node::{ListItemLayout, ListItemLayoutPosition, Marker},
    stylo_to_parley,
};

pub(super) const BULLET_FONT_FAMILY: &str = "Bullet, monospace, sans-serif";

pub(super) fn collect_list_item_children(
    doc: &mut BaseDocument,
    index: &mut usize,
    reversed: bool,
    node_id: NodeId,
) {
    use style::selector_parser::PseudoElement;
    use style::stylesheets::Origin;
    let has_author_or_user_marker_rules = doc
        .stylist
        .cascade_data()
        .borrow_for_origin(Origin::Author)
        .has_rules_for_pseudo(&PseudoElement::Marker)
        || doc
            .stylist
            .cascade_data()
            .borrow_for_origin(Origin::User)
            .has_rules_for_pseudo(&PseudoElement::Marker);
    let mut symbol_cache = style::FxHashMap::default();
    collect_list_item_children_inner(
        doc,
        index,
        reversed,
        node_id,
        has_author_or_user_marker_rules,
        &mut symbol_cache,
    );
}

type SymbolMarkerCache =
    style::FxHashMap<(usize, bool, Option<bool>), std::sync::Arc<parley::Layout<crate::node::TextBrush>>>;

fn collect_list_item_children_inner(
    doc: &mut BaseDocument,
    index: &mut usize,
    reversed: bool,
    node_id: NodeId,
    has_author_or_user_marker_rules: bool,
    symbol_cache: &mut SymbolMarkerCache,
) {
    let mut children = doc.nodes[node_id].children.clone();
    // pyro: a `::before` or `::after` box is a list item too (`display: list-item`).
    if let Some(before) = doc.nodes[node_id].before() {
        children.insert(0, before);
    }
    if let Some(after) = doc.nodes[node_id].after() {
        children.push(after);
    }
    if reversed {
        children.reverse();
    }
    for child in children.into_iter() {
        // pyro: the item's number is its `list-item` counter value (`layout::counters`: `value`,
        // `start`, `reversed` and the counter properties); its position in its list without one.
        let number = {
            let node = &doc.nodes[node_id];
            let numbers = &doc.list_item_numbers;
            let pseudo = if node.before() == Some(child) {
                numbers.1.get(&(node_id, true))
            } else if node.after() == Some(child) {
                numbers.1.get(&(node_id, false))
            } else {
                numbers.0.get(&child)
            };
            pseudo.copied().unwrap_or(*index as i32 + 1)
        };
        if let Some(layout) =
            node_list_item_child(doc, child, number, has_author_or_user_marker_rules, symbol_cache)
        {
            let node = &mut doc.nodes[child];
            let element_data = node.element_data_mut().unwrap();
            let inside = matches!(layout.position, ListItemLayoutPosition::Inside);
            // (A marker styled by `::marker` is built again: its style may have changed.)
            let same = layout.style_node.is_none()
                && element_data.list_item_data().is_some_and(|old| {
                    old.style_node.is_none()
                        && old.marker == layout.marker
                        && matches!(old.position, ListItemLayoutPosition::Inside) == inside
                });
            element_data.set_list_item_data(Some(Box::new(layout)));
            if !same {
                marker_changed(node);
            }
            *index += 1;
            crate::util::ensure_stack(|| {
                collect_list_item_children_inner(
                    doc,
                    index,
                    reversed,
                    child,
                    has_author_or_user_marker_rules,
                    symbol_cache,
                )
            });
        } else {
            // Unset marker in case it was previously set
            let node = &mut doc.nodes[child];
            if let Some(element_data) = node.element_data_mut() {
                if element_data.take_list_item_data().is_some() {
                    marker_changed(node);
                }
            }
            // pyro: the list items of a `display: contents` child (a slot's assigned items) are
            // this list's, numbered on (WPT css-lists `counter-list-item-slot-order`); a list
            // element numbers its own (the numbers come from `layout::counters` anyway).
            // pyro: so are those of an inline box (an `ol` with `display: inline`), which its
            // inline formatting context lays out and no construction of its own numbers (WPT
            // css-lists `inline-block-list`).
            if doc.nodes[child].primary_styles().is_some_and(|style| {
                let display = style.get_box().display;
                display.is_contents()
                    || (display.outside() == style::values::specified::box_::DisplayOutside::Inline
                        && display.inside() == style::values::specified::box_::DisplayInside::Flow)
            }) {
                match list_numbering(doc, child) {
                    Some((mut own, own_reversed)) => crate::util::ensure_stack(|| {
                        collect_list_item_children_inner(
                            doc,
                            &mut own,
                            own_reversed,
                            child,
                            has_author_or_user_marker_rules,
                            symbol_cache,
                        )
                    }),
                    None => crate::util::ensure_stack(|| {
                        collect_list_item_children_inner(
                            doc,
                            index,
                            reversed,
                            child,
                            has_author_or_user_marker_rules,
                            symbol_cache,
                        )
                    }),
                }
            }
        }
    }
}

/// pyro: the first index and direction of the numbering a list element (`ol`, `ul`, `menu`,
/// `dir`) starts for its items; `None` for other elements, whose items continue their parent's.
pub(super) fn list_numbering(doc: &BaseDocument, node_id: NodeId) -> Option<(usize, bool)> {
    let el = doc.nodes[node_id].element_data()?;
    match el.name.local {
        local_name!("ol") => Some((
            el.attr_parsed(local_name!("start")).map(|start: usize| start - 1).unwrap_or(0),
            el.has_attr(local_name!("reversed")),
        )),
        local_name!("ul") | local_name!("menu") | local_name!("dir") => Some((0, false)),
        _ => None,
    }
}

/// pyro: a list item whose marker changed (its number, after an item was added, moved or
/// removed before it) is built and laid out again: an `inside` marker is text of its inline layout,
/// and an `outside` one sizes its line.
fn marker_changed(node: &mut crate::Node) {
    node.insert_damage(super::damage::ALL_DAMAGE);
    node.clear_layout_cache();
}

// Return a child node which is of display: list-item
fn node_list_item_child(
    doc: &mut BaseDocument,
    child_id: NodeId,
    number: i32,
    has_author_or_user_marker_rules: bool,
    symbol_cache: &mut SymbolMarkerCache,
) -> Option<ListItemLayout> {
    let node = &doc.nodes[child_id];

    // We only care about elements with display: list-item (li's have this automatically)
    // pyro: HTML § 15.3.13: a `<fieldset>` with `display: list-item` does not generate a list
    // marker (WPT `fieldset-list-item`).
    if node.is_fieldset()
        || !node
            .primary_styles()
            .is_some_and(|style| style.get_box().display.is_list_item())
    {
        return None;
    }

    //Break on container elements when already in a list
    if node
        .element_data()
        .map(|element_data| {
            matches!(
                element_data.name.local,
                local_name!("ol") | local_name!("ul"),
            )
        })
        .unwrap_or(false)
    {
        return None;
    };

    let styles = style::servo_arc::Arc::clone(&*node.primary_styles().unwrap());
    let list_style_type = styles.get_list_style_type();
    // pyro: an inline list item's marker is always inside its inline box (CSS Lists 3 § 3.2; WPT
    // css-lists `inline-list`, `inline-list-marker`).
    let list_style_position = if styles.get_box().display.outside()
        == style::values::specified::box_::DisplayOutside::Inline
        && styles.get_box().display.inside() == style::values::specified::box_::DisplayInside::Flow
    {
        ListStylePosition::Inside
    } else {
        styles.clone_list_style_position()
    };
    // pyro: an outside item's loaded `list-style-image` is its marker; while it loads, when it
    // fails and inside the item (not supported), the `list-style-type` marker is.
    // pyro: inside the item too (a box at the start of its first line, `inline::build`), and
    // at the resolution of an `image-set()` option.
    let resolution = crate::util::image_resolution(&styles.get_list().list_style_image);
    // pyro: a marker image without a natural size (a gradient, an SVG without `width` and
    // `height`) is, as Blink's `ListMarker`, a square of half the font's ascent.
    let font_ctx = doc.font_ctx.clone();
    let default_size = || {
        let provider = crate::font_metrics::BlitzFontMetricsProvider { font_ctx: font_ctx.clone() };
        let font = styles.get_font();
        let ascent = provider.metrics_for(font, font.font_size.computed_size(), ' ').ascent.px();
        Marker::Image { width: ascent / 2.0, height: ascent / 2.0 }
    };
    let image = match node.element_data().and_then(|element| image_marker(element, resolution)) {
        Some(Marker::Image { width, height }) if width.is_nan() || height.is_nan() => Some(default_size()),
        Some(marker) => Some(marker),
        None => matches!(
            styles.get_list().list_style_image,
            style::values::computed::Image::Gradient(_) | style::values::computed::Image::Image(_)
        )
            .then(default_size),
    };
    // pyro: when no author/user `::marker` rule exists (and the item is not in a shadow tree,
    // has no `::marker` animations, no `text-combine-upright`, no `text-transform` override needed,
    // and is not one of the UA-suppressed element tags), only the UA universal `::marker` rule
    // applies (`unicode-bidi: isolate; font-variant-numeric: tabular-nums; text-transform: none;
    // text-indent: 0`). Skipping Stylo pseudo-style cascade and `marker_style_node` slab
    // allocation avoids O(N) cascades, slab nodes, and Parley marker builds on long lists.
    let ua_only_marker = !has_author_or_user_marker_rules
        && {
            use style::dom::TElement;
            let n = &doc.nodes[child_id];
            n.containing_shadow().is_none()
                && n.element_data().is_some_and(|e| {
                    e.sampled_marker().is_none()
                        && !matches!(
                            e.name.local.as_ref(),
                            "geolocation" | "install" | "usermedia" | "camera" | "microphone"
                        )
                })
        }
        && matches!(
            styles.get_inherited_text().text_combine_upright,
            style::values::computed::text::TextCombineUpright::None
        )
        && styles.get_inherited_text().text_transform.is_empty();
    // pyro: the item's `::marker` style, on a node of its own (the marker text's brush), and
    // the marker's `content`: `none` leaves no marker, strings replace it (CSS Lists 3 § 3.2).
    let (marker_style, rule_style) = if ua_only_marker {
        (None, None)
    } else {
        item_marker_style(doc, child_id, &styles)
    };
    // pyro: content that reads other counters is evaluated with the document's counters
    // (`layout::counters`); the first such marker turns that evaluation on.
    let content = match rule_style.as_ref() {
        Some(style) if marker_reads_counters(style) => match doc.marker_texts.get(&child_id) {
            Some(text) => Some(text.clone()),
            None => {
                if !doc.marker_counters {
                    doc.marker_counters = true;
                    doc.marker_counters_pending = true;
                    doc.generated_counters = true;
                    doc.counters_dirty = true;
                }
                None
            }
        },
        Some(style) => marker_content(doc, child_id, style, number),
        None => None,
    };
    let from_content = content.is_some();
    // pyro: a `content` image (`marker_content_image`), loaded in the list-style slot: nothing
    // until it has loaded.
    let content_image = rule_style.as_ref().and_then(|style| single_content_image(style));
    if let Some(url) = &content_image {
        let stored = doc.nodes[child_id]
            .element_data()
            .and_then(|element| element.list_style_images().first().cloned().flatten())
            .map(|data| data.url.as_str().to_string());
        if stored.as_deref() != Some(url.as_str()) {
            doc.flush_image_layers_from_style(child_id, crate::util::ImageLayerKind::ListStyle);
        }
    }
    let image = match &content_image {
        Some(_) => doc.nodes[child_id].element_data().and_then(|element| image_marker(element, 1.0)).map(
            |marker| match marker {
                Marker::Image { width, height } if width.is_nan() || height.is_nan() => default_size(),
                marker => marker,
            },
        ),
        None => image,
    };
    let style_node = marker_style_node(doc, child_id, marker_style.clone());
    let mut marker = match (content, image) {
        (Some(text), _) => Marker::String(text),
        (None, Some(image)) => image,
        (None, None) if content_image.is_some() => Marker::String(String::new()),
        (None, None) => match custom_counter_marker(doc, child_id, list_style_type, number) {
            Some(marker) => marker,
            None => marker_for_style(list_style_type, number)?,
        },
    };
    // pyro: a `::marker` rule's `text-transform` transforms the marker's string; the item's
    // does not reach it (Blink's UA sheet has `::marker { text-transform: none }`).
    if let (Marker::String(text), Some(style)) = (&marker, rule_style.as_ref())
        && doc.style_declares(style, &[style::properties::LonghandId::TextTransform])
    {
        let transform = crate::layout::text_transform::CaseTransform::from_style(style);
        let text = crate::layout::text_transform::TextTransformer::default().transform_alone(text, &transform);
        marker = Marker::String(text);
    }
    // pyro: ASCII digits are tabular unless a `::marker` rule declares `font-variant-numeric`;
    // non-Latin digits (such as Devanagari in Kohinoor) have wider `tnum` glyphs than `<bdi>` text
    // and strip UA `tnum` unless `font-variant-numeric: tabular-nums` is declared or inherited.
    let declares_fvn = rule_style
        .as_ref()
        .is_some_and(|style| doc.style_declares(style, &[style::properties::LonghandId::FontVariantNumeric]));
    let tabular_nums = if declares_fvn {
        None
    } else if matches!(&marker, Marker::String(text) if text.bytes().any(|b| b.is_ascii_digit())) {
        Some(true)
    } else if !styles.get_font().font_variant_numeric.contains(style::values::computed::font::FontVariantNumeric::TABULAR_NUMS) {
        Some(false)
    } else {
        None
    };
    let isolate = !rule_style.as_ref().is_some_and(|style| {
        style.clone_unicode_bidi() == style::computed_values::unicode_bidi::T::Normal
            && doc.style_declares(style, &[style::properties::LonghandId::UnicodeBidi])
    });
    // The marker's text has the pseudo-element's style.
    let text_style = marker_style.as_ref().unwrap_or(&styles);
    let brush = style_node.unwrap_or(child_id);

    let mut annotations = Vec::new();
    let position = match list_style_position {
        ListStylePosition::Inside => {
            // pyro: a symbol marker inside the item is drawn from the bundled bullet font, unless
            // a `::marker` rule sets its `font-family`: then it is text in that font, as
            // `counter(c, square)` is (WPT CSS2 `content-counter-004`). Other `::marker` styles
            // keep the symbol (WPT css-pseudo `marker-word-spacing`, in Ahem).
            if let Marker::Char(symbol) = marker
                && rule_style
                    .as_ref()
                    .is_some_and(|style| doc.style_declares(style, &[style::properties::LonghandId::FontFamily]))
            {
                marker = Marker::String(format!("{symbol} "));
            }
            ListItemLayoutPosition::Inside
        }
        ListStylePosition::Outside => {
            // pyro: blitz-paint paints a disc, circle or square as a shape sized from the item's
            // font (Blink's `ListMarker::RelativeSymbolMarkerRect`), so their layout is a line of
            // that font (always `"x"`). Items sharing the same `ComputedValues` reuse one `Arc`.
            let symbol = matches!(marker, Marker::Char('•' | '◦' | '▪') | Marker::Image { .. });
            let is_rtl = text_style.clone_direction() == style::computed_values::direction::T::Rtl;
            let cache_key = if symbol && marker_style.is_none() {
                Some((styles.raw_ptr().as_ptr() as usize, is_rtl, tabular_nums))
            } else {
                None
            };
            let layout = if let Some(cached) = cache_key.and_then(|k| symbol_cache.get(&k)) {
                std::sync::Arc::clone(cached)
            } else {
                let mut parley_style = stylo_to_parley::style(brush, text_style);
                // pyro: an outside marker is `white-space: pre` whatever its style says, as Chrome's
                // style adjuster makes it (the UA sheet leaves inside markers the item's white-space):
                // its suffix space takes room, as a no-break space of a `content` string does, and
                // it never wraps.
                parley_style.white_space_collapse = parley::WhiteSpaceCollapse::Preserve;
                parley_style.text_wrap_mode = parley::TextWrapMode::NoWrap;
                match tabular_nums {
                    Some(true) => {
                        parley_style.font_features = parley::FontFeatures::List(std::borrow::Cow::Owned(
                            stylo_to_parley::with_tabular_nums(&parley_style.font_features),
                        ));
                    }
                    Some(false) => {
                        parley_style.font_features = parley::FontFeatures::List(std::borrow::Cow::Owned(
                            stylo_to_parley::without_tabular_nums(&parley_style.font_features),
                        ));
                    }
                    None => {}
                }

                // (A `content` string is text in the marker's own font.)
                if let Some(font_family) = font_for_bullet_style(list_style_type).filter(|_| !symbol && !from_content) {
                    parley_style.font_family = font_family;
                }

                // Create a parley tree builder
                let mut font_ctx = doc.font_ctx.lock().unwrap();
                let mut builder = doc.layout_ctx.tree_builder(
                    &mut font_ctx,
                    doc.viewport.scale(),
                    true,
                    &parley_style,
                );
                // pyro: the marker's text is a paragraph of the item's direction (an isolate).
                builder.set_base_direction(if is_rtl {
                    parley::BaseDirection::Rtl
                } else {
                    parley::BaseDirection::Ltr
                });

                match &marker {
                    Marker::Char(_) | Marker::Image { .. } if symbol => builder.push_text("x"),
                    Marker::Char(char) => {
                        let mut buf = [0u8; 4];
                        builder.push_text(char.encode_utf8(&mut buf));
                    }
                    Marker::String(str) => builder.push_text(str),
                    Marker::Image { .. } => {}
                };

                let mut layout = builder.build().0;
                let width = layout.calculate_content_widths().max;
                layout.break_all_lines(Some(width));
                let arc = std::sync::Arc::new(layout);
                if let Some(k) = cache_key {
                    symbol_cache.insert(k, std::sync::Arc::clone(&arc));
                }
                arc
            };
            // pyro: its emphasis marks (`text-emphasis`), drawn as over the item's text.
            if !matches!(
                text_style.get_inherited_text().text_emphasis_style,
                style::values::computed::text::TextEmphasisStyle::None
            ) {
                let mut font_ctx = doc.font_ctx.lock().unwrap();
                annotations.extend(super::inline::build::marker_emphasis(
                    &doc.nodes,
                    &mut doc.layout_ctx,
                    &mut font_ctx,
                    doc.viewport.scale(),
                    brush,
                ));
            }

            ListItemLayoutPosition::Outside(layout)
        }
    };

    Some(ListItemLayout {
        marker,
        style_node,
        position,
        tabular_nums,
        isolate,
        image_gap: if content_image.is_some() { 0.0 } else { 7.0 },
        content_box_subpixel_offset: taffy::Point::ZERO,
        annotations,
    })
}

/// pyro: the URL of the one image a `::marker` style's `content` is, if it is one.
fn single_content_image(style: &style::properties::ComputedValues) -> Option<String> {
    use style::values::computed::{Content, ContentItem};
    match &style.get_counters().content {
        Content::Items(items) => match &items.items[..] {
            [ContentItem::Image(image)] => match crate::util::unfiltered_image(image) {
                style::values::computed::Image::Url(style::url::ComputedUrl::Valid(url, _)) => Some(url.as_str().to_string()),
                _ => None,
            },
            _ => None,
        },
        _ => None,
    }
}

/// pyro: the image a list item's `::marker` `content` is, which it shows instead of its
/// `list-style-image` (`flush_image_layers_from_style` loads it in the list-style slot).
pub(crate) fn marker_content_image(doc: &BaseDocument, node_id: NodeId) -> Option<style::values::computed::Image> {
    use style::values::computed::{Content, ContentItem};
    let node = doc.nodes.get(node_id)?;
    let style = node.primary_styles()?;
    if !style.get_box().display.is_list_item() {
        return None;
    }
    let style = style::servo_arc::Arc::clone(&*style);
    let marker = marker_pseudo_style(doc, node_id, &style)?;
    match &marker.get_counters().content {
        Content::Items(items) => match &items.items[..] {
            [ContentItem::Image(image)] => Some(image.clone()),
            _ => None,
        },
        _ => None,
    }
}

/// pyro: the marker an item's `list-style-image` makes once it has loaded: its natural size.
fn image_marker(element: &crate::node::ElementData, resolution: f32) -> Option<Marker> {
    use crate::node::{ImageData, Status};
    let image = element.list_style_images().first()?.as_ref()?;
    if !matches!(image.status, Status::Ok) {
        return None;
    }
    let (width, height) = match &image.image {
        ImageData::Raster(raster) => {
            let (dx, dy) = raster.shown_density(false);
            (raster.width as f32 / (resolution * dx), raster.height as f32 / (resolution * dy))
        }
        #[cfg(feature = "svg")]
        // pyro: no natural size at all → NaN (the caller's default size).
        ImageData::Svg(svg) => match (svg.intrinsic_width(), svg.intrinsic_height()) {
            (None, None) if svg.viewbox_aspect_ratio().is_none() => (f32::NAN, f32::NAN),
            _ => (svg.tree.size().width(), svg.tree.size().height()),
        },
        _ => return None,
    };
    Some(Marker::Image { width, height })
}

/// pyro: the style of the marker of the list item `node_id` (style `item_style`): its `::marker`
/// style with the values of the animations on the marker (`Element.animate` with `pseudoElement:
/// '::marker'`, `ElementData::sampled_marker`) cascaded on it, none without either; and the
/// `::marker` style alone.
fn item_marker_style(
    doc: &BaseDocument,
    node_id: NodeId,
    item_style: &style::servo_arc::Arc<style::properties::ComputedValues>,
) -> (
    Option<style::servo_arc::Arc<style::properties::ComputedValues>>,
    Option<style::servo_arc::Arc<style::properties::ComputedValues>>,
) {
    let rule_style = marker_pseudo_style(doc, node_id, item_style);
    let style = doc.animated_marker_style(&doc.nodes[node_id], item_style, rule_style.as_ref()).or_else(|| rule_style.clone());
    (style, rule_style)
}

/// pyro: a list item with a `::marker` style node was restyled: the node takes the marker's
/// style as it is now (it inherits from the item's), so paint reads the new colours; a marker
/// that lost its style, or whose `content` changed, is built again with its list.
pub(crate) fn item_restyled(doc: &mut BaseDocument, item: NodeId) {
    let Some(node) = doc.nodes.get(item) else { return };
    let Some(style_node) = node.element_data().and_then(|element| element.marker_style) else { return };
    let Some(styles) = node.primary_styles().map(|style| style::servo_arc::Arc::clone(&*style)) else { return };
    let (style, _) = item_marker_style(doc, item, &styles);
    let content = |style: Option<&style::servo_arc::Arc<style::properties::ComputedValues>>| {
        style.map(|style| style.get_counters().content.clone())
    };
    let old = doc.nodes.get(style_node).and_then(|node| node.primary_styles().map(|style| style::servo_arc::Arc::clone(&*style)));
    let rebuild = style.is_none() || content(old.as_ref()) != content(style.as_ref());
    if style.is_some() {
        marker_style_node(doc, item, style);
    }
    if rebuild {
        let list = doc.nodes[item].parent.unwrap_or(item);
        for target in [item, list] {
            if let Some(node) = doc.nodes.get_mut(target) {
                node.insert_damage(super::damage::ALL_DAMAGE);
                node.mark_damaged();
            }
        }
    }
}

/// pyro: the `::marker` style of the list item `node_id`, when a rule matches its marker.
pub(crate) fn marker_pseudo_style(
    doc: &BaseDocument,
    node_id: NodeId,
    item_style: &style::servo_arc::Arc<style::properties::ComputedValues>,
) -> Option<style::servo_arc::Arc<style::properties::ComputedValues>> {
    use style::selector_parser::PseudoElement;
    use style::shared_lock::StylesheetGuards;
    use style::stylist::RuleInclusion;
    // (Of an element, or of its `::before` or `::after` box: `::after::marker`.)
    let node = &doc.nodes[node_id];
    let pseudo_box = node.parent.is_some_and(|parent| {
        let parent = &doc.nodes[parent];
        parent.before() == Some(node_id) || parent.after() == Some(node_id)
    });
    if !matches!(node.data, crate::NodeData::Element(_)) && !pseudo_box {
        return None;
    }
    let read_guard = doc.guard.read();
    let guards = StylesheetGuards::same(&read_guard);
    doc.stylist.lazily_compute_pseudo_element_style::<&crate::Node>(
        &guards,
        &doc.nodes[node_id],
        &PseudoElement::Marker,
        RuleInclusion::All,
        item_style,
        true,
        None,
    )
}

/// pyro: whether a `::marker` style's `content` reads a counter other than `counter(list-item)`
/// (`marker_content` evaluates that one alone).
pub(super) fn marker_reads_counters(style: &style::servo_arc::Arc<style::properties::ComputedValues>) -> bool {
    use style::values::generics::counters::{Content, ContentItem};
    match &style.get_counters().content {
        Content::Items(items) => items.items.iter().any(|item| match item {
            ContentItem::Counter(name, _) => &*name.0 != "list-item",
            ContentItem::Counters(..) => true,
            _ => false,
        }),
        _ => false,
    }
}

/// pyro: the text a `::marker` style's `content` gives the marker of the item at `index`: none
/// for `normal` (the marker of `list-style`), empty for `none`, else its strings, the item's
/// number for `counter(list-item)` and the quotes of the style's `quotes`. Other counters and
/// images are not supported: with one, the marker stays that of `list-style`.
fn marker_content(
    doc: &BaseDocument,
    item: NodeId,
    style: &style::servo_arc::Arc<style::properties::ComputedValues>,
    number: i32,
) -> Option<String> {
    use style::values::generics::counters::{Content, ContentItem};
    let lookup = super::counters::Lookup::new(doc, item);
    match &style.get_counters().content {
        Content::Normal => None,
        Content::None => Some(String::new()),
        Content::Items(items) => {
            let mut text = String::new();
            let mut depth = 0usize;
            for item in items.items.iter() {
                match item {
                    ContentItem::String(string) => text.push_str(string),
                    ContentItem::Counter(name, counter_style) if &*name.0 == "list-item" => {
                        text.push_str(&super::counters::format_in(Some(&lookup), number, counter_style));
                    }
                    ContentItem::OpenQuote => {
                        if let Some((open, _)) = super::counters::quote(style, depth, None) {
                            text.push_str(&open);
                        }
                        depth += 1;
                    }
                    ContentItem::CloseQuote => {
                        depth = depth.saturating_sub(1);
                        if let Some((_, close)) = super::counters::quote(style, depth, None) {
                            text.push_str(&close);
                        }
                    }
                    ContentItem::NoOpenQuote => depth += 1,
                    ContentItem::NoCloseQuote => depth = depth.saturating_sub(1),
                    _ => return None,
                }
            }
            Some(text)
        }
    }
}

/// pyro: the node holding the list item's `::marker` style `style` (created when the item has
/// none, with the item as its parent), or none, the item's node dropped, without a style.
fn marker_style_node(
    doc: &mut BaseDocument,
    item: NodeId,
    style: Option<style::servo_arc::Arc<style::properties::ComputedValues>>,
) -> Option<NodeId> {
    use markup5ever::{QualName, ns};
    const NAME: QualName = QualName { prefix: None, ns: ns!(html), local: local_name!("span") };
    let existing = doc.nodes[item]
        .element_data()
        .and_then(|element| element.marker_style)
        .filter(|&id| doc.nodes.contains_key(id));
    let Some(style) = style else {
        if let Some(element) = doc.nodes[item].element_data_mut() {
            element.marker_style = None;
        }
        if let Some(id) = existing {
            doc.remove_node_from_tree(id);
        }
        return None;
    };
    let node_id = match existing {
        Some(node_id) => node_id,
        None => {
            let node_id = doc.create_node(crate::NodeData::AnonymousBlock(Box::new(crate::ElementData::new(NAME, Vec::new()))));
            doc.nodes[item].element_data_mut()?.marker_style = Some(node_id);
            node_id
        }
    };
    doc.note_tracked_style(node_id, &style);
    let node = &mut doc.nodes[node_id];
    node.parent = Some(item);
    let mut data = style::data::ElementData::default();
    data.styles.primary = Some(style);
    data.set_restyled();
    *node.stylo_element_data_mut().ensure_init_mut() = data;
    node.update_layout_styles();
    Some(node_id)
}

/// pyro: the marker of an item whose `list-style-type` names an `@counter-style` rule: the item's
/// number in that style (`layout::counters::Lookup`: the rule's system, `range`, `negative`,
/// `pad` and `fallback`, the extended style's for what it leaves out), with the rule's `prefix`
/// and `suffix` (CSS Counter Styles 3 § 3.1). It is text in the item's font, also for an extended
/// `disc` (only the predefined bullets may be drawn otherwise). Overriding a predefined name
/// (`@counter-style lower-roman { ... }`) is allowed.
fn custom_counter_marker(doc: &BaseDocument, item: NodeId, list_style_type: &ListStyleType, number: i32) -> Option<Marker> {
    let CounterStyle::Name(name) = &list_style_type.0.value else {
        return None;
    };
    super::counters::Lookup::for_list_style_type(doc, item).marker(&name.0, number).map(Marker::String)
}

// Determine the marker to render for a given list style type
fn marker_for_style(list_style_type: &ListStyleType, number: i32) -> Option<Marker> {
    // pyro: numbers below 1 are out of the alphabetic and roman styles' ranges (their fallback,
    // `decimal`, formats them); `index` is the 0-based position of the others.
    let index = (number - 1).max(0) as usize;
    let positive = number >= 1;
    Some(match &list_style_type.0.value {
        CounterStyle::Name(name)
            if !positive
                && matches!(
                    &*name.0,
                    "lower-alpha" | "upper-alpha" | "lower-latin" | "upper-latin" | "lower-roman" | "upper-roman"
                ) =>
        {
            Marker::String(format!("{number}. "))
        }
        CounterStyle::None => return None,
        CounterStyle::Name(name) => match &*name.0 {
            "lower-alpha" => {
                let mut marker = String::new();
                build_alpha_marker(index, &mut marker);
                Marker::String(format!("{marker}. "))
            }
            "upper-alpha" => {
                let mut marker = String::new();
                build_alpha_marker(index, &mut marker);
                Marker::String(format!("{}. ", marker.to_ascii_uppercase()))
            }
            "decimal" => Marker::String(format!("{number}. ")),
            "decimal-leading-zero" => Marker::String(format!(
                "{}. ",
                super::counters::format(number, &list_style_type.0.value)
            )),
            "lower-roman" => Marker::String(format!("{}. ", roman(index + 1).to_ascii_lowercase())),
            "upper-roman" => Marker::String(format!("{}. ", roman(index + 1))),
            "lower-latin" => {
                let mut marker = String::new();
                build_alpha_marker(index, &mut marker);
                Marker::String(format!("{marker}. "))
            }
            "upper-latin" => {
                let mut marker = String::new();
                build_alpha_marker(index, &mut marker);
                Marker::String(format!("{}. ", marker.to_ascii_uppercase()))
            }
            "disc" => Marker::Char('•'),
            "circle" => Marker::Char('◦'),
            "square" => Marker::Char('▪'),
            "disclosure-open" => Marker::Char('▾'),
            "disclosure-closed" => Marker::Char('▸'),
            // pyro: the other predefined styles (`armenian`, `georgian`, `lower-greek`, ...) as
            // `counter()` formats them, with their `. ` suffix; an unknown name is `decimal`.
            // pyro: and the suffix of the style (`、` after a CJK numeral).
            _ => Marker::String(format!(
                "{}{}",
                super::counters::format(number, &list_style_type.0.value),
                super::counters::predef_suffix(&name.0)
            )),
        },
        CounterStyle::String(atom_string) => Marker::String(atom_string.as_ref().to_string()),
        // pyro: `symbols()` is an anonymous style with the default suffix of a space (CSS Counter
        // Styles 3 § 3.5); a value its system cannot write is `decimal`.
        CounterStyle::Symbols { .. } => {
            Marker::String(format!("{} ", super::counters::format(number, &list_style_type.0.value)))
        }
    })
}

/// pyro: the default `::marker` text of a `list-item` (`content: normal`).
pub(super) fn default_marker_text(doc: &BaseDocument, item: NodeId, styles: &style::properties::ComputedValues) -> Option<String> {
    let number = doc.list_item_numbers.0.get(&item).copied().unwrap_or(1);
    let list_style_type = styles.get_list_style_type();
    let marker = custom_counter_marker(doc, item, list_style_type, number)
        .or_else(|| marker_for_style(list_style_type, number))?;
    Some(match marker {
        Marker::Char(c) => c.to_string(),
        Marker::String(s) => s,
        Marker::Image { .. } => return None,
    })
}

// Override the font to our specific bullet font when rendering bullets
fn font_for_bullet_style(list_style_type: &ListStyleType) -> Option<FontFamily<'static>> {
    if list_style_type.is_bullet() {
        return Some(BULLET_FONT_FAMILY.into());
    }

    None
}

// A roman numeral (the `upper-roman` counter style, 1 to 3999, then decimal).
fn roman(n: usize) -> String {
    if n >= 4000 {
        return n.to_string();
    }
    const DIGITS: [(usize, &str); 13] = [
        (1000, "M"),
        (900, "CM"),
        (500, "D"),
        (400, "CD"),
        (100, "C"),
        (90, "XC"),
        (50, "L"),
        (40, "XL"),
        (10, "X"),
        (9, "IX"),
        (5, "V"),
        (4, "IV"),
        (1, "I"),
    ];
    let (mut n, mut out) = (n, String::new());
    for (value, digits) in DIGITS {
        while n >= value {
            out.push_str(digits);
            n -= value;
        }
    }
    out
}

const ALPHABET: [char; 26] = [
    'a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i', 'j', 'k', 'l', 'm', 'n', 'o', 'p', 'q', 'r', 's',
    't', 'u', 'v', 'w', 'x', 'y', 'z',
];

// Construct alphanumeric marker from index, appending characters when index exceeds powers of 26
fn build_alpha_marker(index: usize, str: &mut String) {
    let rem = index % 26;
    let sym = ALPHABET[rem];
    str.insert(0, sym);
    let rest = (index - rem) as i64 / 26 - 1;
    if rest >= 0 {
        build_alpha_marker(rest as usize, str);
    }
}

#[cfg(test)]
mod tests {
    use crate::node::Marker;
    use style::{
        Atom,
        counter_style::CounterStyle,
        values::{CustomIdent, computed::ListStyleType},
    };

    use super::marker_for_style;

    fn list_style(s: &str) -> ListStyleType {
        ListStyleType(style::values::generics::position::TreeScoped::with_default_level(
            CounterStyle::Name(CustomIdent(Atom::from(s))),
        ))
    }

    #[test]
    fn test_marker_for_disc() {
        let result = marker_for_style(&ListStyleType::disc(), 1);
        assert_eq!(result, Some(Marker::Char('•')));
    }

    #[test]
    fn test_marker_for_decimal() {
        let result_1 = marker_for_style(&list_style("decimal"), 1);
        let result_2 = marker_for_style(&list_style("decimal"), 2);
        assert_eq!(result_1, Some(Marker::String("1. ".to_string())));
        assert_eq!(result_2, Some(Marker::String("2. ".to_string())));
    }

    #[test]
    fn test_marker_for_lower_alpha() {
        let result_1 = marker_for_style(&list_style("lower-alpha"), 1);
        let result_2 = marker_for_style(&list_style("lower-alpha"), 2);
        let result_extended_1 = marker_for_style(&list_style("lower-alpha"), 27);
        let result_extended_2 = marker_for_style(&list_style("lower-alpha"), 28);
        assert_eq!(result_1, Some(Marker::String("a. ".to_string())));
        assert_eq!(result_2, Some(Marker::String("b. ".to_string())));
        assert_eq!(result_extended_1, Some(Marker::String("aa. ".to_string())));
        assert_eq!(result_extended_2, Some(Marker::String("ab. ".to_string())));
    }

    #[test]
    fn test_marker_for_upper_alpha() {
        let result_1 = marker_for_style(&list_style("upper-alpha"), 1);
        let result_2 = marker_for_style(&list_style("upper-alpha"), 2);
        let result_extended_1 = marker_for_style(&list_style("upper-alpha"), 27);
        let result_extended_2 = marker_for_style(&list_style("upper-alpha"), 28);
        assert_eq!(result_1, Some(Marker::String("A. ".to_string())));
        assert_eq!(result_2, Some(Marker::String("B. ".to_string())));
        assert_eq!(result_extended_1, Some(Marker::String("AA. ".to_string())));
        assert_eq!(result_extended_2, Some(Marker::String("AB. ".to_string())));
    }
}
