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
    width_in("@font-face{font-family:Ahem;src:url(ahem.ttf)}", font, &format!("<input id=t {attrs}>"))
}

/// The same for a document with the font rules `faces` and the fields `inputs` (every blue pixel of the first row: fields side by side add up).
fn width_in(faces: &str, font: &str, inputs: &str) -> usize {
    let fetcher: Arc<dyn Fetcher> = Arc::new(AhemFetch);
    let snapshot = Snapshot {
        html: format!(
            "<!doctype html><style>{faces}
             body{{margin:0}} input{{appearance:none;background:#00f;border:0;padding:0;margin:0;outline:0;height:10px;font:{font}}}</style>
             {inputs}"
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
    // (Counted per document: the record is the document's. One field shapes the probe glyphs some
    // number of times, before and after its font arrives; three fields in the same font shape them
    // as often, not three times as often.)
    let before = blitz_square_font_shapings();
    width_of("21px Ahem", "size=3");
    let one = blitz_square_font_shapings() - before;
    assert!(one >= 1, "the first layout in a new font shapes the probe glyphs");
    let between = blitz_square_font_shapings();
    let w = width_in("@font-face{font-family:Ahem;src:url(ahem.ttf)}", "21px Ahem", "<input size=3><input size=7><input size=3>");
    assert_eq!(w, 273, "3 + 7 + 3 ems of 21px");
    assert_eq!(blitz_square_font_shapings() - between, one, "the same font again in one document: looked up, not shaped");
}

/// What one document's font is says nothing about another document's font of the same name: a
/// document that names a family it never registered gets the proportional estimate, whatever a
/// document laid out before it on the same thread registered under that name (and the other way
/// round: a document that did register it is not held to an earlier document's answer).
#[test]
fn a_documents_font_record_is_its_own() {
    let ahem_as_sq = "@font-face{font-family:SqOnly;src:url(ahem.ttf)}";
    let unknown = || width_in("", "16px SqOnly, serif", "<input size=10>");
    let registered = || width_in(ahem_as_sq, "16px SqOnly, serif", "<input size=10>");
    assert!((86..=87).contains(&unknown()), "no such font here: the estimate");
    assert_eq!(registered(), 160, "after a document without the font: this one has it");
    let w = unknown();
    assert!((86..=87).contains(&w), "after a document with the font: still none here, got {w}");
    assert_eq!(registered(), 160);
}
