//! The `<hr>` presentational attributes (HTML rendering, "the hr element"; WPT
//! html/rendering/non-replaced-elements/the-hr-element-0 `size`, `color`, `align`,
//! `size-with-color-or-noshade`), as Chromium maps them: before, `size`, `color`, `noshade` and
//! `align` did nothing.
use std::sync::Arc;

use pyro_render::*;

struct NoFetch;
impl Fetcher for NoFetch {
    fn fetch(&self, _url: String, done: Box<dyn FnOnce(Result<Vec<u8>, String>) + Send>) {
        done(Err("404".into()));
    }
}

fn render(body: &str) -> RgbaImage {
    let fetcher: Arc<dyn Fetcher> = Arc::new(NoFetch);
    let snapshot = Snapshot {
        html: format!("<!doctype html><body style='margin:0;background:#fff'>{body}"),
        base_url: "http://test/".into(),
        width: 300,
        height: 300,
        device_scale_factor: 1.0,
        ..Default::default()
    };
    Renderer::new().render(&snapshot, Area::Viewport, Backend::Cpu, &fetcher).unwrap().0
}

fn pixel(img: &RgbaImage, x: u32, y: u32) -> [u8; 3] {
    let i = ((y * img.width + x) * 4) as usize;
    [img.data[i], img.data[i + 1], img.data[i + 2]]
}

/// The rows a column of the page is not white in: its extent from the top.
fn painted_rows(img: &RgbaImage, x: u32) -> u32 {
    (0..img.height).filter(|&y| pixel(img, x, y) != [255, 255, 255]).count() as u32
}

#[test]
fn size_is_the_height_and_a_size_of_one_drops_the_bottom_border() {
    // 50px tall in all (48 + two 1px borders; `noshade` fills it), then 1px (the bottom border is
    // gone: the inset rule is its top border alone).
    let img = render("<hr size=50 noshade style='margin:0'>");
    assert_eq!(painted_rows(&img, 150), 50);
    let img = render("<hr size=1 style='margin:0'>");
    assert_eq!(painted_rows(&img, 150), 1);
}

#[test]
fn color_and_noshade_make_a_solid_filled_rule() {
    // `color=green`: a 2px rule of the colour, as border and as background (green is #008000).
    let img = render("<hr color=green style='margin:0'>");
    assert_eq!(pixel(&img, 150, 0), [0, 128, 0]);
    assert_eq!(pixel(&img, 150, 1), [0, 128, 0]);
    // `noshade`: solid gray (#808080), `size` still the height.
    let img = render("<hr noshade size=10 style='margin:0'>");
    assert_eq!(painted_rows(&img, 150), 10);
    assert_eq!(pixel(&img, 150, 5), [128, 128, 128]);
    // An invalid colour keeps the border colour (gray), solid.
    let img = render("<hr color='totally-not-a-color' style='margin:0'>");
    assert_eq!(painted_rows(&img, 150), 2);
}

#[test]
fn align_left_and_right_place_the_rule() {
    // A 100px wide rule: centred by default, at the left or right edge for `align`.
    let at = |attr: &str| {
        let img = render(&format!("<hr {attr} width=100 noshade style='margin-top:0;margin-bottom:0'>"));
        let row: Vec<bool> = (0..img.width).map(|x| pixel(&img, x, 0) != [255, 255, 255]).collect();
        (row.iter().position(|&p| p).unwrap(), row.iter().rposition(|&p| p).unwrap())
    };
    assert_eq!(at("align=left").0, 0);
    assert_eq!(at("align=right").1, 299);
    let (start, end) = at("align=center");
    assert!(start > 90 && end < 210, "centred: {start}..{end}");
    assert_eq!(at("align=foobar"), at("align=center"));
}
