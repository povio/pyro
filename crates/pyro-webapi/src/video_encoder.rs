//! WebCodecs VideoEncoder bridge between the control queue and packet encoder.
use std::cell::RefCell;

use pyro_js::{ClassDef, JsClass, JsError, JsResult, Object, Persistent, Scope, Value};
use pyro_media::video::encode::{EncoderConfig, PacketEncoder, PixelLayout};

use crate::lazy_module::{lazy_globals, LazyModule};
use crate::window::WindowHost;

static MODULE: LazyModule = LazyModule {
    key: "lpVideoEncoder",
    source: include_str!("video_encoder.js"),
    url: "pyro://internal/video_encoder.js",
    natives: Some(natives),
};

pub(crate) fn define<W: JsClass>(def: &mut ClassDef<W>)
where
    W::Data: WindowHost,
{
    lazy_globals!(def, MODULE, "VideoEncoder");
}

pub(crate) fn install_worker(s: &Scope<'_>) -> JsResult<()> {
    struct VideoEncoder;
    impl pyro_js::LazyGlobalInterface for VideoEncoder {
        const NAME: &'static str = "VideoEncoder";
        fn value<'s>(s: &Scope<'s>) -> JsResult<Value<'s>> {
            MODULE.module(s, &crate::target::page_of(s)?)?.get_atom(Self::NAME)
        }
    }
    s.define_lazy_global_interface::<VideoEncoder>()
}

struct Config {
    codec: EncoderConfig,
    display_width: u32,
    display_height: u32,
}

fn config(value: Value<'_>) -> JsResult<Option<Config>> {
    let d = value.as_object().ok_or_else(|| JsError::Type("Expected a VideoEncoderConfig".into()))?;
    let optional_number = |name| -> JsResult<Option<f64>> {
        let v = d.get_atom(name)?;
        if v.is_undefined() {
            Ok(None)
        } else {
            Ok(Some(v.to_number()?))
        }
    };
    let width = d.get_atom("width")?.to_number()? as u32;
    let height = d.get_atom("height")?.to_number()? as u32;
    let bitrate = optional_number("bitrate")?;
    let scalability = d.get_atom("scalabilityMode")?;
    if bitrate.is_some_and(|v| v > f64::from(u32::MAX))
        || d.get_atom("alpha")?.to_string()? == "keep"
    {
        return Ok(None);
    }
    // Temporal scalability only (one spatial layer): OpenH264 emits L1T1 to L1T3.
    let temporal_layers = if scalability.is_undefined() {
        0
    } else {
        match scalability.to_string()?.as_str() {
            "L1T1" => 1,
            "L1T2" => 2,
            "L1T3" => 3,
            _ => return Ok(None),
        }
    };
    let format = match d.get_atom("avc")?.as_object() {
        Some(avc) => avc.get_atom("format")?.to_string()?,
        None => "avc".into(),
    };
    let mode = d.get_atom("bitrateMode")?;
    Ok(Some(Config {
        codec: EncoderConfig {
            codec: d.get_atom("codec")?.to_string()?,
            width,
            height,
            bitrate: bitrate.map(|v| v as u32),
            framerate: optional_number("framerate")?,
            bitrate_mode: if mode.is_undefined() { "variable".into() } else { mode.to_string()? },
            format,
            temporal_layers,
        },
        display_width: optional_number("displayWidth")?.map_or(width, |v| v as u32),
        display_height: optional_number("displayHeight")?.map_or(height, |v| v as u32),
    }))
}

fn frame<'s>(s: &Scope<'s>, op: &str, value: Value<'s>) -> JsResult<Value<'s>> {
    if let Some(realm) = value.as_object().and_then(|o| s.object_realm(o)) {
        let home = realm.scope()?;
        let page = crate::target::page_of(&home)?;
        if let Some(module) = crate::canvas::VIDEO_FRAMES.existing(&home, &page)? {
            let get = module.get_atom("encoderFrame")?.as_object().ok_or(JsError::ContextDestroyed)?;
            let result = get.call(None, &[home.string(op), home.rehome(value)])?;
            return Ok(Persistent::new(&home, result).get(s));
        }
    }
    if op == "brand" {
        Ok(s.boolean(false))
    } else {
        Err(JsError::Type("Expected a VideoFrame".into()))
    }
}

struct Picture {
    timestamp: i64,
    duration: Option<u64>,
    rotation: u32,
    flip: bool,
    data: Vec<u8>,
}

