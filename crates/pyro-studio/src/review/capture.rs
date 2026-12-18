//! Captures: a frame's pixels as PNG at device pixels. [`Capturer`] is a [`Sink`] that keeps the
//! latest frame; [`capture_state`] opens a State at a size, waits until it is quiet and returns
//! the picture. PNG encoding and decoding live here too (`png` crate).

use std::io::Cursor;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::engine::{FrameId, FrameSpec, FrameUpdate, Sink};

/// Straight RGBA8, `width * 4` bytes per row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl Image {
    pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> Image {
        debug_assert_eq!(rgba.len(), width as usize * height as usize * 4);
        Image { width, height, rgba }
    }

    pub fn filled(width: u32, height: u32, px: [u8; 4]) -> Image {
        Image { width, height, rgba: px.iter().copied().cycle().take(width as usize * height as usize * 4).collect() }
    }

    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let i = (y as usize * self.width as usize + x as usize) * 4;
        [self.rgba[i], self.rgba[i + 1], self.rgba[i + 2], self.rgba[i + 3]]
    }

    pub fn set(&mut self, x: u32, y: u32, px: [u8; 4]) {
        let i = (y as usize * self.width as usize + x as usize) * 4;
        self.rgba[i..i + 4].copy_from_slice(&px);
    }

    pub fn to_png(&self) -> Vec<u8> {
        encode_png(self)
    }
}

pub fn encode_png(img: &Image) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(Cursor::new(&mut out), img.width.max(1), img.height.max(1));
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut w = enc.write_header().expect("png header");
        if img.width == 0 || img.height == 0 {
            w.write_image_data(&[0, 0, 0, 0]).expect("png data");
        } else {
            w.write_image_data(&img.rgba).expect("png data");
        }
    }
    out
}

pub fn decode_png(bytes: &[u8]) -> Result<Image, String> {
    let mut dec = png::Decoder::new(Cursor::new(bytes));
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = dec.read_info().map_err(|e| format!("not a PNG: {e}"))?;
    let mut buf = vec![0; reader.output_buffer_size().ok_or("the PNG is too large")?];
    let info = reader.next_frame(&mut buf).map_err(|e| format!("the PNG could not be read: {e}"))?;
    buf.truncate(info.buffer_size());
    let rgba = match info.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::Rgb => buf.chunks_exact(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
        png::ColorType::Grayscale => buf.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        png::ColorType::GrayscaleAlpha => buf.chunks_exact(2).flat_map(|p| [p[0], p[0], p[0], p[1]]).collect(),
        png::ColorType::Indexed => return Err("indexed PNG was not expanded".into()),
    };
    Ok(Image { width: info.width, height: info.height, rgba })
}

#[derive(Default)]
struct Latest {
    image: Option<Image>,
    /// Frames seen.
    seq: u64,
    at: Option<Instant>,
}

/// A sink that keeps the latest frame of every frame it is given (clone it freely).
#[derive(Clone, Default)]
pub struct Capturer(Arc<(Mutex<Latest>, Condvar)>);

impl Sink for Capturer {
    fn frame(&self, u: &FrameUpdate, rgba: &[u8]) {
        let mut l = self.0 .0.lock().unwrap_or_else(|e| e.into_inner());
        l.image = Some(Image { width: u.width, height: u.height, rgba: rgba[..(u.width as usize * u.height as usize * 4).min(rgba.len())].to_vec() });
        l.seq += 1;
        l.at = Some(Instant::now());
        self.0 .1.notify_all();
    }
    fn loaded(&self, _: FrameId, _: bool) {}
}

impl Capturer {
    pub fn new() -> Capturer {
        Capturer::default()
    }

    /// Frames received so far.
    pub fn count(&self) -> u64 {
        self.0 .0.lock().unwrap_or_else(|e| e.into_inner()).seq
    }

    /// Waits for a frame newer than `after` (a [`Capturer::count`]); false on timeout.
    pub fn wait_after(&self, after: u64, timeout: Duration) -> bool {
        let end = Instant::now() + timeout;
        let mut l = self.0 .0.lock().unwrap_or_else(|e| e.into_inner());
        while l.seq <= after {
            let now = Instant::now();
            if now >= end {
                return false;
            }
            l = self.0 .1.wait_timeout(l, end - now).unwrap_or_else(|e| e.into_inner()).0;
        }
        true
    }

    /// The latest frame, once no new one came for `quiet` (at most `max` of waiting); `None`
    /// when the frame never painted.
    pub fn settled(&self, quiet: Duration, max: Duration) -> Option<Image> {
        let end = Instant::now() + max;
        loop {
            let (at, now) = {
                let l = self.0 .0.lock().unwrap_or_else(|e| e.into_inner());
                (l.at, Instant::now())
            };
            match at {
                Some(t) if now.duration_since(t) >= quiet => break,
                _ if now >= end => break,
                _ => std::thread::sleep(Duration::from_millis(15)),
            }
        }
        self.0 .0.lock().unwrap_or_else(|e| e.into_inner()).image.clone()
    }

    pub fn latest(&self) -> Option<Image> {
        self.0 .0.lock().unwrap_or_else(|e| e.into_inner()).image.clone()
    }
}

/// Opens State `state` in a frame of `width` x `height` CSS px at `scale`, waits for it to be
/// quiet and returns its pixels (device px). `frame`: an id not in use.
#[cfg(unix)]
pub fn capture_state(core: &Arc<crate::states::StatesCore>, state: &str, width: u32, height: u32, scale: f64, frame: FrameId) -> Result<Image, String> {
    let sink = Capturer::new();
    let spec = FrameSpec { url: String::new(), width, height, scale, mobile: false };
    let live = core.open(state, spec, frame, 0.0, Box::new(sink.clone()))?;
    if !sink.wait_after(0, Duration::from_secs(20)) {
        return Err(format!("State {state:?} did not paint"));
    }
    let img = sink.settled(Duration::from_millis(150), Duration::from_secs(4)).ok_or_else(|| format!("State {state:?} did not paint"))?;
    live.close();
    Ok(img)
}

/// The file name of a capture: `<state>@<w>x<h>.png` (the size in CSS px).
pub fn capture_name(state: &str, width: u32, height: u32) -> String {
    format!("{state}@{width}x{height}.png")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_round_trip() {
        let mut img = Image::filled(5, 3, [10, 20, 30, 255]);
        img.set(4, 2, [255, 0, 0, 128]);
        let back = decode_png(&img.to_png()).unwrap();
        assert_eq!(back, img);
        assert!(decode_png(b"nope").is_err());
        assert_eq!(capture_name("home", 1280, 800), "home@1280x800.png");
    }
}
