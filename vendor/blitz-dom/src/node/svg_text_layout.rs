//! pyro: SVG 2 `<text>` layout helpers for features `usvg` does not support natively:
//! - `textLength` across multiple `x`/`y` chunks (`textLength-list-*`)
//! - `direction: rtl` (`text-anchor` flipping + RTL base level), `unicode-bidi`, and bidi controls
//! - `inline-size`, `shape-inside`/`shape-subtract`/`shape-padding`, and multiline `<text>`

use std::cell::RefCell;
use std::fmt::Write as _;

use markup5ever::{local_name, ns};
use style::computed_values::direction::T as Direction;
use style::values::specified::text::UnicodeBidi;
use unicode_bidi::{BidiInfo, Level};

use super::Node;
use crate::node::{NodeData, TextBrush};

thread_local! {
    static SVG_TEXT_LAYOUT_CTX: RefCell<parley::LayoutContext<TextBrush>> =
        RefCell::new(parley::LayoutContext::new());
}

fn is_bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{200E}' | '\u{200F}' | '\u{061C}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

pub(crate) fn parse_number_list(attr: Option<&str>) -> Vec<f64> {
    attr.map(|s| {
        s.split(|c: char| c == ',' || c.is_ascii_whitespace())
            .filter(|t| !t.is_empty())
            .filter_map(|t| t.trim().strip_suffix("px").unwrap_or(t.trim()).parse::<f64>().ok())
            .collect()
    })
    .unwrap_or_default()
}

pub(crate) fn parse_length_px(attr: Option<&str>) -> Option<f64> {
    let s = attr?.trim();
    let s = s.strip_suffix("px").unwrap_or(s).trim();
    s.parse::<f64>().ok()
}

fn encode_text(text: &str, out: &mut String) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
}

fn encode_attr(text: &str, out: &mut String) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
}

