//! The page's selection (`Snapshot::selection`, pyro-webapi's document selection) is painted as
//! Chromium paints it, compared as reftests are: selected text renders as text styled with the
//! highlight's colours does.
//!
//! - Text selected under a `::selection` style takes its colour, on its background (transparent
//!   when it sets none); text without one takes `HighlightText` on `Highlight`.
//! - Decorations whose colour is the text's (`currentcolor`) take the highlight's colour over the
//!   selected text; one of another colour stays one line in its colour.
//! - A `::selection` style's own text decoration is drawn over the selected text.
//! - Text in `user-select: none` is not highlighted.
//!
//! The lines are lower than the text's content area, which the highlight then covers (it covers
//! the line box or the content area, whichever reaches further), as a span's background does. The
//! text is aliased Ahem, as WPT's selection reftests draw it: its glyphs end at their advances, where
//! the selection's stretches end.
use std::{cell::RefCell, rc::Rc, sync::Arc};

use pyro_dom::{
    parse::{parse_document, DomRef},
    snapshot::{render_key, RenderHtml, RenderNodeKind},
};
use pyro_render::*;

/// Serves Ahem (`tests/fonts`) as `ahem.ttf`.
struct AhemFetch;
impl Fetcher for AhemFetch {
    fn fetch(&self, url: String, done: Box<dyn FnOnce(Result<Vec<u8>, String>) + Send>) {
        done(match url.ends_with("/ahem.ttf") {
            true => Ok(include_bytes!("fonts/Ahem.ttf").to_vec()),
            false => Err("offline".into()),
        });
    }
}

const STYLE: &str = "<!doctype html><style>@font-face{font-family:Ahem;src:url(ahem.ttf)}
  body{margin:0;background:white;font:20px/16px Ahem;color:black;text-underline-offset:6px} p{margin:0 0 10px}</style>";

/// Renders `body` as a live page, the text of the element with id `start` selected from UTF-16
/// offset `from` and that of `end` up to `to` (their first text children).
fn render(body: &str, selection: Option<(&str, u32, &str, u32)>) -> RgbaImage {
    render_highlighted(body, selection, &[])
}

/// A page's range: the text of the element with id `.0` from UTF-16 offset `.1` to that of `.2`
/// up to `.3`.
type Ends<'a> = (&'a str, u32, &'a str, u32);

/// As `render`, with custom highlights (by name) or the target text (`None`) under the selection.
fn render_highlighted(body: &str, selection: Option<Ends>, highlights: &[(Option<&str>, Ends)]) -> RgbaImage {
    let dom: DomRef = Rc::new(RefCell::new(pyro_dom::Dom::new()));
    let doc = parse_document(&dom, "http://test/", &format!("{STYLE}{body}"));
    let d = dom.borrow();
    let text = |id: &str| {
        let element = d.get_element_by_id(doc, id).unwrap().unwrap();
        render_key(d.first_child(element).unwrap().unwrap())
    };
    let ends = |(start, from, end, to): Ends| TextSelection { start: (text(start), from), end: (text(end), to) };
    let selection = selection.map(ends);
    let highlights: Vec<TextHighlight> = highlights
        .iter()
        .map(|&(name, range)| TextHighlight { name: name.map(str::to_owned), ranges: vec![ends(range)] })
        .collect();
    let tree = d
        .render_tree(doc, &RenderHtml { style_text: &|_| None, stylesheet_href: &|_| None, mark: None, adopted: None })
        .unwrap();
    let tree = Tree {
        nodes: tree
            .nodes
            .into_iter()
            .map(|node| TreeNode {
                key: node.key,
                parent: node.parent,
                kind: match node.kind {
                    RenderNodeKind::Element { name, attrs } => TreeKind::Element { name, attrs },
                    RenderNodeKind::Text(text) => TreeKind::Text(text),
                },
            })
            .collect(),
    };
    let snap = Snapshot {
        base_url: "http://test/".into(),
        width: 400,
        height: 120,
        device_scale_factor: 1.0,
        live: Some(Live { page: 1, tree: Arc::new(tree), clip: None, interaction: None }),
        selection,
        highlights,
        control_selection: None,
        selected_replaced: Vec::new(),
        highlighted_replaced: Vec::new(),
        caret: None,
        url_target: None,
        image_time_ms: 0.0,
        image_anim_times: Vec::new(),
        video_cues: Vec::new(),
        ..Default::default()
    };
    let fetcher: Arc<dyn Fetcher> = Arc::new(AhemFetch);
    let mut renderer = Renderer::new();
    renderer.text_antialiasing = false;
    renderer.render(&snap, Area::Viewport, Backend::Cpu, &fetcher).unwrap().0
}