fn picture(s: &Scope<'_>, frame_data: Object<'_>, w: usize, h: usize, layout: PixelLayout) -> JsResult<Picture> {
    let invalid = || JsError::dom("EncodingError", "Invalid source picture");
    let src = crate::encoding::buffer_source_bytes(s, frame_data.get_atom("data")?)?.ok_or_else(invalid)?;
    let number = |key| frame_data.get_atom(key)?.to_number();
    let sw = number("width")? as usize;
    let sh = number("height")? as usize;
    let offset = number("offset")? as usize;
    let stride = number("stride")? as usize;
    let kind = frame_data.get_atom("kind")?.to_string()?;
    let data = convert_for_layout(&src, sw, sh, offset, stride, &kind, w, h, layout).ok_or_else(invalid)?;
    let duration = frame_data.get_atom("duration")?;
    Ok(Picture {
        timestamp: number("timestamp")? as i64,
        duration: if duration.is_null() { None } else { Some(duration.to_number()? as u64) },
        rotation: number("rotation")? as u32,
        flip: frame_data.get_atom("flip")?.to_bool(),
        data,
    })
}

// Convert sRGB code values to the BT.709 transfer curve before the Y'CbCr matrix.
static SRGB_TO_709: std::sync::LazyLock<[f64; 256]> = std::sync::LazyLock::new(|| {
    std::array::from_fn(|i| {
        let v = i as f64 / 255.;
        let light = if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
        if light < 0.018 {
            4.5 * light
        } else {
            1.099 * light.powf(0.45) - 0.099
        }
    })
});

// Map pixel centers when the visible crop and coded output sizes differ.
fn scaled(pos: usize, input: usize, output: usize) -> usize {
    (2 * pos + 1) * input / (2 * output)
}

#[cfg(test)]
fn convert(
    src: &[u8],
    sw: usize,
    sh: usize,
    offset: usize,
    stride: usize,
    kind: &str,
    w: usize,
    h: usize,
) -> Option<Vec<u8>> {
    convert_for_layout(src, sw, sh, offset, stride, kind, w, h, PixelLayout::I420)
}

