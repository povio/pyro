//! The canvas text API beyond `fillText` and `measureText`: the clusters of a measured or shaped line
//! (`TextMetrics.getTextClusters`, `getIndexFromOffset`, `getSelectionRects`, `getActualBoundingBox`,
//! `CanvasRenderingContext2D.shapeText`) and drawing parts of such a line (`fillTextCluster`,
//! `fillGlyphRun`, ...).
//!
//! A measurement keeps a snapshot of its text and the text state (`snapshot`, a JS array that
//! canvas2d.js hands back); the line is shaped again from it when a page asks for its clusters
//! (`textAnalysis`) or draws a part of it (`draw_text_parts`), so `measureText` itself pays only for
//! the snapshot. What the page sees (the objects, the index and range rules) is in canvas2d.js.

use super::*;

/// The values of a snapshot (canvas2d.js "Text clusters").
struct Snap {
    text: String,
    family: String,
    size: f32,
    weight: f32,
    italic: bool,
    letter_spacing: f32,
    word_spacing: f32,
    lang: String,
    caps: String,
    kerning: bool,
    /// The paragraph's direction (right-to-left when true).
    base: Option<bool>,
}

fn read_snap(v: Value<'_>) -> JsResult<Snap> {
    let o = v.as_object().ok_or(JsError::ContextDestroyed)?;
    let string = |i: u32| -> JsResult<String> { o.get_index(i)?.to_string() };
    let number = |i: u32| -> JsResult<f64> { o.get_index(i)?.to_number() };
    // The text is laid out in the direction the context resolved (a canvas inherits CSS's).
    let base = Some(o.get_index(10)?.to_bool());
    Ok(Snap {
        text: string(0)?,
        family: string(1)?,
        size: number(2)? as f32,
        weight: number(3)? as f32,
        italic: o.get_index(4)?.to_bool(),
        letter_spacing: number(5)? as f32,
        word_spacing: number(6)? as f32,
        lang: string(7)?,
        caps: string(8)?,
        kerning: o.get_index(9)?.to_bool(),
        base,
    })
}

/// The line of `snap` with its clusters.
fn shape_snap(page: &PageDom, snap: &Snap) -> pyro_canvas::text::TextLayout {
    let style = pyro_canvas::text::TextStyle {
        family: &snap.family,
        size: snap.size,
        weight: snap.weight,
        stretch: 1.0,
        italic: snap.italic,
        letter_spacing: snap.letter_spacing,
        word_spacing: snap.word_spacing,
        lang: (!snap.lang.is_empty()).then_some(snap.lang.as_str()),
        variant_caps: &snap.caps,
        kerning: snap.kerning,
        rtl: snap.base,
    };
    let (key, faces) = canvas_web_faces(page, &snap.family);
    pyro_canvas::text::layout_with_clusters(&snap.text, &style, key, &faces)
}

/// What a TextMetrics or ShapedText of `text` made in `state` keeps: `rtl` is the resolved
/// `direction`, which `align` (`left`, `center` or `right`) is resolved against.
pub(super) fn snapshot<'s>(s: &Scope<'s>, c: &ContextData, text: &str, state: &State, rtl: bool) -> JsResult<Value<'s>> {
    let font = &state.font;
    let align = match state.text_align {
        "center" => "center",
        "right" => "right",
        "end" if !rtl => "right",
        "start" if rtl => "right",
        _ => "left",
    };
    let lang = text_lang(c, state).unwrap_or_default();
    let items = [
        s.string(text),
        s.string(&font.family),
        s.number(font.size),
        s.number(f64::from(font.weight)),
        s.boolean(font.style != "normal"),
        s.number(f64::from(spacing_px(&state.letter_spacing, font.size))),
        s.number(f64::from(spacing_px(&state.word_spacing, font.size))),
        s.string(&lang),
        s.string(font.variant_caps),
        s.boolean(state.font_kerning != "none"),
        s.boolean(rtl),
        s.string(align),
        s.string(state.text_baseline),
        s.string(&font.serialize()),
        s.string(state.text_align),
    ];
    Ok(s.array(&items)?.value())
}