fn differing(a: &RgbaImage, b: &RgbaImage) -> usize {
    assert_eq!((a.width, a.height), (b.width, b.height));
    a.data.chunks(4).zip(b.data.chunks(4)).filter(|(p, q)| p[..3] != q[..3]).count()
}

/// `test` with `selection` renders as `reference` without one, and unlike `test` without it.
fn matches(test: &str, selection: (&str, u32, &str, u32), reference: &str) {
    let (t, r, p) = (render(test, Some(selection)), render(reference, None), render(test, None));
    assert_eq!(differing(&t, &r), 0, "{test} with {selection:?}\n  differs from the reference\n{reference}");
    assert!(differing(&t, &p) > 0, "{test}\n  renders the same with {selection:?}");
}

#[test]
fn selected_text_takes_the_selection_colour() {
    // `::selection` without a background: none.
    matches(
        "<style>p::selection{color:#0a0}</style><p id=a>Some text</p>",
        ("a", 2, "a", 7),
        "<p>So<span style='color:#0a0'>me te</span>xt</p>",
    );
    // From one element to another, with a background.
    matches(
        "<style>::selection{color:#fff;background:#00f}</style><p id=a>First</p><p id=b>Second</p>",
        ("a", 3, "b", 2),
        "<p>Fir<span style='color:#fff;background:#00f'>st</span></p><p><span style='color:#fff;background:#00f'>Se</span>cond</p>",
    );
}

#[test]
fn text_without_a_selection_style_takes_the_system_highlight() {
    matches(
        // (Ahem's glyphs cover their em boxes: the background shows between the words.)
        "<p><span id=a>Sel ected</span> not</p>",
        ("a", 0, "a", 9),
        "<p><span style='color:HighlightText;background:Highlight'>Sel ected</span> not</p>",
    );
}

#[test]
fn decorations_of_the_text_colour_take_the_selection_colour() {
    let style = "<style>p::selection{color:#0a0}</style>";
    matches(
        &format!("{style}<p id=a style='text-decoration:underline'>Underlined</p>"),
        ("a", 0, "a", 10),
        "<p style='text-decoration:underline;color:#0a0'>Underlined</p>",
    );
    // A decoration of its own colour takes the selection's over the selected part too when the
    // decorating element has a `::selection` style of its own (Chrome 158: the #00f underline
    // turns #0a0 under the selection; WPT css-text-decor
    // `selection-pseudo-with-decoration-invalidation-001`).
    matches(
        &format!("{style}<p id=a style='text-decoration:underline #00f'>Underlined</p>"),
        ("a", 2, "a", 6),
        "<p style='text-decoration:underline #00f'>Un<span style='color:#0a0;text-decoration:underline #0a0'>derl</span>ined</p>",
    );
    // A line-through of its own colour takes the selection's over the selected part (Blink; WPT
    // css-pseudo `selection-originating-decoration-color`).
    matches(
        &format!("{style}<p id=a style='text-decoration:line-through #00f'>Struck</p>"),
        ("a", 2, "a", 4),
        "<p style='text-decoration:line-through #00f'>St<span style='color:#0a0;text-decoration:line-through #0a0'>ru</span>ck</p>",
    );
}

/// A `::selection` style's own text decoration is drawn over the selected text (WPT
/// `selection-pseudo-with-decoration-invalidation-*`).
#[test]
fn the_selection_style_draws_its_own_decoration() {
    matches(
        "<style>p::selection{background:#ff0;color:currentcolor;text-decoration:underline #00f 2px}</style><p id=a>Selected</p>",
        ("a", 0, "a", 8),
        "<p style='background:#ff0;display:inline-block;text-decoration:underline #00f 2px'>Selected</p>",
    );
    // Only over the selected stretch, next to the element's own line, which takes the
    // selection's colour there: a highlight with a decoration of its own recolours the
    // originating decorations under it (Chrome 2026-11: the blue underline turns green under the
    // selection; WPT css-pseudo `highlight-painting-004`).
    matches(
        "<style>p::selection{color:#0a0;text-decoration:overline}</style><p id=a style='text-decoration:underline #00f'>Selected</p>",
        ("a", 2, "a", 6),
        "<p style='text-decoration:underline #00f'>Se<span style='color:#0a0;text-decoration:underline overline'>lect</span>ed</p>",
    );
}

#[test]
fn unselectable_text_is_not_highlighted() {
    matches(
        "<p><span id=a>Selected</span> <span id=b style='user-select:none'>kept</span></p>",
        ("a", 0, "b", 4),
        "<p><span style='color:HighlightText;background:Highlight'>Selected </span><span>kept</span></p>",
    );
}

