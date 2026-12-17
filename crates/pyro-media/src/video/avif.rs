//! Single-frame AVIF YUV decoding through `rav1d` for WebCodecs `ImageDecoder`.
#[cfg(feature = "av1")]
use std::mem::MaybeUninit;
#[cfg(feature = "av1")]
use std::ptr::NonNull;

#[cfg(feature = "av1")]
use rav1d::include::dav1d::data::Dav1dData;
#[cfg(feature = "av1")]
use rav1d::include::dav1d::dav1d::{Dav1dContext, Dav1dSettings};
#[cfg(feature = "av1")]
use rav1d::include::dav1d::headers::{
    DAV1D_PIXEL_LAYOUT_I420, DAV1D_PIXEL_LAYOUT_I422, DAV1D_PIXEL_LAYOUT_I444,
};
#[cfg(feature = "av1")]
use rav1d::include::dav1d::picture::Dav1dPicture;
#[cfg(feature = "av1")]
use rav1d::src::lib::{
    dav1d_close, dav1d_data_create, dav1d_data_unref, dav1d_default_settings, dav1d_flush, dav1d_get_picture,
    dav1d_open, dav1d_picture_unref, dav1d_send_data,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AvifColorSpace {
    pub primaries: Option<&'static str>,
    pub transfer: Option<&'static str>,
    pub matrix: Option<&'static str>,
    pub full_range: Option<bool>,
}

pub struct AvifYuvFrame {
    pub width: u32,
    pub height: u32,
    pub format: &'static str,
    pub data: Vec<u8>,
    pub color: AvifColorSpace,
}

#[derive(Clone, Copy)]
struct Nclx {
    primaries: u16,
    transfer: u16,
    matrix: u16,
    full_range: bool,
}

fn be_u16(b: &[u8], o: usize) -> Option<u16> {
    b.get(o..o + 2).map(|s| u16::from_be_bytes([s[0], s[1]]))
}

fn be_u32(b: &[u8], o: usize) -> Option<u32> {
    b.get(o..o + 4).map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

fn read_uint(b: &[u8], o: &mut usize, size: usize) -> Option<u64> {
    let s = b.get(*o..*o + size)?;
    *o += size;
    let mut v = 0u64;
    for &byte in s {
        v = (v << 8) | u64::from(byte);
    }
    Some(v)
}

struct BoxIter<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> BoxIter<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }
}

impl<'a> Iterator for BoxIter<'a> {
    type Item = ([u8; 4], &'a [u8]);

    fn next(&mut self) -> Option<Self::Item> {
        if self.pos + 8 > self.buf.len() {
            return None;
        }
        let size32 = be_u32(self.buf, self.pos)?;
        let kind: [u8; 4] = self.buf[self.pos + 4..self.pos + 8].try_into().ok()?;
        let (hdr, total) = if size32 == 1 {
            if self.pos + 16 > self.buf.len() {
                return None;
            }
            let size64 = u64::from_be_bytes(self.buf[self.pos + 8..self.pos + 16].try_into().ok()?);
            (16usize, usize::try_from(size64).ok()?)
        } else if size32 == 0 {
            (8usize, self.buf.len() - self.pos)
        } else {
            (8usize, size32 as usize)
        };
        if total < hdr || self.pos + total > self.buf.len() {
            return None;
        }
        let payload = &self.buf[self.pos + hdr..self.pos + total];
        self.pos += total;
        Some((kind, payload))
    }
}

fn map_primaries(v: u16) -> Option<&'static str> {
    match v {
        1 => Some("bt709"),
        4 | 5 => Some("bt470bg"),
        6 | 7 => Some("smpte170m"),
        9 => Some("bt2020"),
        12 => Some("smpte432"),
        _ => None,
    }
}

fn map_transfer(v: u16) -> Option<&'static str> {
    match v {
        1 => Some("bt709"),
        6 => Some("smpte170m"),
        8 => Some("linear"),
        13 => Some("iec61966-2-1"),
        16 => Some("pq"),
        18 => Some("hlg"),
        _ => None,
    }
}

