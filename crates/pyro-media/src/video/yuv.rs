//! Y'CbCr planes to straight RGBA, as a browser's compositor converts a
//! decoded frame: the stream's matrix (BT.601, BT.709 or BT.2020) and range,
//! chroma upsampled by nearest sample.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Matrix {
    Identity,
    Bt601,
    Bt709,
    Bt2020,
}

impl Matrix {
    /// (Kr, Kb).
    fn coefficients(self) -> (f32, f32) {
        match self {
            Matrix::Identity => (0.0, 0.0),
            Matrix::Bt601 => (0.299, 0.114),
            Matrix::Bt709 => (0.2126, 0.0722),
            Matrix::Bt2020 => (0.2627, 0.0593),
        }
    }
    /// Chrome's choice for a stream that does not say: BT.709 for HD, else BT.601.
    pub fn untagged(height: u32) -> Matrix {
        if height >= 720 { Matrix::Bt709 } else { Matrix::Bt601 }
    }
}

/// One plane: its samples (8-bit, or little-endian 16-bit when `wide`) and
/// its row stride in bytes.
pub struct Plane<'a> {
    pub data: &'a [u8],
    pub stride: usize,
}

pub struct Picture<'a> {
    pub width: usize,
    pub height: usize,
    pub y: Plane<'a>,
    /// Absent for monochrome.
    pub uv: Option<(Plane<'a>, Plane<'a>)>,
    /// Chroma subsampling shifts (1, 1 for 4:2:0).
    pub ss: (u32, u32),
    /// Bits per sample (8, 10 or 12); above 8 samples are 16-bit.
    pub depth: u32,
    pub full_range: bool,
    pub matrix: Matrix,
}

#[derive(Clone, Copy)]
pub enum OutputTransfer {
    Preserve,
    Bt709ToSrgb,
    Bt601ToSrgb,
}

static BT601_TO_LINEAR: std::sync::LazyLock<[f32; 4096]> = std::sync::LazyLock::new(|| {
    std::array::from_fn(|i| (i as f64 / 4095.).powf(2.2) as f32)
});

static LINEAR_TO_SRGB: std::sync::LazyLock<[u8; 8192]> = std::sync::LazyLock::new(|| {
    std::array::from_fn(|i| {
        let l = i as f64 / 8191.0;
        let s = if l <= 0.0031308 { 12.92 * l } else { 1.055 * l.powf(1.0 / 2.4) - 0.055 };
        (s * 255.0).round().clamp(0.0, 255.0) as u8
    })
});

// Map nonlinear BT.709 R'G'B' through linear light to the sRGB transfer
// curve. Keep 12-bit precision through the YUV matrix and quantize once
// at the output; the per-frame conversion uses only lookups.
static BT709_TO_SRGB: std::sync::LazyLock<[u8; 4096]> = std::sync::LazyLock::new(|| {
    std::array::from_fn(|i| {
        let signal = i as f64 / 4095.;
        let linear = if signal < 0.081 { signal / 4.5 } else { ((signal + 0.099) / 1.099).powf(1. / 0.45) };
        let srgb = if linear <= 0.0031308 { 12.92 * linear } else { 1.055 * linear.powf(1. / 2.4) - 0.055 };
        (srgb * 255.).round().clamp(0., 255.) as u8
    })
});

#[inline(always)]
fn linear_to_srgb_lut(l: f32) -> u8 {
    let idx = (l.clamp(0.0, 1.0) * 8191.0 + 0.5) as usize;
    LINEAR_TO_SRGB[idx.min(8191)]
}

fn planes_fit_8bit(p: &Picture<'_>) -> bool {
    if p.depth != 8 || p.width == 0 || p.height == 0 {
        return false;
    }
    let y_need = (p.height - 1) * p.y.stride + p.width;
    if p.y.data.len() < y_need {
        return false;
    }
    if let Some((u, v)) = &p.uv {
        let cw = ((p.width - 1) >> p.ss.0) + 1;
        let ch = ((p.height - 1) >> p.ss.1) + 1;
        let u_need = (ch - 1) * u.stride + cw;
        let v_need = (ch - 1) * v.stride + cw;
        if u.data.len() < u_need || v.data.len() < v_need {
            return false;
        }
    }
    true
}

