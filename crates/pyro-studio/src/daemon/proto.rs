//! The binary tile message. Everything little-endian; the header and tile table are multiples of
//! four bytes and every payload is padded to four, so a client can build `Uint32Array` views
//! straight on the received `ArrayBuffer`.
//!
//! ```text
//! header (48 bytes)          u32 magic "PYST" | u16 version | u16 flags (bit0: whole frame)
//!                            u32 frame | u32 seq | u32 frame_w | u32 frame_h (device px)
//!                            u32 tile_count | u32 tag | u32 cause_us | u32 recv_to_sink_us
//!                            u32 encode_us | u32 reserved
//! per tile: header (24 bytes) u32 x | u32 y | u32 w | u32 h | u32 encoding | u32 payload_len
//!           then the payload, padded with zeros to a multiple of four bytes
//! ```
use super::encode;

pub const MAGIC: u32 = 0x5453_5950; // bytes 'P' 'Y' 'S' 'T'
pub const VERSION: u16 = 1;
pub const HEADER_LEN: usize = 48;
pub const TILE_HEADER_LEN: usize = 24;
pub const FLAG_FULL: u16 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    /// Straight (non-premultiplied) RGBA8, rows tightly packed: what `ImageData` wants.
    Raw = 0,
    /// Pixel RLE (literal / same-as-above / same-as-left runs), see `encode`.
    Rle = 1,
    /// PNG (RGBA8, fast, `Up` filter): a browser decodes it natively with `createImageBitmap`.
    Png = 2,
    /// Raw deflate (RFC 1951) of the raw tile: `DecompressionStream('deflate-raw')`.
    Deflate = 3,
}