fn fmt_num(v: f64) -> String {
    if (v - v.round()).abs() < 1e-6 {
        format!("{}", v.round() as i64)
    } else {
        let s = format!("{v:.4}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

/// Returns the `font-size-adjust`-adjusted font size in CSS px for `node`, if `font-size-adjust` is active.
pub(crate) fn adjusted_font_size_px(
    node: &Node,
    style: &style::properties::ComputedValues,
) -> Option<f64> {
    if style.get_font().font_size_adjust == style::values::computed::font::FontSizeAdjust::None {
        return None;
    }
    let parley_style = crate::stylo_to_parley::style(node.id, style);
    let mut font_ctx = node.tree().font_ctx.as_ref()?.lock().ok()?;
    let mut adjusted = None;
    SVG_TEXT_LAYOUT_CTX.with(|ctx| {
        let mut layout_ctx = ctx.borrow_mut();
        let mut builder = layout_ctx.tree_builder(&mut font_ctx, 1.0, true, &parley_style);
        builder.push_text("x");
        let (mut layout, _) = builder.build();
        layout.break_all_lines(None);
        if let Some(line) = layout.lines().next() {
            for item in line.items() {
                if let parley::PositionedLayoutItem::GlyphRun(run) = item {
                    adjusted = Some(f64::from(run.run().font_size()));
                    break;
                }
            }
        }
    });
    let zoom = f64::from(style.effective_zoom.value());
    adjusted.map(|px| px / zoom)
}

/// Shapes `text` with `node`'s computed font/text style via `parley` and returns
/// `(byte_range, advance)` for each glyph cluster in logical order.
pub(crate) fn shape_cluster_advances(node: &Node, text: &str) -> Option<Vec<(std::ops::Range<usize>, f64)>> {
    let style = node.primary_styles()?;
    let parley_style = crate::stylo_to_parley::style(node.id, &style);
    let mut font_ctx = node.tree().font_ctx.as_ref()?.lock().ok()?;
    let mut out = Vec::new();
    SVG_TEXT_LAYOUT_CTX.with(|ctx| {
        let mut layout_ctx = ctx.borrow_mut();
        let mut builder = layout_ctx.tree_builder(&mut font_ctx, 1.0, true, &parley_style);
        builder.push_text(text);
        let (mut layout, _) = builder.build();
        layout.break_all_lines(None);
        for line in layout.lines() {
            for item in line.items() {
                if let parley::PositionedLayoutItem::GlyphRun(run) = item {
                    let mut by_cluster: Vec<(std::ops::Range<usize>, f64)> = Vec::new();
                    for cluster in run.run().visual_clusters() {
                        let adv = f64::from(cluster.advance());
                        let range = cluster.text_range();
                        by_cluster.push((range, adv));
                    }
                    by_cluster.sort_by_key(|(r, _)| r.start);
                    out.extend(by_cluster);
                }
            }
        }
    });
    if out.is_empty() && !text.is_empty() {
        return None;
    }
    Some(out)
}

/// Rewrites `<text textLength="..." x="x0 x1 ..." y="y0 y1 ...">` when `x` or `y` has
/// multiple values (where `usvg` incorrectly applies `textLength` per 1-char chunk).
/// Returns the inner `<tspan>...</tspan>` markup if handled.
pub(crate) fn rewrite_text_length_list(
    node: &Node,
    x_attr: Option<&str>,
    y_attr: Option<&str>,
    text_length_attr: Option<&str>,
    length_adjust_attr: Option<&str>,
) -> Option<String> {
    let target_len = parse_length_px(text_length_attr)?;
    if target_len <= 0.0 || !target_len.is_finite() {
        return None;
    }
    // Only handle simple `<text>` with a single text child (or plain text children).
    if node.children.len() != 1 {
        return None;
    }
    let NodeData::Text(text_data) = &node.tree()[node.children[0]].data else {
        return None;
    };
    let xs = parse_number_list(x_attr);
    let ys = parse_number_list(y_attr);
    if xs.len() <= 1 && ys.len() <= 1 {
        return None;
    }
    let text = &text_data.content;
    let clusters = shape_cluster_advances(node, text)?;
    if clusters.is_empty() {
        return None;
    }
    let total_adv: f64 = clusters.iter().map(|(_, a)| *a).sum();
    if total_adv <= 0.0 {
        return None;
    }
    let spacing_and_glyphs = length_adjust_attr
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("spacingAndGlyphs"));

    let mut out = String::new();
    let x0 = xs.first().copied().unwrap_or(0.0);
    let y0 = ys.first().copied().unwrap_or(0.0);
    let mut cur_x = x0;

    if spacing_and_glyphs {
        let scale = target_len / total_adv;
        for (i, (range, adv)) in clusters.iter().enumerate() {
            let chunk = &text[range.clone()];
            let x = if xs.len() > 1 {
                xs.get(i).copied().unwrap_or(cur_x)
            } else {
                cur_x
            };
            let y = if ys.len() > 1 {
                ys.get(i).copied()
            } else if i == 0 && !ys.is_empty() {
                Some(y0)
            } else {
                None
            };
            let scaled_adv = adv * scale;
            let _ = write!(out, "<tspan x=\"{}\"", fmt_num(x));
            if let Some(yv) = y {
                let _ = write!(out, " y=\"{}\"", fmt_num(yv));
            }
            let _ = write!(
                out,
                " textLength=\"{}\" lengthAdjust=\"spacingAndGlyphs\">",
                fmt_num(scaled_adv)
            );
            encode_text(chunk, &mut out);
            out.push_str("</tspan>");
            cur_x = x + scaled_adv;
        }
    } else {
        let n = clusters.len();
        let extra = if n > 1 {
            (target_len - total_adv) / ((n - 1) as f64)
        } else {
            0.0
        };
        for (i, (range, adv)) in clusters.iter().enumerate() {
            let chunk = &text[range.clone()];
            let x = if xs.len() > 1 {
                xs.get(i).copied().unwrap_or(cur_x)
            } else {
                cur_x
            };
            let y = if ys.len() > 1 {
                ys.get(i).copied()
            } else if i == 0 && !ys.is_empty() {
                Some(y0)
            } else {
                None
            };
            let _ = write!(out, "<tspan x=\"{}\"", fmt_num(x));
            if let Some(yv) = y {
                let _ = write!(out, " y=\"{}\"", fmt_num(yv));
            }
            out.push('>');
            encode_text(chunk, &mut out);
            out.push_str("</tspan>");
            cur_x = x + adv + extra;
        }
    }
    Some(out)
}

struct TextSegment {
    text: String,
    /// Inline style/attributes to wrap in `<tspan ...>` if inside a child element.
    tspan_attrs: Option<String>,
}

fn collect_text_segments(node: &Node, inherited_attrs: Option<&str>, out: &mut Vec<TextSegment>) {
    for &cid in &node.children {
        let child = &node.tree()[cid];
        match &child.data {
            NodeData::Text(t) => {
                if !t.content.is_empty() {
                    out.push(TextSegment {
                        text: t.content.clone(),
                        tspan_attrs: inherited_attrs.map(str::to_owned),
                    });
                }
            }
            NodeData::Element(el) if el.name.ns == ns!(svg) && matches!(&*el.name.local, "tspan" | "a") => {
                let mut attrs = String::new();
                let mut style_decls = String::new();
                for a in el.attrs() {
                    let local: &str = a.name.local.as_ref();
                    if local == "style" {
                        style_decls.push_str(a.value.trim().trim_end_matches(';'));
                        if !style_decls.is_empty() {
                            style_decls.push(';');
                        }
                    } else if matches!(
                        local,
                        "fill" | "stroke" | "fill-opacity" | "stroke-opacity" | "font-size" | "font-family"
                            | "font-weight" | "font-style" | "text-decoration" | "baseline-shift"
                    ) {
                        attrs.push(' ');
                        attrs.push_str(local);
                        attrs.push_str("=\"");
                        encode_attr(&a.value, &mut attrs);
                        attrs.push('"');
                    }
                }
                if let Some(st) = child.primary_styles() {
                    let op = st.get_effects().opacity;
                    if op < 1.0 {
                        use style::values::generics::svg::GenericSVGOpacity;
                        let svg_s = st.get_inherited_svg();
                        let base_fo = match svg_s.fill_opacity {
                            GenericSVGOpacity::Opacity(o) => o,
                            _ => 1.0,
                        };
                        let base_so = match svg_s.stroke_opacity {
                            GenericSVGOpacity::Opacity(o) => o,
                            _ => 1.0,
                        };
                        let _ = write!(
                            style_decls,
                            "fill-opacity:{};stroke-opacity:{};",
                            fmt_num(f64::from(base_fo.clamp(0.0, 1.0) * op.clamp(0.0, 1.0))),
                            fmt_num(f64::from(base_so.clamp(0.0, 1.0) * op.clamp(0.0, 1.0)))
                        );
                    }
                }
                if !style_decls.is_empty() {
                    attrs.push_str(" style=\"");
                    encode_attr(&style_decls, &mut attrs);
                    attrs.push('"');
                }
                let combined = if attrs.is_empty() {
                    inherited_attrs.map(str::to_owned)
                } else {
                    Some(attrs)
                };
                collect_text_segments(child, combined.as_deref(), out);
            }
            _ => {}
        }
    }
}

fn has_svg_text_path_or_pos_children(node: &Node) -> bool {
    for &cid in &node.children {
        let child = &node.tree()[cid];
        if let NodeData::Element(el) = &child.data
            && el.name.ns == ns!(svg)
        {
            if &*el.name.local == "textPath" {
                return true;
            }
            if el.attr(local_name!("x")).is_some()
                || el.attr(local_name!("y")).is_some()
                || el.attr(local_name!("dx")).is_some()
                || el.attr(local_name!("dy")).is_some()
            {
                return true;
            }
            if has_svg_text_path_or_pos_children(child) {
                return true;
            }
        }
    }
    false
}

/// Rewrites `<text>` inner markup when `direction: rtl`, `unicode-bidi != normal`, or bidi
/// control characters are present, so `usvg` (which hardcodes `Level::ltr()` and ignores
/// `unicode-bidi`) renders the exact UAX #9 visual order.
pub(crate) fn rewrite_bidi_text(node: &Node) -> Option<String> {
    let style = node.primary_styles()?;
    let dir = style.get_inherited_box().direction;
    let ubidi = style.get_text().unicode_bidi;
    if has_svg_text_path_or_pos_children(node) {
        return None;
    }

    let mut segments = Vec::new();
    collect_text_segments(node, None, &mut segments);
    if segments.is_empty() {
        return None;
    }

    let full_raw: String = segments.iter().map(|s| s.text.as_str()).collect();
    let has_controls = full_raw.chars().any(is_bidi_control);
    let is_override = matches!(ubidi, UnicodeBidi::BidiOverride | UnicodeBidi::IsolateOverride);
    if dir == Direction::Ltr && !is_override && !has_controls {
        return None;
    }

    // Build byte-offset -> segment index map.
    let mut flat = String::with_capacity(full_raw.len());
    let mut seg_ranges: Vec<(std::ops::Range<usize>, Option<&str>)> = Vec::with_capacity(segments.len());
    for seg in &segments {
        let start = flat.len();
        flat.push_str(&seg.text);
        seg_ranges.push((start..flat.len(), seg.tspan_attrs.as_deref()));
    }

    if is_override {
        // Shape each segment in forced LTR/RTL order so each gets its exact `x` chunk
        // position without emitting `\u{202d}`/`\u{202c}` into `usvg`.
        let mut cur_x = node
            .element_data()
            .and_then(|d| d.attr(local_name!("x")))
            .and_then(|v| parse_length_px(Some(v)))
            .unwrap_or(0.0);
        let y_attr = node.element_data().and_then(|d| d.attr(local_name!("y")));
        let mut out = String::new();
        let ordered: Vec<&(std::ops::Range<usize>, Option<&str>)> = if dir == Direction::Rtl {
            seg_ranges.iter().rev().collect()
        } else {
            seg_ranges.iter().collect()
        };
        for (idx, (range, attrs)) in ordered.into_iter().enumerate() {
            let clean: String = flat[range.clone()]
                .chars()
                .filter(|&c| !is_bidi_control(c))
                .collect();
            if clean.is_empty() {
                continue;
            }
            let text_for_dir: String = if dir == Direction::Rtl {
                clean.chars().rev().collect()
            } else {
                clean
            };
            let seg_adv: f64 = shape_cluster_advances(node, &text_for_dir)
                .map(|cs| cs.iter().map(|(_, a)| *a).sum())
                .unwrap_or(0.0);
            out.push_str("<tspan x=\"");
            out.push_str(&fmt_num(cur_x));
            out.push('"');
            if idx == 0
                && let Some(yv) = y_attr
            {
                out.push_str(" y=\"");
                encode_attr(yv, &mut out);
                out.push('"');
            }
            if let Some(a) = attrs {
                out.push_str(a);
            }
            out.push('>');
            encode_text(&text_for_dir, &mut out);
            out.push_str("</tspan>");
            cur_x += seg_adv;
        }
        return Some(out);
    }

    let base_level = if dir == Direction::Rtl {
        Level::rtl()
    } else {
        Level::ltr()
    };
    let bidi_info = BidiInfo::new(&flat, Some(base_level));
    let Some(paragraph) = bidi_info.paragraphs.first() else {
        return None;
    };
    let (levels, runs) = bidi_info.visual_runs(paragraph, paragraph.range.clone());

    let mut out = String::new();
    for run in runs {
        let rtl = levels[run.start].is_rtl();
        let run_text = &flat[run.clone()];
        let clean_run: String = run_text.chars().filter(|&c| !is_bidi_control(c)).collect();
        if clean_run.is_empty() {
            continue;
        }
        // Check if this RTL run contains LTR characters (e.g. from RLO `\u{202e}...\u{202c}`):
        // wrap it in `\u{202e}...\u{202c}` so `usvg` shapes it RTL.
        let has_ltr_chars = clean_run
            .chars()
            .any(|c| matches!(unicode_bidi::bidi_class(c), unicode_bidi::BidiClass::L));
        let wrap_rlo = rtl && has_ltr_chars;

        for (range, attrs) in &seg_ranges {
            let s = range.start.max(run.start);
            let e = range.end.min(run.end);
            if s >= e {
                continue;
            }
            let clean: String = flat[s..e].chars().filter(|&c| !is_bidi_control(c)).collect();
            if clean.is_empty() {
                continue;
            }
            let emitted: String = if wrap_rlo {
                clean.chars().rev().collect()
            } else {
                clean
            };
            if let Some(a) = attrs {
                let _ = write!(out, "<tspan{a}>");
                encode_text(&emitted, &mut out);
                out.push_str("</tspan>");
            } else {
                encode_text(&emitted, &mut out);
            }
        }
    }
    Some(out)
}

struct StyledRun {
    range: std::ops::Range<usize>,
    parley_style: parley::TextStyle<'static, 'static, TextBrush>,
    tspan_attrs: Option<String>,
}

fn parley_style_for_svg_text(
    node_id: crate::NodeId,
    style: &style::properties::ComputedValues,
) -> parley::TextStyle<'static, 'static, TextBrush> {
    let mut ps = crate::stylo_to_parley::style(node_id, style);
    if style.get_font().line_height == style::values::generics::font::LineHeight::Normal {
        ps.line_height = parley::LineHeight::FontSizeRelative(1.25);
    }
    ps
}

fn collect_styled_text(
    node: &Node,
    parent_style: &style::properties::ComputedValues,
    inherited_attrs: Option<&str>,
    collapse_ws: bool,
    flat: &mut String,
    runs: &mut Vec<StyledRun>,
) {
    for &cid in &node.children {
        let child = &node.tree()[cid];
        match &child.data {
            NodeData::Text(t) => {
                if t.content.is_empty() {
                    continue;
                }
                let start = flat.len();
                if collapse_ws {
                    let mut prev_ws = flat.ends_with(' ');
                    for ch in t.content.chars() {
                        if ch.is_ascii_whitespace() {
                            if !prev_ws {
                                flat.push(' ');
                                prev_ws = true;
                            }
                        } else {
                            flat.push(ch);
                            prev_ws = false;
                        }
                    }
                } else {
                    flat.push_str(&t.content);
                }
                let end = flat.len();
                if end > start {
                    runs.push(StyledRun {
                        range: start..end,
                        parley_style: parley_style_for_svg_text(node.id, parent_style),
                        tspan_attrs: inherited_attrs.map(str::to_owned),
                    });
                }
            }
            NodeData::Element(el) if el.name.ns == ns!(svg) && matches!(&*el.name.local, "tspan" | "a") => {
                let child_style = child.primary_styles();
                let eff_style: &style::properties::ComputedValues =
                    child_style.as_deref().map_or(parent_style, |s| &**s);
                let mut attrs = String::new();
                let mut style_decls = String::new();
                for a in el.attrs() {
                    let local: &str = a.name.local.as_ref();
                    if local == "style" {
                        style_decls.push_str(a.value.trim().trim_end_matches(';'));
                        if !style_decls.is_empty() {
                            style_decls.push(';');
                        }
                    } else if matches!(
                        local,
                        "fill" | "stroke" | "fill-opacity" | "stroke-opacity" | "font-size" | "font-family"
                            | "font-weight" | "font-style" | "text-decoration" | "baseline-shift"
                    ) {
                        attrs.push(' ');
                        attrs.push_str(local);
                        attrs.push_str("=\"");
                        encode_attr(&a.value, &mut attrs);
                        attrs.push('"');
                    }
                }
                if !style_decls.is_empty() {
                    attrs.push_str(" style=\"");
                    encode_attr(&style_decls, &mut attrs);
                    attrs.push('"');
                }
                let combined = if attrs.is_empty() {
                    inherited_attrs.map(str::to_owned)
                } else {
                    Some(attrs)
                };
                collect_styled_text(child, eff_style, combined.as_deref(), collapse_ws, flat, runs);
            }
            _ => {}
        }
    }
}

fn emit_line_range(
    flat: &str,
    runs: &[StyledRun],
    line_range: std::ops::Range<usize>,
    x: f64,
    y: f64,
    out: &mut String,
) {
    let trimmed = flat[line_range.clone()].trim_end_matches(|c: char| c.is_ascii_whitespace());
    let end = line_range.start + trimmed.len();
    let _ = write!(out, "<tspan x=\"{}\" y=\"{}\">", fmt_num(x), fmt_num(y));
    if end > line_range.start {
        for run in runs {
            let s = run.range.start.max(line_range.start);
            let e = run.range.end.min(end);
            if s >= e {
                continue;
            }
            let slice = &flat[s..e];
            if let Some(a) = &run.tspan_attrs {
                let _ = write!(out, "<tspan{a}>");
                encode_text(slice, out);
                out.push_str("</tspan>");
            } else {
                encode_text(slice, out);
            }
        }
    }
    out.push_str("</tspan>");
}

/// Resolves SVG 2 `inline-size` on `<text>` (when non-auto) into wrapped `<tspan>` lines.
/// Returns `(inner_markup, vertical_sideways_rotate)` where `vertical_sideways_rotate` is
/// `Some((base_x, base_y))` when `writing-mode != horizontal-tb` and `text-orientation: sideways`.
pub(crate) fn rewrite_inline_size_text(
    node: &Node,
    view_box: (f64, f64),
) -> Option<(String, Option<(f64, f64)>)> {
    use style::values::computed::Size;
    let style = node.primary_styles()?;
    let wm = style.get_inherited_box().writing_mode;
    let is_vertical = wm != style::computed_values::writing_mode::T::HorizontalTb;
    let size = if is_vertical {
        &style.get_position().height
    } else {
        &style.get_position().width
    };
    let Size::LengthPercentage(lp) = size else {
        return None;
    };
    let basis = if is_vertical { view_box.1 } else { view_box.0 };
    let zoom = f64::from(style.effective_zoom.value());
    let inline_size = f64::from(lp.0.resolve(style::values::computed::Length::new(basis as f32)).px()) / zoom;
    if inline_size <= 0.0 || !inline_size.is_finite() {
        return None;
    }

    let data = node.element_data()?;
    let base_x = parse_length_px(data.attr(local_name!("x"))).unwrap_or(0.0);
    let base_y = parse_length_px(data.attr(local_name!("y"))).unwrap_or(0.0);
    let collapse_ws = style.get_inherited_text().white_space_collapse
        == style::computed_values::white_space_collapse::T::Collapse;

    let mut flat = String::new();
    let mut runs = Vec::new();
    collect_styled_text(node, &style, None, collapse_ws, &mut flat, &mut runs);
    if collapse_ws {
        let leading = flat.len() - flat.trim_start_matches(|c: char| c.is_ascii_whitespace()).len();
        if leading > 0 {
            flat.drain(..leading);
            for r in &mut runs {
                r.range.start = r.range.start.saturating_sub(leading);
                r.range.end = r.range.end.saturating_sub(leading);
            }
            runs.retain(|r| r.range.start < r.range.end);
        }
        let trimmed_len = flat.trim_end_matches(|c: char| c.is_ascii_whitespace()).len();
        if trimmed_len < flat.len() {
            flat.truncate(trimmed_len);
            for r in &mut runs {
                r.range.end = r.range.end.min(trimmed_len);
            }
            runs.retain(|r| r.range.start < r.range.end);
        }
    }
    if flat.is_empty() {
        return Some((String::new(), None));
    }

    let root_parley = parley_style_for_svg_text(node.id, &style);
    let mut font_ctx = node.tree().font_ctx.as_ref()?.lock().ok()?;
    let mut line_ranges: Vec<(std::ops::Range<usize>, f64)> = Vec::new();
    SVG_TEXT_LAYOUT_CTX.with(|ctx| {
        let mut layout_ctx = ctx.borrow_mut();
        let mut builder = layout_ctx.tree_builder(&mut font_ctx, 1.0, true, &root_parley);
        for run in &runs {
            let props = [
                parley::StyleProperty::FontSize(run.parley_style.font_size),
                parley::StyleProperty::LineHeight(run.parley_style.line_height),
                parley::StyleProperty::LetterSpacing(run.parley_style.letter_spacing),
                parley::StyleProperty::WordSpacing(run.parley_style.word_spacing),
            ];
            builder.push_style_modification_span(&props);
            builder.push_text(&flat[run.range.clone()]);
            builder.pop_style_span();
        }
        let (mut layout, _) = builder.build();
        layout.break_all_lines(Some(inline_size as f32));
        for line in layout.lines() {
            let m = line.metrics();
            line_ranges.push((line.text_range(), f64::from(m.baseline)));
        }
    });
    if line_ranges.is_empty() {
        return None;
    }

    let first_baseline = line_ranges[0].1;
    let sideways = is_vertical
        && style.get_inherited_box().text_orientation
            == style::properties::longhands::text_orientation::computed_value::T::Sideways;
    let mut out = String::new();
    for (range, baseline) in line_ranges {
        let offset = baseline - first_baseline;
        let (lx, ly) = if sideways {
            // In rotated horizontal-tb coordinates (`rotate(90, base_x, base_y)`),
            // +y in rotated space corresponds to -x in SVG user space.
            (base_x, base_y + offset)
        } else if is_vertical {
            (base_x - offset, base_y)
        } else {
            (base_x, base_y + offset)
        };
        emit_line_range(&flat, &runs, range, lx, ly, &mut out);
    }
    let rotate = sideways.then_some((base_x, base_y));
    Some((out, rotate))
}

#[derive(Clone, Copy)]
enum SvgShape {
    Rect { x: f64, y: f64, w: f64, h: f64 },
    Circle { cx: f64, cy: f64, r: f64 },
}

impl SvgShape {
    fn inset(self, pad: f64) -> Option<Self> {
        match self {
            SvgShape::Rect { x, y, w, h } => {
                let nw = w - 2.0 * pad;
                let nh = h - 2.0 * pad;
                (nw > 0.0 && nh > 0.0).then_some(SvgShape::Rect {
                    x: x + pad,
                    y: y + pad,
                    w: nw,
                    h: nh,
                })
            }
            SvgShape::Circle { cx, cy, r } => {
                let nr = r - pad;
                (nr > 0.0).then_some(SvgShape::Circle { cx, cy, r: nr })
            }
        }
    }

    fn outset(self, margin: f64) -> Self {
        match self {
            SvgShape::Rect { x, y, w, h } => SvgShape::Rect {
                x: x - margin,
                y: y - margin,
                w: (w + 2.0 * margin).max(0.0),
                h: (h + 2.0 * margin).max(0.0),
            },
            SvgShape::Circle { cx, cy, r } => SvgShape::Circle {
                cx,
                cy,
                r: (r + margin).max(0.0),
            },
        }
    }

    fn y_bounds(self) -> (f64, f64) {
        match self {
            SvgShape::Rect { y, h, .. } => (y, y + h),
            SvgShape::Circle { cy, r, .. } => (cy - r, cy + r),
        }
    }

    fn x_bounds(self) -> (f64, f64) {
        match self {
            SvgShape::Rect { x, w, .. } => (x, x + w),
            SvgShape::Circle { cx, r, .. } => (cx - r, cx + r),
        }
    }

    /// Horizontal interval `[x0, x1]` that fits inside `self` across the entire band `[y0, y1]`.
    fn horizontal_band(self, y0: f64, y1: f64) -> Option<(f64, f64)> {
        match self {
            SvgShape::Rect { x, y, w, h } => {
                (y0 >= y - 1e-4 && y1 <= y + h + 1e-4).then_some((x, x + w))
            }
            SvgShape::Circle { cx, cy, r } => {
                let dy0 = (y0 - cy).abs();
                let dy1 = (y1 - cy).abs();
                let dy = dy0.max(dy1);
                if dy >= r {
                    return None;
                }
                let hw = (r * r - dy * dy).sqrt();
                Some((cx - hw, cx + hw))
            }
        }
    }

    /// Horizontal interval `[x0, x1]` of `self` that overlaps the band `[y0, y1]` (for subtraction).
    fn horizontal_overlap(self, y0: f64, y1: f64) -> Option<(f64, f64)> {
        match self {
            SvgShape::Rect { x, y, w, h } => {
                (y1 > y && y0 < y + h).then_some((x, x + w))
            }
            SvgShape::Circle { cx, cy, r } => {
                if y1 <= cy - r || y0 >= cy + r {
                    return None;
                }
                let closest_dy = if cy >= y0 && cy <= y1 {
                    0.0
                } else {
                    (y0 - cy).abs().min((y1 - cy).abs())
                };
                let hw = (r * r - closest_dy * closest_dy).max(0.0).sqrt();
                Some((cx - hw, cx + hw))
            }
        }
    }

    /// Vertical interval `[y0, y1]` that fits inside `self` across the entire band `[x0, x1]`.
    fn vertical_band(self, x0: f64, x1: f64) -> Option<(f64, f64)> {
        match self {
            SvgShape::Rect { x, y, w, h } => {
                (x0 >= x - 1e-4 && x1 <= x + w + 1e-4).then_some((y, y + h))
            }
            SvgShape::Circle { cx, cy, r } => {
                let dx = (x0 - cx).abs().max((x1 - cx).abs());
                if dx >= r {
                    return None;
                }
                let hh = (r * r - dx * dx).sqrt();
                Some((cy - hh, cy + hh))
            }
        }
    }
}

fn subtract_intervals(base: (f64, f64), subs: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let mut intervals = vec![base];
    for &(sx0, sx1) in subs {
        let mut next = Vec::new();
        for (ix0, ix1) in intervals {
            if sx1 <= ix0 || sx0 >= ix1 {
                next.push((ix0, ix1));
            } else {
                if sx0 > ix0 {
                    next.push((ix0, sx0));
                }
                if sx1 < ix1 {
                    next.push((sx1, ix1));
                }
            }
        }
        intervals = next;
    }
    intervals
}

fn parse_inline_decl<'a>(decls: &'a str, prop: &str) -> Option<&'a str> {
    let mut found = None;
    for part in decls.split(';') {
        if let Some((k, v)) = part.split_once(':')
            && k.trim().eq_ignore_ascii_case(prop)
        {
            found = Some(v.trim());
        }
    }
    found
}