/// Fixed-point 8-bit 4:2:0 / 4:4:4 fast path for `Preserve` and `Bt709ToSrgb`.
#[allow(clippy::too_many_arguments)]
fn to_rgba_8bit_fast(p: &Picture<'_>, transfer: OutputTransfer) -> Vec<u8> {
    let (kr, kb) = p.matrix.coefficients();
    let kg = 1.0 - kr - kb;
    let (y_off, y_scale, c_scale): (i32, f32, f32) = if p.full_range {
        (0, 1.0, 1.0)
    } else {
        (16, 255.0 / 219.0, 255.0 / 224.0)
    };
    let out_len = p.width * p.height * 4;
    let mut out = vec![0u8; out_len];

    let cr_r = 2.0 * (1.0 - kr) * c_scale;
    let cb_b = 2.0 * (1.0 - kb) * c_scale;
    let cr_g = 2.0 * kr * (1.0 - kr) * c_scale / kg;
    let cb_g = 2.0 * kb * (1.0 - kb) * c_scale / kg;

    match transfer {
        OutputTransfer::Preserve => {
            let y_off_f = y_off as f32;
            let kr_2 = 2.0 * (1.0 - kr) * c_scale;
            let kb_2 = 2.0 * (1.0 - kb) * c_scale;
            let encode_f = |v: f32| v.round().clamp(0.0, 255.0) as u8;

            match (&p.uv, p.ss) {
                (Some((u, v)), (1, 1)) => {
                    let w = p.width;
                    let pairs = w / 2;
                    let odd_x = w & 1 != 0;
                    let mut row = 0;
                    while row + 1 < p.height {
                        let y0 = &p.y.data[row * p.y.stride..row * p.y.stride + w];
                        let y1 = &p.y.data[(row + 1) * p.y.stride..(row + 1) * p.y.stride + w];
                        let crow = row >> 1;
                        let cw = (w + 1) >> 1;
                        let u_row = &u.data[crow * u.stride..crow * u.stride + cw];
                        let v_row = &v.data[crow * v.stride..crow * v.stride + cw];
                        let (line0, line1) = out[row * w * 4..(row + 2) * w * 4].split_at_mut(w * 4);

                        for cx in 0..pairs {
                            let cb = f32::from(u_row[cx]) - 128.0;
                            let cr = f32::from(v_row[cx]) - 128.0;
                            let r_uv = kr_2 * cr;
                            let b_uv = kb_2 * cb;

                            let x = cx * 2;
                            let l00 = (f32::from(y0[x]) - y_off_f) * y_scale;
                            let l01 = (f32::from(y0[x + 1]) - y_off_f) * y_scale;
                            let l10 = (f32::from(y1[x]) - y_off_f) * y_scale;
                            let l11 = (f32::from(y1[x + 1]) - y_off_f) * y_scale;

                            let r00 = l00 + r_uv;
                            let b00 = l00 + b_uv;
                            let g00 = (l00 - kr * r00 - kb * b00) / kg;
                            let r01 = l01 + r_uv;
                            let b01 = l01 + b_uv;
                            let g01 = (l01 - kr * r01 - kb * b01) / kg;

                            let o0 = &mut line0[x * 4..x * 4 + 8];
                            o0[0] = encode_f(r00);
                            o0[1] = encode_f(g00);
                            o0[2] = encode_f(b00);
                            o0[3] = 255;
                            o0[4] = encode_f(r01);
                            o0[5] = encode_f(g01);
                            o0[6] = encode_f(b01);
                            o0[7] = 255;

                            let r10 = l10 + r_uv;
                            let b10 = l10 + b_uv;
                            let g10 = (l10 - kr * r10 - kb * b10) / kg;
                            let r11 = l11 + r_uv;
                            let b11 = l11 + b_uv;
                            let g11 = (l11 - kr * r11 - kb * b11) / kg;

                            let o1 = &mut line1[x * 4..x * 4 + 8];
                            o1[0] = encode_f(r10);
                            o1[1] = encode_f(g10);
                            o1[2] = encode_f(b10);
                            o1[3] = 255;
                            o1[4] = encode_f(r11);
                            o1[5] = encode_f(g11);
                            o1[6] = encode_f(b11);
                            o1[7] = 255;
                        }
                        if odd_x {
                            let x = w - 1;
                            let cx = x >> 1;
                            let cb = f32::from(u_row[cx]) - 128.0;
                            let cr = f32::from(v_row[cx]) - 128.0;
                            let r_uv = kr_2 * cr;
                            let b_uv = kb_2 * cb;
                            let l0 = (f32::from(y0[x]) - y_off_f) * y_scale;
                            let l1 = (f32::from(y1[x]) - y_off_f) * y_scale;
                            let r0 = l0 + r_uv;
                            let b0 = l0 + b_uv;
                            let g0 = (l0 - kr * r0 - kb * b0) / kg;
                            let o0 = &mut line0[x * 4..x * 4 + 4];
                            o0[0] = encode_f(r0);
                            o0[1] = encode_f(g0);
                            o0[2] = encode_f(b0);
                            o0[3] = 255;
                            let r1 = l1 + r_uv;
                            let b1 = l1 + b_uv;
                            let g1 = (l1 - kr * r1 - kb * b1) / kg;
                            let o1 = &mut line1[x * 4..x * 4 + 4];
                            o1[0] = encode_f(r1);
                            o1[1] = encode_f(g1);
                            o1[2] = encode_f(b1);
                            o1[3] = 255;
                        }
                        row += 2;
                    }
                    if row < p.height {
                        let y0 = &p.y.data[row * p.y.stride..row * p.y.stride + w];
                        let crow = row >> 1;
                        let cw = (w + 1) >> 1;
                        let u_row = &u.data[crow * u.stride..crow * u.stride + cw];
                        let v_row = &v.data[crow * v.stride..crow * v.stride + cw];
                        let line0 = &mut out[row * w * 4..(row + 1) * w * 4];
                        for (x, px) in line0.chunks_exact_mut(4).enumerate() {
                            let cx = x >> 1;
                            let cb = f32::from(u_row[cx]) - 128.0;
                            let cr = f32::from(v_row[cx]) - 128.0;
                            let luma = (f32::from(y0[x]) - y_off_f) * y_scale;
                            let r = luma + kr_2 * cr;
                            let b = luma + kb_2 * cb;
                            let g = (luma - kr * r - kb * b) / kg;
                            px[0] = encode_f(r);
                            px[1] = encode_f(g);
                            px[2] = encode_f(b);
                            px[3] = 255;
                        }
                    }
                }
                (Some((u, v)), (ssx, ssy)) => {
                    let w = p.width;
                    for row in 0..p.height {
                        let y_row = &p.y.data[row * p.y.stride..row * p.y.stride + w];
                        let crow = row >> ssy;
                        let cw = ((w - 1) >> ssx) + 1;
                        let u_row = &u.data[crow * u.stride..crow * u.stride + cw];
                        let v_row = &v.data[crow * v.stride..crow * v.stride + cw];
                        let line = &mut out[row * w * 4..(row + 1) * w * 4];
                        for (col, px) in line.chunks_exact_mut(4).enumerate() {
                            let cx = col >> ssx;
                            let cb = f32::from(u_row[cx]) - 128.0;
                            let cr = f32::from(v_row[cx]) - 128.0;
                            let luma = (f32::from(y_row[col]) - y_off_f) * y_scale;
                            let r = luma + kr_2 * cr;
                            let b = luma + kb_2 * cb;
                            let g = (luma - kr * r - kb * b) / kg;
                            px[0] = encode_f(r);
                            px[1] = encode_f(g);
                            px[2] = encode_f(b);
                            px[3] = 255;
                        }
                    }
                }
                (None, _) => {
                    let w = p.width;
                    for row in 0..p.height {
                        let y_row = &p.y.data[row * p.y.stride..row * p.y.stride + w];
                        let line = &mut out[row * w * 4..(row + 1) * w * 4];
                        for (col, px) in line.chunks_exact_mut(4).enumerate() {
                            let v = encode_f((f32::from(y_row[col]) - y_off_f) * y_scale);
                            px[0] = v;
                            px[1] = v;
                            px[2] = v;
                            px[3] = 255;
                        }
                    }
                }
            }
        }
        OutputTransfer::Bt709ToSrgb => {
            const SHIFT: i32 = 10;
            const ROUND: i32 = 1 << (SHIFT - 1);
            const SCALE: f32 = (4095.0 / 255.0) * ((1 << SHIFT) as f32);
            let cy = (y_scale * SCALE).round() as i32;
            let crv = (cr_r * SCALE).round() as i32;
            let cbu = (cb_b * SCALE).round() as i32;
            let cgv = (cr_g * SCALE).round() as i32;
            let cgu = (cb_g * SCALE).round() as i32;
            let lut = &*BT709_TO_SRGB;

            match (&p.uv, p.ss) {
                (Some((u, v)), (1, 1)) => {
                    let w = p.width;
                    let pairs = w / 2;
                    let odd_x = w & 1 != 0;
                    let mut row = 0;
                    while row + 1 < p.height {
                        let y0 = &p.y.data[row * p.y.stride..row * p.y.stride + w];
                        let y1 = &p.y.data[(row + 1) * p.y.stride..(row + 1) * p.y.stride + w];
                        let crow = row >> 1;
                        let cw = (w + 1) >> 1;
                        let u_row = &u.data[crow * u.stride..crow * u.stride + cw];
                        let v_row = &v.data[crow * v.stride..crow * v.stride + cw];
                        let (line0, line1) = out[row * w * 4..(row + 2) * w * 4].split_at_mut(w * 4);

                        for cx in 0..pairs {
                            let cb = i32::from(u_row[cx]) - 128;
                            let cr = i32::from(v_row[cx]) - 128;
                            let r_uv = crv * cr + ROUND;
                            let g_uv = -cgu * cb - cgv * cr + ROUND;
                            let b_uv = cbu * cb + ROUND;

                            let x = cx * 2;
                            let l00 = (i32::from(y0[x]) - y_off) * cy;
                            let l01 = (i32::from(y0[x + 1]) - y_off) * cy;
                            let l10 = (i32::from(y1[x]) - y_off) * cy;
                            let l11 = (i32::from(y1[x + 1]) - y_off) * cy;

                            let o0 = &mut line0[x * 4..x * 4 + 8];
                            o0[0] = lut[((l00 + r_uv) >> SHIFT).clamp(0, 4095) as usize];
                            o0[1] = lut[((l00 + g_uv) >> SHIFT).clamp(0, 4095) as usize];
                            o0[2] = lut[((l00 + b_uv) >> SHIFT).clamp(0, 4095) as usize];
                            o0[3] = 255;
                            o0[4] = lut[((l01 + r_uv) >> SHIFT).clamp(0, 4095) as usize];
                            o0[5] = lut[((l01 + g_uv) >> SHIFT).clamp(0, 4095) as usize];
                            o0[6] = lut[((l01 + b_uv) >> SHIFT).clamp(0, 4095) as usize];
                            o0[7] = 255;

                            let o1 = &mut line1[x * 4..x * 4 + 8];
                            o1[0] = lut[((l10 + r_uv) >> SHIFT).clamp(0, 4095) as usize];
                            o1[1] = lut[((l10 + g_uv) >> SHIFT).clamp(0, 4095) as usize];
                            o1[2] = lut[((l10 + b_uv) >> SHIFT).clamp(0, 4095) as usize];
                            o1[3] = 255;
                            o1[4] = lut[((l11 + r_uv) >> SHIFT).clamp(0, 4095) as usize];
                            o1[5] = lut[((l11 + g_uv) >> SHIFT).clamp(0, 4095) as usize];
                            o1[6] = lut[((l11 + b_uv) >> SHIFT).clamp(0, 4095) as usize];
                            o1[7] = 255;
                        }
                        if odd_x {
                            let x = w - 1;
                            let cx = x >> 1;
                            let cb = i32::from(u_row[cx]) - 128;
                            let cr = i32::from(v_row[cx]) - 128;
                            let r_uv = crv * cr + ROUND;
                            let g_uv = -cgu * cb - cgv * cr + ROUND;
                            let b_uv = cbu * cb + ROUND;
                            let l0 = (i32::from(y0[x]) - y_off) * cy;
                            let l1 = (i32::from(y1[x]) - y_off) * cy;
                            let o0 = &mut line0[x * 4..x * 4 + 4];
                            o0[0] = lut[((l0 + r_uv) >> SHIFT).clamp(0, 4095) as usize];
                            o0[1] = lut[((l0 + g_uv) >> SHIFT).clamp(0, 4095) as usize];
                            o0[2] = lut[((l0 + b_uv) >> SHIFT).clamp(0, 4095) as usize];
                            o0[3] = 255;
                            let o1 = &mut line1[x * 4..x * 4 + 4];
                            o1[0] = lut[((l1 + r_uv) >> SHIFT).clamp(0, 4095) as usize];
                            o1[1] = lut[((l1 + g_uv) >> SHIFT).clamp(0, 4095) as usize];
                            o1[2] = lut[((l1 + b_uv) >> SHIFT).clamp(0, 4095) as usize];
                            o1[3] = 255;
                        }
                        row += 2;
                    }
                    if row < p.height {
                        let y0 = &p.y.data[row * p.y.stride..row * p.y.stride + w];
                        let crow = row >> 1;
                        let cw = (w + 1) >> 1;
                        let u_row = &u.data[crow * u.stride..crow * u.stride + cw];
                        let v_row = &v.data[crow * v.stride..crow * v.stride + cw];
                        let line0 = &mut out[row * w * 4..(row + 1) * w * 4];
                        for (x, px) in line0.chunks_exact_mut(4).enumerate() {
                            let cx = x >> 1;
                            let cb = i32::from(u_row[cx]) - 128;
                            let cr = i32::from(v_row[cx]) - 128;
                            let luma = (i32::from(y0[x]) - y_off) * cy + ROUND;
                            px[0] = lut[((luma + crv * cr) >> SHIFT).clamp(0, 4095) as usize];
                            px[1] = lut[((luma - cgu * cb - cgv * cr) >> SHIFT).clamp(0, 4095) as usize];
                            px[2] = lut[((luma + cbu * cb) >> SHIFT).clamp(0, 4095) as usize];
                            px[3] = 255;
                        }
                    }
                }
                (Some((u, v)), (ssx, ssy)) => {
                    let w = p.width;
                    for row in 0..p.height {
                        let y_row = &p.y.data[row * p.y.stride..row * p.y.stride + w];
                        let crow = row >> ssy;
                        let cw = ((w - 1) >> ssx) + 1;
                        let u_row = &u.data[crow * u.stride..crow * u.stride + cw];
                        let v_row = &v.data[crow * v.stride..crow * v.stride + cw];
                        let line = &mut out[row * w * 4..(row + 1) * w * 4];
                        for (col, px) in line.chunks_exact_mut(4).enumerate() {
                            let cx = col >> ssx;
                            let cb = i32::from(u_row[cx]) - 128;
                            let cr = i32::from(v_row[cx]) - 128;
                            let luma = (i32::from(y_row[col]) - y_off) * cy + ROUND;
                            px[0] = lut[((luma + crv * cr) >> SHIFT).clamp(0, 4095) as usize];
                            px[1] = lut[((luma - cgu * cb - cgv * cr) >> SHIFT).clamp(0, 4095) as usize];
                            px[2] = lut[((luma + cbu * cb) >> SHIFT).clamp(0, 4095) as usize];
                            px[3] = 255;
                        }
                    }
                }
                (None, _) => {
                    let w = p.width;
                    for row in 0..p.height {
                        let y_row = &p.y.data[row * p.y.stride..row * p.y.stride + w];
                        let line = &mut out[row * w * 4..(row + 1) * w * 4];
                        for (col, px) in line.chunks_exact_mut(4).enumerate() {
                            let v = lut[(((i32::from(y_row[col]) - y_off) * cy + ROUND) >> SHIFT).clamp(0, 4095) as usize];
                            px[0] = v;
                            px[1] = v;
                            px[2] = v;
                            px[3] = 255;
                        }
                    }
                }
            }
        }
        OutputTransfer::Bt601ToSrgb => {
            const SHIFT: i32 = 10;
            const ROUND: i32 = 1 << (SHIFT - 1);
            const SCALE: f32 = (4095.0 / 255.0) * ((1 << SHIFT) as f32);
            let cy = (y_scale * SCALE).round() as i32;
            let crv = (cr_r * SCALE).round() as i32;
            let cbu = (cb_b * SCALE).round() as i32;
            let cgv = (cr_g * SCALE).round() as i32;
            let cgu = (cb_g * SCALE).round() as i32;
            let to_lin = &*BT601_TO_LINEAR;
            let srgb_lut = &*LINEAR_TO_SRGB;

            let w = p.width;
            let write_bt601_px = |px: &mut [u8], luma: i32, r_uv: i32, g_uv: i32, b_uv: i32| {
                let rl = to_lin[((luma + r_uv) >> SHIFT).clamp(0, 4095) as usize];
                let gl = to_lin[((luma + g_uv) >> SHIFT).clamp(0, 4095) as usize];
                let bl = to_lin[((luma + b_uv) >> SHIFT).clamp(0, 4095) as usize];
                let sr = 0.9395420 * rl + 0.0501813 * gl + 0.0102767 * bl;
                let sg = 0.0177722 * rl + 0.9657928 * gl + 0.0164349 * bl;
                let sb = -0.0016216 * rl - 0.0043698 * gl + 1.0059914 * bl;
                px[0] = srgb_lut[((sr.clamp(0.0, 1.0) * 8191.0 + 0.5) as usize).min(8191)];
                px[1] = srgb_lut[((sg.clamp(0.0, 1.0) * 8191.0 + 0.5) as usize).min(8191)];
                px[2] = srgb_lut[((sb.clamp(0.0, 1.0) * 8191.0 + 0.5) as usize).min(8191)];
                px[3] = 255;
            };
            match (&p.uv, p.ss) {
                (Some((u, v)), (1, 1)) => {
                    let pairs = w / 2;
                    let odd_x = w & 1 != 0;
                    let mut row = 0;
                    while row + 1 < p.height {
                        let y0 = &p.y.data[row * p.y.stride..row * p.y.stride + w];
                        let y1 = &p.y.data[(row + 1) * p.y.stride..(row + 1) * p.y.stride + w];
                        let crow = row >> 1;
                        let cw = (w + 1) >> 1;
                        let u_row = &u.data[crow * u.stride..crow * u.stride + cw];
                        let v_row = &v.data[crow * v.stride..crow * v.stride + cw];
                        let (line0, line1) = out[row * w * 4..(row + 2) * w * 4].split_at_mut(w * 4);
                        for cx in 0..pairs {
                            let cb = i32::from(u_row[cx]) - 128;
                            let cr = i32::from(v_row[cx]) - 128;
                            let r_uv = crv * cr + ROUND;
                            let g_uv = -cgu * cb - cgv * cr + ROUND;
                            let b_uv = cbu * cb + ROUND;
                            let x = cx * 2;
                            let l00 = (i32::from(y0[x]) - y_off) * cy;
                            let l01 = (i32::from(y0[x + 1]) - y_off) * cy;
                            let l10 = (i32::from(y1[x]) - y_off) * cy;
                            let l11 = (i32::from(y1[x + 1]) - y_off) * cy;
                            write_bt601_px(&mut line0[x * 4..x * 4 + 4], l00, r_uv, g_uv, b_uv);
                            write_bt601_px(&mut line0[x * 4 + 4..x * 4 + 8], l01, r_uv, g_uv, b_uv);
                            write_bt601_px(&mut line1[x * 4..x * 4 + 4], l10, r_uv, g_uv, b_uv);
                            write_bt601_px(&mut line1[x * 4 + 4..x * 4 + 8], l11, r_uv, g_uv, b_uv);
                        }
                        if odd_x {
                            let x = w - 1;
                            let cx = x >> 1;
                            let cb = i32::from(u_row[cx]) - 128;
                            let cr = i32::from(v_row[cx]) - 128;
                            let r_uv = crv * cr + ROUND;
                            let g_uv = -cgu * cb - cgv * cr + ROUND;
                            let b_uv = cbu * cb + ROUND;
                            let l0 = (i32::from(y0[x]) - y_off) * cy;
                            let l1 = (i32::from(y1[x]) - y_off) * cy;
                            write_bt601_px(&mut line0[x * 4..x * 4 + 4], l0, r_uv, g_uv, b_uv);
                            write_bt601_px(&mut line1[x * 4..x * 4 + 4], l1, r_uv, g_uv, b_uv);
                        }
                        row += 2;
                    }
                    if row < p.height {
                        let y0 = &p.y.data[row * p.y.stride..row * p.y.stride + w];
                        let crow = row >> 1;
                        let cw = (w + 1) >> 1;
                        let u_row = &u.data[crow * u.stride..crow * u.stride + cw];
                        let v_row = &v.data[crow * v.stride..crow * v.stride + cw];
                        let line0 = &mut out[row * w * 4..(row + 1) * w * 4];
                        for (col, px) in line0.chunks_exact_mut(4).enumerate() {
                            let cx = col >> 1;
                            let cb = i32::from(u_row[cx]) - 128;
                            let cr = i32::from(v_row[cx]) - 128;
                            let luma = (i32::from(y0[col]) - y_off) * cy + ROUND;
                            write_bt601_px(px, luma, crv * cr, -cgu * cb - cgv * cr, cbu * cb);
                        }
                    }
                }
                (Some((u, v)), (ssx, ssy)) => {
                    for row in 0..p.height {
                        let y_row = &p.y.data[row * p.y.stride..row * p.y.stride + w];
                        let crow = row >> ssy;
                        let cw = ((w - 1) >> ssx) + 1;
                        let u_row = &u.data[crow * u.stride..crow * u.stride + cw];
                        let v_row = &v.data[crow * v.stride..crow * v.stride + cw];
                        let line = &mut out[row * w * 4..(row + 1) * w * 4];
                        for (col, px) in line.chunks_exact_mut(4).enumerate() {
                            let cx = col >> ssx;
                            let cb = i32::from(u_row[cx]) - 128;
                            let cr = i32::from(v_row[cx]) - 128;
                            let luma = (i32::from(y_row[col]) - y_off) * cy + ROUND;
                            write_bt601_px(px, luma, crv * cr, -cgu * cb - cgv * cr, cbu * cb);
                        }
                    }
                }
                (None, _) => {
                    for row in 0..p.height {
                        let y_row = &p.y.data[row * p.y.stride..row * p.y.stride + w];
                        let line = &mut out[row * w * 4..(row + 1) * w * 4];
                        for (col, px) in line.chunks_exact_mut(4).enumerate() {
                            let l = to_lin[(((i32::from(y_row[col]) - y_off) * cy + ROUND) >> SHIFT).clamp(0, 4095) as usize];
                            let v = srgb_lut[((l.clamp(0.0, 1.0) * 8191.0 + 0.5) as usize).min(8191)];
                            px[0] = v;
                            px[1] = v;
                            px[2] = v;
                            px[3] = 255;
                        }
                    }
                }
            }
        }
    }
    out
}