fn map_matrix(v: u16) -> Option<&'static str> {
    match v {
        0 => Some("rgb"),
        1 => Some("bt709"),
        5 => Some("bt470bg"),
        6 => Some("smpte170m"),
        9 => Some("bt2020-ncl"),
        _ => None,
    }
}

struct PrimaryItem<'a> {
    obus: Vec<&'a [u8]>,
    nclx: Option<Nclx>,
}

fn parse_primary_item(bytes: &[u8]) -> Option<PrimaryItem<'_>> {
    if bytes.len() < 12 || &bytes[4..8] != b"ftyp" || &bytes[8..12] != b"avif" {
        return None;
    }
    let meta = BoxIter::new(bytes).find(|(k, _)| k == b"meta")?.1;
    if meta.len() < 4 {
        return None;
    }
    let meta_children = &meta[4..];

    let mut primary_id: Option<u32> = None;
    let mut item_type_ok = false;
    let mut has_alpha = false;
    let mut iloc_payload: Option<&[u8]> = None;
    let mut ipco_payload: Option<&[u8]> = None;
    let mut ipma_payload: Option<&[u8]> = None;

    for (kind, payload) in BoxIter::new(meta_children) {
        match &kind {
            b"pitm" => {
                if payload.len() < 6 {
                    return None;
                }
                primary_id = if payload[0] == 0 {
                    be_u16(payload, 4).map(u32::from)
                } else {
                    be_u32(payload, 4)
                };
            }
            b"iloc" => iloc_payload = Some(payload),
            b"iprp" => {
                for (pk, pp) in BoxIter::new(payload) {
                    if &pk == b"ipco" {
                        ipco_payload = Some(pp);
                    } else if &pk == b"ipma" {
                        ipma_payload = Some(pp);
                    }
                }
            }
            _ => {}
        }
    }

    let pid = primary_id?;
    for (kind, payload) in BoxIter::new(meta_children) {
        match &kind {
            b"iinf" => {
                if payload.len() < 6 {
                    return None;
                }
                let ver = payload[0];
                let off = if ver == 0 { 6 } else { 8 };
                if payload.len() < off {
                    return None;
                }
                for (ik, ip) in BoxIter::new(&payload[off..]) {
                    if &ik != b"infe" || ip.len() < 12 {
                        continue;
                    }
                    let iver = ip[0];
                    let (id, itype) = if iver == 2 {
                        (be_u16(ip, 4).map(u32::from)?, ip.get(8..12)?)
                    } else if iver == 3 && ip.len() >= 14 {
                        (be_u32(ip, 4)?, ip.get(10..14)?)
                    } else {
                        continue;
                    };
                    if id == pid {
                        item_type_ok = itype == b"av01";
                    }
                }
            }
            b"iref" => {
                if payload.len() < 4 {
                    continue;
                }
                let ver = payload[0];
                for (rk, rp) in BoxIter::new(&payload[4..]) {
                    if &rk != b"auxl" {
                        continue;
                    }
                    let mut o = 0;
                    let id_sz = if ver == 0 { 2 } else { 4 };
                    let _from = read_uint(rp, &mut o, id_sz)?;
                    let count = read_uint(rp, &mut o, 2)?;
                    for _ in 0..count {
                        let to = read_uint(rp, &mut o, id_sz)?;
                        if to == u64::from(pid) {
                            has_alpha = true;
                        }
                    }
                }
            }
            _ => {}
        }
    }

    if !item_type_ok || has_alpha {
        return None;
    }

    // Parse iloc extents for primary item.
    let iloc = iloc_payload?;
    if iloc.len() < 8 {
        return None;
    }
    let ver = iloc[0];
    let offset_size = usize::from(iloc[4] >> 4);
    let length_size = usize::from(iloc[4] & 0x0f);
    let base_offset_size = usize::from(iloc[5] >> 4);
    let index_size = if ver == 1 || ver == 2 { usize::from(iloc[5] & 0x0f) } else { 0 };
    let mut o = 6usize;
    let item_count = read_uint(iloc, &mut o, if ver < 2 { 2 } else { 4 })?;
    let mut obus = Vec::new();
    for _ in 0..item_count {
        let item_id = read_uint(iloc, &mut o, if ver < 2 { 2 } else { 4 })?;
        let construction = if ver == 1 || ver == 2 {
            read_uint(iloc, &mut o, 2)? & 0x0f
        } else {
            0
        };
        let data_ref = read_uint(iloc, &mut o, 2)?;
        let base_off = read_uint(iloc, &mut o, base_offset_size)?;
        let ext_count = read_uint(iloc, &mut o, 2)?;
        for _ in 0..ext_count {
            if index_size > 0 {
                let _ = read_uint(iloc, &mut o, index_size)?;
            }
            let ext_off = read_uint(iloc, &mut o, offset_size)?;
            let ext_len = read_uint(iloc, &mut o, length_size)?;
            if item_id == u64::from(pid) {
                if construction != 0 || data_ref != 0 {
                    return None;
                }
                let start = usize::try_from(base_off.checked_add(ext_off)?).ok()?;
                let len = usize::try_from(ext_len).ok()?;
                let slice = bytes.get(start..start.checked_add(len)?)?;
                obus.push(slice);
            }
        }
    }
    if obus.is_empty() {
        return None;
    }

    // Parse ipco / ipma to get nclx color and bail on transforms (irot/imir/clap) so ImageIO handles them.
    let mut nclx = None;
    if let (Some(ipco), Some(ipma)) = (ipco_payload, ipma_payload) {
        let mut props: Vec<( [u8; 4], &[u8] )> = Vec::new();
        for (pk, pp) in BoxIter::new(ipco) {
            props.push((pk, pp));
        }
        if ipma.len() >= 8 {
            let iver = ipma[0];
            let flags = ipma[3];
            let mut io = 4usize;
            if let Some(ecount) = read_uint(ipma, &mut io, 4) {
                for _ in 0..ecount {
                    let Some(id) = read_uint(ipma, &mut io, if iver < 1 { 2 } else { 4 }) else { break };
                    let Some(acount) = read_uint(ipma, &mut io, 1) else { break };
                    for _ in 0..acount {
                        let Some(val) = read_uint(ipma, &mut io, if (flags & 1) != 0 { 2 } else { 1 }) else { break };
                        let idx = if (flags & 1) != 0 { (val & 0x7fff) as usize } else { (val & 0x7f) as usize };
                        if id == u64::from(pid) && idx > 0 {
                            if let Some((pk, pp)) = props.get(idx - 1) {
                                if pk == b"irot" || pk == b"imir" || pk == b"clap" {
                                    return None;
                                }
                                if pk == b"colr" && pp.len() >= 11 && &pp[0..4] == b"nclx" {
                                    nclx = Some(Nclx {
                                        primaries: be_u16(pp, 4)?,
                                        transfer: be_u16(pp, 6)?,
                                        matrix: be_u16(pp, 8)?,
                                        full_range: (pp[10] & 0x80) != 0,
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    Some(PrimaryItem { obus, nclx })
}

#[cfg(feature = "av1")]
struct Rav1dGuard(Option<Dav1dContext>);
#[cfg(feature = "av1")]
impl Drop for Rav1dGuard {
    fn drop(&mut self) {
        if self.0.is_some() {
            // SAFETY: context came from dav1d_open and is closed once.
            unsafe { dav1d_close(NonNull::new(&mut self.0)) };
        }
    }
}

/// Decodes a single-frame AVIF image to tightly packed planar YUV (8/10/12-bit, 4:2:0/4:2:2/4:4:4).
/// Returns `None` for animated AVIF, grid/alpha/rotated items, or unsupported formats so callers can fall back to RGBA.
#[cfg(not(feature = "av1"))]
pub fn decode_avif_yuv(_bytes: &[u8]) -> Option<AvifYuvFrame> {
    None
}

#[cfg(feature = "av1")]
thread_local! {
    static AVIF_CTX: std::cell::RefCell<Option<Rav1dGuard>> = const { std::cell::RefCell::new(None) };
}

/// Decodes a single-frame AVIF image to tightly packed planar YUV (8/10/12-bit, 4:2:0/4:2:2/4:4:4).
/// Returns `None` for animated AVIF, grid/alpha/rotated items, or unsupported formats so callers can fall back to RGBA.
#[cfg(feature = "av1")]
pub fn decode_avif_yuv(bytes: &[u8]) -> Option<AvifYuvFrame> {
    let item = parse_primary_item(bytes)?;
    let total_len: usize = item.obus.iter().map(|s| s.len()).sum();

    AVIF_CTX.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            let mut settings = MaybeUninit::<Dav1dSettings>::uninit();
            let mut ctx: Option<Dav1dContext> = None;
            unsafe {
                dav1d_default_settings(NonNull::new(settings.as_mut_ptr())?);
                let mut settings = settings.assume_init();
                settings.n_threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(4) as i32);
                settings.max_frame_delay = 1;
                if dav1d_open(NonNull::new(&mut ctx), NonNull::new(&mut settings)).0 != 0 {
                    return None;
                }
            }
            *slot = Some(Rav1dGuard(ctx));
        } else if let Some(ctx) = slot.as_ref().and_then(|g| g.0) {
            // SAFETY: context is open and exclusively borrowed via thread-local RefCell.
            unsafe { dav1d_flush(ctx) };
        }
        let guard = slot.as_ref()?;

        let mut data = MaybeUninit::<Dav1dData>::zeroed();
        unsafe {
            let ptr = dav1d_data_create(NonNull::new(data.as_mut_ptr()), total_len);
            if ptr.is_null() {
                return None;
            }
            let mut off = 0usize;
            for s in item.obus {
                std::ptr::copy_nonoverlapping(s.as_ptr(), ptr.add(off), s.len());
                off += s.len();
            }
        }
        let mut data = unsafe { data.assume_init() };
        let r = unsafe { dav1d_send_data(guard.0, NonNull::new(&mut data)) }.0;
        if data.sz != 0 {
            unsafe { dav1d_data_unref(NonNull::new(&mut data)) };
        }
        if r < 0 {
            return None;
        }

        let mut pic = MaybeUninit::<Dav1dPicture>::zeroed();
        let r = unsafe { dav1d_get_picture(guard.0, NonNull::new(pic.as_mut_ptr())) }.0;
        if r < 0 {
            return None;
        }
        let mut pic = unsafe { pic.assume_init() };
        let result = extract_picture(&pic, item.nclx);
        unsafe { dav1d_picture_unref(NonNull::new(&mut pic)) };
        result
    })
}

#[cfg(feature = "av1")]
fn extract_picture(pic: &Dav1dPicture, nclx: Option<Nclx>) -> Option<AvifYuvFrame> {
    let w = usize::try_from(pic.p.w).ok()?;
    let h = usize::try_from(pic.p.h).ok()?;
    let bpc = u32::try_from(pic.p.bpc).ok()?;
    let (ss_x, ss_y, base_fmt) = match pic.p.layout {
        DAV1D_PIXEL_LAYOUT_I420 => (1usize, 1usize, 0usize),
        DAV1D_PIXEL_LAYOUT_I422 => (1usize, 0usize, 1usize),
        DAV1D_PIXEL_LAYOUT_I444 => (0usize, 0usize, 2usize),
        _ => return None,
    };
    let (format, bps) = match (base_fmt, bpc) {
        (0, 8) => ("I420", 1usize),
        (1, 8) => ("I422", 1usize),
        (2, 8) => ("I444", 1usize),
        (0, 10) => ("I420P10", 2usize),
        (1, 10) => ("I422P10", 2usize),
        (2, 10) => ("I444P10", 2usize),
        (0, 12) => ("I420P12", 2usize),
        (1, 12) => ("I422P12", 2usize),
        (2, 12) => ("I444P12", 2usize),
        _ => return None,
    };

    let cw = (w + ss_x) >> ss_x;
    let ch = (h + ss_y) >> ss_y;
    let ys = usize::try_from(pic.stride[0]).ok()?;
    let cs = usize::try_from(pic.stride[1]).ok()?;
    let y_ptr = pic.data[0]?.as_ptr() as *const u8;
    let u_ptr = pic.data[1]?.as_ptr() as *const u8;
    let v_ptr = pic.data[2]?.as_ptr() as *const u8;

    let mut out = Vec::with_capacity(w * h * bps + 2 * cw * ch * bps);
    let copy_plane = |out: &mut Vec<u8>, ptr: *const u8, stride: usize, row_bytes: usize, rows: usize| {
        for r in 0..rows {
            // SAFETY: dav1d guarantees `stride * rows` bytes in each plane.
            let row = unsafe { std::slice::from_raw_parts(ptr.add(r * stride), row_bytes) };
            out.extend_from_slice(row);
        }
    };
    copy_plane(&mut out, y_ptr, ys, w * bps, h);
    copy_plane(&mut out, u_ptr, cs, cw * bps, ch);
    copy_plane(&mut out, v_ptr, cs, cw * bps, ch);

    let seq = pic.seq_hdr.map(|s| unsafe { s.as_ref() });
    let (pri, trc, mtrx, full) = if let Some(c) = nclx {
        (c.primaries, c.transfer, c.matrix, Some(c.full_range))
    } else if let Some(s) = seq {
        (s.pri as u16, s.trc as u16, s.mtrx as u16, Some(s.color_range != 0))
    } else {
        (1, 13, 1, Some(false))
    };

    let color = AvifColorSpace {
        primaries: map_primaries(pri).or(Some("bt709")),
        transfer: map_transfer(trc).or(Some("iec61966-2-1")),
        matrix: map_matrix(mtrx).or(Some("bt709")),
        full_range: full,
    };

    Some(AvifYuvFrame {
        width: w as u32,
        height: h as u32,
        format,
        data: out,
        color,
    })
}

/// Decodes a single-frame lossy WebP (`VP8 `) image to tightly packed `I420` YUV via `libvpx`.
/// Returns `None` for lossless (`VP8L`), alpha (`ALPH`), animated (`ANIM`), or ICC-profiled WebP.
pub fn decode_webp_vp8_yuv(bytes: &[u8]) -> Option<AvifYuvFrame> {
    if bytes.len() < 20 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return None;
    }
    let mut pos = 12usize;
    let mut vp8: Option<&[u8]> = None;
    while pos + 8 <= bytes.len() {
        let fourcc = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().ok()?) as usize;
        let payload_start = pos + 8;
        let payload_end = payload_start.checked_add(size)?;
        if payload_end > bytes.len() {
            return None;
        }
        match fourcc {
            b"VP8L" | b"ALPH" | b"ANIM" | b"ANMF" | b"ICCP" => return None,
            b"VP8 " => {
                if vp8.is_some() {
                    return None;
                }
                vp8 = Some(&bytes[payload_start..payload_end]);
            }
            _ => {}
        }
        pos = payload_end + (size & 1);
    }
    let vp8 = vp8?;
    thread_local! {
        static WEBP_VP8_DEC: std::cell::RefCell<Option<super::packet::PacketDecoder>> =
            const { std::cell::RefCell::new(None) };
    }
    let frame = WEBP_VP8_DEC.with(|cell| -> Option<super::packet::PacketFrame> {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            let cfg = super::packet::PacketConfig::parse("vp8", None)?.with_limited_bt709()?.for_webcodecs(false);
            *slot = cfg.decoder();
        }
        let dec = slot.as_mut()?;
        let mut frames = match dec.decode(vp8, 0) {
            Ok(f) => f,
            Err(_) => {
                *slot = None;
                return None;
            }
        };
        if frames.is_empty() {
            frames = dec.flush().ok()?;
        }
        frames.into_iter().next()
    })?;
    let super::packet::PacketPixels::I420LimitedBt709(data) = frame.pixels else {
        return None;
    };
    Some(AvifYuvFrame {
        width: frame.width,
        height: frame.height,
        format: "I420",
        data,
        color: AvifColorSpace {
            primaries: Some("bt709"),
            transfer: Some("iec61966-2-1"),
            matrix: Some("smpte170m"),
            full_range: Some(false),
        },
    })
}
