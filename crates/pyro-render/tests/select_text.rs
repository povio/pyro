//! Regression tests for native drop-down `<select>` label text painting.
use std::{cell::RefCell, rc::Rc, sync::Arc};

use pyro_dom::{
    parse::{parse_document, DomRef},
    snapshot::{RenderHtml, RenderNodeKind},
};
use pyro_render::*;

struct NoFetch;
impl Fetcher for NoFetch {
    fn fetch(&self, _: String, done: Box<dyn FnOnce(Result<Vec<u8>, String>) + Send>) {
        done(Err("offline".into()));
    }
}

fn fetcher() -> Arc<dyn Fetcher> {
    Arc::new(NoFetch)
}

fn render_html(html: &str, width: u32, height: u32) -> Vec<u8> {
    use_fork_safe_fonts();
    let snap = Snapshot {
        html: html.into(),
        base_url: "http://test/".into(),
        width,
        height,
        device_scale_factor: 1.0,
        ..Default::default()
    };
    Renderer::new().render(&snap, Area::Viewport, Backend::Cpu, &fetcher()).unwrap().0.data
}

fn render_live(dom: &pyro_dom::Dom, doc: pyro_dom::NodeId, renderer: &mut Renderer, width: u32, height: u32) -> Vec<u8> {
    use_fork_safe_fonts();
    let tree = dom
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
        width,
        height,
        device_scale_factor: 1.0,
        frames: Arc::new(FrameTableData { nonce: dom.frame_table(doc).nonce, entries: Default::default() }),
        live: Some(Live { page: 1, tree: Arc::new(tree), clip: None, interaction: None }),
        ..Default::default()
    };
    renderer.render(&snap, Area::Viewport, Backend::Cpu, &fetcher()).unwrap().0.data
}

fn count_red(data: &[u8], w: usize, x0: usize, x1: usize, y0: usize, y1: usize) -> usize {
    let mut n = 0;
    for y in y0..y1 {
        for x in x0..x1 {
            let p = &data[(y * w + x) * 4..][..3];
            if p[0] > 150 && p[1] < 80 && p[2] < 80 {
                n += 1;
            }
        }
    }
    n
}

#[test]
fn native_select_draws_selected_option_text() {
    let html = "<!doctype html><style>body{margin:0}select{color:red;width:160px;height:30px;font-size:16px}</style>\
        <select><option>Hello World</option><option>Other</option></select>";
    let data = render_html(html, 200, 50);
    // Label text is drawn in the left portion (well left of the arrow at x ~ 150).
    let label_red = count_red(&data, 200, 2, 130, 2, 28);
    let arrow_red = count_red(&data, 200, 140, 159, 2, 28);
    assert!(label_red > 20, "expected red text pixels in label area, got {label_red}");
    assert!(arrow_red > 0, "expected red arrow pixels at inline-end, got {arrow_red}");
}

#[test]
fn native_select_draws_explicitly_selected_option() {
    let first = render_html(
        "<!doctype html><style>body{margin:0}select{color:red;width:200px;height:30px;font-size:16px}</style>\
         <select><option selected>A</option><option>Wide Selected Option</option></select>",
        220,
        50,
    );
    let second = render_html(
        "<!doctype html><style>body{margin:0}select{color:red;width:200px;height:30px;font-size:16px}</style>\
         <select><option>A</option><option selected>Wide Selected Option</option></select>",
        220,
        50,
    );
    let first_mid = count_red(&first, 220, 40, 160, 2, 28);
    let second_mid = count_red(&second, 220, 40, 160, 2, 28);
    assert_eq!(first_mid, 0, "short 'A' should not paint at x=40..160");
    assert!(second_mid > 30, "selected 'Wide Selected Option' should paint at x=40..160, got {second_mid}");
}

#[test]
fn native_select_draws_optgroup_and_label_attribute() {
    let grouped = render_html(
        "<!doctype html><style>body{margin:0}select{color:red;width:160px;height:30px;font-size:16px}</style>\
         <select><optgroup label='Group'><option label='Short'>Very Long Hidden Text</option></optgroup></select>",
        200,
        50,
    );
    let plain = render_html(
        "<!doctype html><style>body{margin:0}select{color:red;width:160px;height:30px;font-size:16px}</style>\
         <select><option>Short</option></select>",
        200,
        50,
    );
    assert_eq!(grouped, plain, "<optgroup> + option[label] should render identically to plain option");
}

