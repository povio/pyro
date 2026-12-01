//! Lane round-4 C: size containers make no containing block (container-queries
//! no-layout-containment-*), `display: contents` on SVG elements (css-display
//! display-contents-svg-elements), custom `@counter-style` systems for list markers, also over a
//! predefined name (css-shadow scoped-reference-animation-*).
use std::sync::Arc;

use pyro_render::*;

struct NoFetch;
impl Fetcher for NoFetch {
    fn fetch(&self, _: String, done: Box<dyn FnOnce(Result<Vec<u8>, String>) + Send>) {
        done(Err("offline".into()));
    }
}

fn render(body: &str) -> RgbaImage {
    let fetcher: Arc<dyn Fetcher> = Arc::new(NoFetch);
    let snapshot = Snapshot {
        html: format!("<!doctype html><html><head><style>body{{margin:0;background:#fff}}</style></head><body>{body}</body></html>"),
        base_url: "http://test/".into(),
        width: 200,
        height: 120,
        device_scale_factor: 1.0,
        ..Default::default()
    };
    Renderer::new().render(&snapshot, Area::Viewport, Backend::Cpu, &fetcher).unwrap().0
}

fn pixel(img: &RgbaImage, x: usize, y: usize) -> [u8; 3] {
    let i = (y * img.width as usize + x) * 4;
    [img.data[i], img.data[i + 1], img.data[i + 2]]
}

#[test]
fn a_size_container_is_no_containing_block_for_positioned_descendants() {
    let img = render(
        "<div style='position:relative;width:100px;height:100px;background:red'>\
           <div style='container-type:inline-size;height:0'>\
             <div style='position:absolute;inset:0;background:#0f0'></div></div></div>",
    );
    assert_eq!(pixel(&img, 50, 50), [0, 255, 0]);
    assert_eq!(pixel(&img, 50, 95), [0, 255, 0]);
}

#[test]
fn display_contents_unboxes_svg_groups_and_hides_other_svg_elements() {
    // The group's opacity goes with its box; a rect with `display: contents` renders nothing.
    let img = render(
        "<svg width=200 height=100>\
           <g style='display:contents;opacity:0'><rect width=50 height=50 fill='#0f0'/></g>\
           <rect x=100 width=50 height=50 fill='red' style='display:contents'/></svg>",
    );
    assert_eq!(pixel(&img, 25, 25), [0, 255, 0]);
    assert_eq!(pixel(&img, 125, 25), [255, 255, 255]);
}

#[test]
fn custom_counter_style_systems_format_list_markers() {
    let custom = render(
        "<style>@counter-style lower-roman { system: cyclic; symbols: 'X' }\
           @counter-style abc { system: alphabetic; symbols: A B C; suffix: ') ' }</style>\
         <ul style='list-style-type:lower-roman;font:20px monospace'><li>a</ul>\
         <ul style='list-style-type:abc;font:20px monospace'><li>b<li>c<li>d<li>e</ul>",
    );
    let strings = render(
        "<ul style='list-style-type:\"X. \";font:20px monospace'><li>a</ul>\
         <ul style='font:20px monospace;list-style-type:none'>\
           <li style='list-style-type:\"A) \"'>b<li style='list-style-type:\"B) \"'>c\
           <li style='list-style-type:\"C) \"'>d<li style='list-style-type:\"AA) \"'>e</ul>",
    );
    assert!(custom.data == strings.data, "custom counter styles draw as their strings");
}

/// A counter style whose representation would be far longer than any list marker (the page's own
/// symbol, repeated by a value or a `pad`: 2 MB, 1 MB and 4 MB here) has no representation: its
/// fallback, `decimal`, prints, and the marker is the plain list's.
#[test]
fn a_representation_that_would_be_huge_falls_back_to_decimal() {
    let big = "x".repeat(1000);
    let huge = render(&format!(
        "<style>@counter-style s {{ system: symbolic; symbols: '{big}' }}\
           @counter-style a {{ system: additive; additive-symbols: 1 '{big}' }}\
           @counter-style p {{ system: cyclic; symbols: 'q'; pad: 4000 '{big}' }}</style>\
         <ol style='list-style-type:s;font:20px monospace'><li value=2000>a</ol>\
         <ol style='list-style-type:a;font:20px monospace'><li value=1000>b</ol>\
         <ol style='list-style-type:p;font:20px monospace'><li value=1>c</ol>"
    ));
    let plain = render(
        "<ol style='font:20px monospace'><li value=2000>a</ol>\
         <ol style='font:20px monospace'><li value=1000>b</ol>\
         <ol style='font:20px monospace'><li value=1>c</ol>",
    );
    assert!(huge.data == plain.data, "the markers are the decimal ones");
}

/// The same styles at a size a marker can have keep their own representation (the marker is not
/// the decimal one), and a chain of fallbacks that all fail, or a cycle of them, ends in decimal.
#[test]
fn ordinary_representations_and_fallback_chains_are_unchanged() {
    let own = render(
        "<style>@counter-style s { system: symbolic; symbols: 'ab' }</style>\
         <ol style='list-style-type:s;font:20px monospace'><li value=3>a</ol>",
    );
    let strings = render("<ol style='font:20px monospace;list-style-type:\"ababab. \"'><li>a</ol>");
    assert!(own.data == strings.data, "symbolic 'ab' at 3 is ababab");

    let mut sheet = String::new();
    for i in 0..24 {
        sheet.push_str(&format!("@counter-style c{i} {{ system: symbolic; symbols: x; fallback: c{} }}", i + 1));
    }
    sheet.push_str("@counter-style c24 { system: symbolic; symbols: x; fallback: c0 }");
    let chain = render(&format!(
        "<style>{sheet}</style><ol style='list-style-type:c0;font:20px monospace'><li value=0>a</ol>"
    ));
    let plain = render("<ol style='font:20px monospace'><li value=0>a</ol>");
    assert!(chain.data == plain.data, "a cycle of 25 failing fallbacks prints the number");
}