fn parse_url_ids(val: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = val;
    while let Some(idx) = rest.find("url(") {
        rest = &rest[idx + 4..];
        if let Some(end) = rest.find(')') {
            let inner = rest[..end].trim().trim_matches(|c| c == '\'' || c == '"');
            if let Some(id) = inner.strip_prefix('#') {
                out.push(id);
            }
            rest = &rest[end + 1..];
        } else {
            break;
        }
    }
    out
}

fn find_svg_element_by_id<'a>(root: &'a Node, id: &str) -> Option<&'a Node> {
    if let Some(el) = root.element_data()
        && el.attr(local_name!("id")) == Some(id)
    {
        return Some(root);
    }
    for &cid in &root.children {
        if let Some(found) = find_svg_element_by_id(&root.tree()[cid], id) {
            return Some(found);
        }
    }
    None
}

fn svg_root_of<'a>(mut node: &'a Node) -> &'a Node {
    let mut top = node;
    while let Some(pid) = node.parent {
        let p = &node.tree()[pid];
        if let Some(el) = p.element_data()
            && el.name.ns == ns!(svg)
        {
            top = p;
            node = p;
        } else {
            break;
        }
    }
    top
}

fn parse_svg_shape(node: &Node) -> Option<(SvgShape, f64)> {
    let el = node.element_data()?;
    if el.name.ns != ns!(svg) {
        return None;
    }
    let shape = match &*el.name.local {
        "rect" => {
            let x = parse_length_px(el.attr(local_name!("x"))).unwrap_or(0.0);
            let y = parse_length_px(el.attr(local_name!("y"))).unwrap_or(0.0);
            let w = parse_length_px(el.attr(local_name!("width"))).unwrap_or(0.0);
            let h = parse_length_px(el.attr(local_name!("height"))).unwrap_or(0.0);
            if w <= 0.0 || h <= 0.0 {
                return None;
            }
            SvgShape::Rect { x, y, w, h }
        }
        "circle" => {
            let cx = parse_length_px(el.attr(local_name!("cx"))).unwrap_or(0.0);
            let cy = parse_length_px(el.attr(local_name!("cy"))).unwrap_or(0.0);
            let r = parse_length_px(el.attr(local_name!("r"))).unwrap_or(0.0);
            if r <= 0.0 {
                return None;
            }
            SvgShape::Circle { cx, cy, r }
        }
        _ => return None,
    };
    let margin = el
        .inline_declarations()
        .and_then(|d| parse_inline_decl(d, "shape-margin"))
        .and_then(|v| parse_length_px(Some(v)))
        .unwrap_or(0.0);
    Some((shape, margin))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ShapeAlign {
    Start,
    Middle,
    End,
    Justify,
}

/// Rewrites `<text style="shape-inside: url(#...)">` into positioned `<tspan>` lines.
/// Returns `(inner_markup, text_anchor_override)` if handled.
pub(crate) fn rewrite_shape_inside_text(
    node: &Node,
) -> Option<(String, Option<&'static str>)> {
    let data = node.element_data()?;
    let decls = data.inline_declarations()?;
    let shape_inside_val = parse_inline_decl(decls, "shape-inside")?;
    let inside_ids = parse_url_ids(shape_inside_val);
    if inside_ids.is_empty() {
        return None;
    }

    let style = node.primary_styles()?;
    let svg_root = svg_root_of(node);
    let shape_padding = parse_inline_decl(decls, "shape-padding")
        .and_then(|v| parse_length_px(Some(v)))
        .unwrap_or(0.0);

    let mut inside_shapes = Vec::new();
    for id in inside_ids {
        if let Some(target) = find_svg_element_by_id(svg_root, id)
            && let Some((shape, _)) = parse_svg_shape(target)
            && let Some(padded) = shape.inset(shape_padding)
        {
            inside_shapes.push(padded);
        }
    }
    if inside_shapes.is_empty() {
        return None;
    }

    let mut subtract_shapes = Vec::new();
    if let Some(sub_val) = parse_inline_decl(decls, "shape-subtract") {
        for id in parse_url_ids(sub_val) {
            if let Some(target) = find_svg_element_by_id(svg_root, id)
                && let Some((shape, margin)) = parse_svg_shape(target)
            {
                subtract_shapes.push(shape.outset(margin));
            }
        }
    }

    let collapse_ws = style.get_inherited_text().white_space_collapse
        == style::computed_values::white_space_collapse::T::Collapse;
    let mut flat = String::new();
    let mut runs = Vec::new();
    collect_styled_text(node, &style, None, collapse_ws, &mut flat, &mut runs);
    let flat_trimmed = flat.trim();
    if flat_trimmed.is_empty() {
        return Some((String::new(), None));
    }
    let flat_owned = flat_trimmed.to_string();

    let wm = style.get_inherited_box().writing_mode;
    let is_vertical = wm != style::computed_values::writing_mode::T::HorizontalTb;
    let dir = style.get_inherited_box().direction;
    let root_parley = parley_style_for_svg_text(node.id, &style);
    let mut font_ctx = node.tree().font_ctx.as_ref()?.lock().ok()?;

    // Measure single-line metrics (line height and baseline offset from line top).
    let has_rtl_script = flat_owned
        .chars()
        .any(|c| ('\u{0590}'..='\u{08FF}').contains(&c));
    let fs = f64::from(root_parley.font_size);
    let (line_height, baseline_from_top) = SVG_TEXT_LAYOUT_CTX.with(|ctx| {
        let mut layout_ctx = ctx.borrow_mut();
        let mut builder = layout_ctx.tree_builder(&mut font_ctx, 1.0, true, &root_parley);
        builder.push_text(&flat_owned);
        let (mut layout, _) = builder.build();
        layout.break_all_lines(None);
        layout.lines().next().map_or((20.0, 14.8), |l| {
            let m = l.metrics();
            let lh = f64::from(m.line_height).max(1.0);
            let bl = if !has_rtl_script && lh >= fs {
                fs * 0.8 + (lh - fs) * 0.5
            } else {
                f64::from(m.baseline)
            };
            (lh, bl)
        })
    });

    let align = match parse_inline_decl(decls, "text-align") {
        Some("center") => ShapeAlign::Middle,
        Some("right") => {
            if dir == Direction::Rtl {
                ShapeAlign::End
            } else {
                ShapeAlign::End
            }
        }
        Some("left") => ShapeAlign::Start,
        Some("justify") => ShapeAlign::Justify,
        Some("end") => ShapeAlign::End,
        _ => {
            if dir == Direction::Rtl {
                ShapeAlign::End
            } else {
                ShapeAlign::Start
            }
        }
    };
    let anchor_override = match align {
        ShapeAlign::Middle => Some("middle"),
        ShapeAlign::End => Some("end"),
        ShapeAlign::Start | ShapeAlign::Justify => Some("start"),
    };

    let mut out = String::new();
    let mut cursor = 0usize;

    for shape in inside_shapes {
        if cursor >= flat_owned.len() {
            break;
        }
        if !is_vertical {
            let (sy0, sy1) = shape.y_bounds();
            let mut y_top = sy0;
            while y_top + line_height <= sy1 + 1e-4 && cursor < flat_owned.len() {
                let y_bot = y_top + line_height;
                let Some(base_iv) = shape.horizontal_band(y_top, y_bot) else {
                    y_top += 0.25;
                    continue;
                };
                let subs: Vec<(f64, f64)> = subtract_shapes
                    .iter()
                    .filter_map(|s| s.horizontal_overlap(y_top, y_bot))
                    .collect();
                let intervals = subtract_intervals(base_iv, &subs);
                let mut placed = false;
                for (ix0, ix1) in intervals {
                    let iw = ix1 - ix0;
                    if iw <= 1.0 {
                        continue;
                    }
                    let rem = flat_owned[cursor..].trim_start_matches(|c: char| c.is_ascii_whitespace());
                    let skip = flat_owned.len() - cursor - rem.len();
                    if rem.is_empty() {
                        cursor = flat_owned.len();
                        break;
                    }
                    let mut broken: Option<(usize, f64)> = None;
                    SVG_TEXT_LAYOUT_CTX.with(|ctx| {
                        let mut layout_ctx = ctx.borrow_mut();
                        let mut builder =
                            layout_ctx.tree_builder(&mut font_ctx, 1.0, true, &root_parley);
                        builder.push_text(rem);
                        let (mut layout, _) = builder.build();
                        layout.break_all_lines(Some(iw as f32));
                        if let Some(line) = layout.lines().next() {
                            let adv = f64::from(line.metrics().advance);
                            let r = line.text_range();
                            if r.end > r.start && adv <= iw + 0.5 {
                                broken = Some((r.end, adv));
                            }
                        }
                    });
                    if let Some((len, _adv)) = broken {
                        let line_text = rem[..len].trim_end_matches(|c: char| c.is_ascii_whitespace());
                        let is_last = cursor + skip + len >= flat_owned.len();
                        let y = y_top + baseline_from_top;
                        if align == ShapeAlign::Justify && !is_last {
                            let words: Vec<&str> = line_text.split_ascii_whitespace().collect();
                            if words.len() > 1 {
                                let mut word_advs = Vec::with_capacity(words.len());
                                let mut total_w = 0.0;
                                SVG_TEXT_LAYOUT_CTX.with(|ctx| {
                                    let mut layout_ctx = ctx.borrow_mut();
                                    for w in &words {
                                        let mut builder = layout_ctx.tree_builder(
                                            &mut font_ctx,
                                            1.0,
                                            true,
                                            &root_parley,
                                        );
                                        builder.push_text(w);
                                        let (mut layout, _) = builder.build();
                                        layout.break_all_lines(None);
                                        let wa = layout
                                            .lines()
                                            .next()
                                            .map_or(0.0, |l| f64::from(l.metrics().advance));
                                        total_w += wa;
                                        word_advs.push(wa);
                                    }
                                });
                                let gap = (iw - total_w) / ((words.len() - 1) as f64);
                                let mut wx = ix0;
                                for (wi, (w, wa)) in words.iter().zip(word_advs.iter()).enumerate() {
                                    let _ = write!(out, "<tspan x=\"{}\"", fmt_num(wx));
                                    if wi == 0 {
                                        let _ = write!(out, " y=\"{}\"", fmt_num(y));
                                    }
                                    out.push('>');
                                    encode_text(w, &mut out);
                                    out.push_str("</tspan>");
                                    wx += wa + gap;
                                }
                            } else {
                                let _ = write!(out, "<tspan x=\"{}\" y=\"{}\">", fmt_num(ix0), fmt_num(y));
                                encode_text(line_text, &mut out);
                                out.push_str("</tspan>");
                            }
                        } else {
                            let x = match align {
                                ShapeAlign::Start | ShapeAlign::Justify => ix0,
                                ShapeAlign::Middle => (ix0 + ix1) * 0.5,
                                ShapeAlign::End => ix1,
                            };
                            let _ = write!(out, "<tspan x=\"{}\" y=\"{}\">", fmt_num(x), fmt_num(y));
                            encode_text(line_text, &mut out);
                            out.push_str("</tspan>");
                        }
                        cursor += skip + len;
                        placed = true;
                        break;
                    }
                }
                if placed {
                    y_top += line_height;
                } else {
                    y_top += 0.25;
                }
            }
        } else {
            let (sx0, sx1) = shape.x_bounds();
            let mut x_right = sx1;
            while x_right - line_height >= sx0 - 1e-4 && cursor < flat_owned.len() {
                let x_left = x_right - line_height;
                let Some((iy0, iy1)) = shape.vertical_band(x_left, x_right) else {
                    x_right -= 1.0;
                    continue;
                };
                let ih = iy1 - iy0;
                let rem = flat_owned[cursor..].trim_start_matches(|c: char| c.is_ascii_whitespace());
                let skip = flat_owned.len() - cursor - rem.len();
                if rem.is_empty() {
                    cursor = flat_owned.len();
                    break;
                }
                let mut broken: Option<(usize, f64)> = None;
                SVG_TEXT_LAYOUT_CTX.with(|ctx| {
                    let mut layout_ctx = ctx.borrow_mut();
                    let mut builder =
                        layout_ctx.tree_builder(&mut font_ctx, 1.0, true, &root_parley);
                    builder.push_text(rem);
                    let (mut layout, _) = builder.build();
                    layout.break_all_lines(Some(ih as f32));
                    if let Some(line) = layout.lines().next() {
                        let adv = f64::from(line.metrics().advance);
                        let r = line.text_range();
                        if r.end > r.start && adv <= ih + 0.5 {
                            broken = Some((r.end, adv));
                        }
                    }
                });
                if let Some((len, _adv)) = broken {
                    let line_text = rem[..len].trim_end_matches(|c: char| c.is_ascii_whitespace());
                    let is_last = cursor + skip + len >= flat_owned.len();
                    let y = match align {
                        ShapeAlign::Start | ShapeAlign::Justify => iy0,
                        ShapeAlign::Middle => (iy0 + iy1) * 0.5,
                        ShapeAlign::End => iy1,
                    };
                    let x = x_right - line_height * 0.5;
                    let _ = write!(out, "<tspan x=\"{}\" y=\"{}\"", fmt_num(x), fmt_num(y));
                    if align == ShapeAlign::Justify && !is_last {
                        let _ = write!(out, " textLength=\"{}\"", fmt_num(ih));
                    }
                    out.push('>');
                    encode_text(line_text, &mut out);
                    out.push_str("</tspan>");
                    cursor += skip + len;
                    x_right -= line_height;
                } else {
                    x_right -= 1.0;
                }
            }
        }
    }

    Some((out, anchor_override))
}
