//! A JPEG a PDF reader shows as the page does is printed as the file it is (a `/DCTDecode`
//! image, as Skia's PDF backend and pdfkit write one), not as its decoded pixels deflated:
//! a tenth of the bytes and no deflating. Its metadata stays out of the PDF. Every other
//! image, and a JPEG the reader would show otherwise, prints its pixels as before.
use std::collections::HashMap;
use std::io::Cursor;
use std::sync::Arc;

use pyro_render::*;

use crate::pdf_fidelity::{find, inflated};

/// Serves files by name.
struct Files(HashMap<&'static str, Vec<u8>>);
impl Fetcher for Files {
    fn fetch(&self, url: String, done: Box<dyn FnOnce(Result<Vec<u8>, String>) + Send>) {
        let name = url.rsplit('/').next().unwrap_or_default();
        done(self.0.get(name).cloned().ok_or_else(|| format!("no {url}")))
    }
}

fn photo(seed: u32) -> image::RgbImage {
    image::RgbImage::from_fn(96, 120, |x, y| {
        image::Rgb([(x * 2 + seed) as u8, (y * 2) as u8, ((x ^ y) * 3 + seed) as u8])
    })
}

fn encoded(seed: u32, format: image::ImageFormat) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    photo(seed).write_to(&mut out, format).unwrap();
    out.into_inner()
}

/// `file` with the segment `marker` after its SOI.
fn with_segment(file: &[u8], marker: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = file[..2].to_vec();
    out.extend_from_slice(&[0xff, marker]);
    out.extend_from_slice(&(payload.len() as u16 + 2).to_be_bytes());
    out.extend_from_slice(payload);
    out.extend_from_slice(&file[2..]);
    out
}

/// An EXIF segment with a camera's name and the orientation.
fn exif(orientation: u8) -> Vec<u8> {
    let mut out = b"Exif\0\0MM\0\x2a\0\0\0\x08\0\x02\x01\x12\0\x03\0\0\0\x01\0".to_vec();
    out.extend_from_slice(&[orientation, 0, 0]);
    // Model (0x0110), ASCII, 12 bytes at offset 38.
    out.extend_from_slice(b"\x01\x10\0\x02\0\0\0\x0c\0\0\0\x26\0\0\0\0SECRETCAM 1\0");
    out
}

fn encoded_size(w: u32, h: u32, seed: u32, format: image::ImageFormat) -> Vec<u8> {
    let img = image::RgbImage::from_fn(w, h, |x, y| {
        image::Rgb([(x.wrapping_mul(2) + seed) as u8, (y.wrapping_mul(2)) as u8, ((x ^ y).wrapping_mul(3) + seed) as u8])
    });
    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, format).unwrap();
    out.into_inner()
}

