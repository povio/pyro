//! The default width of a text `<input>`: in a font whose glyphs are all one em wide (Ahem) it is
//! `ceil(size x font-size)`, Chromium's `size` x average character width for that case (read on
//! headless Chrome: Ahem 16px size 1/10/20 is 16/160/320, 30px is 30/300/600); a proportional font
//! keeps the (size / 2 + 0.4)em estimate. The probe that tells the two apart shapes a font once and is
//! looked up after that (a counter, not time).
use std::sync::Arc;

use pyro_render::*;

struct AhemFetch;
impl Fetcher for AhemFetch {
    fn fetch(&self, url: String, done: Box<dyn FnOnce(Result<Vec<u8>, String>) + Send>) {
        done(match url.ends_with("/ahem.ttf") {
            true => Ok(include_bytes!("fonts/Ahem.ttf").to_vec()),
            false => Err("offline".into()),
        });
    }
}

/// The width in pixels of the blue run of `<input id=t>` set in `font` with `attrs`.
fn width_of(font: &str, attrs: &str) -> usize {
    let fetcher: Arc<dyn Fetcher> = Arc::new(AhemFetch);
    let snapshot = Snapshot {
        html: format!(
            "<!doctype html><style>@font-face{{font-family:Ahem;src:url(ahem.ttf)}}
             body{{margin:0}} input{{appearance:none;background:#00f;border:0;padding:0;margin:0;outline:0;height:10px;font:{font}}}</style>
             <input id=t {attrs}>"
        ),
        base_url: "http://test/".into(),
        width: 800,
        height: 40,
        device_scale_factor: 1.0,
        ..Default::default()
    };
    let image = Renderer::new().render(&snapshot, Area::Viewport, Backend::Cpu, &fetcher).unwrap().0;
    let row = &image.data[(5 * 800) * 4..][..800 * 4];
    row.chunks(4).filter(|p| p[..3] == [0, 0, 255]).count()
}

#[test]
fn a_one_em_font_makes_a_text_input_size_ems_wide() {
    for (px, expected) in [(16, [16, 160, 320]), (30, [30, 300, 600])] {
        for (size, expected) in [1, 10, 20].into_iter().zip(expected) {
            assert_eq!(width_of(&format!("{px}px Ahem"), &format!("size={size}")), expected, "Ahem {px}px size={size}");
        }
    }
    assert_eq!(width_of("16px Ahem", ""), 320, "the default size is 20");
}

#[test]
fn a_proportional_font_keeps_the_old_estimate() {
    // (20 / 2 + 0.4) x 16 = 166.4, painted 166 or 167 pixels wide.
    let w = width_of("16px serif", "size=20");
    assert!((166..=167).contains(&w), "serif 16px size=20 is {w} wide");
    let w = width_of("16px serif", "size=10");
    assert!((86..=87).contains(&w), "serif 16px size=10 is {w} wide");
}

#[test]
fn a_font_the_probe_knows_is_looked_up_not_shaped_again() {
    let before = blitz_square_font_shapings();
    width_of("21px Ahem", "size=3");
    let first = blitz_square_font_shapings() - before;
    assert!(first >= 1, "the first layout in a new font shapes the probe glyphs");
    let between = blitz_square_font_shapings();
    width_of("21px Ahem", "size=7");
    width_of("21px Ahem", "size=3");
    assert_eq!(blitz_square_font_shapings(), between, "the same font again: a cache hit, no shaping");
}