fn convert_for_layout(
    src: &[u8],
    sw: usize,
    sh: usize,
    offset: usize,
    stride: usize,
    kind: &str,
    w: usize,
    h: usize,
    layout: PixelLayout,
) -> Option<Vec<u8>> {
    if sw == 0 || sh == 0 || w == 0 || h == 0 {
        return None;
    }
    let (chroma_444, bit_depth) = match layout {
        PixelLayout::I420 => (false, 8u32),
        PixelLayout::I444 => (true, 8),
        PixelLayout::I420P10 => (false, 10),
        PixelLayout::I420P12 => (false, 12),
        PixelLayout::I444P10 => (true, 10),
        PixelLayout::I444P12 => (true, 12),
    };
    let cw = if chroma_444 { w } else { w.div_ceil(2) };
    let ch = if chroma_444 { h } else { h.div_ceil(2) };
    let bpp = if bit_depth > 8 { 2usize } else { 1usize };
    let y_bytes = w.checked_mul(h)?.checked_mul(bpp)?;
    let uv_bytes = cw.checked_mul(ch)?.checked_mul(bpp)?;
    let len = y_bytes.checked_add(uv_bytes.checked_mul(2)?)?;
    let mut data = Vec::new();
    data.try_reserve_exact(len).ok()?;
    data.resize(len, 0);

    let write_sample = |buf: &mut [u8], idx: usize, val: u16| {
        if bpp == 1 {
            buf[idx] = val as u8;
        } else {
            let [lo, hi] = val.to_le_bytes();
            buf[idx * 2] = lo;
            buf[idx * 2 + 1] = hi;
        }
    };

    if kind == "I420" {
        let shift = bit_depth - 8;
        let iw_y = sw;
        let ih_y = sh;
        let iw_uv = sw.div_ceil(2);
        let ih_uv = sh.div_ceil(2);
        let y_src = src.get(0..iw_y * ih_y)?;
        let u_src = src.get(iw_y * ih_y..iw_y * ih_y + iw_uv * ih_uv)?;
        let v_src = src.get(iw_y * ih_y + iw_uv * ih_uv..iw_y * ih_y + 2 * iw_uv * ih_uv)?;
        let (y_dst, uv_dst) = data.split_at_mut(y_bytes);
        let (u_dst, v_dst) = uv_dst.split_at_mut(uv_bytes);
        if bpp == 1 && iw_y == w && ih_y == h {
            y_dst.copy_from_slice(y_src);
        } else {
            for y in 0..h {
                let row = &y_src[scaled(y, ih_y, h) * iw_y..];
                for x in 0..w {
                    write_sample(y_dst, y * w + x, u16::from(row[scaled(x, iw_y, w)]) << shift);
                }
            }
        }
        for (plane_src, plane_dst) in [(u_src, u_dst), (v_src, v_dst)] {
            if bpp == 1 && iw_uv == cw && ih_uv == ch {
                plane_dst.copy_from_slice(plane_src);
            } else {
                for y in 0..ch {
                    let row = &plane_src[scaled(y, ih_uv, ch) * iw_uv..];
                    for x in 0..cw {
                        write_sample(plane_dst, y * cw + x, u16::from(row[scaled(x, iw_uv, cw)]) << shift);
                    }
                }
            }
        }
        return Some(data);
    }

    let red = match kind {
        "RGBA" => 0,
        "BGRA" => 2,
        _ => return None,
    };
    if stride < sw * 4 || offset.checked_add((sh - 1).checked_mul(stride)?)?.checked_add(sw * 4)? > src.len() {
        return None;
    }
    let scale = f64::from(1u32 << (bit_depth - 8));
    let max_val = f64::from((1u32 << bit_depth) - 1);
    let (y_dst, uv_dst) = data.split_at_mut(y_bytes);
    let (u_dst, v_dst) = uv_dst.split_at_mut(uv_bytes);

    if chroma_444 {
        for y in 0..h {
            let row = offset + scaled(y, sh, h) * stride;
            for x in 0..w {
                let at = row + scaled(x, sw, w) * 4;
                let r = SRGB_TO_709[src[at + red] as usize];
                let g = SRGB_TO_709[src[at + 1] as usize];
                let b = SRGB_TO_709[src[at + 2 - red] as usize];
                let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                let cb = (b - luma) / (2. * (1. - 0.0722));
                let cr = (r - luma) / (2. * (1. - 0.2126));
                let idx = y * w + x;
                write_sample(y_dst, idx, ((16. + 219. * luma) * scale).round().clamp(0., max_val) as u16);
                write_sample(u_dst, idx, ((128. + 224. * cb) * scale).round().clamp(0., max_val) as u16);
                write_sample(v_dst, idx, ((128. + 224. * cr) * scale).round().clamp(0., max_val) as u16);
            }
        }
    } else {
        for cy in 0..ch {
            let y0 = cy * 2;
            let y1 = (y0 + 1).min(h - 1);
            for cx in 0..cw {
                let x0 = cx * 2;
                let x1 = (x0 + 1).min(w - 1);
                let (mut cb, mut cr, mut count) = (0., 0., 0.);
                for y in [y0, y1] {
                    let row = offset + scaled(y, sh, h) * stride;
                    for x in [x0, x1] {
                        let at = row + scaled(x, sw, w) * 4;
                        let r = SRGB_TO_709[src[at + red] as usize];
                        let g = SRGB_TO_709[src[at + 1] as usize];
                        let b = SRGB_TO_709[src[at + 2 - red] as usize];
                        let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                        write_sample(y_dst, y * w + x, ((16. + 219. * luma) * scale).round().clamp(0., max_val) as u16);
                        cb += (b - luma) / (2. * (1. - 0.0722));
                        cr += (r - luma) / (2. * (1. - 0.2126));
                        count += 1.;
                    }
                }
                let idx = cy * cw + cx;
                write_sample(u_dst, idx, ((128. + 224. * (cb / count)) * scale).round().clamp(0., max_val) as u16);
                write_sample(v_dst, idx, ((128. + 224. * (cr / count)) * scale).round().clamp(0., max_val) as u16);
            }
        }
    }
    Some(data)
}
fn decoder_config<'s>(s: &Scope<'s>, cfg: &Config, pic: &Picture, description: Option<&[u8]>) -> JsResult<Value<'s>> {
    let color = s.object();
    let proto = color.prototype();
    color.set_prototype(s.null());
    for name in ["primaries", "transfer", "matrix"] {
        color.set_atom(name, s.string("bt709"))?;
    }
    color.set_atom("fullRange", s.boolean(false))?;
    color.set_prototype(proto);
    let out = s.object();
    out.set_prototype(s.null());
    out.set_atom("codec", s.string(&cfg.codec.codec))?;
    for (name, dim) in [
        ("codedWidth", cfg.codec.width),
        ("codedHeight", cfg.codec.height),
        ("displayAspectWidth", cfg.display_width),
        ("displayAspectHeight", cfg.display_height),
        ("rotation", pic.rotation),
    ] {
        out.set_atom(name, s.number(f64::from(dim)))?;
    }
    out.set_atom("flip", s.boolean(pic.flip))?;
    out.set_atom("colorSpace", color.value())?;
    if let Some(bytes) = description {
        out.set_atom("description", crate::encoding::array_buffer(s, bytes)?)?;
    }
    out.set_prototype(proto);
    Ok(out.value())
}

