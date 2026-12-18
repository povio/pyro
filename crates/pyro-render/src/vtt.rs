//! WebVTT cue box layout, positioning, and `::cue` / `::cue(...)` styling (WebVTT 1 § 6 & § 7).
//!
//! Renders active cues of a `<video>` element into a transparent overlay `BaseDocument` sized to
//! the `<video>`'s content box, painted directly on top of the video frame by `blitz-paint`.

use blitz_dom::{BaseDocument, DocumentConfig};
use blitz_traits::shell::Viewport;
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Payload {
    current_time: f64,
    #[serde(default)]
    styles: Vec<String>,
    #[serde(default)]
    track_styles: Vec<Option<Vec<String>>>,
    #[serde(default)]
    cues: Vec<Cue>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Cue {
    #[serde(default)]
    track_index: usize,
    #[serde(default)]
    id: String,
    #[serde(default)]
    vertical: String,
    #[serde(default = "default_true")]
    snap_to_lines: bool,
    #[serde(default)]
    line: serde_json::Value,
    #[serde(default = "default_start")]
    line_align: String,
    #[serde(default)]
    position: serde_json::Value,
    #[serde(default = "default_auto")]
    position_align: String,
    #[serde(default = "default_100")]
    size: f64,
    #[serde(default = "default_center")]
    align: String,
    #[serde(default)]
    text: String,
    #[serde(default)]
    language: String,
    #[serde(default)]
    region: Option<Region>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Region {
    #[serde(default)]
    id: String,
    #[serde(default = "default_100")]
    width: f64,
    #[serde(default = "default_3")]
    lines: u32,
    #[serde(default)]
    region_anchor_x: f64,
    #[serde(default = "default_100")]
    region_anchor_y: f64,
    #[serde(default)]
    viewport_anchor_x: f64,
    #[serde(default = "default_100")]
    viewport_anchor_y: f64,
    #[serde(default)]
    #[allow(dead_code)]
    scroll: String,
}

fn default_true() -> bool { true }
fn default_start() -> String { "start".to_owned() }
fn default_auto() -> String { "auto".to_owned() }
fn default_center() -> String { "center".to_owned() }
fn default_100() -> f64 { 100.0 }
fn default_3() -> u32 { 3 }

/// Builds a laid-out WebVTT overlay `BaseDocument` for a `<video>` element's content box.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_overlay(
    json: &str,
    video_width: u32,
    video_height: u32,
    dpr: f32,
    snap: &crate::Snapshot,
    doc_css: &[String],
    container_css: &str,
    media_props: &[(&'static str, String)],
    media_device: Option<&style::device::Device>,
    font_ctx: parley::FontContext,
    fetcher: &std::sync::Arc<dyn crate::Fetcher>,
    resources: &mut crate::net::ResourceCache,
    fetch_timeout: std::time::Duration,
) -> Option<Box<BaseDocument>> {
    if video_width == 0 || video_height == 0 {
        return None;
    }
    let payload: Payload = serde_json::from_str(json).ok()?;
    if payload.cues.is_empty() {
        return None;
    }

    let font_size_px = f64::from(video_width.min(video_height)) * 0.05;

    // 1. Collect @font-face / @keyframes rules and translated ::cue / ::cue-region rules from document CSS.
    let mut font_faces = String::new();
    let mut author_cue_css = String::new();
    for sheet in doc_css {
        extract_at_rules(sheet, &mut font_faces);
        rewrite_cue_stylesheet(sheet, false, media_props, media_device, &mut author_cue_css);
    }

    // 2. Collect embedded WebVTT STYLE blocks (placed after author stylesheets so they win
    //    cascade priority per WebVTT § 7.2, with @import and external URLs blocked).
    //    When per-track `track_styles` are provided, scope each track's styles to its own cues.
    let mut embedded_cue_css = String::new();
    for block in &payload.styles {
        extract_at_rules(block, &mut font_faces);
        rewrite_cue_stylesheet(block, true, media_props, media_device, &mut embedded_cue_css);
    }
    for (ti, blocks) in payload.track_styles.iter().enumerate() {
        let Some(blocks) = blocks else { continue };
        let mut scoped = String::new();
        for block in blocks {
            extract_at_rules(block, &mut font_faces);
            rewrite_cue_stylesheet(block, true, media_props, media_device, &mut scoped);
        }
        if !scoped.is_empty() {
            let scoped = scoped
                .replace(".vtt-cue-box", "@@VTT_BOX@@")
                .replace(".vtt-region-child", "@@VTT_RCHILD@@")
                .replace(".vtt-cue", &format!("[data-vtt-track=\"{ti}\"] .vtt-cue"))
                .replace("@@VTT_BOX@@", &format!(".vtt-cue-box[data-vtt-track=\"{ti}\"]"))
                .replace("@@VTT_RCHILD@@", &format!(".vtt-region-child[data-vtt-track=\"{ti}\"]"));
            embedded_cue_css.push_str(&scoped);
        }
    }

    // 3. Build cue HTML body (grouping cues by region when a region is attached).
    let mut body = String::new();
    let mut region_groups: Vec<(usize, Vec<&Cue>)> = Vec::new();
    let mut region_defs: Vec<&Region> = Vec::new();
    let mut free_cues: Vec<&Cue> = Vec::new();

    for cue in &payload.cues {
        if let Some(region) = &cue.region {
            if let Some(idx) = region_defs.iter().position(|r| r.id == region.id && !r.id.is_empty()) {
                region_groups[idx].1.push(cue);
            } else {
                let idx = region_defs.len();
                region_defs.push(region);
                region_groups.push((idx, vec![cue]));
            }
        } else {
            free_cues.push(cue);
        }
    }

    // Render region containers.
    for (idx, cues) in &region_groups {
        let r = region_defs[*idx];
        let left = r.viewport_anchor_x - (r.region_anchor_x * r.width / 100.0);
        let region_height_px = f64::from(r.lines) * font_size_px;
        let top_px = (r.viewport_anchor_y / 100.0) * f64::from(video_height)
            - (r.region_anchor_y / 100.0) * region_height_px;
        let mut region_id_attr = String::new();
        if !r.id.is_empty() {
            region_id_attr.push_str(" id=\"");
            escape_html(&r.id, &mut region_id_attr);
            region_id_attr.push('"');
        }
        body.push_str(&format!(
            "<div{region_id_attr} class=\"vtt-region\" data-vtt-region=\"{idx}\" style=\"left:{left:.4}%;top:{top_px:.4}px;width:{:.4}%;height:{region_height_px:.4}px;\">",
            r.width
        ));
        for cue in cues {
            let align_css = css_text_align(&cue.align);
            let inner = cue_text_to_html(&cue.text, payload.current_time);
            let cue_attrs = cue_root_attrs(cue);
            body.push_str(&format!(
                "<div class=\"vtt-region-child\" data-vtt-track=\"{}\" style=\"text-align:{align_css};\"><span class=\"vtt-cue\" data-vtt-root=\"1\"{cue_attrs}>{inner}</span></div>",
                cue.track_index
            ));
        }
        body.push_str("</div>");
    }

    // Render non-region cues with WebVTT § 6.1 positioning and auto-line stacking.
    let mut auto_bottom_line = 0i32;
    let mut cue_base_styles: Vec<String> = Vec::with_capacity(free_cues.len());
    for (idx, cue) in free_cues.iter().enumerate() {
        let is_vertical = cue.vertical == "rl" || cue.vertical == "lr";
        let writing_mode = match cue.vertical.as_str() {
            "rl" => "vertical-rl",
            "lr" => "vertical-lr",
            _ => "horizontal-tb",
        };
        let align_css = css_text_align(&cue.align);

        // Computed position (WebVTT § 6.1 step 10.4).
        let position = match cue.position.as_f64() {
            Some(p) => p.clamp(0.0, 100.0),
            None => match cue.align.as_str() {
                "left" => 0.0,
                "right" => 100.0,
                _ => 50.0,
            },
        };
        // Computed position alignment (WebVTT § 6.1 step 10.5).
        let pos_align = match cue.position_align.as_str() {
            "line-left" => "line-left",
            "line-right" => "line-right",
            "center" => "center",
            _ => match cue.align.as_str() {
                "left" => "line-left",
                "right" => "line-right",
                "start" => "line-left",
                "end" => "line-right",
                _ => "center",
            },
        };
        // Maximum size (WebVTT § 6.1 step 10.6).
        let max_size = match pos_align {
            "line-left" => (100.0 - position).max(0.0),
            "line-right" => position.max(0.0),
            _ => {
                if position <= 50.0 {
                    (position * 2.0).max(0.0)
                } else {
                    ((100.0 - position) * 2.0).max(0.0)
                }
            }
        };
        let box_size = cue.size.clamp(0.0, 100.0).min(max_size);
        let inline_offset = match pos_align {
            "line-left" => position,
            "line-right" => (position - box_size).max(0.0),
            _ => (position - box_size / 2.0).max(0.0),
        };

        let mut base_style = format!(
            "writing-mode:{writing_mode};text-align:{align_css};"
        );
        if is_vertical {
            base_style.push_str(&format!("top:{inline_offset:.4}%;height:{box_size:.4}%;"));
        } else {
            base_style.push_str(&format!("left:{inline_offset:.4}%;width:{box_size:.4}%;"));
        }
        cue_base_styles.push(base_style.clone());
        let mut style = base_style;

        // Line positioning (WebVTT § 6.1 step 10.9 & 10.12).
        if cue.snap_to_lines {
            let line_num = match cue.line.as_f64() {
                Some(n) => n,
                None => {
                    auto_bottom_line -= 1;
                    f64::from(auto_bottom_line)
                }
            };
            if is_vertical {
                let offset_px = if line_num >= 0.0 {
                    line_num * font_size_px
                } else {
                    (-1.0 - line_num) * font_size_px
                };
                if cue.vertical == "rl" {
                    if line_num >= 0.0 {
                        style.push_str(&format!("right:{offset_px:.4}px;"));
                    } else {
                        style.push_str(&format!("left:{offset_px:.4}px;"));
                    }
                } else if line_num >= 0.0 {
                    style.push_str(&format!("left:{offset_px:.4}px;"));
                } else {
                    style.push_str(&format!("right:{offset_px:.4}px;"));
                }
            } else if line_num >= 0.0 {
                let top_px = line_num * font_size_px;
                style.push_str(&format!("top:{top_px:.4}px;"));
            } else {
                let bottom_px = (-1.0 - line_num) * font_size_px;
                style.push_str(&format!("bottom:{bottom_px:.4}px;"));
            }
        } else {
            let pct = cue.line.as_f64().unwrap_or(100.0).clamp(0.0, 100.0);
            if is_vertical {
                if cue.vertical == "rl" {
                    style.push_str(&format!("right:{pct:.4}%;"));
                } else {
                    style.push_str(&format!("left:{pct:.4}%;"));
                }
            } else {
                style.push_str(&format!("top:{pct:.4}%;"));
                match cue.line_align.as_str() {
                    "center" => style.push_str("transform:translateY(-50%);"),
                    "end" => style.push_str("transform:translateY(-100%);"),
                    _ => {}
                }
            }
        }

        let inner = cue_text_to_html(&cue.text, payload.current_time);
        let cue_attrs = cue_root_attrs(cue);
        body.push_str(&format!(
            "<div id=\"vtt-cue-{idx}\" class=\"vtt-cue-box\" data-vtt-track=\"{}\" style=\"{style}\"><span class=\"vtt-cue\" data-vtt-root=\"1\"{cue_attrs}>{inner}</span></div>",
            cue.track_index
        ));
    }

    let html = format!(
        "<!DOCTYPE html><html><head><style>\
        {font_faces}\
        html,body{{margin:0;padding:0;width:{video_width}px;height:{video_height}px;background:transparent;position:relative;overflow:hidden;}}\
        body{{{container_css}}}\
        .vtt-cue-box{{position:absolute;unicode-bidi:plaintext;overflow-wrap:break-word;text-wrap:balance;font-family:sans-serif;font-size:{font_size_px:.4}px;white-space:pre-line;}}\
        .vtt-cue{{color:rgba(255,255,255,1);background-color:rgba(0,0,0,0.8);white-space:pre-line;}}\
        .vtt-region{{position:absolute;writing-mode:horizontal-tb;overflow-wrap:break-word;font-family:sans-serif;font-size:{font_size_px:.4}px;color:rgba(255,255,255,1);white-space:pre-line;overflow:hidden;min-height:0;display:inline-flex;flex-flow:column;justify-content:flex-end;}}\
        .vtt-region-child{{position:relative;unicode-bidi:plaintext;width:auto;text-align:center;}}\
        b{{font-weight:bold;}}i{{font-style:italic;}}u{{text-decoration:underline;}}\
        ruby{{display:ruby;}}rt{{display:ruby-text;font-size:50%;}}\
        {author_cue_css}\
        {embedded_cue_css}\
        </style></head><body>{body}</body></html>"
    );

    let phys_w = (f32::from(video_width as u16) * dpr).round().max(1.0) as u32;
    let phys_h = (f32::from(video_height as u16) * dpr).round().max(1.0) as u32;
    let bridge = crate::net::Bridge::new_eager(snap, fetcher.clone(), resources.scoped(&snap.resource_scope));
    let config = DocumentConfig {
        viewport: Some(Viewport::new(phys_w, phys_h, dpr, blitz_traits::shell::ColorScheme::Light)),
        base_url: (!snap.base_url.is_empty()).then(|| snap.base_url.clone()),
        net_provider: Some(bridge.provider()),
        font_ctx: Some(font_ctx),
        style_threading: blitz_dom::StyleThreading::Sequential,
        raster_budget: snap.raster_budget.clone(),
        ..DocumentConfig::default()
    };
    let mut doc = blitz_html::HtmlDocument::from_html(&html, config).into_inner();
    let _ = bridge.settle(&mut doc, std::time::Instant::now() + fetch_timeout, std::time::Duration::ZERO, false);
    if !region_groups.is_empty() {
        adjust_regions(&mut doc, &region_defs, video_height as f32, font_size_px as f32);
    }
    if !free_cues.is_empty() {
        adjust_cues(
            &mut doc,
            &free_cues,
            &cue_base_styles,
            video_width as f32,
            video_height as f32,
            font_size_px as f32,
        );
    }
    doc.ensure_paint_tree();
    Some(Box::new(doc))
}

fn cue_root_attrs(cue: &Cue) -> String {
    let mut attrs = String::new();
    if !cue.id.is_empty() {
        attrs.push_str(" id=\"");
        escape_html(&cue.id, &mut attrs);
        attrs.push('"');
    }
    if !cue.language.is_empty() {
        attrs.push_str(" lang=\"");
        escape_html(&cue.language, &mut attrs);
        attrs.push('"');
    }
    attrs
}

/// Adjusts WebVTT region heights and vertical positions post-layout when `::cue-region`
/// overrides `line-height` or `font-size`.
fn adjust_regions(
    doc: &mut BaseDocument,
    region_defs: &[&Region],
    video_height: f32,
    fallback_line_h: f32,
) {
    let mut updates: Vec<(blitz_dom::NodeId, String)> = Vec::new();
    for node_id in doc.query_selector_all(".vtt-region").unwrap_or_default() {
        let Some(node) = doc.get_node(node_id) else { continue };
        let Some(idx) = node
            .element_data()
            .and_then(|e| e.attr(blitz_dom::LocalName::from("data-vtt-region")))
            .and_then(|v| v.parse::<usize>().ok())
        else {
            continue;
        };
        let Some(r) = region_defs.get(idx) else { continue };
        let line_h = node
            .children
            .iter()
            .filter_map(|&cid| doc.get_node(cid))
            .find_map(|child| {
                child
                    .element_data()
                    .and_then(|e| e.inline_layout_data.as_ref())
                    .and_then(|il| il.layout.lines().next())
                    .map(|line| line.metrics().line_height)
                    .filter(|&lh| lh > 0.0)
            })
            .unwrap_or(fallback_line_h);
        if (line_h - fallback_line_h).abs() > 0.5 {
            let left = r.viewport_anchor_x - (r.region_anchor_x * r.width / 100.0);
            let region_height_px = (r.lines as f32) * line_h;
            let top_px = ((r.viewport_anchor_y as f32) / 100.0) * video_height
                - ((r.region_anchor_y as f32) / 100.0) * region_height_px;
            updates.push((
                node_id,
                format!(
                    "left:{left:.4}%;top:{top_px:.4}px;width:{:.4}%;height:{region_height_px:.4}px;",
                    r.width
                ),
            ));
        }
    }
    if !updates.is_empty() {
        let style_attr = blitz_dom::QualName::new(None, blitz_dom::ns!(), blitz_dom::local_name!("style"));
        {
            let mut mutator = doc.mutate();
            for (node_id, style) in updates {
                mutator.set_attribute(node_id, style_attr.clone(), &style);
            }
        }
        doc.resolve(0.0);
    }
}

/// WebVTT § 6.1 step 10.12: post-layout line stepping, overlap avoidance, viewport clamping, and
/// out-of-bounds suppression for both `snap-to-lines` and percentage-positioned cues.
fn adjust_cues(
    doc: &mut BaseDocument,
    free_cues: &[&Cue],
    base_styles: &[String],
    video_width: f32,
    video_height: f32,
    fallback_step: f32,
) {
    let mut placed: Vec<(f32, f32, f32, f32)> = Vec::with_capacity(free_cues.len());
    let mut updates: Vec<(blitz_dom::NodeId, String)> = Vec::new();

    for (idx, cue) in free_cues.iter().enumerate() {
        let Some(node_id) = doc.get_element_by_id(&format!("vtt-cue-{idx}")) else {
            continue;
        };
        let Some(node) = doc.get_node(node_id) else {
            continue;
        };
        let layout = *node.final_layout();
        let orig_x = layout.location.x;
        let orig_y = layout.location.y;
        let w = layout.size.width;
        let h = layout.size.height;

        let is_vertical = cue.vertical == "rl" || cue.vertical == "lr";
        if is_vertical || h <= 0.0 {
            placed.push((orig_x, orig_y, w, h));
            continue;
        }

        if h > video_height + 0.5 || w > video_width + 0.5 {
            let mut style = base_styles[idx].clone();
            style.push_str("display:none;");
            updates.push((node_id, style));
            continue;
        }

        let fits = |cx: f32, cy: f32| {
            cx >= -0.5 && cx + w <= video_width + 0.5 && cy >= -0.5 && cy + h <= video_height + 0.5
        };
        let overlaps = |cx: f32, cy: f32| {
            placed.iter().any(|&(px, py, pw, ph)| {
                cx < px + pw - 0.5 && cx + w > px + 0.5 && cy < py + ph - 0.5 && cy + h > py + 0.5
            })
        };

        let chosen: Option<(f32, f32)> = if cue.snap_to_lines {
            let first_line_h = node
                .element_data()
                .and_then(|e| e.inline_layout_data.as_ref())
                .and_then(|il| il.layout.lines().next())
                .map(|line| line.metrics().line_height)
                .filter(|&lh| lh > 0.0)
                .unwrap_or(if h > 0.0 { h } else { fallback_step });
            let step = first_line_h.max(1.0);
            let (init_y, step_dir) = match cue.line.as_f64() {
                Some(n) if n >= 0.0 => ((n as f32) * step, step),
                Some(n) => (video_height - h - ((-1.0 - n) as f32) * step, -step),
                None => (video_height - h, -step),
            };
            let mut found = None;
            let mut cy = init_y;
            for _ in 0..256 {
                if fits(orig_x, cy) && !overlaps(orig_x, cy) {
                    found = Some((orig_x, cy));
                    break;
                }
                if (step_dir < 0.0 && cy < -0.5) || (step_dir > 0.0 && cy + h > video_height + 0.5) {
                    break;
                }
                cy += step_dir;
            }
            if found.is_none() {
                let mut cy = init_y - step_dir;
                for _ in 0..256 {
                    if (step_dir < 0.0 && cy + h > video_height + 0.5) || (step_dir > 0.0 && cy < -0.5) {
                        break;
                    }
                    if fits(orig_x, cy) && !overlaps(orig_x, cy) {
                        found = Some((orig_x, cy));
                        break;
                    }
                    cy -= step_dir;
                }
            }
            found
        } else {
            let pct = cue.line.as_f64().unwrap_or(100.0).clamp(0.0, 100.0) as f32;
            let raw_y = match cue.line_align.as_str() {
                "center" => (pct / 100.0) * video_height - h * 0.5,
                "end" => (pct / 100.0) * video_height - h,
                _ => (pct / 100.0) * video_height,
            };
            let init_y = raw_y.clamp(0.0, (video_height - h).max(0.0));
            let init_x = orig_x.clamp(0.0, (video_width - w).max(0.0));
            let mut xs = vec![init_x, 0.0, (video_width - w).max(0.0)];
            let mut ys = vec![init_y, 0.0, (video_height - h).max(0.0)];
            for &(px, py, pw, ph) in &placed {
                xs.push((px - w).clamp(0.0, (video_width - w).max(0.0)));
                xs.push((px + pw).clamp(0.0, (video_width - w).max(0.0)));
                ys.push((py - h).clamp(0.0, (video_height - h).max(0.0)));
                ys.push((py + ph).clamp(0.0, (video_height - h).max(0.0)));
            }
            let mut best: Option<(f32, f32, f32)> = None;
            for &cy in &ys {
                for &cx in &xs {
                    if !fits(cx, cy) || overlaps(cx, cy) {
                        continue;
                    }
                    let d2 = (cx - init_x).powi(2) + (cy - init_y).powi(2);
                    let better = match best {
                        None => true,
                        Some((bd2, bx, by)) => {
                            d2 < bd2 - 0.01
                                || ((d2 - bd2).abs() <= 0.01
                                    && (cy < by - 0.01 || ((cy - by).abs() <= 0.01 && cx < bx - 0.01)))
                        }
                    };
                    if better {
                        best = Some((d2, cx, cy));
                    }
                }
            }
            best.map(|(_, cx, cy)| (cx, cy))
        };

        match chosen {
            Some((x, y)) => {
                placed.push((x, y, w, h));
                if (x - orig_x).abs() > 0.5 || (y - orig_y).abs() > 0.5 {
                    let mut style = base_styles[idx].clone();
                    if (x - orig_x).abs() > 0.5 {
                        style.push_str(&format!("left:{x:.4}px;"));
                    }
                    style.push_str(&format!("top:{y:.4}px;"));
                    updates.push((node_id, style));
                }
            }
            None => {
                let mut style = base_styles[idx].clone();
                style.push_str("display:none;");
                updates.push((node_id, style));
            }
        }
    }

    if !updates.is_empty() {
        let style_attr = blitz_dom::QualName::new(None, blitz_dom::ns!(), blitz_dom::local_name!("style"));
        {
            let mut mutator = doc.mutate();
            for (node_id, style) in updates {
                mutator.set_attribute(node_id, style_attr.clone(), &style);
            }
        }
        doc.resolve(0.0);
    }
}

fn css_text_align(align: &str) -> &'static str {
    match align {
        "start" => "start",
        "end" => "end",
        "left" => "left",
        "right" => "right",
        _ => "center",
    }
}

/// Converts WebVTT cue text into HTML using `<c>`, `<v voice="...">`, `<lang lang="...">`,
/// `<b>`, `<i>`, `<u>`, `<ruby>`, `<rt>` and `data-vtt-past` / `data-vtt-future` attributes.
fn cue_text_to_html(text: &str, current_time: f64) -> String {
    let mut out = String::with_capacity(text.len() + 32);
    let mut stack: Vec<&'static str> = Vec::new();
    let mut ts_state: Option<bool> = None; // Some(true) = past, Some(false) = future
    let mut ts_span_open = false;

    let close_ts_span = |out: &mut String, open: &mut bool| {
        if *open {
            out.push_str("</span>");
            *open = false;
        }
    };

    let bytes = text.as_bytes();
    let mut pos = 0usize;
    while pos < bytes.len() {
        if bytes[pos] != b'<' {
            let end = text[pos..].find('<').map_or(bytes.len(), |i| pos + i);
            let raw = &text[pos..end];
            let decoded = if raw.contains('&') {
                pyro_dom::prescan::decode_webvtt_references(raw)
            } else {
                std::borrow::Cow::Borrowed(raw)
            };
            if let Some(is_past) = ts_state {
                if !ts_span_open {
                    out.push_str(if is_past {
                        "<span data-vtt-past=\"1\">"
                    } else {
                        "<span data-vtt-future=\"1\">"
                    });
                    ts_span_open = true;
                }
            }
            escape_html(&decoded, &mut out);
            pos = end;
            continue;
        }
        let end = text[pos + 1..].find('>').map_or(bytes.len(), |i| pos + 1 + i);
        let tag = &text[pos + 1..end];
        pos = (end + 1).min(bytes.len());

        if let Some(close_name) = tag.strip_prefix('/') {
            close_ts_span(&mut out, &mut ts_span_open);
            if close_name == "ruby" && stack.last() == Some(&"rt") {
                stack.pop();
                out.push_str("</rt>");
                if stack.last() == Some(&"ruby") {
                    stack.pop();
                    out.push_str("</ruby>");
                }
            } else if !close_name.is_empty() && stack.last() == Some(&close_name) {
                let popped = stack.pop().unwrap();
                out.push_str("</");
                out.push_str(popped);
                out.push('>');
            }
            continue;
        }

        // Timestamp tag: <MM:SS.mmm> or <HH:MM:SS.mmm>
        if tag.as_bytes().first().is_some_and(u8::is_ascii_digit) {
            if let Some(ts) = parse_cue_timestamp(tag) {
                close_ts_span(&mut out, &mut ts_span_open);
                ts_state = Some(ts <= current_time);
            }
            continue;
        }

        let split = tag.find(|c: char| matches!(c, '\t' | '\n' | '\x0C' | ' '));
        let head = match split {
            Some(i) => &tag[..i],
            None => tag,
        };
        let mut parts = head.split('.');
        let name = parts.next().unwrap_or("");
        let canonical: &'static str = match name {
            "c" => "c",
            "i" => "i",
            "b" => "b",
            "u" => "u",
            "ruby" => "ruby",
            "rt" => "rt",
            "v" => "v",
            "lang" => "lang",
            _ => continue,
        };
        if canonical == "rt" && stack.last() != Some(&"ruby") {
            continue;
        }
        close_ts_span(&mut out, &mut ts_span_open);
        out.push('<');
        out.push_str(canonical);
        let classes: Vec<&str> = parts.filter(|s| !s.is_empty()).collect();
        if !classes.is_empty() {
            out.push_str(" class=\"");
            for (idx, cls) in classes.iter().enumerate() {
                if idx > 0 {
                    out.push(' ');
                }
                escape_html(cls, &mut out);
            }
            out.push('"');
        }
        if canonical == "v" || canonical == "lang" {
            let raw_ann = split.map_or("", |i| &tag[i + 1..]);
            let decoded = if raw_ann.contains('&') {
                pyro_dom::prescan::decode_webvtt_references(raw_ann)
            } else {
                std::borrow::Cow::Borrowed(raw_ann)
            };
            let normalized: String = decoded.split_whitespace().collect::<Vec<_>>().join(" ");
            let attr_name = if canonical == "v" { "voice" } else { "lang" };
            out.push(' ');
            out.push_str(attr_name);
            out.push_str("=\"");
            escape_html(&normalized, &mut out);
            out.push('"');
        }
        if let Some(is_past) = ts_state {
            out.push_str(if is_past {
                " data-vtt-past=\"1\""
            } else {
                " data-vtt-future=\"1\""
            });
        }
        out.push('>');
        stack.push(canonical);
    }

    close_ts_span(&mut out, &mut ts_span_open);
    while let Some(popped) = stack.pop() {
        out.push_str("</");
        out.push_str(popped);
        out.push('>');
    }
    out
}

fn parse_cue_timestamp(tag: &str) -> Option<f64> {
    let (time_part, ms_part) = tag.split_once('.')?;
    if ms_part.len() != 3 || !ms_part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let ms: u64 = ms_part.parse().ok()?;
    let parts: Vec<&str> = time_part.split(':').collect();
    let (h, m, s) = match parts.as_slice() {
        [m, s] if m.len() == 2 && s.len() == 2 => (0u64, m.parse::<u64>().ok()?, s.parse::<u64>().ok()?),
        [h, m, s] if !h.is_empty() && m.len() == 2 && s.len() == 2 => {
            (h.parse::<u64>().ok()?, m.parse::<u64>().ok()?, s.parse::<u64>().ok()?)
        }
        _ => return None,
    };
    if m >= 60 || s >= 60 {
        return None;
    }
    Some((h * 3600 + m * 60 + s) as f64 + (ms as f64) / 1000.0)
}

fn escape_html(s: &str, out: &mut String) {
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
}

/// Extracts `@font-face { ... }` and `@keyframes { ... }` rules from a stylesheet.
fn extract_at_rules(css: &str, out: &mut String) {
    let clean = strip_css_comments(css);
    let lower = clean.to_ascii_lowercase();
    for kw in ["@font-face", "@keyframes", "@-webkit-keyframes"] {
        let mut pos = 0usize;
        while let Some(rel) = lower[pos..].find(kw) {
            let start = pos + rel;
            let Some(brace_rel) = clean[start..].find('{') else { break };
            let body_start = start + brace_rel + 1;
            let end = find_matching_brace(&clean, body_start).unwrap_or(clean.len());
            if end < clean.len() {
                out.push_str(&clean[start..=end]);
            } else {
                out.push_str(&clean[start..]);
                out.push('}');
            }
            out.push('\n');
            pos = end.saturating_add(1).min(clean.len());
        }
    }
}

/// Rewrites `::cue`, `::cue(...)`, `::cue-region`, and `::cue-region(...)` rules from a CSS
/// stylesheet into rules matching our overlay DOM, filtering declarations to WebVTT-allowed
/// properties and blocking `@import` and external URLs in embedded CSS.
fn rewrite_cue_stylesheet(
    css: &str,
    embedded: bool,
    media_props: &[(&'static str, String)],
    media_device: Option<&style::device::Device>,
    out: &mut String,
) {
    let clean = strip_css_comments(css);
    rewrite_block(&clean, embedded, media_props, media_device, out);
}

fn rewrite_block(
    css: &str,
    embedded: bool,
    media_props: &[(&'static str, String)],
    media_device: Option<&style::device::Device>,
    out: &mut String,
) {
    let bytes = css.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i] == b'}' {
            i += 1;
            continue;
        }
        if bytes[i] == b'@' {
            // At-rule: handle @layer / @media / @supports by recursing; skip @import / @font-face / etc.
            let start = i;
            let mut in_str: Option<u8> = None;
            while i < bytes.len() {
                let b = bytes[i];
                if let Some(q) = in_str {
                    if b == b'\\' {
                        i += 2;
                        continue;
                    }
                    if b == q {
                        in_str = None;
                    }
                } else if b == b'"' || b == b'\'' {
                    in_str = Some(b);
                } else if b == b';' || b == b'{' {
                    break;
                }
                i += 1;
            }
            if i >= bytes.len() {
                break;
            }
            let prelude = css[start..i].trim();
            if bytes[i] == b';' {
                let lower = prelude.to_ascii_lowercase();
                if lower.starts_with("@layer") {
                    out.push_str(prelude);
                    out.push_str(";\n");
                }
                i += 1;
                continue;
            }
            // Block at-rule `{ ... }`.
            let end = find_matching_brace(css, i + 1).unwrap_or(css.len());
            let inner = &css[i + 1..end];
            let lower = prelude.to_ascii_lowercase();
            if lower.starts_with("@layer") {
                let mut sub = String::new();
                rewrite_block(inner, embedded, media_props, media_device, &mut sub);
                if !sub.is_empty() {
                    if embedded {
                        out.push_str(prelude);
                        out.push_str(" {\n");
                        out.push_str(&sub);
                        out.push_str("}\n");
                    } else {
                        out.push_str(&sub);
                    }
                }
            } else if lower.starts_with("@media") {
                let query = prelude[6..].trim();
                let matches = media_device
                    .is_none_or(|d| pyro_dom::cssom::MediaQueryList::parse(query).matches(d));
                if matches {
                    let mut sub = String::new();
                    rewrite_block(inner, embedded, media_props, media_device, &mut sub);
                    if !sub.is_empty() {
                        if media_device.is_some() {
                            // Evaluated against the host document's viewport so `@media` does not
                            // re-evaluate against the video cue box dimensions.
                            out.push_str(&sub);
                        } else {
                            out.push_str(prelude);
                            out.push_str(" {\n");
                            out.push_str(&sub);
                            out.push_str("}\n");
                        }
                    }
                }
            } else if lower.starts_with("@supports") || lower.starts_with("@container") {
                let mut sub = String::new();
                rewrite_block(inner, embedded, media_props, media_device, &mut sub);
                if !sub.is_empty() {
                    out.push_str(prelude);
                    out.push_str(" {\n");
                    out.push_str(&sub);
                    out.push_str("}\n");
                }
            }
            i = (end + 1).min(css.len());
            continue;
        }

        // Qualified style rule: `selector { declarations }`
        let sel_start = i;
        let mut in_str: Option<u8> = None;
        let mut paren_depth = 0usize;
        while i < bytes.len() {
            let b = bytes[i];
            if let Some(q) = in_str {
                if b == b'\\' {
                    i += 2;
                    continue;
                }
                if b == q {
                    in_str = None;
                }
            } else if b == b'"' || b == b'\'' {
                in_str = Some(b);
            } else if b == b'(' {
                paren_depth += 1;
            } else if b == b')' {
                paren_depth = paren_depth.saturating_sub(1);
            } else if b == b'{' && paren_depth == 0 {
                break;
            }
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let selector_list = css[sel_start..i].trim();
        let end = find_matching_brace(css, i + 1).unwrap_or(css.len());
        let decls = &css[i + 1..end];
        i = (end + 1).min(css.len());

        let lower_list = selector_list.to_ascii_lowercase();
        if !lower_list.contains("::cue") {
            continue;
        }

        let mut plain_cue_selectors = Vec::new();
        let mut func_root_selectors = Vec::new();
        let mut func_cue_selectors = Vec::new();
        let mut region_selectors = Vec::new();
        for sel in split_top_level_commas(selector_list) {
            match rewrite_cue_selector(sel.trim(), embedded) {
                Some(CueSelectorTarget::PlainCue(s)) => plain_cue_selectors.push(s),
                Some(CueSelectorTarget::FuncRoot(s)) => func_root_selectors.push(s),
                Some(CueSelectorTarget::FuncCue(s)) => func_cue_selectors.push(s),
                Some(CueSelectorTarget::Region(s)) => region_selectors.push(s),
                None => {}
            }
        }
        if !plain_cue_selectors.is_empty() {
            let (cue_decls, box_decls) = filter_vtt_declarations(decls, false, true, embedded, media_props);
            if !box_decls.is_empty() {
                out.push_str(".vtt-cue-box, .vtt-region-child { ");
                out.push_str(&box_decls);
                out.push_str(" }\n");
            }
            if !cue_decls.is_empty() {
                out.push_str(&plain_cue_selectors.join(", "));
                out.push_str(" { ");
                out.push_str(&cue_decls);
                out.push_str(" }\n");
            }
        }
        if !func_root_selectors.is_empty() {
            let (cue_decls, box_decls) = filter_vtt_declarations(decls, true, true, embedded, media_props);
            if !box_decls.is_empty() {
                out.push_str(".vtt-cue-box, .vtt-region-child { ");
                out.push_str(&box_decls);
                out.push_str(" }\n");
            }
            if !cue_decls.is_empty() {
                out.push_str(&func_root_selectors.join(", "));
                out.push_str(" { ");
                out.push_str(&cue_decls);
                out.push_str(" }\n");
            }
        }
        if !func_cue_selectors.is_empty() {
            let (cue_decls, box_decls) = filter_vtt_declarations(decls, true, false, embedded, media_props);
            if !box_decls.is_empty() {
                out.push_str(".vtt-cue-box, .vtt-region-child { ");
                out.push_str(&box_decls);
                out.push_str(" }\n");
            }
            if !cue_decls.is_empty() {
                out.push_str(&func_cue_selectors.join(", "));
                out.push_str(" { ");
                out.push_str(&cue_decls);
                out.push_str(" }\n");
            }
        }
        if !region_selectors.is_empty() {
            let (reg_decls, _) = filter_vtt_declarations(decls, false, false, embedded, media_props);
            if !reg_decls.is_empty() {
                out.push_str(&region_selectors.join(", "));
                out.push_str(" { ");
                out.push_str(&reg_decls);
                out.push_str(" }\n");
            }
        }
    }
}

enum CueSelectorTarget {
    PlainCue(String),
    FuncRoot(String),
    FuncCue(String),
    Region(String),
}

fn prefix_matches_cue_origin(prefix: &str, embedded: bool) -> bool {
    if prefix.is_empty() || prefix == "*" || prefix == "*|*" || prefix == "|*" {
        return true;
    }
    if embedded {
        // In embedded WebVTT STYLE blocks, the originating element is a hypothetical empty
        // element with no tag name, no namespace, no attributes, no classes, no IDs, and
        // no ancestors/siblings.
        let lower = prefix.to_ascii_lowercase();
        if prefix.contains(char::is_whitespace)
            || prefix.contains('>')
            || prefix.contains('+')
            || prefix.contains('~')
            || prefix.contains('#')
            || prefix.contains('.')
            || prefix.contains('[')
            || !prefix.starts_with(':')
        {
            return false;
        }
        // `:not(|*)` or `:not(*)` does not match the hypothetical element.
        if lower == ":not(|*)" || lower == ":not(*)" || lower == ":not(*|*)" {
            return false;
        }
        return true;
    }
    let last_part = prefix.split_whitespace().last().unwrap_or("");
    let lower_last = last_part.to_ascii_lowercase();
    lower_last.starts_with("video")
        || lower_last.starts_with('#')
        || lower_last.starts_with('.')
        || lower_last.starts_with('[')
        || lower_last.starts_with(':')
        || lower_last == "*|*"
        || lower_last == "|*"
        || lower_last == "*"
}

/// Rewrites a single selector containing `::cue`, `::cue(...)`, `::cue-region`, or `::cue-region(...)`
/// into a selector matching our overlay DOM.
fn rewrite_cue_selector(sel: &str, embedded: bool) -> Option<CueSelectorTarget> {
    let lower = sel.to_ascii_lowercase();
    let idx = lower.find("::cue")?;
    if idx > 0 && sel.as_bytes()[idx - 1] == b':' {
        return None;
    }
    let raw_prefix = &sel[..idx];
    if raw_prefix.chars().last().is_some_and(char::is_whitespace) {
        return None;
    }
    let prefix = raw_prefix.trim();
    if !prefix_matches_cue_origin(prefix, embedded) {
        return None;
    }
    let after = &sel[idx + 5..];
    if let Some(reg_after) = after.strip_prefix("-region") {
        if reg_after.is_empty() {
            return Some(CueSelectorTarget::Region(".vtt-region".to_owned()));
        }
        if let Some(rest) = reg_after.strip_prefix('(') {
            let inner = rest.strip_suffix(')')?.trim();
            if inner.is_empty() {
                return None;
            }
            return Some(CueSelectorTarget::Region(format!(".vtt-region{inner}")));
        }
        return None;
    }
    if after.is_empty() {
        return Some(CueSelectorTarget::PlainCue(".vtt-cue".to_owned()));
    }
    if let Some(rest) = after.strip_prefix('(') {
        let rest = rest.strip_suffix(')')?;
        let inner = rest.trim();
        if inner.is_empty() {
            return None;
        }
        return rewrite_cue_function_arg(inner);
    }
    None
}

/// Rewrites the selector inside `::cue(<arg>)`.
fn rewrite_cue_function_arg(arg: &str) -> Option<CueSelectorTarget> {
    let mut s = arg.to_owned();
    if let Some(pipe_idx) = s.find('|') {
        let ns = &s[..pipe_idx];
        let is_attr_op = s.as_bytes().get(pipe_idx + 1) == Some(&b'=');
        if !is_attr_op {
            if ns.is_empty() || ns == "*" {
                s = s[pipe_idx + 1..].to_owned();
            } else {
                return None;
            }
        }
    }
    if s == "*" {
        return Some(CueSelectorTarget::FuncRoot(".vtt-cue, .vtt-cue *".to_owned()));
    }
    s = s.replace(":past", "[data-vtt-past]");
    s = s.replace(":future", "[data-vtt-future]");
    s = s.replace(":root", "[data-vtt-root]");
    if s == "[data-vtt-root]" {
        return Some(CueSelectorTarget::FuncRoot(".vtt-cue[data-vtt-root]".to_owned()));
    }
    if s.starts_with('#') || s.starts_with('[') || s.starts_with(':') {
        return Some(CueSelectorTarget::FuncCue(format!(".vtt-cue{s}, .vtt-cue {s}")));
    }
    Some(CueSelectorTarget::FuncCue(format!(".vtt-cue {s}")))
}

fn contains_non_data_url(val: &str) -> bool {
    let lower = val.to_ascii_lowercase();
    let mut pos = 0usize;
    while let Some(rel) = lower[pos..].find("url(") {
        let after = lower[pos + rel + 4..].trim_start();
        let unquoted = after.strip_prefix('"').or_else(|| after.strip_prefix('\'')).unwrap_or(after);
        if !unquoted.starts_with("data:") {
            return true;
        }
        pos += rel + 4;
    }
    false
}

fn media_prop<'a>(media_props: &'a [(&'static str, String)], name: &str) -> Option<&'a str> {
    media_props.iter().find(|&&(k, _)| k == name).map(|(_, v)| v.as_str())
}

fn push_resolved_inherit(
    prop: &str,
    is_root_target: bool,
    media_props: &[(&'static str, String)],
    cue_out: &mut String,
    box_out: &mut String,
) -> bool {
    if !is_root_target || media_props.is_empty() {
        return false;
    }
    let emit = |out: &mut String, name: &str| {
        if let Some(v) = media_prop(media_props, name) {
            out.push_str(name);
            out.push(':');
            out.push_str(v);
            out.push(';');
        }
    };
    match prop {
        "font" => {
            for p in ["font-style", "font-variant-caps", "font-weight", "font-stretch", "font-size", "line-height", "font-family"] {
                emit(cue_out, p);
                emit(box_out, p);
            }
            true
        }
        "white-space" => {
            for p in ["white-space-collapse", "text-wrap-mode"] {
                emit(cue_out, p);
                emit(box_out, p);
            }
            box_out.push_str("text-wrap-style:auto;");
            true
        }
        "background" => {
            for p in ["background-color", "background-image", "background-repeat", "background-position-x", "background-position-y", "background-size", "background-clip", "background-origin", "background-attachment"] {
                emit(cue_out, p);
            }
            true
        }
        "outline" => {
            for p in ["outline-width", "outline-style", "outline-color", "outline-offset"] {
                emit(box_out, p);
            }
            true
        }
        "text-decoration" => {
            for p in ["text-decoration-line", "text-decoration-color", "text-decoration-style", "text-decoration-thickness"] {
                emit(cue_out, p);
            }
            true
        }
        "outline-width" | "outline-style" | "outline-color" | "outline-offset" => {
            emit(box_out, prop);
            true
        }
        _ => {
            if media_prop(media_props, prop).is_some() {
                emit(cue_out, prop);
                if matches!(prop, "font-family" | "font-size" | "font-style" | "font-weight" | "font-variant" | "font-stretch" | "line-height") {
                    emit(box_out, prop);
                }
                true
            } else {
                false
            }
        }
    }
}

/// Filters CSS declarations to ONLY the properties allowed on WebVTT cues (WebVTT § 7.2.1).
/// Returns `(cue_decls, box_decls)` where `box_decls` holds inherited layout properties (`font*`,
/// `line-height`, `white-space`) and `outline*` that apply to `.vtt-cue-box`.
fn filter_vtt_declarations(
    decls: &str,
    is_cue_function: bool,
    is_root_target: bool,
    embedded: bool,
    media_props: &[(&'static str, String)],
) -> (String, String) {
    let mut cue_out = String::new();
    let mut box_out = String::new();
    for part in split_top_level_semicolons(decls) {
        let part = part.trim();
        let Some((name, value)) = part.split_once(':') else { continue };
        let prop = name.trim().to_ascii_lowercase();
        let val = value.trim();
        if val.is_empty() {
            continue;
        }
        let allowed = matches!(
            prop.as_str(),
            "color"
                | "visibility"
                | "text-decoration"
                | "text-decoration-line"
                | "text-decoration-color"
                | "text-decoration-style"
                | "text-decoration-thickness"
                | "text-shadow"
                | "background"
                | "background-color"
                | "background-image"
                | "background-repeat"
                | "background-position"
                | "background-size"
                | "background-clip"
                | "background-origin"
                | "background-attachment"
                | "outline"
                | "outline-width"
                | "outline-style"
                | "outline-color"
                | "outline-offset"
                | "font"
                | "font-family"
                | "font-size"
                | "font-style"
                | "font-weight"
                | "font-variant"
                | "font-stretch"
                | "line-height"
                | "white-space"
                | "text-combine-upright"
                | "ruby-position"
                | "ruby-overhang"
                | "ruby-align"
                | "transition"
                | "transition-property"
                | "transition-duration"
                | "transition-timing-function"
                | "transition-delay"
                | "animation"
                | "animation-name"
                | "animation-duration"
                | "animation-timing-function"
                | "animation-delay"
                | "animation-iteration-count"
                | "animation-direction"
                | "animation-fill-mode"
                | "animation-play-state"
        ) || (!is_cue_function && prop == "opacity");
        if !allowed {
            continue;
        }
        if embedded && contains_non_data_url(val) {
            continue;
        }
        if val.eq_ignore_ascii_case("inherit")
            && push_resolved_inherit(&prop, is_root_target, media_props, &mut cue_out, &mut box_out)
        {
            continue;
        }
        if is_root_target
            && matches!(
                prop.as_str(),
                "outline" | "outline-width" | "outline-style" | "outline-color" | "outline-offset"
            )
        {
            box_out.push_str(&prop);
            box_out.push(':');
            box_out.push_str(val);
            box_out.push(';');
            continue;
        }
        cue_out.push_str(&prop);
        cue_out.push(':');
        cue_out.push_str(val);
        let unclosed_parens = val.bytes().filter(|&b| b == b'(').count().saturating_sub(val.bytes().filter(|&b| b == b')').count());
        for _ in 0..unclosed_parens {
            cue_out.push(')');
        }
        cue_out.push(';');

        if is_root_target
            && matches!(
                prop.as_str(),
                "font"
                    | "font-family"
                    | "font-size"
                    | "font-style"
                    | "font-weight"
                    | "font-variant"
                    | "font-stretch"
                    | "line-height"
                    | "white-space"
            )
        {
            box_out.push_str(&prop);
            box_out.push(':');
            box_out.push_str(val);
            box_out.push(';');
        }
        if prop == "white-space" {
            let ws_val = val.split_whitespace().next().unwrap_or("").to_ascii_lowercase();
            if ws_val == "pre" {
                box_out.push_str("overflow:hidden;text-wrap:wrap;");
            } else if ws_val == "pre-wrap" {
                box_out.push_str("text-wrap:wrap;");
            }
        }
    }
    (cue_out, box_out)
}

fn strip_css_comments(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    let bytes = css.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
        } else {
            let ch = css[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn find_matching_brace(s: &str, start_after_open: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut depth = 1usize;
    let mut i = start_after_open;
    let mut in_str: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = in_str {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                in_str = None;
            }
        } else if b == b'"' || b == b'\'' {
            in_str = Some(b);
        } else if b == b'{' {
            depth += 1;
        } else if b == b'}' {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn split_top_level_commas(s: &str) -> Vec<&str> {
    split_top_level(s, b',')
}

fn split_top_level_semicolons(s: &str) -> Vec<&str> {
    split_top_level(s, b';')
}

fn split_top_level(s: &str, sep: u8) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut start = 0usize;
    let mut depth = 0usize;
    let mut in_str: Option<u8> = None;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = in_str {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                in_str = None;
            }
        } else if b == b'"' || b == b'\'' {
            in_str = Some(b);
        } else if b == b'(' || b == b'[' {
            depth += 1;
        } else if b == b')' || b == b']' {
            depth = depth.saturating_sub(1);
        } else if b == sep && depth == 0 {
            out.push(&s[start..i]);
            start = i + 1;
        }
        i += 1;
    }
    if start <= s.len() {
        out.push(&s[start..]);
    }
    out
}