#[test]
fn native_select_appearance_none_draws_text_without_arrow() {
    let html = "<!doctype html><style>body{margin:0}select{appearance:none;color:red;width:140px;height:30px;font-size:16px;border:1px solid black}</style>\
        <select><option>Hello</option></select>";
    let data = render_html(html, 160, 50);
    let text_red = count_red(&data, 160, 1, 80, 2, 28);
    let arrow_red = count_red(&data, 160, 120, 139, 2, 28);
    assert!(text_red > 15, "appearance:none select must still draw text, got {text_red}");
    assert_eq!(arrow_red, 0, "appearance:none select must not draw native arrow");
}

#[test]
fn native_select_clips_overflowing_text_away_from_arrow() {
    let html = "<!doctype html><style>body{margin:0}select{color:red;width:60px;height:30px;font-size:16px;border:1px solid black}</style>\
        <select><option>MMMMMMMMMMMMMMMMMMMM</option></select>";
    let data = render_html(html, 200, 50);
    let outside_red = count_red(&data, 200, 61, 200, 0, 50);
    assert_eq!(outside_red, 0, "overflowing select text must not spill past the box");
    // Between the clip edge (padding_end - 17 = 42) and arrow left edge (padding_end - 13 = 46),
    // there should be a clean gap with no red pixels.
    let gap_red = count_red(&data, 200, 43, 46, 2, 28);
    assert_eq!(gap_red, 0, "select text must clip before the dropdown arrow, got {gap_red}");
}

#[test]
fn native_select_updates_on_selection_change_and_deselection() {
    let dom: DomRef = Rc::new(RefCell::new(pyro_dom::Dom::new()));
    let html = "<!doctype html><style>body{margin:0}select{color:red;width:200px;height:30px;font-size:16px}</style>\
        <select id=s><option id=o1>A</option><option id=o2>Wide Selected Option</option></select>";
    let doc = parse_document(&dom, "http://test/", html);
    let sel = dom.borrow().get_element_by_id(doc, "s").unwrap().unwrap();
    let mut renderer = Renderer::new();

    let initial = render_live(&dom.borrow(), doc, &mut renderer, 220, 50);
    assert!(count_red(&initial, 220, 2, 35, 2, 28) > 5, "initial option 'A' should paint");
    assert_eq!(count_red(&initial, 220, 40, 160, 2, 28), 0, "initial 'A' should not reach x=40..160");

    dom.borrow_mut().set_selected_index(sel, 1).unwrap();
    let after_select = render_live(&dom.borrow(), doc, &mut renderer, 220, 50);
    assert!(
        count_red(&after_select, 220, 40, 160, 2, 28) > 30,
        "after set_selected_index(1), 'Wide Selected Option' should paint"
    );

    dom.borrow_mut().set_selected_index(sel, -1).unwrap();
    let deselected = render_live(&dom.borrow(), doc, &mut renderer, 220, 50);
    assert_eq!(
        count_red(&deselected, 220, 2, 175, 2, 28),
        0,
        "after set_selected_index(-1), no option text should be painted"
    );
    assert!(
        count_red(&deselected, 220, 180, 199, 2, 28) > 0,
        "dropdown arrow should still be painted when selectedIndex is -1"
    );
}

#[test]
fn native_select_respects_rtl_and_text_transform() {
    let rtl = render_html(
        "<!doctype html><style>body{margin:0}select{direction:rtl;color:red;width:160px;height:30px;font-size:16px}</style>\
         <select><option>Hi</option></select>",
        200,
        50,
    );
    // In RTL, arrow is on the left (x ~ 10) and short text 'Hi' is on the right (x ~ 130..155).
    let left_arrow = count_red(&rtl, 200, 1, 20, 2, 28);
    let right_text = count_red(&rtl, 200, 120, 158, 2, 28);
    let mid_empty = count_red(&rtl, 200, 40, 100, 2, 28);
    assert!(left_arrow > 0, "RTL select should paint arrow on the left");
    assert!(right_text > 10, "RTL select should paint text on the right, got {right_text}");
    assert_eq!(mid_empty, 0, "RTL short text should stay on the right");

    let lower = render_html(
        "<!doctype html><style>body{margin:0}select{color:red;width:160px;height:30px;font-size:16px}</style>\
         <select><option>abc</option></select>",
        200,
        50,
    );
    let upper = render_html(
        "<!doctype html><style>body{margin:0}select{text-transform:uppercase;color:red;width:160px;height:30px;font-size:16px}</style>\
         <select><option>abc</option></select>",
        200,
        50,
    );
    let explicit_upper = render_html(
        "<!doctype html><style>body{margin:0}select{color:red;width:160px;height:30px;font-size:16px}</style>\
         <select><option>ABC</option></select>",
        200,
        50,
    );
    assert_ne!(lower, upper, "text-transform: uppercase should change select label");
    assert_eq!(upper, explicit_upper, "text-transform: uppercase should match uppercase text");
}