impl Encoding {
    pub fn from_u32(v: u32) -> Option<Encoding> {
        Some(match v {
            0 => Encoding::Raw,
            1 => Encoding::Rle,
            2 => Encoding::Png,
            3 => Encoding::Deflate,
            _ => return None,
        })
    }
    pub fn from_name(s: &str) -> Option<Encoding> {
        Some(match s {
            "raw" => Encoding::Raw,
            "rle" => Encoding::Rle,
            "png" => Encoding::Png,
            "deflate" => Encoding::Deflate,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

impl Rect {
    pub fn is_empty(&self) -> bool {
        self.w == 0 || self.h == 0
    }
    pub fn union(self, o: Rect) -> Rect {
        if self.is_empty() {
            return o;
        }
        if o.is_empty() {
            return self;
        }
        let x0 = self.x.min(o.x);
        let y0 = self.y.min(o.y);
        let x1 = (self.x + self.w).max(o.x + o.w);
        let y1 = (self.y + self.h).max(o.y + o.h);
        Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 }
    }
    pub fn clamp(self, w: u32, h: u32) -> Rect {
        let x0 = self.x.min(w);
        let y0 = self.y.min(h);
        let x1 = (self.x + self.w).min(w);
        let y1 = (self.y + self.h).min(h);
        Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MsgHeader {
    pub flags: u16,
    pub frame: u32,
    pub seq: u32,
    pub width: u32,
    pub height: u32,
    pub tile_count: u32,
    pub tag: u32,
    pub cause_us: u32,
    pub recv_to_sink_us: u32,
    pub encode_us: u32,
}

fn put32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

pub fn write_header(out: &mut Vec<u8>, h: &MsgHeader) {
    put32(out, MAGIC);
    out.extend_from_slice(&VERSION.to_le_bytes());
    out.extend_from_slice(&h.flags.to_le_bytes());
    for v in [h.frame, h.seq, h.width, h.height, h.tile_count, h.tag, h.cause_us, h.recv_to_sink_us, h.encode_us, 0] {
        put32(out, v);
    }
}

/// Patches the header's fields that are only known after the tiles were written.
pub fn patch_header(msg: &mut [u8], base: usize, tile_count: u32, encode_us: u32) {
    msg[base + 24..base + 28].copy_from_slice(&tile_count.to_le_bytes());
    msg[base + 40..base + 44].copy_from_slice(&encode_us.to_le_bytes());
}

/// Appends one tile (header and padded payload) of `rect` read out of `frame` (`fw` px wide
/// RGBA8). Raw tiles are copied row by row straight into `out`; the others go through a tight copy.
pub fn append_tile(out: &mut Vec<u8>, enc: Encoding, frame: &[u8], fw: u32, rect: Rect) {
    for v in [rect.x, rect.y, rect.w, rect.h, enc as u32] {
        put32(out, v);
    }
    let len_at = out.len();
    put32(out, 0);
    let start = out.len();
    let stride = fw as usize * 4;
    let row = rect.w as usize * 4;
    let src_row = |y: u32| {
        let o = (rect.y + y) as usize * stride + rect.x as usize * 4;
        &frame[o..o + row]
    };
    match enc {
        Encoding::Raw => {
            out.reserve(row * rect.h as usize);
            for y in 0..rect.h {
                out.extend_from_slice(src_row(y));
            }
        }
        _ => {
            let mut tight = Vec::with_capacity(row * rect.h as usize);
            for y in 0..rect.h {
                tight.extend_from_slice(src_row(y));
            }
            match enc {
                Encoding::Rle => encode::rle_encode(&tight, rect.w, rect.h, out),
                Encoding::Deflate => encode::deflate_encode(&tight, out),
                Encoding::Png => encode::png_encode(&tight, rect.w, rect.h, out),
                Encoding::Raw => unreachable!(),
            }
        }
    }
    let len = (out.len() - start) as u32;
    out[len_at..len_at + 4].copy_from_slice(&len.to_le_bytes());
    // Pad relative to the payload, not to `out`: the buffer may start with WS_ROOM bytes of room.
    while (out.len() - start) % 4 != 0 {
        out.push(0);
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ProtoError {
    Short,
    Magic,
    Version(u16),
    Encoding(u32),
}

#[derive(Debug, PartialEq, Eq)]
pub struct TileRef<'a> {
    pub rect: Rect,
    pub enc: Encoding,
    pub payload: &'a [u8],
}

pub fn parse(msg: &[u8]) -> Result<(MsgHeader, Vec<TileRef<'_>>), ProtoError> {
    if msg.len() < HEADER_LEN {
        return Err(ProtoError::Short);
    }
    let u32_at = |o: usize| u32::from_le_bytes(msg[o..o + 4].try_into().unwrap());
    if u32_at(0) != MAGIC {
        return Err(ProtoError::Magic);
    }
    let version = u16::from_le_bytes([msg[4], msg[5]]);
    if version != VERSION {
        return Err(ProtoError::Version(version));
    }
    let h = MsgHeader {
        flags: u16::from_le_bytes([msg[6], msg[7]]),
        frame: u32_at(8),
        seq: u32_at(12),
        width: u32_at(16),
        height: u32_at(20),
        tile_count: u32_at(24),
        tag: u32_at(28),
        cause_us: u32_at(32),
        recv_to_sink_us: u32_at(36),
        encode_us: u32_at(40),
    };
    let mut tiles = Vec::new();
    let mut o = HEADER_LEN;
    // The tile table is interleaved with the payloads: header, payload, header, payload.
    for _ in 0..h.tile_count {
        if msg.len() < o + TILE_HEADER_LEN {
            return Err(ProtoError::Short);
        }
        let rect = Rect { x: u32_at(o), y: u32_at(o + 4), w: u32_at(o + 8), h: u32_at(o + 12) };
        let enc = Encoding::from_u32(u32_at(o + 16)).ok_or(ProtoError::Encoding(u32_at(o + 16)))?;
        let len = u32_at(o + 20) as usize;
        o += TILE_HEADER_LEN;
        if msg.len() < o + len {
            return Err(ProtoError::Short);
        }
        tiles.push(TileRef { rect, enc, payload: &msg[o..o + len] });
        o += (len + 3) & !3;
    }
    Ok((h, tiles))
}

/// Bytes reserved in front of a message for the WebSocket frame header.
pub const WS_ROOM: usize = 10;

/// Writes the (unmasked, FIN) server frame header for a payload that starts at `WS_ROOM` in
/// `buf`; returns the index the wire bytes start at.
pub fn ws_finish(buf: &mut [u8], opcode: u8) -> usize {
    let len = buf.len() - WS_ROOM;
    let mut h = [0u8; WS_ROOM];
    h[0] = 0x80 | opcode;
    let hl = if len < 126 {
        h[1] = len as u8;
        2
    } else if len <= 0xffff {
        h[1] = 126;
        h[2..4].copy_from_slice(&(len as u16).to_be_bytes());
        4
    } else {
        h[1] = 127;
        h[2..10].copy_from_slice(&(len as u64).to_be_bytes());
        10
    };
    let start = WS_ROOM - hl;
    buf[start..WS_ROOM].copy_from_slice(&h[..hl]);
    start
}

/// A complete text frame.
pub fn ws_text(text: &str) -> Vec<u8> {
    let mut v = vec![0u8; WS_ROOM];
    v.extend_from_slice(text.as_bytes());
    let s = ws_finish(&mut v, 0x1);
    v.drain(..s);
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::encode;

    fn frame(w: u32, h: u32) -> Vec<u8> {
        (0..w * h).flat_map(|i| if (i % w) < 20 { [10, 20, 30, 255] } else { [(i % 251) as u8, 7, (i / w) as u8, 255] }).collect()
    }

    #[test]
    fn tile_round_trips_in_every_encoding() {
        let (fw, fh) = (64, 48);
        let f = frame(fw, fh);
        let rect = Rect { x: 5, y: 7, w: 33, h: 21 };
        for enc in [Encoding::Raw, Encoding::Rle, Encoding::Png, Encoding::Deflate] {
            let mut msg = vec![0u8; 0];
            write_header(&mut msg, &MsgHeader { flags: FLAG_FULL, frame: 3, seq: 9, width: fw, height: fh, tile_count: 2, tag: 77, cause_us: 5, recv_to_sink_us: 6, encode_us: 0 });
            append_tile(&mut msg, enc, &f, fw, rect);
            append_tile(&mut msg, enc, &f, fw, Rect { x: 0, y: 0, w: 1, h: 1 });
            assert_eq!(msg.len() % 4, 0);
            let (h, tiles) = parse(&msg).unwrap();
            assert_eq!((h.frame, h.seq, h.tag, h.width, h.flags), (3, 9, 77, fw, FLAG_FULL));
            assert_eq!(tiles.len(), 2);
            assert_eq!(tiles[0].rect, rect);
            let mut want = Vec::new();
            for y in 0..rect.h {
                let o = ((rect.y + y) * fw + rect.x) as usize * 4;
                want.extend_from_slice(&f[o..o + rect.w as usize * 4]);
            }
            let got = match enc {
                Encoding::Raw => tiles[0].payload.to_vec(),
                Encoding::Rle => encode::rle_decode(tiles[0].payload, rect.w, rect.h).unwrap(),
                Encoding::Deflate => encode::deflate_decode(tiles[0].payload).unwrap(),
                Encoding::Png => encode::png_decode(tiles[0].payload).unwrap().2,
            };
            assert_eq!(got, want, "{enc:?}");
        }
    }

    #[test]
    fn parse_rejects_bad_messages() {
        assert_eq!(parse(&[0; 10]), Err(ProtoError::Short));
        let mut m = Vec::new();
        write_header(&mut m, &MsgHeader::default());
        m[0] = 0;
        assert_eq!(parse(&m), Err(ProtoError::Magic));
        m[0] = b'P';
        m[4] = 9;
        assert_eq!(parse(&m), Err(ProtoError::Version(9)));
        m[4] = 1;
        m[24] = 1; // one tile announced, none present
        assert_eq!(parse(&m), Err(ProtoError::Short));
    }

    #[test]
    fn rect_union_and_clamp() {
        let a = Rect { x: 10, y: 10, w: 5, h: 5 };
        let b = Rect { x: 20, y: 0, w: 5, h: 5 };
        assert_eq!(a.union(b), Rect { x: 10, y: 0, w: 15, h: 15 });
        assert_eq!(Rect::default().union(a), a);
        assert_eq!(a.clamp(12, 12), Rect { x: 10, y: 10, w: 2, h: 2 });
    }

    #[test]
    fn websocket_frame_headers() {
        let t = ws_text("hi");
        assert_eq!(t, [0x81, 2, b'h', b'i']);
        let mut big = vec![0u8; WS_ROOM + 70000];
        let s = ws_finish(&mut big, 0x2);
        assert_eq!(big[s], 0x82);
        assert_eq!(big[s + 1], 127);
        assert_eq!(u64::from_be_bytes(big[s + 2..s + 10].try_into().unwrap()), 70000);
    }
}