fn create<'s>(s: &Scope<'s>, value: Value<'s>) -> JsResult<Value<'s>> {
    let cfg = config(value)?.ok_or_else(|| JsError::dom("NotSupportedError", "Unsupported VideoEncoderConfig"))?;
    let encoder = PacketEncoder::new(&cfg.codec).map_err(|e| JsError::dom("NotSupportedError", e))?;
    let layout = encoder.input_layout();
    let active = RefCell::new(Some((encoder, true, None::<Vec<u8>>)));
    Ok(s.function("videoPacketEncoder", move |s, _, a| {
        let op = a.get(0).to_string()?;
        match op.as_str() {
            "close" => {
                active.borrow_mut().take();
                return Ok(s.undefined());
            }
            "flush" => return Ok(s.array(&[])?.value()),
            "encode" => {}
            _ => return Err(JsError::Type("Unknown VideoEncoder operation".into())),
        }
        let descriptor = frame(s, "pixels", a.get(1))?.as_object().ok_or(JsError::ContextDestroyed)?;
        let pic = picture(s, descriptor, cfg.codec.width as usize, cfg.codec.height as usize, layout)?;
        let opts = a.get(2).as_object().ok_or(JsError::ContextDestroyed)?;
        let key = opts.get_atom("keyFrame")?.to_bool();
        let quantizer = opts
            .get_atom("vp9")?
            .as_object()
            .map(|vp9| vp9.get_atom("quantizer"))
            .transpose()?
            .filter(|v| !v.is_undefined() && !v.is_null())
            .map(|v| v.to_number().map(|n| n.clamp(0.0, 255.0) as u16))
            .transpose()?;
        let (packet, changed) = {
            let mut active = active.borrow_mut();
            let (encoder, first, description) =
                active.as_mut().ok_or_else(|| JsError::dom("InvalidStateError", "Encoder closed"))?;
            let packet = encoder
                .encode_with_qp(pic.timestamp, pic.duration, key, quantizer, &pic.data)
                .map_err(|e| JsError::dom("EncodingError", e))?;
            let changed = *first || packet.description.as_ref().is_some_and(|v| Some(v) != description.as_ref());
            if changed {
                *description = packet.description.clone();
            }
            *first = false;
            (packet, changed)
        };
        let metadata = s.object();
        if cfg.codec.temporal_layers > 0 {
            // VideoEncoderOutputMetadata.svc: the temporal layer of this chunk.
            let svc = s.object();
            svc.set_atom("temporalLayerId", s.number(f64::from(packet.temporal_layer)))?;
            metadata.set_atom("svc", svc.value())?;
        }
        if changed {
            let proto = metadata.prototype();
            metadata.set_prototype(s.null());
            metadata.set_atom("decoderConfig", decoder_config(s, &cfg, &pic, packet.description.as_deref())?)?;
            metadata.set_prototype(proto);
        }
        let chunk =
            crate::encoded_chunks::encoded_video(s, packet.key, packet.timestamp, packet.duration, packet.data)?;
        let output = s.object();
        output.set_prototype(s.null());
        output.set_atom("chunk", chunk)?;
        output.set_atom("metadata", metadata.value())?;
        Ok(s.array(&[output.value()])?.value())
    })?
    .value())
}

fn natives<'s>(s: &Scope<'s>) -> JsResult<Object<'s>> {
    let methods = s.object();
    for (name, op) in
        [("isVideoFrame", "brand"), ("capture", "capture"), ("release", "release"), ("orientation", "orientation")]
    {
        methods.set_atom(name, s.function(name, move |s, _, a| frame(s, op, a.get(0)))?.value())?;
    }
    methods.set_atom(
        "supports",
        s.function("supports", |s, _, a| {
            Ok(s.boolean(config(a.get(0))?.is_some_and(|cfg| PacketEncoder::supports(&cfg.codec))))
        })?
        .value(),
    )?;
    methods.set_atom("create", s.function("create", |s, _, a| create(s, a.get(0)))?.value())?;
    crate::video_decoder::install_queue_tasks(s, &methods)?;
    Ok(methods)
}

#[cfg(test)]
mod tests {
    use super::convert;

    #[test]
    fn resamples_visible_bgra_crop_and_discards_alpha() {
        let mut src = vec![0; 4 * 4 * 4];
        for y in 1..3 {
            for x in 1..3 {
                src[(y * 4 + x) * 4 + 2] = 255;
            }
        }
        let out = convert(&src, 2, 2, 20, 16, "BGRA", 4, 2).unwrap();
        assert_eq!(&out[..8], &[63; 8]);
        assert_eq!(&out[8..], &[102, 102, 240, 240]);
    }

    #[test]
    fn scales_odd_i420_planes_independently() {
        let src = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17];
        assert_eq!(convert(&src, 3, 3, 0, 3, "I420", 2, 2).unwrap(), [1, 3, 7, 9, 13, 17]);
    }
}