/// `natives.textAnalysis(snapshot)`: [width, ascent, descent, hanging baseline, ideographic
/// baseline, cluster count, then per cluster in visual order: start, end, x, width, rtl, run,
/// ink x0, y0, x1, y1 (NaN without ink)].
pub(super) fn install<'s>(s: &Scope<'s>, natives: &Object<'s>) -> JsResult<()> {
    let analysis = s.function("textAnalysis", |s, _this, a| {
        let page = crate::target::page_of(s)?;
        let layout = shape_snap(&page, &read_snap(a.get(0))?);
        let mut values = vec![
            s.number(layout.width),
            s.number(layout.ascent),
            s.number(layout.descent),
            s.number(hanging_baseline(&layout)),
            s.number(ideographic_baseline(&layout)),
            s.number(layout.clusters.len() as f64),
        ];
        for cluster in &layout.clusters {
            let ink = cluster.ink.map_or([f64::NAN; 4], |r| [r.x0, r.y0, r.x1, r.y1]);
            values.extend([
                s.number(cluster.start as f64),
                s.number(cluster.end as f64),
                s.number(cluster.x),
                s.number(cluster.width),
                s.number(if cluster.rtl { 1.0 } else { 0.0 }),
                s.number(cluster.run as f64),
                s.number(ink[0]),
                s.number(ink[1]),
                s.number(ink[2]),
                s.number(ink[3]),
            ]);
        }
        Ok(s.array(&values)?.value())
    })?;
    natives.set_atom("textAnalysis", analysis.value())?;
    Ok(())
}

/// `fillTextCluster`, `fillGlyphRun`, `fillGlyphRuns` and their stroke forms: canvas2d.js
/// `drawParts` says which glyphs to draw where, and they are drawn as `fillText` draws a line
/// (the fill or stroke style, the transform, shadows, filters and clip of the context).
fn draw_text_parts(s: &Scope<'_>, c: &ContextData, a: Args<'_>, fill: bool, kind: &str, what: &str) -> JsResult<()> {
    a.require(3, what)?;
    let given = s.array(&[a.get(0), a.get(1), a.get(2), a.get(3)])?;
    let parts = module_helper(s, c, "drawParts", &[s.string(kind), given.value()])?;
    let Some(parts) = parts.as_object().filter(|_| parts.is_array()) else { return Ok(()) };
    for i in 0..parts.get_atom("length")?.to_number()? as u32 {
        let part = parts.get_index(i)?.as_object().ok_or(JsError::ContextDestroyed)?;
        let snap = read_snap(part.get_index(0)?)?;
        let indexes = part.get_index(1)?.as_object().ok_or(JsError::ContextDestroyed)?;
        let mut which = Vec::new();
        for k in 0..indexes.get_atom("length")?.to_number()? as u32 {
            which.push(indexes.get_index(k)?.to_number()? as usize);
        }
        let (x, y, max_width) = (part.get_index(2)?.to_number()?, part.get_index(3)?.to_number()?, part.get_index(4)?.to_number()?);
        let line = shape_snap(&c.page, &snap);
        let width: f64 = which.iter().filter_map(|&k| line.clusters.get(k)).map(|k| k.width).sum();
        let layout = line.of_clusters(&which);
        if layout.runs.is_empty() {
            continue;
        }
        let scale = if max_width > 0.0 && width > max_width { max_width / width } else { 1.0 };
        let stroke = (!fill).then(|| c.state.borrow().stroke());
        with_paint(s, c, fill, |surface, paint, state| {
            surface.text(&layout, Point::new(x, y), scale, stroke.as_ref(), paint, &state.draw_state());
        })?;
    }
    Ok(())
}

pub(super) fn define<C: JsClass<Data = ContextData>>(def: &mut ClassDef<C>) {
    def.method("shapeText", 1, |s, c, a| {
        let text = arg_string(&a, 0, "CanvasRenderingContext2D.shapeText")?;
        let snap = {
            let state = c.state.borrow();
            let rtl = is_rtl(c, &state);
            snapshot(s, c, &text, &state, rtl)?
        };
        module_helper(s, c, "shapedText", &[snap])
    });
    def.method("fillTextCluster", 3, |s, c, a| {
        draw_text_parts(s, c, a, true, "cluster", "CanvasRenderingContext2D.fillTextCluster")?;
        Ok(s.undefined())
    });
    def.method("strokeTextCluster", 3, |s, c, a| {
        draw_text_parts(s, c, a, false, "cluster", "CanvasRenderingContext2D.strokeTextCluster")?;
        Ok(s.undefined())
    });
    def.method("fillGlyphRun", 3, |s, c, a| {
        draw_text_parts(s, c, a, true, "run", "CanvasRenderingContext2D.fillGlyphRun")?;
        Ok(s.undefined())
    });
    def.method("strokeGlyphRun", 3, |s, c, a| {
        draw_text_parts(s, c, a, false, "run", "CanvasRenderingContext2D.strokeGlyphRun")?;
        Ok(s.undefined())
    });
    def.method("fillGlyphRuns", 3, |s, c, a| {
        draw_text_parts(s, c, a, true, "runs", "CanvasRenderingContext2D.fillGlyphRuns")?;
        Ok(s.undefined())
    });
    def.method("strokeGlyphRuns", 3, |s, c, a| {
        draw_text_parts(s, c, a, false, "runs", "CanvasRenderingContext2D.strokeGlyphRuns")?;
        Ok(s.undefined())
    });
}
