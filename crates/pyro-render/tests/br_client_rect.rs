//! The rect of a `<br>` (`getClientRects`, `getBoundingClientRect`): where its line ends, with no inline size
//! and the content area's block size. It is the newline at the end of a line of its own, so its place follows
//! the paragraph's direction and writing mode (WPT cssom-view `getClientRects-br-*`; Chrome 156: `200,100,0x19`
//! for a `<br>` alone in a 200px wide `direction: rtl` block, `181,200,19x0` in `vertical-rl`).
use std::{cell::RefCell, rc::Rc, sync::Arc};

use pyro_dom::{
    parse::{parse_document, DomRef},
    snapshot::{render_key, RenderHtml, RenderNodeKind},
};
use pyro_render::*;

struct NoFetch;
impl Fetcher for NoFetch {
    fn fetch(&self, _: String, done: Box<dyn FnOnce(Result<Vec<u8>, String>) + Send>) {
        done(Err("offline".into()));
    }
}

/// The box of the `<br>` with id `br` in `<div style="position:absolute;top:0;left:0;width:200px;height:100px;{style}"><br id=br></div>`.
fn br_box(style: &str) -> LayoutBox {
    let html = format!(
        "<!doctype html><body style=\"margin:0\"><div style=\"position:absolute;top:0;left:0;width:200px;height:100px;{style}\"><br id=br></div>"
    );
    let dom: DomRef = Rc::new(RefCell::new(pyro_dom::Dom::new()));
    let doc = parse_document(&dom, "http://test/", &html);
    let d = dom.borrow();
    let key = render_key(d.get_element_by_id(doc, "br").unwrap().unwrap());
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
        width: 500,
        height: 300,
        device_scale_factor: 1.0,
        live: Some(Live { page: 1, tree: Arc::new(tree), clip: None, interaction: None }),
        ..Default::default()
    };
    let mut renderer = Renderer::new();
    renderer.sync_layout(&snap, &(Arc::new(NoFetch) as Arc<dyn Fetcher>)).unwrap();
    renderer.element_box(1, key).unwrap()
}

#[test]
fn br_in_a_right_to_left_block_is_at_the_right_edge() {
    let b = br_box("direction:rtl");
    assert!((b.x - 200.0).abs() < 1.0, "left {} should be the block's right edge", b.x);
    assert!(b.y >= 0.0 && b.y < 50.0, "top {}", b.y);
    assert_eq!(b.width, 0.0);
}

#[test]
fn br_in_a_left_to_right_block_is_at_the_left_edge() {
    let b = br_box("");
    assert!(b.x.abs() < 1.0, "left {}", b.x);
    assert!(b.y >= 0.0 && b.y < 50.0, "top {}", b.y);
    assert_eq!(b.width, 0.0);
}

#[test]
fn br_in_vertical_rl_starts_at_the_top_of_the_right_line() {
    let b = br_box("writing-mode:vertical-rl;direction:ltr");
    assert!(b.x > 150.0 && b.x < 200.0, "left {} is a line's width from the right edge", b.x);
    assert!(b.y.abs() < 1.0, "top {}", b.y);
    assert_eq!(b.height, 0.0);
}

#[test]
fn br_in_vertical_rl_rtl_starts_at_the_bottom() {
    let b = br_box("writing-mode:vertical-rl;direction:rtl");
    assert!(b.x > 150.0 && b.x < 200.0, "left {}", b.x);
    assert!((b.y - 100.0).abs() < 1.0, "top {} should be the block's bottom edge", b.y);
}

#[test]
fn br_in_vertical_lr_rtl_starts_at_the_bottom_of_the_left_line() {
    let b = br_box("writing-mode:vertical-lr;direction:rtl");
    assert!(b.x >= 0.0 && b.x < 50.0, "left {}", b.x);
    assert!((b.y - 100.0).abs() < 1.0, "top {}", b.y);
}