/// Straight RGBA rows (opaque).
pub fn to_rgba(p: &Picture<'_>, transfer: OutputTransfer) -> Vec<u8> {
    if p.matrix != Matrix::Identity && planes_fit_8bit(p) {
        return to_rgba_8bit_fast(p, transfer);
    }
    let (kr, kb) = p.matrix.coefficients();
    let kg = 1.0 - kr - kb;
    let max = ((1u32 << p.depth) - 1) as f32;
    let scale = 255.0 / max;
    let lut = match transfer {
        OutputTransfer::Preserve | OutputTransfer::Bt601ToSrgb => None,
        OutputTransfer::Bt709ToSrgb => Some(&*BT709_TO_SRGB),
    };
    let bt601_to_srgb = matches!(transfer, OutputTransfer::Bt601ToSrgb);
    let encode = |sample: f32| match lut {
        Some(lut) => lut[(sample * (4095. / max)).round().clamp(0., 4095.) as usize],
        None => (sample * scale).round().clamp(0., 255.) as u8,
    };
    let to_linear = |sample: f32| BT601_TO_LINEAR[(sample * (4095. / max)).round().clamp(0., 4095.) as usize];
    let shift = p.depth.saturating_sub(8) as i32;
    let (y_off, y_scale, c_scale) = if p.full_range {
        (0.0, 1.0, 1.0)
    } else {
        let unit = (1 << shift) as f32;
        (16.0 * unit, 255.0 / 219.0, 255.0 / 224.0)
    };
    let half = (128 << shift) as f32;
    let wide = p.depth > 8;
    let read = |plane: &Plane<'_>, x: usize, y: usize| -> f32 {
        if wide {
            let at = y * plane.stride + x * 2;
            plane.data.get(at..at + 2).map_or(0.0, |b| f32::from(u16::from_le_bytes([b[0], b[1]])))
        } else {
            plane.data.get(y * plane.stride + x).map_or(0.0, |&b| f32::from(b))
        }
    };
    let mut out = vec![255u8; p.width * p.height * 4];
    if p.matrix == Matrix::Identity {
        for row in 0..p.height {
            let line = &mut out[row * p.width * 4..(row + 1) * p.width * 4];
            for col in 0..p.width {
                let g = (read(&p.y, col, row) - y_off) * y_scale;
                let (b, r) = match &p.uv {
                    Some((u, v)) => {
                        let (cx, cy) = (col >> p.ss.0, row >> p.ss.1);
                        ((read(u, cx, cy) - y_off) * y_scale, (read(v, cx, cy) - y_off) * y_scale)
                    }
                    None => (g, g),
                };
                let px = &mut line[col * 4..col * 4 + 3];
                px[0] = encode(r);
                px[1] = encode(g);
                px[2] = encode(b);
            }
        }
        return out;
    }
    for row in 0..p.height {
        let line = &mut out[row * p.width * 4..(row + 1) * p.width * 4];
        for col in 0..p.width {
            let luma = (read(&p.y, col, row) - y_off) * y_scale;
            let (cb, cr) = match &p.uv {
                Some((u, v)) => {
                    let (cx, cy) = (col >> p.ss.0, row >> p.ss.1);
                    ((read(u, cx, cy) - half) * c_scale, (read(v, cx, cy) - half) * c_scale)
                }
                None => (0.0, 0.0),
            };
            let r = luma + 2.0 * (1.0 - kr) * cr;
            let b = luma + 2.0 * (1.0 - kb) * cb;
            let g = (luma - kr * r - kb * b) / kg;
            let px = &mut line[col * 4..col * 4 + 3];
            if bt601_to_srgb {
                let (rl, gl, bl) = (to_linear(r), to_linear(g), to_linear(b));
                px[0] = linear_to_srgb_lut(0.9395420 * rl + 0.0501813 * gl + 0.0102767 * bl);
                px[1] = linear_to_srgb_lut(0.0177722 * rl + 0.9657928 * gl + 0.0164349 * bl);
                px[2] = linear_to_srgb_lut(-0.0016216 * rl - 0.0043698 * gl + 1.0059914 * bl);
            } else {
                px[0] = encode(r);
                px[1] = encode(g);
                px[2] = encode(b);
            }
        }
    }
    out
}