/// A selection ending at the end of a span's text: the space before the span is in the span's text
/// in the line (trailing white space belongs to the next text), and its last letter is still
/// highlighted; one starting at the span's text leaves the space out.
#[test]
fn selected_span_text_after_a_space_keeps_its_ends() {
    let style = "<style>p::selection{color:lime;background:red}</style>";
    // The colours of row 8 at each 20px glyph cell: "Text sample".
    let cells = |img: &RgbaImage| -> Vec<[u8; 3]> {
        (0..11)
            .map(|cell| {
                let i = (8 * img.width as usize + cell * 20 + 10) * 4;
                [img.data[i], img.data[i + 1], img.data[i + 2]]
            })
            .collect()
    };
    let (lime, red, black) = ([0, 255, 0], [255, 0, 0], [0, 0, 0]);
    let whole = render(&format!("{style}<p id=a>Text <span id=b>sample</span></p>"), Some(("a", 0, "b", 6)));
    // "p" (cell 7) has no ink at row 8: the highlight's background shows.
    assert_eq!(cells(&whole), [lime, lime, lime, lime, red, lime, lime, lime, red, lime, lime]);
    let span = render(&format!("{style}<p id=a>Text <span id=b>sample</span></p>"), Some(("b", 0, "b", 6)));
    assert_eq!(cells(&span)[3..6], [black, [255, 255, 255], lime]);
}

/// A `::selection` style that declares neither `color` nor `background-color` (no declarations,
/// others only, an invalid one, a `revert`) is drawn in the system's colours; one that declares a
/// background alone leaves the text its colour; a style without colours defers to an ancestor's
/// that has them (WPT `active-selection-05*`, `-025`, `highlight-paired-cascade-008`).
#[test]
fn a_selection_style_without_colours_takes_the_system_highlight() {
    let system = "<p><span style='color:HighlightText;background:Highlight'>Sel ected</span></p>";
    for style in ["", "padding:4px", "color:foo", "background-color:red;background-color:revert"] {
        matches(&format!("<style>p::selection{{{style}}}</style><p id=a>Sel ected</p>"), ("a", 0, "a", 9), system);
    }
    matches(
        "<style>p{color:#0a0} p::selection{background:#ff0}</style><p id=a>Sel ected</p>",
        ("a", 0, "a", 9),
        "<p style='color:#0a0'><span style='background:#ff0'>Sel ected</span></p>",
    );
    matches(
        "<style>p::selection{background:#ff0} span::selection{--x:1}</style><p><span id=b>Sel ected</span></p>",
        ("b", 0, "b", 9),
        "<p><span style='background:#ff0'>Sel ected</span></p>",
    );
}

/// Custom highlights and the target text are painted as the selection is, under it: a
/// highlight's `currentcolor` text colour is that of the highlight below (WPT
/// `highlight-painting-currentcolor-*`), and each property comes from the nearest style that
/// declares it (WPT `cascade-highlight-005`).
#[test]
fn highlights_paint_under_the_selection() {
    let highlighted = |test: &str, highlights: &[(Option<&str>, Ends)], selection: Option<Ends>, reference: &str| {
        let (t, r) = (render_highlighted(test, selection, highlights), render(reference, None));
        assert_eq!(differing(&t, &r), 0, "{test} with {highlights:?}\n  differs from the reference\n{reference}");
    };
    highlighted(
        "<style>::highlight(h){color:#0a0;background:#00f}</style><p id=a>Some text</p>",
        &[(Some("h"), ("a", 2, "a", 7))],
        None,
        "<p>So<span style='color:#0a0;background:#00f'>me te</span>xt</p>",
    );
    // The selection's `currentcolor` is the highlight's colour where they overlap.
    highlighted(
        "<style>::highlight(h){color:#0a0;background:#00f}::selection{color:currentcolor;background:#000}</style>\
         <p id=a>Some text</p>",
        &[(Some("h"), ("a", 0, "a", 4))],
        Some(("a", 2, "a", 9)),
        "<p><span style='color:#0a0;background:#00f'>So</span><span style='color:#0a0;background:#000'>me</span>\
         <span style='background:#000'> text</span></p>",
    );
    // The target text: `Mark` on `MarkText` without a style of its own.
    highlighted(
        "<p id=a>Some text</p>",
        &[(None, ("a", 5, "a", 9))],
        None,
        "<p>Some <span style='color:#000;background:#ff0'>text</span></p>",
    );
    // Colour from the span's style, background from the paragraph's.
    highlighted(
        "<style>p::selection{color:#ff0;background:#0a0}.s::selection{color:#f80}</style>\
         <p id=a>Te<span id=b class=s>xt se</span>lected</p>",
        &[],
        Some(("a", 0, "b", 5)),
        "<p><span style='color:#ff0;background:#0a0'>Te</span><span style='color:#f80;background:#0a0'>xt se</span>lected</p>",
    );
}
