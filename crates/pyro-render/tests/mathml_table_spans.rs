//! A MathML `<mtd>` spans columns with `columnspan` and rows with `rowspan` (MathML Core, "table or
//! matrix"); it has no `colspan`. WPT mathml/presentation-markup/tables `columnspan-rowspan-*`.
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
        html: format!("<!doctype html><style>mtd {{ padding: 0 }}</style><body style='margin:0;background:#fff'>{body}"),
        base_url: "http://test/".into(),
        width: 300,
        height: 300,
        device_scale_factor: 1.0,
        ..Default::default()
    };
    Renderer::new().render(&snapshot, Area::Viewport, Backend::Cpu, &fetcher).unwrap().0
}

/// The width and height of the box that holds all the green pixels.
fn green_extent(img: &RgbaImage) -> (u32, u32) {
    let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0, 0);
    for y in 0..img.height {
        for x in 0..img.width {
            let i = ((y * img.width + x) * 4) as usize;
            if img.data[i..i + 3] == [0, 128, 0] {
                (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
            }
        }
    }
    (x1 + 1 - x0, y1 + 1 - y0)
}

#[test]
fn columnspan_and_rowspan_make_one_green_square() {
    let cell = |attr: &str, w: u32, h: u32| {
        format!("<mtd {attr}><mspace width='{w}px' depth='{h}px' style='background:green'/></mtd>")
    };
    // 80x80: a 2-column cell over two 40px ones, and a 2-row cell beside two 40px rows.
    let img = render(&format!(
        "<math><mtable><mtr>{}</mtr><mtr>{}{}</mtr></mtable></math>",
        cell("columnspan='2'", 80, 40),
        cell("", 40, 40),
        cell("", 40, 40)
    ));
    assert_eq!(green_extent(&img), (80, 80), "columnspan");
    let img = render(&format!(
        "<math><mtable><mtr>{}{}</mtr><mtr>{}</mtr></mtable></math>",
        cell("rowspan='2'", 40, 80),
        cell("", 40, 40),
        cell("", 40, 40)
    ));
    assert_eq!(green_extent(&img), (80, 80), "rowspan");
}