static BT2020_TO_LINEAR: std::sync::LazyLock<[f32; 4096]> = std::sync::LazyLock::new(|| {
    std::array::from_fn(|i| {
        let e = i as f64 / 4095.;
        let lin = if e < 0.0812428582986315 {
            e / 4.5
        } else {
            ((e + 0.09929682680944) / 1.09929682680944).powf(1. / 0.45)
        };
        lin as f32
    })
});

fn planes_fit(p: &Picture<'_>) -> bool {
    if p.width == 0 || p.height == 0 {
        return false;
    }
    let bps = if p.depth > 8 { 2 } else { 1 };
    let y_need = (p.height - 1) * p.y.stride + p.width * bps;
    if p.y.data.len() < y_need {
        return false;
    }
    if let Some((u, v)) = &p.uv {
        let cw = ((p.width - 1) >> p.ss.0) + 1;
        let ch = ((p.height - 1) >> p.ss.1) + 1;
        let u_need = (ch - 1) * u.stride + cw * bps;
        let v_need = (ch - 1) * v.stride + cw * bps;
        if u.data.len() < u_need || v.data.len() < v_need {
            return false;
        }
    }
    true
}

#[inline(always)]
fn read_sample_row(row: &[u8], x: usize, wide: bool) -> i32 {
    if wide {
        i32::from(u16::from_le_bytes([row[x * 2], row[x * 2 + 1]]))
    } else {
        i32::from(row[x])
    }
}