fn print_with(html: &str, files: &[(&'static str, Vec<u8>)], f: impl FnOnce(&mut PdfOptions)) -> PdfOutput {
    let snapshot = Snapshot {
        html: format!(
            "<!doctype html><body style='margin:0'><div class=pz-page style='width:816px;height:1056px'>{html}</div>"
        ),
        base_url: "http://test/".into(),
        width: 816,
        height: 1056,
        device_scale_factor: 1.0,
        ..Default::default()
    };
    let fetcher: Arc<dyn Fetcher> = Arc::new(Files(files.iter().cloned().collect()));
    let mut opts = PdfOptions::new(".pz-page", (816.0, 1056.0));
    f(&mut opts);
    Renderer::new().print_pdf(&snapshot, &fetcher, &opts).unwrap()
}

fn print(html: &str, files: &[(&'static str, Vec<u8>)]) -> Vec<u8> {
    print_with(html, files, |_| {}).bytes
}

fn count(hay: &[u8], needle: &[u8]) -> usize {
    hay.windows(needle.len()).filter(|w| *w == needle).count()
}

/// The drawing operators of the PDF's content: transforms, clips, graphics states and images.
fn drawing(pdf: &[u8]) -> Vec<String> {
    inflated(pdf)
        .lines()
        .filter(|line| [" cm", " re", " Do", " gs", "W n", "W* n"].iter().any(|op| line.ends_with(op)))
        .map(str::to_owned)
        .collect()
}

const CARD: &str = "<div style='width:65px;height:66px;border-radius:8px;overflow:hidden'>\
    <img src='SRC' style='width:100%;height:100%;object-fit:cover;display:block'></div>";

#[test]
fn a_photo_is_printed_as_its_own_jpeg() {
    let file = encoded(0, image::ImageFormat::Jpeg);
    let pdf = print(&CARD.replace("SRC", "a.jpg"), &[("a.jpg", file.clone())]);
    assert_eq!(count(&pdf, b"/DCTDecode"), 1);
    assert!(find(&pdf, &file).is_some(), "the file's own bytes");
    assert!(pdf.len() < file.len() + 4096, "{} for a {} byte photo", pdf.len(), file.len());
    // The pixels, as before, for a PNG of the same picture: drawn by the same operators.
    let png = print(&CARD.replace("SRC", "a.png"), &[("a.png", encoded(0, image::ImageFormat::Png))]);
    assert_eq!(count(&png, b"/DCTDecode"), 0);
    assert!(drawing(&pdf).iter().any(|line| line.ends_with(" Do")));
    assert_eq!(drawing(&pdf), drawing(&png));
}

#[test]
fn opacity_and_crops_draw_the_jpeg_as_they_draw_pixels() {
    let html = "<img src='SRC' style='width:200px;height:90px;object-fit:cover;object-position:10% 80%;opacity:.4'>\
        <div style='width:300px;height:200px;background:url(SRC) 20px 10px / 50px 60px repeat'></div>";
    let jpeg = print(&html.replace("SRC", "a.jpg"), &[("a.jpg", encoded(0, image::ImageFormat::Jpeg))]);
    let png = print(&html.replace("SRC", "a.png"), &[("a.png", encoded(0, image::ImageFormat::Png))]);
    // One file for the element and for every tile of the background.
    assert_eq!(count(&jpeg, b"/DCTDecode"), 1);
    assert!(drawing(&jpeg).iter().filter(|line| line.ends_with(" Do")).count() > 20);
    assert_eq!(drawing(&jpeg), drawing(&png));
}

#[test]
fn each_photo_is_one_image_however_often_it_is_drawn() {
    let files = [("a.jpg", encoded(0, image::ImageFormat::Jpeg)), ("b.jpg", encoded(40, image::ImageFormat::Jpeg))];
    let html = [CARD.replace("SRC", "a.jpg"), CARD.replace("SRC", "b.jpg"), CARD.replace("SRC", "a.jpg")].concat();
    let pdf = print(&html, &files);
    assert_eq!(count(&pdf, b"/DCTDecode"), 2);
    assert_eq!(count(&pdf, &files[0].1), 1);
    assert_eq!(count(&pdf, &files[1].1), 1);
}

#[test]
fn a_photos_metadata_stays_out_of_the_pdf() {
    let plain = encoded(0, image::ImageFormat::Jpeg);
    let file = with_segment(&with_segment(&plain, 0xfe, b"SECRETNOTE"), 0xe1, &exif(1));
    let pdf = print(&CARD.replace("SRC", "a.jpg"), &[("a.jpg", file)]);
    assert_eq!(count(&pdf, b"/DCTDecode"), 1);
    assert!(find(&pdf, &plain).is_some());
    assert!(find(&pdf, b"SECRET").is_none());
}

#[test]
fn a_photo_a_reader_would_show_otherwise_prints_its_pixels() {
    let plain = encoded(0, image::ImageFormat::Jpeg);
    // Turned by its EXIF orientation, which a PDF reader does not read.
    let turned = with_segment(&plain, 0xe1, &exif(6));
    let pdf = print("<img src='a.jpg'>", &[("a.jpg", turned)]);
    assert_eq!(count(&pdf, b"/DCTDecode"), 0);
    assert!(find(&pdf, b"SECRET").is_none());
    assert!(inflated(&pdf).contains("/Width 120"), "the turned pixels: 120 wide");
    // Converted to sRGB by its profile.
    let p3 = moxcms::ColorProfile::new_display_p3().encode().unwrap();
    let tagged = with_segment(&plain, 0xe2, &[b"ICC_PROFILE\0\x01\x01".as_slice(), &p3].concat());
    let pdf = print("<img src='a.jpg'>", &[("a.jpg", tagged)]);
    assert_eq!(count(&pdf, b"/DCTDecode"), 0);
}

#[test]
fn object_fit_cover_without_wrapper_clips_dct_decode_jpeg() {
    let html = "<img src='SRC' style='width:120px;height:60px;object-fit:cover;display:block'>";
    let jpeg = print(&html.replace("SRC", "a.jpg"), &[("a.jpg", encoded(0, image::ImageFormat::Jpeg))]);
    let png = print(&html.replace("SRC", "a.png"), &[("a.png", encoded(0, image::ImageFormat::Png))]);
    assert_eq!(count(&jpeg, b"/DCTDecode"), 1);
    let text = inflated(&jpeg);
    assert!(text.contains("90 792 l 90 747 l 0 747 l\nW\nn"), "expected object-fit: cover PDF clip path in:\n{text}");
    assert_eq!(drawing(&jpeg), drawing(&png));
}

#[test]
fn oversized_jpeg_downscales_to_print_dpi_as_dct_decode() {
    let file = encoded_size(1200, 900, 7, image::ImageFormat::Jpeg);
    let html = "<img src='a.jpg' style='width:144px;height:108px;display:block'>";
    let full = print_with(html, &[("a.jpg", file.clone())], |_| {});
    assert_eq!(count(&full.bytes, b"/DCTDecode"), 1);
    assert_eq!(full.stats.images_downscaled, 0);
    let full_text = inflated(&full.bytes);
    assert!(full_text.contains("/Width 1200"));
    assert!(full_text.contains("/Height 900"));

    let down = print_with(html, &[("a.jpg", file)], |o| o.image_dpi = Some(150.0));
    assert_eq!(count(&down.bytes, b"/DCTDecode"), 1);
    assert_eq!(down.stats.images_downscaled, 1);
    let down_text = inflated(&down.bytes);
    assert!(down_text.contains("/Width 225"), "{down_text}");
    assert!(down_text.contains("/Height 169"), "{down_text}");
    assert!(down.bytes.len() < full.bytes.len(), "downscaled {} vs full {}", down.bytes.len(), full.bytes.len());
    assert_eq!(drawing(&down.bytes), drawing(&full.bytes));
}

#[test]
fn small_jpeg_not_upscaled_when_below_print_dpi() {
    let file = encoded_size(96, 120, 0, image::ImageFormat::Jpeg);
    let html = "<img src='a.jpg' style='width:96px;height:120px;display:block'>";
    let out = print_with(html, &[("a.jpg", file.clone())], |o| o.image_dpi = Some(300.0));
    assert_eq!(count(&out.bytes, b"/DCTDecode"), 1);
    assert_eq!(out.stats.images_downscaled, 0);
    assert!(find(&out.bytes, &file).is_some(), "original JPEG bytes preserved");
}

#[test]
fn oversized_transparent_png_downscales_preserving_alpha() {
    let img = image::RgbaImage::from_fn(600, 600, |x, y| {
        image::Rgba([(x % 255) as u8, (y % 255) as u8, 180, 128])
    });
    let mut png_bytes = Cursor::new(Vec::new());
    img.write_to(&mut png_bytes, image::ImageFormat::Png).unwrap();
    let html = "<img src='a.png' style='width:96px;height:96px;display:block'>";
    let out = print_with(html, &[("a.png", png_bytes.into_inner())], |o| o.image_dpi = Some(150.0));
    assert_eq!(count(&out.bytes, b"/DCTDecode"), 0);
    assert_eq!(out.stats.images_downscaled, 1);
    let text = inflated(&out.bytes);
    assert!(text.contains("/Width 150"), "{text}");
    assert!(text.contains("/Height 150"), "{text}");
    assert!(text.contains("/SMask"), "expected alpha SMask to be preserved");
}

#[test]
fn marginal_png_downscale_skips_blurring_to_avoid_bloat() {
    let img = image::RgbaImage::from_fn(600, 600, |x, y| {
        image::Rgba([(x % 255) as u8, (y % 255) as u8, 180, if (x + y) % 2 == 0 { 180 } else { 96 }])
    });
    let mut png_bytes = Cursor::new(Vec::new());
    img.write_to(&mut png_bytes, image::ImageFormat::Png).unwrap();
    // 600x600 in 150x150 CSS px (1.5625 in -> 384 DPI): 300 DPI target is 469x469 (< 2x area reduction).
    let html = "<img src='a.png' style='width:150px;height:150px;display:block'>";
    let out = print_with(html, &[("a.png", png_bytes.into_inner())], |o| o.image_dpi = Some(300.0));
    assert_eq!(out.stats.images_downscaled, 0);
    let text = inflated(&out.bytes);
    assert!(text.contains("/Width 600"), "{text}");
    assert!(text.contains("/Height 600"), "{text}");
}