/// Converts a BT.2020 (non-constant luminance) picture to `(srgb_rgba, display_p3_rgba)`.
pub fn to_rgba_bt2020(p: &Picture<'_>) -> (Vec<u8>, Vec<u8>) {
    if planes_fit(p) {
        return to_rgba_bt2020_fast(p);
    }
    let (kr, kb) = Matrix::Bt2020.coefficients();
    let kg = 1.0 - kr - kb;
    let max = ((1u32 << p.depth) - 1) as f32;
    let shift = p.depth.saturating_sub(8) as i32;
    let (y_off, y_scale, c_scale) = if p.full_range {
        (0.0, 1.0, 1.0)
    } else {
        let unit = (1 << shift) as f32;
        (16.0 * unit, 255.0 / 219.0, 255.0 / 224.0)
    };
    let half = (128 << shift) as f32;
    let wide = p.depth > 8;
    let read = |plane: &Plane<'_>, x: usize, y: usize| -> f32 {
        if wide {
            let at = y * plane.stride + x * 2;
            plane.data.get(at..at + 2).map_or(0.0, |b| f32::from(u16::from_le_bytes([b[0], b[1]])))
        } else {
            plane.data.get(y * plane.stride + x).map_or(0.0, |&b| f32::from(b))
        }
    };
    let lut = &*BT2020_TO_LINEAR;
    let srgb_lut = &*LINEAR_TO_SRGB;
    let norm = 4095.0 / max;
    let to_lin = |sample: f32| lut[(sample * norm).round().clamp(0.0, 4095.0) as usize];
    let to_srgb = |l: f32| srgb_lut[((l.clamp(0.0, 1.0) * 8191.0 + 0.5) as usize).min(8191)];
    let cr_r = 2.0 * (1.0 - kr) * c_scale;
    let cb_b = 2.0 * (1.0 - kb) * c_scale;
    let cr_g = 2.0 * kr * (1.0 - kr) * c_scale / kg;
    let cb_g = 2.0 * kb * (1.0 - kb) * c_scale / kg;
    let len = p.width * p.height * 4;
    let mut srgb_out = vec![0u8; len];
    let mut p3_out = vec![0u8; len];
    for row in 0..p.height {
        let srgb_line = &mut srgb_out[row * p.width * 4..(row + 1) * p.width * 4];
        let p3_line = &mut p3_out[row * p.width * 4..(row + 1) * p.width * 4];
        for col in 0..p.width {
            let luma = (read(&p.y, col, row) - y_off) * y_scale;
            let (cb_raw, cr_raw) = match &p.uv {
                Some((u, v)) => {
                    let (cx, cy) = (col >> p.ss.0, row >> p.ss.1);
                    (read(u, cx, cy) - half, read(v, cx, cy) - half)
                }
                None => (0.0, 0.0),
            };
            let r = to_lin(luma + cr_r * cr_raw);
            let b = to_lin(luma + cb_b * cb_raw);
            let g = to_lin(luma - cb_g * cb_raw - cr_g * cr_raw);

            let spx = &mut srgb_line[col * 4..col * 4 + 4];
            spx[0] = to_srgb(1.6604910 * r - 0.5876411 * g - 0.0728499 * b);
            spx[1] = to_srgb(-0.1245505 * r + 1.1328999 * g - 0.0083494 * b);
            spx[2] = to_srgb(-0.0181508 * r - 0.1005789 * g + 1.1187297 * b);
            spx[3] = 255;

            let ppx = &mut p3_line[col * 4..col * 4 + 4];
            ppx[0] = to_srgb(1.3435782 * r - 0.2821797 * g - 0.0613986 * b);
            ppx[1] = to_srgb(-0.0652975 * r + 1.0757879 * g - 0.0104905 * b);
            ppx[2] = to_srgb(0.0028218 * r - 0.0195985 * g + 1.0167767 * b);
            ppx[3] = 255;
        }
    }
    (srgb_out, p3_out)
}

fn to_rgba_bt2020_fast(p: &Picture<'_>) -> (Vec<u8>, Vec<u8>) {
    let (kr, kb) = Matrix::Bt2020.coefficients();
    let kg = 1.0 - kr - kb;
    let max = ((1u32 << p.depth) - 1) as f32;
    let shift_bits = p.depth.saturating_sub(8) as i32;
    let (y_off, y_scale, c_scale) = if p.full_range {
        (0, 1.0f32, 1.0f32)
    } else {
        (16 << shift_bits, 255.0 / 219.0, 255.0 / 224.0)
    };
    let half = 128 << shift_bits;
    let wide = p.depth > 8;
    let bps = if wide { 2 } else { 1 };

    const SHIFT: i32 = 10;
    const ROUND: i32 = 1 << (SHIFT - 1);
    let scale = (4095.0 / max) * ((1 << SHIFT) as f32);
    let cy = (y_scale * scale).round() as i32;
    let crv = (2.0 * (1.0 - kr) * c_scale * scale).round() as i32;
    let cbu = (2.0 * (1.0 - kb) * c_scale * scale).round() as i32;
    let cgv = (2.0 * kr * (1.0 - kr) * c_scale / kg * scale).round() as i32;
    let cgu = (2.0 * kb * (1.0 - kb) * c_scale / kg * scale).round() as i32;

    let lut = &*BT2020_TO_LINEAR;
    let srgb_lut = &*LINEAR_TO_SRGB;
    let write_px = |spx: &mut [u8], ppx: &mut [u8], luma: i32, r_uv: i32, g_uv: i32, b_uv: i32| {
        let r = lut[((luma + r_uv) >> SHIFT).clamp(0, 4095) as usize];
        let g = lut[((luma + g_uv) >> SHIFT).clamp(0, 4095) as usize];
        let b = lut[((luma + b_uv) >> SHIFT).clamp(0, 4095) as usize];

        let sr = 1.6604910 * r - 0.5876411 * g - 0.0728499 * b;
        let sg = -0.1245505 * r + 1.1328999 * g - 0.0083494 * b;
        let sb = -0.0181508 * r - 0.1005789 * g + 1.1187297 * b;
        spx[0] = srgb_lut[((sr.clamp(0.0, 1.0) * 8191.0 + 0.5) as usize).min(8191)];
        spx[1] = srgb_lut[((sg.clamp(0.0, 1.0) * 8191.0 + 0.5) as usize).min(8191)];
        spx[2] = srgb_lut[((sb.clamp(0.0, 1.0) * 8191.0 + 0.5) as usize).min(8191)];
        spx[3] = 255;

        let pr = 1.3435782 * r - 0.2821797 * g - 0.0613986 * b;
        let pg = -0.0652975 * r + 1.0757879 * g - 0.0104905 * b;
        let pb = 0.0028218 * r - 0.0195985 * g + 1.0167767 * b;
        ppx[0] = srgb_lut[((pr.clamp(0.0, 1.0) * 8191.0 + 0.5) as usize).min(8191)];
        ppx[1] = srgb_lut[((pg.clamp(0.0, 1.0) * 8191.0 + 0.5) as usize).min(8191)];
        ppx[2] = srgb_lut[((pb.clamp(0.0, 1.0) * 8191.0 + 0.5) as usize).min(8191)];
        ppx[3] = 255;
    };

    let w = p.width;
    let len = w * p.height * 4;
    let mut srgb_out = vec![0u8; len];
    let mut p3_out = vec![0u8; len];

    match (&p.uv, p.ss) {
        (Some((u, v)), (1, 1)) => {
            let pairs = w / 2;
            let odd_x = w & 1 != 0;
            let cw = (w + 1) >> 1;
            let mut row = 0;
            while row + 1 < p.height {
                let y0 = &p.y.data[row * p.y.stride..row * p.y.stride + w * bps];
                let y1 = &p.y.data[(row + 1) * p.y.stride..(row + 1) * p.y.stride + w * bps];
                let crow = row >> 1;
                let u_row = &u.data[crow * u.stride..crow * u.stride + cw * bps];
                let v_row = &v.data[crow * v.stride..crow * v.stride + cw * bps];
                let (sline0, sline1) = srgb_out[row * w * 4..(row + 2) * w * 4].split_at_mut(w * 4);
                let (pline0, pline1) = p3_out[row * w * 4..(row + 2) * w * 4].split_at_mut(w * 4);
                for cx in 0..pairs {
                    let cb = read_sample_row(u_row, cx, wide) - half;
                    let cr = read_sample_row(v_row, cx, wide) - half;
                    let r_uv = crv * cr + ROUND;
                    let g_uv = -cgu * cb - cgv * cr + ROUND;
                    let b_uv = cbu * cb + ROUND;
                    let x = cx * 2;
                    let l00 = (read_sample_row(y0, x, wide) - y_off) * cy;
                    let l01 = (read_sample_row(y0, x + 1, wide) - y_off) * cy;
                    let l10 = (read_sample_row(y1, x, wide) - y_off) * cy;
                    let l11 = (read_sample_row(y1, x + 1, wide) - y_off) * cy;
                    write_px(&mut sline0[x * 4..x * 4 + 4], &mut pline0[x * 4..x * 4 + 4], l00, r_uv, g_uv, b_uv);
                    write_px(&mut sline0[x * 4 + 4..x * 4 + 8], &mut pline0[x * 4 + 4..x * 4 + 8], l01, r_uv, g_uv, b_uv);
                    write_px(&mut sline1[x * 4..x * 4 + 4], &mut pline1[x * 4..x * 4 + 4], l10, r_uv, g_uv, b_uv);
                    write_px(&mut sline1[x * 4 + 4..x * 4 + 8], &mut pline1[x * 4 + 4..x * 4 + 8], l11, r_uv, g_uv, b_uv);
                }
                if odd_x {
                    let x = w - 1;
                    let cx = x >> 1;
                    let cb = read_sample_row(u_row, cx, wide) - half;
                    let cr = read_sample_row(v_row, cx, wide) - half;
                    let r_uv = crv * cr + ROUND;
                    let g_uv = -cgu * cb - cgv * cr + ROUND;
                    let b_uv = cbu * cb + ROUND;
                    let l0 = (read_sample_row(y0, x, wide) - y_off) * cy;
                    let l1 = (read_sample_row(y1, x, wide) - y_off) * cy;
                    write_px(&mut sline0[x * 4..x * 4 + 4], &mut pline0[x * 4..x * 4 + 4], l0, r_uv, g_uv, b_uv);
                    write_px(&mut sline1[x * 4..x * 4 + 4], &mut pline1[x * 4..x * 4 + 4], l1, r_uv, g_uv, b_uv);
                }
                row += 2;
            }
            if row < p.height {
                let y0 = &p.y.data[row * p.y.stride..row * p.y.stride + w * bps];
                let crow = row >> 1;
                let u_row = &u.data[crow * u.stride..crow * u.stride + cw * bps];
                let v_row = &v.data[crow * v.stride..crow * v.stride + cw * bps];
                let sline = &mut srgb_out[row * w * 4..(row + 1) * w * 4];
                let pline = &mut p3_out[row * w * 4..(row + 1) * w * 4];
                for col in 0..w {
                    let cx = col >> 1;
                    let cb = read_sample_row(u_row, cx, wide) - half;
                    let cr = read_sample_row(v_row, cx, wide) - half;
                    let luma = (read_sample_row(y0, col, wide) - y_off) * cy + ROUND;
                    write_px(&mut sline[col * 4..col * 4 + 4], &mut pline[col * 4..col * 4 + 4], luma, crv * cr, -cgu * cb - cgv * cr, cbu * cb);
                }
            }
        }
        (Some((u, v)), (ssx, ssy)) => {
            let cw = ((w - 1) >> ssx) + 1;
            for row in 0..p.height {
                let y_row = &p.y.data[row * p.y.stride..row * p.y.stride + w * bps];
                let crow = row >> ssy;
                let u_row = &u.data[crow * u.stride..crow * u.stride + cw * bps];
                let v_row = &v.data[crow * v.stride..crow * v.stride + cw * bps];
                let sline = &mut srgb_out[row * w * 4..(row + 1) * w * 4];
                let pline = &mut p3_out[row * w * 4..(row + 1) * w * 4];
                for col in 0..w {
                    let cx = col >> ssx;
                    let cb = read_sample_row(u_row, cx, wide) - half;
                    let cr = read_sample_row(v_row, cx, wide) - half;
                    let luma = (read_sample_row(y_row, col, wide) - y_off) * cy + ROUND;
                    write_px(&mut sline[col * 4..col * 4 + 4], &mut pline[col * 4..col * 4 + 4], luma, crv * cr, -cgu * cb - cgv * cr, cbu * cb);
                }
            }
        }
        (None, _) => {
            for row in 0..p.height {
                let y_row = &p.y.data[row * p.y.stride..row * p.y.stride + w * bps];
                let sline = &mut srgb_out[row * w * 4..(row + 1) * w * 4];
                let pline = &mut p3_out[row * w * 4..(row + 1) * w * 4];
                for col in 0..w {
                    let luma = (read_sample_row(y_row, col, wide) - y_off) * cy + ROUND;
                    write_px(&mut sline[col * 4..col * 4 + 4], &mut pline[col * 4..col * 4 + 4], luma, 0, 0, 0);
                }
            }
        }
    }
    (srgb_out, p3_out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packet_bt709_gray_levels_are_encoded_as_srgb() {
        let picture = Picture {
            width: 4,
            height: 1,
            y: Plane { data: &[16, 38, 126, 235], stride: 4 },
            uv: None,
            ss: (1, 1),
            depth: 8,
            full_range: false,
            matrix: Matrix::Bt709,
        };
        let gray = |transfer| to_rgba(&picture, transfer).chunks_exact(4).map(|pixel| pixel[0]).collect::<Vec<_>>();
        assert_eq!(gray(OutputTransfer::Preserve), [0, 26, 128, 255]);
        assert_eq!(gray(OutputTransfer::Bt709ToSrgb), [0, 41, 140, 255]);
    }

    #[test]
    fn identity_matrix_maps_gbr_planes_to_rgba() {
        let g = [255u8, 0, 0, 255];
        let b = [0u8, 0, 255, 0];
        let r = [255u8, 255, 0, 0];
        let picture = Picture {
            width: 4,
            height: 1,
            y: Plane { data: &g, stride: 4 },
            uv: Some((Plane { data: &b, stride: 4 }, Plane { data: &r, stride: 4 })),
            ss: (0, 0),
            depth: 8,
            full_range: true,
            matrix: Matrix::Identity,
        };
        assert_eq!(
            to_rgba(&picture, OutputTransfer::Preserve),
            [
                255, 255, 0, 255, // yellow
                255, 0, 0, 255,   // red
                0, 0, 255, 255,   // blue
                0, 255, 0, 255,   // green
            ]
        );
    }
}
