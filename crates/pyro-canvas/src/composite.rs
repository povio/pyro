//! Per-pixel compositing of a rendered source image onto the bitmap (HTML
//! canvas "drawing model"): the global alpha, the operator (Porter-Duff, or
//! source-over with a W3C blend mode) and the clipping region's coverage.
//! Pixels are premultiplied RGBA8.

use crate::{Composite, Shadow};

#[inline]
fn unit(v: u8) -> f32 {
    f32::from(v) * (1.0 / 255.0)
}

#[inline]
fn byte(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

/// Whether a transparent source pixel leaves the destination as it is.
/// `clear` is bounded by the source's shape, as Chromium does: the bitmap
/// outside what is drawn keeps its pixels.
pub(crate) fn bounded(op: Composite) -> bool {
    !matches!(
        op,
        Composite::SourceIn
            | Composite::SourceOut
            | Composite::DestinationIn
            | Composite::DestinationAtop
            | Composite::Copy
    )
}

/// Tight sub-rectangle of a rendered shadow (`w` by `h` premultiplied RGBA8 at `(x0, y0)`).
pub(crate) struct ShadowSubrect {
    pub(crate) pixels: Vec<u8>,
    pub(crate) x0: usize,
    pub(crate) y0: usize,
    pub(crate) w: usize,
    pub(crate) h: usize,
}

/// Composites `shadow` and then `src` onto `dst` (`width` by `height`, premultiplied) in f32
/// without an intermediate 8-bit quantization between the shadow and the source.
pub(crate) fn apply_with_shadow(
    dst: &mut [u8],
    shadow: &ShadowSubrect,
    src: &[u8],
    width: usize,
    height: usize,
    alpha: f32,
    op: Composite,
    mask: Option<&[u8]>,
) {
    apply_with_shadow_subrect_in(
        dst,
        shadow,
        src,
        (0, 0),
        width,
        width,
        height,
        (0, 0, width, height),
        alpha,
        op,
        mask,
    );
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_with_shadow_subrect_in(
    dst: &mut [u8],
    shadow: &ShadowSubrect,
    src: &[u8],
    src_origin: (usize, usize),
    src_stride: usize,
    width: usize,
    height: usize,
    bounds: (usize, usize, usize, usize),
    alpha: f32,
    op: Composite,
    mask: Option<&[u8]>,
) {
    if is_porter_duff(op) && bounded(op) && mask.is_none() {
        if shadow.w > 0 && shadow.h > 0 {
            let sh_bounds = (
                shadow.x0.min(width),
                shadow.y0.min(height),
                (shadow.x0 + shadow.w).min(width),
                (shadow.y0 + shadow.h).min(height),
            );
            apply_subrect_in(
                dst,
                &shadow.pixels,
                (shadow.x0, shadow.y0),
                shadow.w,
                width,
                height,
                sh_bounds,
                alpha,
                op,
                None,
            );
        }
        apply_subrect_in(dst, src, src_origin, src_stride, width, height, bounds, alpha, op, None);
        return;
    }
    let skip_transparent = bounded(op);
    let (x0, y0, x1, y1) = if skip_transparent {
        let mut bx0 = bounds.0.min(width);
        let mut by0 = bounds.1.min(height);
        let mut bx1 = bounds.2.min(width);
        let mut by1 = bounds.3.min(height);
        if shadow.w > 0 && shadow.h > 0 {
            bx0 = bx0.min(shadow.x0);
            by0 = by0.min(shadow.y0);
            bx1 = bx1.max((shadow.x0 + shadow.w).min(width));
            by1 = by1.max((shadow.y0 + shadow.h).min(height));
        }
        (bx0, by0, bx1, by1)
    } else {
        (0, 0, width, height)
    };
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let sh_x1 = shadow.x0 + shadow.w;
    let sh_y1 = shadow.y0 + shadow.h;
    let (src_ox, src_oy) = src_origin;
    let src_row_for = |y: usize| -> Option<&[u8]> {
        if y < src_oy {
            return None;
        }
        let sy = y - src_oy;
        let start = sy.checked_mul(src_stride)?.checked_mul(4)?;
        let end = start.checked_add(src_stride.checked_mul(4)?)?;
        src.get(start..end)
    };
    if is_porter_duff(op) {
        let alpha_full = (alpha - 1.0).abs() < 1e-6;
        let alpha_u32 = (alpha.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
        for y in y0..y1 {
            let row_off = y * width;
            let d_row = &mut dst[row_off * 4..(row_off + width) * 4];
            let s_row = src_row_for(y);
            let m_row = mask.map(|m| &m[row_off..row_off + width]);
            let sh_row = if y >= shadow.y0 && y < sh_y1 && shadow.w > 0 {
                let sy = y - shadow.y0;
                Some(&shadow.pixels[sy * shadow.w * 4..(sy + 1) * shadow.w * 4])
            } else {
                None
            };
            for x in x0..x1 {
                let m = m_row.map_or(255, |m| m[x]);
                if m == 0 {
                    continue;
                }
                let s = if let Some(sr) = s_row {
                    if x >= src_ox && x < src_ox + src_stride {
                        let sx = x - src_ox;
                        &sr[sx * 4..sx * 4 + 4]
                    } else {
                        &[0, 0, 0, 0][..]
                    }
                } else {
                    &[0, 0, 0, 0][..]
                };
                let sh = if let Some(sr) = sh_row {
                    if x >= shadow.x0 && x < sh_x1 {
                        let sx = x - shadow.x0;
                        &sr[sx * 4..sx * 4 + 4]
                    } else {
                        &[0, 0, 0, 0][..]
                    }
                } else {
                    &[0, 0, 0, 0][..]
                };
                let do_sh = !skip_transparent || sh[3] != 0;
                let do_src = !skip_transparent || s[3] != 0;
                if !do_sh && !do_src {
                    continue;
                }
                let d = &mut d_row[x * 4..x * 4 + 4];
                let orig = [d[0], d[1], d[2], d[3]];
                let mut dv = orig;
                if do_sh {
                    let sh_p = if alpha_full {
                        [sh[0], sh[1], sh[2], sh[3]]
                    } else {
                        [
                            div255(u32::from(sh[0]) * alpha_u32),
                            div255(u32::from(sh[1]) * alpha_u32),
                            div255(u32::from(sh[2]) * alpha_u32),
                            div255(u32::from(sh[3]) * alpha_u32),
                        ]
                    };
                    dv = pixel_u8(sh_p, dv, op);
                }
                if do_src {
                    let s_p = if alpha_full {
                        [s[0], s[1], s[2], s[3]]
                    } else {
                        [
                            div255(u32::from(s[0]) * alpha_u32),
                            div255(u32::from(s[1]) * alpha_u32),
                            div255(u32::from(s[2]) * alpha_u32),
                            div255(u32::from(s[3]) * alpha_u32),
                        ]
                    };
                    dv = pixel_u8(s_p, dv, op);
                }
                if m == 255 {
                    d.copy_from_slice(&dv);
                } else {
                    let mu = u32::from(m);
                    let inv = 255 - mu;
                    for k in 0..4 {
                        d[k] = div255(u32::from(dv[k]) * mu + u32::from(orig[k]) * inv);
                    }
                }
            }
        }
        return;
    }
    for y in y0..y1 {
        let row_off = y * width;
        let d_row = &mut dst[row_off * 4..(row_off + width) * 4];
        let s_row = src_row_for(y);
        let m_row = mask.map(|m| &m[row_off..row_off + width]);
        let sh_row = if y >= shadow.y0 && y < sh_y1 && shadow.w > 0 {
            let sy = y - shadow.y0;
            Some(&shadow.pixels[sy * shadow.w * 4..(sy + 1) * shadow.w * 4])
        } else {
            None
        };
        for x in x0..x1 {
            let m = m_row.map_or(255, |m| m[x]);
            if m == 0 {
                continue;
            }
            let s = if let Some(sr) = s_row {
                if x >= src_ox && x < src_ox + src_stride {
                    let sx = x - src_ox;
                    &sr[sx * 4..sx * 4 + 4]
                } else {
                    &[0, 0, 0, 0][..]
                }
            } else {
                &[0, 0, 0, 0][..]
            };
            let sh = if let Some(sr) = sh_row {
                if x >= shadow.x0 && x < sh_x1 {
                    let sx = x - shadow.x0;
                    &sr[sx * 4..sx * 4 + 4]
                } else {
                    &[0, 0, 0, 0][..]
                }
            } else {
                &[0, 0, 0, 0][..]
            };
            let do_sh = !skip_transparent || sh[3] != 0;
            let do_src = !skip_transparent || s[3] != 0;
            if !do_sh && !do_src {
                continue;
            }
            let d = &mut d_row[x * 4..x * 4 + 4];
            let mut dv = [unit(d[0]), unit(d[1]), unit(d[2]), unit(d[3])];
            if do_sh {
                let sh_v = [unit(sh[0]) * alpha, unit(sh[1]) * alpha, unit(sh[2]) * alpha, unit(sh[3]) * alpha];
                let out = pixel(sh_v, dv, op);
                if m == 255 {
                    dv = out;
                } else {
                    let mf = unit(m);
                    for k in 0..4 {
                        dv[k] += (out[k] - dv[k]) * mf;
                    }
                }
            }
            if do_src {
                let s_v = [unit(s[0]) * alpha, unit(s[1]) * alpha, unit(s[2]) * alpha, unit(s[3]) * alpha];
                let out = pixel(s_v, dv, op);
                if m == 255 {
                    dv = out;
                } else {
                    let mf = unit(m);
                    for k in 0..4 {
                        dv[k] += (out[k] - dv[k]) * mf;
                    }
                }
            }
            for k in 0..4 {
                d[k] = byte(dv[k]);
            }
        }
    }
}

#[inline]
fn div255(x: u32) -> u8 {
    let t = x + 128;
    ((t + (t >> 8)) >> 8) as u8
}

#[inline]
fn porter_duff_u8(s: [u8; 4], d: [u8; 4], fa: u32, fb: u32) -> [u8; 4] {
    [
        div255(u32::from(s[0]) * fa + u32::from(d[0]) * fb).min(255),
        div255(u32::from(s[1]) * fa + u32::from(d[1]) * fb).min(255),
        div255(u32::from(s[2]) * fa + u32::from(d[2]) * fb).min(255),
        div255(u32::from(s[3]) * fa + u32::from(d[3]) * fb).min(255),
    ]
}

#[inline]
fn is_porter_duff(op: Composite) -> bool {
    matches!(
        op,
        Composite::SourceOver
            | Composite::SourceIn
            | Composite::SourceOut
            | Composite::SourceAtop
            | Composite::DestinationOver
            | Composite::DestinationIn
            | Composite::DestinationOut
            | Composite::DestinationAtop
            | Composite::Destination
            | Composite::Copy
            | Composite::Clear
            | Composite::Xor
            | Composite::Lighter
            | Composite::PlusLighter
    )
}

#[inline]
fn pixel_u8(s: [u8; 4], d: [u8; 4], op: Composite) -> [u8; 4] {
    let sa = u32::from(s[3]);
    let da = u32::from(d[3]);
    match op {
        Composite::SourceOver => porter_duff_u8(s, d, 255, 255 - sa),
        Composite::SourceIn => porter_duff_u8(s, d, da, 0),
        Composite::SourceOut => porter_duff_u8(s, d, 255 - da, 0),
        Composite::SourceAtop => porter_duff_u8(s, d, da, 255 - sa),
        Composite::DestinationOver => porter_duff_u8(s, d, 255 - da, 255),
        Composite::DestinationIn => porter_duff_u8(s, d, 0, sa),
        Composite::DestinationOut => porter_duff_u8(s, d, 0, 255 - sa),
        Composite::DestinationAtop => porter_duff_u8(s, d, 255 - da, sa),
        Composite::Destination => d,
        Composite::Copy => s,
        Composite::Clear => [0; 4],
        Composite::Xor => porter_duff_u8(s, d, 255 - da, 255 - sa),
        Composite::Lighter | Composite::PlusLighter => [
            s[0].saturating_add(d[0]),
            s[1].saturating_add(d[1]),
            s[2].saturating_add(d[2]),
            s[3].saturating_add(d[3]),
        ],
        _ => unreachable!(),
    }
}

/// Composites `src` onto `dst` (same size, premultiplied) with `alpha`, `op`
/// and the clip `mask` (coverage per pixel).
pub(crate) fn apply(dst: &mut [u8], src: &[u8], alpha: f32, op: Composite, mask: Option<&[u8]>) {
    let width = dst.len() / 4;
    apply_in(dst, src, width, 1, (0, 0, width, 1), alpha, op, mask);
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_in(
    dst: &mut [u8],
    src: &[u8],
    width: usize,
    height: usize,
    bounds: (usize, usize, usize, usize),
    alpha: f32,
    op: Composite,
    mask: Option<&[u8]>,
) {
    apply_subrect_in(dst, src, (0, 0), width, width, height, bounds, alpha, op, mask);
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_subrect_in(
    dst: &mut [u8],
    src: &[u8],
    src_origin: (usize, usize),
    src_stride: usize,
    width: usize,
    height: usize,
    bounds: (usize, usize, usize, usize),
    alpha: f32,
    op: Composite,
    mask: Option<&[u8]>,
) {
    if op == Composite::Destination {
        return;
    }
    let skip_transparent = bounded(op);
    let (x0, y0, x1, y1) = if skip_transparent {
        (bounds.0.min(width), bounds.1.min(height), bounds.2.min(width), bounds.3.min(height))
    } else {
        (0, 0, width, height)
    };
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let (src_ox, src_oy) = src_origin;
    let (x0, y0, x1, y1) = if skip_transparent {
        (
            x0.max(src_ox),
            y0.max(src_oy),
            x1.min(src_ox + src_stride),
            y1.min(src_oy + src.len() / (src_stride.max(1) * 4)),
        )
    } else {
        (x0, y0, x1, y1)
    };
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    if is_porter_duff(op) {
        let alpha_full = (alpha - 1.0).abs() < 1e-6;
        let alpha_u32 = (alpha.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
        if mask.is_none() {
            match op {
                Composite::Copy if alpha_full => {
                    for y in y0..y1 {
                        let d_off = y * width;
                        let s_start = ((y - src_oy) * src_stride + (x0 - src_ox)) * 4;
                        dst[(d_off + x0) * 4..(d_off + x1) * 4]
                            .copy_from_slice(&src[s_start..s_start + (x1 - x0) * 4]);
                    }
                    return;
                }
                Composite::Clear if alpha_full => {
                    for y in y0..y1 {
                        let row_off = y * width;
                        dst[(row_off + x0) * 4..(row_off + x1) * 4].fill(0);
                    }
                    return;
                }
                Composite::SourceOver if alpha_full => {
                    for y in y0..y1 {
                        let d_off = y * width;
                        let s_start = ((y - src_oy) * src_stride + (x0 - src_ox)) * 4;
                        let d_row = &mut dst[(d_off + x0) * 4..(d_off + x1) * 4];
                        let s_row = &src[s_start..s_start + (x1 - x0) * 4];
                        source_over_row(d_row, s_row);
                    }
                    return;
                }
                Composite::Lighter | Composite::PlusLighter if alpha_full => {
                    for y in y0..y1 {
                        let d_off = y * width;
                        let s_start = ((y - src_oy) * src_stride + (x0 - src_ox)) * 4;
                        let d_row = &mut dst[(d_off + x0) * 4..(d_off + x1) * 4];
                        let s_row = &src[s_start..s_start + (x1 - x0) * 4];
                        lighter_row(d_row, s_row);
                    }
                    return;
                }
                _ => {
                    #[cfg(target_arch = "aarch64")]
                    if op != Composite::Copy && op != Composite::Clear && op != Composite::Lighter && op != Composite::PlusLighter {
                        for y in y0..y1 {
                            let d_off = y * width;
                            let s_start = ((y - src_oy) * src_stride + (x0 - src_ox)) * 4;
                            let d_row = &mut dst[(d_off + x0) * 4..(d_off + x1) * 4];
                            let s_row = &src[s_start..s_start + (x1 - x0) * 4];
                            porter_duff_row_aarch64(d_row, s_row, alpha_u32 as u8, alpha_full, op);
                        }
                        return;
                    }
                }
            }
        }
        for y in y0..y1 {
            let d_off = y * width;
            let s_start = ((y - src_oy) * src_stride + (x0 - src_ox)) * 4;
            let d_row = &mut dst[(d_off + x0) * 4..(d_off + x1) * 4];
            let s_row = &src[s_start..s_start + (x1 - x0) * 4];
            let m_row = mask.map(|m| &m[d_off + x0..d_off + x1]);
            for (i, (d, s)) in d_row.chunks_exact_mut(4).zip(s_row.chunks_exact(4)).enumerate() {
                let m = m_row.map_or(255, |m| m[i]);
                if m == 0 || (skip_transparent && s[3] == 0) {
                    continue;
                }
                let sp = if alpha_full {
                    [s[0], s[1], s[2], s[3]]
                } else {
                    [
                        div255(u32::from(s[0]) * alpha_u32),
                        div255(u32::from(s[1]) * alpha_u32),
                        div255(u32::from(s[2]) * alpha_u32),
                        div255(u32::from(s[3]) * alpha_u32),
                    ]
                };
                let dp = [d[0], d[1], d[2], d[3]];
                let out = pixel_u8(sp, dp, op);
                if m == 255 {
                    d.copy_from_slice(&out);
                } else {
                    let mu = u32::from(m);
                    let inv = 255 - mu;
                    for k in 0..4 {
                        d[k] = div255(u32::from(out[k]) * mu + u32::from(dp[k]) * inv);
                    }
                }
            }
        }
        return;
    }
    #[cfg(target_arch = "aarch64")]
    if mask.is_none() && is_fast_separable(op) {
        for y in y0..y1 {
            let d_off = y * width;
            let s_start = ((y - src_oy) * src_stride + (x0 - src_ox)) * 4;
            let d_row = &mut dst[(d_off + x0) * 4..(d_off + x1) * 4];
            let s_row = &src[s_start..s_start + (x1 - x0) * 4];
            separable_blend_row_aarch64(d_row, s_row, alpha, op);
        }
        return;
    }
    for y in y0..y1 {
        let d_off = y * width;
        let s_start = ((y - src_oy) * src_stride + (x0 - src_ox)) * 4;
        let d_row = &mut dst[(d_off + x0) * 4..(d_off + x1) * 4];
        let s_row = &src[s_start..s_start + (x1 - x0) * 4];
        let m_row = mask.map(|m| &m[d_off + x0..d_off + x1]);
        for (i, (d, s)) in d_row.chunks_exact_mut(4).zip(s_row.chunks_exact(4)).enumerate() {
            let m = m_row.map_or(255, |m| m[i]);
            if m == 0 || (skip_transparent && s[3] == 0) {
                continue;
            }
            let s = [unit(s[0]) * alpha, unit(s[1]) * alpha, unit(s[2]) * alpha, unit(s[3]) * alpha];
            let dv = [unit(d[0]), unit(d[1]), unit(d[2]), unit(d[3])];
            let out = pixel(s, dv, op);
            if m == 255 {
                for k in 0..4 {
                    d[k] = byte(out[k]);
                }
            } else {
                let m = unit(m);
                for k in 0..4 {
                    d[k] = byte(dv[k] + (out[k] - dv[k]) * m);
                }
            }
        }
    }
}

#[inline]
fn lighter_row(d_row: &mut [u8], s_row: &[u8]) {
    let mut offset = 0;
    #[cfg(target_arch = "aarch64")]
    {
        let chunks = d_row.len() / 64;
        if chunks > 0 {
            // SAFETY: `chunks * 64 <= d_row.len() == s_row.len()`, pointers are valid for 64-byte reads/writes.
            unsafe {
                lighter_row_neon(d_row.as_mut_ptr(), s_row.as_ptr(), chunks);
            }
            offset = chunks * 64;
        }
    }
    for (d, s) in d_row[offset..].iter_mut().zip(&s_row[offset..]) {
        *d = d.saturating_add(*s);
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn lighter_row_neon(mut dst: *mut u8, mut src: *const u8, chunks: usize) {
    use std::arch::aarch64::*;
    unsafe {
        for _ in 0..chunks {
            let d0 = vld1q_u8(dst);
            let d1 = vld1q_u8(dst.add(16));
            let d2 = vld1q_u8(dst.add(32));
            let d3 = vld1q_u8(dst.add(48));
            let s0 = vld1q_u8(src);
            let s1 = vld1q_u8(src.add(16));
            let s2 = vld1q_u8(src.add(32));
            let s3 = vld1q_u8(src.add(48));
            vst1q_u8(dst, vqaddq_u8(d0, s0));
            vst1q_u8(dst.add(16), vqaddq_u8(d1, s1));
            vst1q_u8(dst.add(32), vqaddq_u8(d2, s2));
            vst1q_u8(dst.add(48), vqaddq_u8(d3, s3));
            src = src.add(64);
            dst = dst.add(64);
        }
    }
}

#[cfg(target_arch = "aarch64")]
#[inline]
fn porter_duff_row_aarch64(d_row: &mut [u8], s_row: &[u8], alpha_u8: u8, alpha_full: bool, op: Composite) {
    let mut offset = 0;
    let chunks = d_row.len() / 64;
    if chunks > 0 {
        // SAFETY: `chunks * 64 <= d_row.len() == s_row.len()`, pointers are valid for 64-byte reads/writes.
        unsafe {
            porter_duff_row_neon(d_row.as_mut_ptr(), s_row.as_ptr(), chunks, alpha_u8, alpha_full, op);
        }
        offset = chunks * 64;
    }
    let alpha_u32 = u32::from(alpha_u8);
    let skip_transparent = bounded(op);
    for (d, s) in d_row[offset..].chunks_exact_mut(4).zip(s_row[offset..].chunks_exact(4)) {
        if skip_transparent && s[3] == 0 {
            continue;
        }
        let sp = if alpha_full {
            [s[0], s[1], s[2], s[3]]
        } else {
            [
                div255(u32::from(s[0]) * alpha_u32),
                div255(u32::from(s[1]) * alpha_u32),
                div255(u32::from(s[2]) * alpha_u32),
                div255(u32::from(s[3]) * alpha_u32),
            ]
        };
        let out = pixel_u8(sp, [d[0], d[1], d[2], d[3]], op);
        d.copy_from_slice(&out);
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn porter_duff_row_neon(
    mut dst: *mut u8,
    mut src: *const u8,
    chunks: usize,
    alpha_u8: u8,
    alpha_full: bool,
    op: Composite,
) {
    use std::arch::aarch64::*;
    #[target_feature(enable = "neon")]
    #[inline]
    unsafe fn scale_chan(sc: uint8x16_t, alpha: uint8x8_t, c128: uint16x8_t) -> uint8x16_t {
        let t_lo = vaddq_u16(vmull_u8(vget_low_u8(sc), alpha), c128);
        let r_lo = vshrn_n_u16::<8>(vaddq_u16(t_lo, vshrq_n_u16::<8>(t_lo)));
        let t_hi = vaddq_u16(vmull_u8(vget_high_u8(sc), alpha), c128);
        let r_hi = vshrn_n_u16::<8>(vaddq_u16(t_hi, vshrq_n_u16::<8>(t_hi)));
        vcombine_u8(r_lo, r_hi)
    }
    #[target_feature(enable = "neon")]
    #[inline]
    unsafe fn blend_chan_vec(
        sc: uint8x16_t,
        dc: uint8x16_t,
        fa: uint8x16_t,
        fb: uint8x16_t,
        c128: uint16x8_t,
        max_val: uint16x8_t,
    ) -> uint8x16_t {
        let x_lo = vminq_u16(
            vqaddq_u16(
                vmull_u8(vget_low_u8(sc), vget_low_u8(fa)),
                vmull_u8(vget_low_u8(dc), vget_low_u8(fb)),
            ),
            max_val,
        );
        let t_lo = vaddq_u16(x_lo, c128);
        let r_lo = vshrn_n_u16::<8>(vaddq_u16(t_lo, vshrq_n_u16::<8>(t_lo)));

        let x_hi = vminq_u16(
            vqaddq_u16(
                vmull_u8(vget_high_u8(sc), vget_high_u8(fa)),
                vmull_u8(vget_high_u8(dc), vget_high_u8(fb)),
            ),
            max_val,
        );
        let t_hi = vaddq_u16(x_hi, c128);
        let r_hi = vshrn_n_u16::<8>(vaddq_u16(t_hi, vshrq_n_u16::<8>(t_hi)));

        vcombine_u8(r_lo, r_hi)
    }

    unsafe {
        let v255_q8 = vdupq_n_u8(255);
        let v0_q8 = vdupq_n_u8(0);
        let alpha_8 = vdup_n_u8(alpha_u8);
        let c128 = vdupq_n_u16(128);
        let max_val = vdupq_n_u16(65025);
        let skip_transparent = bounded(op);

        for _ in 0..chunks {
            let mut s = vld4q_u8(src);
            if skip_transparent && vmaxvq_u8(s.3) == 0 {
                src = src.add(64);
                dst = dst.add(64);
                continue;
            }
            if !alpha_full {
                s.0 = scale_chan(s.0, alpha_8, c128);
                s.1 = scale_chan(s.1, alpha_8, c128);
                s.2 = scale_chan(s.2, alpha_8, c128);
                s.3 = scale_chan(s.3, alpha_8, c128);
            }
            let d = vld4q_u8(dst);
            let sa = s.3;
            let da = d.3;
            let (fa, fb) = match op {
                Composite::SourceOver => (v255_q8, vsubq_u8(v255_q8, sa)),
                Composite::SourceIn => (da, v0_q8),
                Composite::SourceOut => (vsubq_u8(v255_q8, da), v0_q8),
                Composite::SourceAtop => (da, vsubq_u8(v255_q8, sa)),
                Composite::DestinationOver => (vsubq_u8(v255_q8, da), v255_q8),
                Composite::DestinationIn => (v0_q8, sa),
                Composite::DestinationOut => (v0_q8, vsubq_u8(v255_q8, sa)),
                Composite::DestinationAtop => (vsubq_u8(v255_q8, da), sa),
                Composite::Xor => (vsubq_u8(v255_q8, da), vsubq_u8(v255_q8, sa)),
                _ => unreachable!(),
            };
            let out = uint8x16x4_t(
                blend_chan_vec(s.0, d.0, fa, fb, c128, max_val),
                blend_chan_vec(s.1, d.1, fa, fb, c128, max_val),
                blend_chan_vec(s.2, d.2, fa, fb, c128, max_val),
                blend_chan_vec(s.3, d.3, fa, fb, c128, max_val),
            );
            vst4q_u8(dst, out);
            src = src.add(64);
            dst = dst.add(64);
        }
    }
}

#[inline]
fn source_over_row(d_row: &mut [u8], s_row: &[u8]) {
    let mut offset = 0;
    #[cfg(target_arch = "aarch64")]
    {
        let chunks = d_row.len() / 64;
        if chunks > 0 {
            // SAFETY: `chunks * 64 <= d_row.len() == s_row.len()`, pointers are valid for 64-byte reads/writes.
            unsafe {
                source_over_row_neon(d_row.as_mut_ptr(), s_row.as_ptr(), chunks);
            }
            offset = chunks * 64;
        }
    }
    for (d, s) in d_row[offset..].chunks_exact_mut(4).zip(s_row[offset..].chunks_exact(4)) {
        let sa = s[3];
        if sa == 0 {
            continue;
        }
        if sa == 255 {
            d.copy_from_slice(s);
            continue;
        }
        let inv = u32::from(255 - sa);
        for k in 0..4 {
            d[k] = div255(u32::from(s[k]) * 255 + u32::from(d[k]) * inv).min(255);
        }
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn source_over_row_neon(mut dst: *mut u8, mut src: *const u8, chunks: usize) {
    use std::arch::aarch64::*;
    #[target_feature(enable = "neon")]
    #[inline]
    unsafe fn blend_chan(
        sc: uint8x16_t,
        dc: uint8x16_t,
        inv: uint8x16_t,
        v255_8: uint8x8_t,
        c128: uint16x8_t,
        max_val: uint16x8_t,
    ) -> uint8x16_t {
        let x_lo = vminq_u16(
            vqaddq_u16(
                vmull_u8(vget_low_u8(sc), v255_8),
                vmull_u8(vget_low_u8(dc), vget_low_u8(inv)),
            ),
            max_val,
        );
        let t_lo = vaddq_u16(x_lo, c128);
        let r_lo = vshrn_n_u16::<8>(vaddq_u16(t_lo, vshrq_n_u16::<8>(t_lo)));

        let x_hi = vminq_u16(
            vqaddq_u16(
                vmull_u8(vget_high_u8(sc), v255_8),
                vmull_u8(vget_high_u8(dc), vget_high_u8(inv)),
            ),
            max_val,
        );
        let t_hi = vaddq_u16(x_hi, c128);
        let r_hi = vshrn_n_u16::<8>(vaddq_u16(t_hi, vshrq_n_u16::<8>(t_hi)));

        vcombine_u8(r_lo, r_hi)
    }

    unsafe {
        let v255_8 = vdup_n_u8(255);
        let v255_q8 = vdupq_n_u8(255);
        let c128 = vdupq_n_u16(128);
        let max_val = vdupq_n_u16(65025);

        for _ in 0..chunks {
            let s = vld4q_u8(src);
            if vmaxvq_u8(s.3) != 0 {
                if vminvq_u8(s.3) == 255 {
                    vst4q_u8(dst, s);
                } else {
                    let d = vld4q_u8(dst);
                    let inv = vsubq_u8(v255_q8, s.3);
                    let out = uint8x16x4_t(
                        blend_chan(s.0, d.0, inv, v255_8, c128, max_val),
                        blend_chan(s.1, d.1, inv, v255_8, c128, max_val),
                        blend_chan(s.2, d.2, inv, v255_8, c128, max_val),
                        blend_chan(s.3, d.3, inv, v255_8, c128, max_val),
                    );
                    vst4q_u8(dst, out);
                }
            }
            src = src.add(64);
            dst = dst.add(64);
        }
    }
}

#[inline]
fn is_fast_separable(op: Composite) -> bool {
    matches!(
        op,
        Composite::Multiply
            | Composite::Screen
            | Composite::Darken
            | Composite::Lighten
            | Composite::Difference
            | Composite::Exclusion
    )
}

#[cfg(target_arch = "aarch64")]
#[inline]
fn separable_blend_row_aarch64(d_row: &mut [u8], s_row: &[u8], alpha: f32, op: Composite) {
    let mut offset = 0;
    let chunks = d_row.len() / 32;
    if chunks > 0 {
        // SAFETY: `chunks * 32 <= d_row.len() == s_row.len()`, pointers are valid for 32-byte reads/writes.
        unsafe {
            separable_blend_row_neon(d_row.as_mut_ptr(), s_row.as_ptr(), chunks, alpha, op);
        }
        offset = chunks * 32;
    }
    for (d, s) in d_row[offset..].chunks_exact_mut(4).zip(s_row[offset..].chunks_exact(4)) {
        if s[3] == 0 {
            continue;
        }
        let sv = [unit(s[0]) * alpha, unit(s[1]) * alpha, unit(s[2]) * alpha, unit(s[3]) * alpha];
        let dv = [unit(d[0]), unit(d[1]), unit(d[2]), unit(d[3])];
        let out = blend(sv, dv, op);
        for k in 0..4 {
            d[k] = byte(out[k]);
        }
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn separable_blend_row_neon(
    mut dst: *mut u8,
    mut src: *const u8,
    chunks: usize,
    alpha: f32,
    op: Composite,
) {
    use std::arch::aarch64::*;
    #[target_feature(enable = "neon")]
    #[inline]
    unsafe fn load_f32x4(v: uint8x8_t, scale: float32x4_t) -> (float32x4_t, float32x4_t) {
        let u16v = vmovl_u8(v);
        let lo = vmulq_f32(vcvtq_f32_u32(vmovl_u16(vget_low_u16(u16v))), scale);
        let hi = vmulq_f32(vcvtq_f32_u32(vmovl_high_u16(u16v)), scale);
        (lo, hi)
    }
    #[target_feature(enable = "neon")]
    #[inline]
    unsafe fn store_u8x8(
        lo: float32x4_t,
        hi: float32x4_t,
        zero: float32x4_t,
        one: float32x4_t,
        v255: float32x4_t,
        half: float32x4_t,
    ) -> uint8x8_t {
        let c_lo = vfmaq_f32(half, vminq_f32(vmaxq_f32(lo, zero), one), v255);
        let c_hi = vfmaq_f32(half, vminq_f32(vmaxq_f32(hi, zero), one), v255);
        let q_lo = vqmovn_u32(vcvtq_u32_f32(c_lo));
        let q_hi = vqmovn_u32(vcvtq_u32_f32(c_hi));
        vqmovn_u16(vcombine_u16(q_lo, q_hi))
    }
    #[target_feature(enable = "neon")]
    #[inline]
    unsafe fn blend_chan(
        sc: float32x4_t,
        dc: float32x4_t,
        sa: float32x4_t,
        da: float32x4_t,
        inv_sa: float32x4_t,
        inv_da: float32x4_t,
        two: float32x4_t,
        op: Composite,
    ) -> float32x4_t {
        match op {
            Composite::Multiply => {
                vfmaq_f32(vfmaq_f32(vmulq_f32(sc, dc), sc, inv_da), dc, inv_sa)
            }
            Composite::Screen => vfmsq_f32(vaddq_f32(sc, dc), sc, dc),
            Composite::Darken => {
                let m = vminq_f32(vmulq_f32(sc, da), vmulq_f32(dc, sa));
                vfmaq_f32(vfmaq_f32(m, sc, inv_da), dc, inv_sa)
            }
            Composite::Lighten => {
                let m = vmaxq_f32(vmulq_f32(sc, da), vmulq_f32(dc, sa));
                vfmaq_f32(vfmaq_f32(m, sc, inv_da), dc, inv_sa)
            }
            Composite::Difference => {
                let diff = vabdq_f32(vmulq_f32(dc, sa), vmulq_f32(sc, da));
                vfmaq_f32(vfmaq_f32(diff, sc, inv_da), dc, inv_sa)
            }
            Composite::Exclusion => {
                vfmsq_f32(vaddq_f32(sc, dc), vmulq_f32(two, sc), dc)
            }
            _ => unreachable!(),
        }
    }

    unsafe {
        let inv255 = vdupq_n_f32(1.0 / 255.0);
        let src_scale = vdupq_n_f32(alpha * (1.0 / 255.0));
        let zero = vdupq_n_f32(0.0);
        let one = vdupq_n_f32(1.0);
        let two = vdupq_n_f32(2.0);
        let v255 = vdupq_n_f32(255.0);
        let half = vdupq_n_f32(0.5);

        for _ in 0..chunks {
            let s = vld4_u8(src);
            if vmaxv_u8(s.3) != 0 {
                let d = vld4_u8(dst);
                let (sr_lo, sr_hi) = load_f32x4(s.0, src_scale);
                let (sg_lo, sg_hi) = load_f32x4(s.1, src_scale);
                let (sb_lo, sb_hi) = load_f32x4(s.2, src_scale);
                let (sa_lo, sa_hi) = load_f32x4(s.3, src_scale);

                let (dr_lo, dr_hi) = load_f32x4(d.0, inv255);
                let (dg_lo, dg_hi) = load_f32x4(d.1, inv255);
                let (db_lo, db_hi) = load_f32x4(d.2, inv255);
                let (da_lo, da_hi) = load_f32x4(d.3, inv255);

                let inv_sa_lo = vsubq_f32(one, sa_lo);
                let inv_sa_hi = vsubq_f32(one, sa_hi);
                let inv_da_lo = vsubq_f32(one, da_lo);
                let inv_da_hi = vsubq_f32(one, da_hi);

                let or_lo = blend_chan(sr_lo, dr_lo, sa_lo, da_lo, inv_sa_lo, inv_da_lo, two, op);
                let or_hi = blend_chan(sr_hi, dr_hi, sa_hi, da_hi, inv_sa_hi, inv_da_hi, two, op);
                let og_lo = blend_chan(sg_lo, dg_lo, sa_lo, da_lo, inv_sa_lo, inv_da_lo, two, op);
                let og_hi = blend_chan(sg_hi, dg_hi, sa_hi, da_hi, inv_sa_hi, inv_da_hi, two, op);
                let ob_lo = blend_chan(sb_lo, db_lo, sa_lo, da_lo, inv_sa_lo, inv_da_lo, two, op);
                let ob_hi = blend_chan(sb_hi, db_hi, sa_hi, da_hi, inv_sa_hi, inv_da_hi, two, op);
                let oa_lo = vfmaq_f32(sa_lo, da_lo, inv_sa_lo);
                let oa_hi = vfmaq_f32(sa_hi, da_hi, inv_sa_hi);

                let out = uint8x8x4_t(
                    store_u8x8(or_lo, or_hi, zero, one, v255, half),
                    store_u8x8(og_lo, og_hi, zero, one, v255, half),
                    store_u8x8(ob_lo, ob_hi, zero, one, v255, half),
                    store_u8x8(oa_lo, oa_hi, zero, one, v255, half),
                );
                vst4_u8(dst, out);
            }
            src = src.add(32);
            dst = dst.add(32);
        }
    }
}

/// `clearRect` restricted to `bounds` `(x0, y0, x1, y1)` where `coverage` has dimensions `(x1 - x0) x (y1 - y0)`.
pub(crate) fn clear_subrect(
    dst: &mut [u8],
    width: usize,
    bounds: (usize, usize, usize, usize),
    coverage: &[u8],
    mask: Option<&[u8]>,
) {
    let (x0, y0, x1, y1) = bounds;
    let bw = x1.saturating_sub(x0);
    if bw == 0 || y0 >= y1 {
        return;
    }
    for y in y0..y1 {
        let d_row = &mut dst[(y * width + x0) * 4..(y * width + x1) * 4];
        let c_row = &coverage[(y - y0) * bw..(y - y0 + 1) * bw];
        let m_row = mask.map(|m| &m[y * width + x0..y * width + x1]);
        for (i, (d, &c)) in d_row.chunks_exact_mut(4).zip(c_row).enumerate() {
            let c = u32::from(c) * u32::from(m_row.map_or(255, |m| m[i])) / 255;
            match c {
                0 => {}
                255 => d.fill(0),
                c => {
                    for v in d.iter_mut() {
                        *v = ((u32::from(*v) * (255 - c) + 127) / 255) as u8;
                    }
                }
            }
        }
    }
}

/// One premultiplied pixel `s` (alpha applied) over `d` with `op`.
fn pixel(s: [f32; 4], d: [f32; 4], op: Composite) -> [f32; 4] {
    let (sa, da) = (s[3], d[3]);
    let porter_duff =
        |fa: f32, fb: f32| [s[0] * fa + d[0] * fb, s[1] * fa + d[1] * fb, s[2] * fa + d[2] * fb, sa * fa + da * fb];
    match op {
        Composite::SourceOver => porter_duff(1.0, 1.0 - sa),
        Composite::SourceIn => porter_duff(da, 0.0),
        Composite::SourceOut => porter_duff(1.0 - da, 0.0),
        Composite::SourceAtop => porter_duff(da, 1.0 - sa),
        Composite::DestinationOver => porter_duff(1.0 - da, 1.0),
        Composite::DestinationIn => porter_duff(0.0, sa),
        Composite::DestinationOut => porter_duff(0.0, 1.0 - sa),
        Composite::DestinationAtop => porter_duff(1.0 - da, sa),
        Composite::Destination => d,
        Composite::Copy => s,
        Composite::Clear => [0.0; 4],
        Composite::Xor => porter_duff(1.0 - da, 1.0 - sa),
        Composite::Lighter | Composite::PlusLighter => {
            [(s[0] + d[0]).min(1.0), (s[1] + d[1]).min(1.0), (s[2] + d[2]).min(1.0), (sa + da).min(1.0)]
        }
        _ => blend(s, d, op),
    }
}

/// Source-over with a blend mode (W3C Compositing and Blending §5):
/// `co = cs (1 - ad) + cd (1 - as) + as ad B(Cd, Cs)`.
#[inline]
fn blend(s: [f32; 4], d: [f32; 4], op: Composite) -> [f32; 4] {
    let (sa, da) = (s[3], d[3]);
    let out_a = sa + da * (1.0 - sa);
    // Separable modes whose `sa * da` factor cancels the `1/sa` and `1/da` unpremultiply
    // divisions in premultiplied space (exact, branch-free, vectorizable).
    match op {
        Composite::Multiply => {
            let inv_da = 1.0 - da;
            let inv_sa = 1.0 - sa;
            return [
                s[0] * inv_da + d[0] * inv_sa + s[0] * d[0],
                s[1] * inv_da + d[1] * inv_sa + s[1] * d[1],
                s[2] * inv_da + d[2] * inv_sa + s[2] * d[2],
                out_a,
            ];
        }
        Composite::Screen => {
            return [
                s[0] + d[0] - s[0] * d[0],
                s[1] + d[1] - s[1] * d[1],
                s[2] + d[2] - s[2] * d[2],
                out_a,
            ];
        }
        Composite::Darken => {
            let inv_da = 1.0 - da;
            let inv_sa = 1.0 - sa;
            return [
                s[0] * inv_da + d[0] * inv_sa + (s[0] * da).min(d[0] * sa),
                s[1] * inv_da + d[1] * inv_sa + (s[1] * da).min(d[1] * sa),
                s[2] * inv_da + d[2] * inv_sa + (s[2] * da).min(d[2] * sa),
                out_a,
            ];
        }
        Composite::Lighten => {
            let inv_da = 1.0 - da;
            let inv_sa = 1.0 - sa;
            return [
                s[0] * inv_da + d[0] * inv_sa + (s[0] * da).max(d[0] * sa),
                s[1] * inv_da + d[1] * inv_sa + (s[1] * da).max(d[1] * sa),
                s[2] * inv_da + d[2] * inv_sa + (s[2] * da).max(d[2] * sa),
                out_a,
            ];
        }
        Composite::Difference => {
            let inv_da = 1.0 - da;
            let inv_sa = 1.0 - sa;
            return [
                s[0] * inv_da + d[0] * inv_sa + (d[0] * sa - s[0] * da).abs(),
                s[1] * inv_da + d[1] * inv_sa + (d[1] * sa - s[1] * da).abs(),
                s[2] * inv_da + d[2] * inv_sa + (d[2] * sa - s[2] * da).abs(),
                out_a,
            ];
        }
        Composite::Exclusion => {
            return [
                s[0] + d[0] - 2.0 * s[0] * d[0],
                s[1] + d[1] - 2.0 * s[1] * d[1],
                s[2] + d[2] - 2.0 * s[2] * d[2],
                out_a,
            ];
        }
        _ => {}
    }
    let straight = |p: [f32; 4]| {
        if p[3] > 0.0 {
            [p[0] / p[3], p[1] / p[3], p[2] / p[3]]
        } else {
            [0.0; 3]
        }
    };
    let (cs, cd) = (straight(s), straight(d));
    let mixed: [f32; 3] = match op {
        Composite::Hue => set_lum(set_sat(cs, sat(cd)), lum(cd)),
        Composite::Saturation => set_lum(set_sat(cd, sat(cs)), lum(cd)),
        Composite::Color => set_lum(cs, lum(cd)),
        Composite::Luminosity => set_lum(cd, lum(cs)),
        _ => [0, 1, 2].map(|k| separable(cd[k], cs[k], op)),
    };
    let mut out = [0.0; 4];
    for k in 0..3 {
        out[k] = s[k] * (1.0 - da) + d[k] * (1.0 - sa) + sa * da * mixed[k];
    }
    out[3] = out_a;
    out
}

fn separable(b: f32, s: f32, op: Composite) -> f32 {
    match op {
        Composite::Multiply => b * s,
        Composite::Screen => b + s - b * s,
        Composite::Overlay => hard_light(s, b),
        Composite::Darken => b.min(s),
        Composite::Lighten => b.max(s),
        Composite::ColorDodge => {
            if b == 0.0 {
                0.0
            } else if s >= 1.0 {
                1.0
            } else {
                (b / (1.0 - s)).min(1.0)
            }
        }
        Composite::ColorBurn => {
            if b >= 1.0 {
                1.0
            } else if s <= 0.0 {
                0.0
            } else {
                1.0 - ((1.0 - b) / s).min(1.0)
            }
        }
        Composite::HardLight => hard_light(b, s),
        Composite::SoftLight => {
            if s <= 0.5 {
                b - (1.0 - 2.0 * s) * b * (1.0 - b)
            } else {
                let d = if b <= 0.25 { ((16.0 * b - 12.0) * b + 4.0) * b } else { b.sqrt() };
                b + (2.0 * s - 1.0) * (d - b)
            }
        }
        Composite::Difference => (b - s).abs(),
        Composite::Exclusion => b + s - 2.0 * b * s,
        _ => s,
    }
}

fn hard_light(b: f32, s: f32) -> f32 {
    if s <= 0.5 {
        b * 2.0 * s
    } else {
        let s = 2.0 * s - 1.0;
        b + s - b * s
    }
}

fn lum(c: [f32; 3]) -> f32 {
    0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2]
}

fn clip_color(c: [f32; 3]) -> [f32; 3] {
    let l = lum(c);
    let n = c[0].min(c[1]).min(c[2]);
    let x = c[0].max(c[1]).max(c[2]);
    let mut c = c;
    if n < 0.0 {
        c = c.map(|v| l + (v - l) * l / (l - n));
    }
    if x > 1.0 {
        c = c.map(|v| l + (v - l) * (1.0 - l) / (x - l));
    }
    c
}

fn set_lum(c: [f32; 3], l: f32) -> [f32; 3] {
    let d = l - lum(c);
    clip_color(c.map(|v| v + d))
}

fn sat(c: [f32; 3]) -> f32 {
    c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2])
}

fn set_sat(c: [f32; 3], s: f32) -> [f32; 3] {
    let max = c[0].max(c[1]).max(c[2]);
    let min = c[0].min(c[1]).min(c[2]);
    if max > min {
        c.map(|v| (v - min) * s / (max - min))
    } else {
        [0.0; 3]
    }
}

fn blur_reach(sigma: f64, side: usize) -> usize {
    if !(sigma > 0.0) {
        return 0;
    }
    if sigma <= 32.0 {
        (sigma * 3.0).ceil().max(1.0) as usize
    } else {
        blur_box(sigma, side) * 3 / 2 + 2
    }
}

/// A shadow of the premultiplied `src` (`w` by `h`): its alpha, offset,
/// blurred (Gaussian with sigma blur/2, as three box blurs) and painted with
/// the shadow color. Premultiplied.
pub(crate) fn shadow(src: &[u8], w: usize, h: usize, shadow: &Shadow) -> ShadowSubrect {
    // An offset past the bitmap moves the shadow off it; clamped so the
    // arithmetic below cannot overflow.
    let (wf, hf) = (w as f64 + 1.0, h as f64 + 1.0);
    let ox = shadow.offset.x.round().clamp(-wf, wf) as i64;
    let oy = shadow.offset.y.round().clamp(-hf, hf) as i64;
    let sigma = shadow.blur / 2.0;
    let pad = if sigma > 0.0 && (ox != 0 || oy != 0) {
        (sigma * 3.0).ceil().min(w.max(h) as f64) as usize
    } else {
        0
    };
    let sw = w + 2 * pad;
    let sh = h + 2 * pad;

    // Find tight non-zero alpha bounding box in `src` (only within visible/padded region).
    let mut min_x = w;
    let mut min_y = h;
    let mut max_x = 0usize;
    let mut max_y = 0usize;
    for y in 0..h {
        let row = &src[y * w * 4..(y + 1) * w * 4];
        for (x, p) in row.chunks_exact(4).enumerate() {
            if p[3] != 0 {
                min_x = min_x.min(x);
                max_x = max_x.max(x + 1);
                min_y = min_y.min(y);
                max_y = max_y.max(y + 1);
            }
        }
    }
    if min_x >= max_x || min_y >= max_y {
        return ShadowSubrect { pixels: Vec::new(), x0: 0, y0: 0, w: 0, h: 0 };
    }

    let reach = blur_reach(sigma, sw.max(sh)) as i64;
    let pad_i = pad as i64;
    let bx0 = (min_x as i64 + pad_i + ox - reach).clamp(0, sw as i64) as usize;
    let by0 = (min_y as i64 + pad_i + oy - reach).clamp(0, sh as i64) as usize;
    let bx1 = (max_x as i64 + pad_i + ox + reach).clamp(0, sw as i64) as usize;
    let by1 = (max_y as i64 + pad_i + oy + reach).clamp(0, sh as i64) as usize;
    if bx0 >= bx1 || by0 >= by1 {
        return ShadowSubrect { pixels: Vec::new(), x0: 0, y0: 0, w: 0, h: 0 };
    }
    let bw = bx1 - bx0;
    let bh = by1 - by0;
    let mut alpha = vec![0f32; bw * bh];
    for ly in 0..bh {
        let sy = (by0 + ly) as i64 - pad_i - oy;
        if sy < 0 || sy >= h as i64 {
            continue;
        }
        let srow = &src[(sy as usize) * w * 4..((sy as usize) + 1) * w * 4];
        let lx_start = (pad_i + ox - bx0 as i64).max(0) as usize;
        let lx_end = (w as i64 + pad_i + ox - bx0 as i64).clamp(0, bw as i64) as usize;
        for lx in lx_start..lx_end {
            let sx = ((bx0 + lx) as i64 - pad_i - ox) as usize;
            alpha[ly * bw + lx] = unit(srow[sx * 4 + 3]);
        }
    }
    blur(&mut alpha, bw, bh, sigma);
    colorize_subrect(&alpha, bw, bh, bx0, by0, pad, w, h, shadow)
}

/// pyro: the shadow of a source already offset (see `lib::shadow_source`),
/// `pad` pixels larger than the `w` by `h` bitmap on each side: blurred
/// whole, then cut to the bitmap.
pub(crate) fn shadow_cropped(src: &[u8], sw: usize, sh: usize, pad: usize, w: usize, h: usize, shadow: &Shadow) -> ShadowSubrect {
    shadow_cropped_in(src, sw, sh, pad, w, h, (0, 0, sw, sh), shadow)
}

pub(crate) fn shadow_cropped_in(
    src: &[u8],
    sw: usize,
    sh: usize,
    pad: usize,
    w: usize,
    h: usize,
    scan: (usize, usize, usize, usize),
    shadow: &Shadow,
) -> ShadowSubrect {
    shadow_subrect_at(src, sw, sh, (-(pad as isize), -(pad as isize)), w, h, scan, shadow)
}

/// Directly composites an unblurred (`blur == 0`) shadow of `src` (`sw` by `sh`, premultiplied)
/// placed at `src_origin` onto `dst` (`w` by `h`, premultiplied) using `SourceOver`, avoiding all
/// intermediate `f32` alpha and RGBA shadow buffers.
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_unblurred_shadow_source_over(
    dst: &mut [u8],
    src: &[u8],
    sw: usize,
    sh: usize,
    src_origin: (isize, isize),
    w: usize,
    h: usize,
    alpha: f32,
    shadow: &Shadow,
) {
    let ox0 = src_origin.0.max(0).min(w as isize) as usize;
    let oy0 = src_origin.1.max(0).min(h as isize) as usize;
    let ox1 = (src_origin.0 + sw as isize).max(0).min(w as isize) as usize;
    let oy1 = (src_origin.1 + sh as isize).max(0).min(h as isize) as usize;
    if ox0 >= ox1 || oy0 >= oy1 {
        return;
    }
    let c = shadow.color.multiply_alpha(alpha.clamp(0.0, 1.0)).premultiply().to_rgba8();
    let (cr, cg, cb, ca) = (u32::from(c.r), u32::from(c.g), u32::from(c.b), u32::from(c.a));
    if ca == 0 {
        return;
    }
    let sx_off = (ox0 as isize - src_origin.0) as usize;
    for y in oy0..oy1 {
        let sy = (y as isize - src_origin.1) as usize;
        let srow = &src[(sy * sw + sx_off) * 4..(sy * sw + sx_off + (ox1 - ox0)) * 4];
        let drow = &mut dst[(y * w + ox0) * 4..(y * w + ox1) * 4];
        for (d, s) in drow.chunks_exact_mut(4).zip(srow.chunks_exact(4)) {
            let sa = u32::from(s[3]);
            if sa == 0 {
                continue;
            }
            let (sr, sg, sb, sha) = if sa == 255 {
                (cr, cg, cb, ca)
            } else {
                (
                    u32::from(div255(cr * sa)),
                    u32::from(div255(cg * sa)),
                    u32::from(div255(cb * sa)),
                    u32::from(div255(ca * sa)),
                )
            };
            if sha == 255 {
                d[0] = sr as u8;
                d[1] = sg as u8;
                d[2] = sb as u8;
                d[3] = 255;
            } else if sha != 0 {
                let inv = 255 - sha;
                d[0] = div255(sr * 255 + u32::from(d[0]) * inv);
                d[1] = div255(sg * 255 + u32::from(d[1]) * inv);
                d[2] = div255(sb * 255 + u32::from(d[2]) * inv);
                d[3] = div255(sha * 255 + u32::from(d[3]) * inv);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn shadow_subrect_at(
    src: &[u8],
    sw: usize,
    sh: usize,
    src_origin: (isize, isize),
    w: usize,
    h: usize,
    scan: (usize, usize, usize, usize),
    shadow: &Shadow,
) -> ShadowSubrect {
    let sigma = shadow.blur / 2.0;
    let sx0 = scan.0.min(sw);
    let sy0 = scan.1.min(sh);
    let sx1 = scan.2.min(sw);
    let sy1 = scan.3.min(sh);
    let mut min_x = sw;
    let mut min_y = sh;
    let mut max_x = 0usize;
    let mut max_y = 0usize;
    for y in sy0..sy1 {
        let row = &src[(y * sw + sx0) * 4..(y * sw + sx1) * 4];
        for (dx, p) in row.chunks_exact(4).enumerate() {
            if p[3] != 0 {
                let x = sx0 + dx;
                min_x = min_x.min(x);
                max_x = max_x.max(x + 1);
                min_y = min_y.min(y);
                max_y = max_y.max(y + 1);
            }
        }
    }
    if min_x >= max_x || min_y >= max_y {
        return ShadowSubrect { pixels: Vec::new(), x0: 0, y0: 0, w: 0, h: 0 };
    }
    let reach = blur_reach(sigma, w.max(h).max(sw).max(sh)) as isize;
    // Allow blur halo to expand past tight `src` subrects, clamped to what can land on
    // the `(w, h)` canvas (with `reach` margin for blur input).
    let min_cx = -src_origin.0 - reach;
    let min_cy = -src_origin.1 - reach;
    let max_cx = w as isize - src_origin.0 + reach;
    let max_cy = h as isize - src_origin.1 + reach;
    let bx0_i = (min_x as isize - reach).max(min_cx);
    let by0_i = (min_y as isize - reach).max(min_cy);
    let bx1_i = (max_x as isize + reach).min(max_cx);
    let by1_i = (max_y as isize + reach).min(max_cy);
    if bx0_i >= bx1_i || by0_i >= by1_i {
        return ShadowSubrect { pixels: Vec::new(), x0: 0, y0: 0, w: 0, h: 0 };
    }
    let bw = (bx1_i - bx0_i) as usize;
    let bh = (by1_i - by0_i) as usize;
    let adj_origin = (src_origin.0 + bx0_i, src_origin.1 + by0_i);

    std::thread_local! {
        static SHADOW_ALPHA: std::cell::RefCell<Vec<f32>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    SHADOW_ALPHA.with(|cell| {
        let mut alpha = cell.borrow_mut();
        alpha.clear();
        alpha.resize(bw * bh, 0.0);
        let copy_x0 = bx0_i.max(0) as usize;
        let copy_y0 = by0_i.max(0) as usize;
        let copy_x1 = bx1_i.min(sw as isize).max(copy_x0 as isize) as usize;
        let copy_y1 = by1_i.min(sh as isize).max(copy_y0 as isize) as usize;
        if copy_x0 < copy_x1 && copy_y0 < copy_y1 {
            let lx_off = (copy_x0 as isize - bx0_i) as usize;
            let cw = copy_x1 - copy_x0;
            for sy in copy_y0..copy_y1 {
                let ly = (sy as isize - by0_i) as usize;
                let srow = &src[(sy * sw + copy_x0) * 4..(sy * sw + copy_x1) * 4];
                let arow = &mut alpha[ly * bw + lx_off..ly * bw + lx_off + cw];
                for (a, p) in arow.iter_mut().zip(srow.chunks_exact(4)) {
                    *a = unit(p[3]);
                }
            }
        }
        blur(&mut alpha, bw, bh, sigma);
        let res = colorize_subrect_at(&alpha, bw, bh, 0, 0, adj_origin, w, h, shadow);
        if alpha.capacity() > 4 * 1024 * 1024 {
            alpha.clear();
            alpha.shrink_to_fit();
        }
        res
    })
}

/// The width of each of the three box passes approximating a Gaussian of
/// standard deviation `sigma` (W3C filter effects §feGaussianBlur), bounded
/// by `side` (the bitmap's longer side) so a huge blur costs what a
/// full-size one does; 0 for no blur.
pub(crate) fn blur_box(sigma: f64, side: usize) -> usize {
    if !(sigma > 0.0) {
        return 0;
    }
    let d = ((sigma * 3.0 * (2.0 * std::f64::consts::PI).sqrt() / 4.0) + 0.5).floor().max(1.0);
    (d.min(1e9) as usize).min(side.saturating_mul(2))
}

fn downsample_2x(src: &[f32], w: usize, h: usize) -> (Vec<f32>, usize, usize) {
    let dw = w.div_ceil(2);
    let dh = h.div_ceil(2);
    let mut dst = vec![0.0f32; dw * dh];
    for dy in 0..dh {
        let sy0 = dy * 2;
        let sy1 = (sy0 + 1).min(h - 1);
        let r0 = &src[sy0 * w..(sy0 + 1) * w];
        let r1 = &src[sy1 * w..(sy1 + 1) * w];
        let out = &mut dst[dy * dw..(dy + 1) * dw];
        let pairs = w / 2;
        for dx in 0..pairs {
            let sx = dx * 2;
            out[dx] = 0.25 * (r0[sx] + r0[sx + 1] + r1[sx] + r1[sx + 1]);
        }
        if w % 2 == 1 {
            let sx = w - 1;
            out[pairs] = 0.25 * (r0[sx] + r1[sx]);
        }
    }
    (dst, dw, dh)
}

fn upsample_2x(src: &[f32], sw: usize, sh: usize, dst: &mut [f32], w: usize, h: usize) {
    if sw == 0 || sh == 0 || w == 0 || h == 0 {
        return;
    }
    for y in 0..h {
        let (y0, y1, wy0, wy1) = if y == 0 {
            (0, 0, 1.0f32, 0.0f32)
        } else {
            let k = (y - 1) >> 1;
            let y0 = k.min(sh - 1);
            let y1 = (k + 1).min(sh - 1);
            if y & 1 == 1 {
                (y0, y1, 0.75f32, 0.25f32)
            } else {
                (y0, y1, 0.25f32, 0.75f32)
            }
        };
        let r0 = &src[y0 * sw..(y0 + 1) * sw];
        let r1 = &src[y1 * sw..(y1 + 1) * sw];
        let out = &mut dst[y * w..(y + 1) * w];
        out[0] = r0[0] * wy0 + r1[0] * wy1;
        let mut x = 1usize;
        let max_k = sw.saturating_sub(1);
        let mut k = 0usize;
        while k < max_k && x + 1 < w {
            let v0 = r0[k] * wy0 + r1[k] * wy1;
            let v1 = r0[k + 1] * wy0 + r1[k + 1] * wy1;
            out[x] = 0.75 * v0 + 0.25 * v1;
            out[x + 1] = 0.25 * v0 + 0.75 * v1;
            x += 2;
            k += 1;
        }
        while x < w {
            let kx = ((x - 1) >> 1).min(max_k);
            let kx1 = (kx + 1).min(max_k);
            let v0 = r0[kx] * wy0 + r1[kx] * wy1;
            let v1 = r0[kx1] * wy0 + r1[kx1] * wy1;
            let (wx0, wx1) = if x & 1 == 1 { (0.75, 0.25) } else { (0.25, 0.75) };
            out[x] = wx0 * v0 + wx1 * v1;
            x += 1;
        }
    }
}

fn gaussian_exact(alpha: &mut [f32], w: usize, h: usize, sigma: f64) {
    let radius = (sigma * 3.0).ceil().max(1.0) as usize;
    let inv_2s2 = 1.0 / (2.0 * sigma * sigma);
    let mut kernel = Vec::with_capacity(radius * 2 + 1);
    let mut sum = 0.0f64;
    for i in -(radius as isize)..=(radius as isize) {
        let v = (-(i * i) as f64 * inv_2s2).exp();
        kernel.push(v as f32);
        sum += v;
    }
    let inv_sum = (1.0 / sum) as f32;
    for k in &mut kernel {
        *k *= inv_sum;
    }
    gaussian_1d(alpha, w, h, &kernel, radius, true);
    gaussian_1d(alpha, w, h, &kernel, radius, false);
}

fn blur(alpha: &mut [f32], w: usize, h: usize, sigma: f64) {
    if !(sigma > 0.0) || w == 0 || h == 0 {
        return;
    }
    // Pyramid-accelerated separable Gaussian blur: matches full-res Gaussian to < 0.5 LSB
    // while cutting work by 8x-200x for medium and large sigmas.
    if sigma >= 20.0 && w >= 32 && h >= 32 {
        let (mut d1, w1, h1) = downsample_2x(alpha, w, h);
        let (mut d2, w2, h2) = downsample_2x(&d1, w1, h1);
        let (mut d3, w3, h3) = downsample_2x(&d2, w2, h2);
        let s3 = ((sigma * 0.125) * (sigma * 0.125) - 0.45).max(0.25).sqrt();
        if s3 <= 32.0 {
            gaussian_exact(&mut d3, w3, h3, s3);
        } else {
            let d = blur_box(s3, w3.max(h3));
            if d > 0 {
                let half = d / 2;
                for _ in 0..3 {
                    box_blur(&mut d3, w3, h3, half, half, d, true);
                    box_blur(&mut d3, w3, h3, half, half, d, false);
                }
            }
        }
        upsample_2x(&d3, w3, h3, &mut d2, w2, h2);
        upsample_2x(&d2, w2, h2, &mut d1, w1, h1);
        upsample_2x(&d1, w1, h1, alpha, w, h);
        return;
    }
    if sigma >= 10.0 && w >= 16 && h >= 16 {
        let (mut d1, w1, h1) = downsample_2x(alpha, w, h);
        let (mut d2, w2, h2) = downsample_2x(&d1, w1, h1);
        let s2 = ((sigma * 0.25) * (sigma * 0.25) - 0.35).max(0.25).sqrt();
        gaussian_exact(&mut d2, w2, h2, s2);
        upsample_2x(&d2, w2, h2, &mut d1, w1, h1);
        upsample_2x(&d1, w1, h1, alpha, w, h);
        return;
    }
    if sigma >= 4.0 && w >= 8 && h >= 8 {
        let (mut d1, w1, h1) = downsample_2x(alpha, w, h);
        let s1 = ((sigma * 0.5) * (sigma * 0.5) - 0.125).max(0.25).sqrt();
        gaussian_exact(&mut d1, w1, h1, s1);
        upsample_2x(&d1, w1, h1, alpha, w, h);
        return;
    }
    if sigma <= 32.0 {
        gaussian_exact(alpha, w, h, sigma);
        return;
    }
    let d = blur_box(sigma, w.max(h));
    if d > 0 {
        if d % 2 == 1 {
            let half = d / 2;
            for _ in 0..3 {
                box_blur(alpha, w, h, half, half, d, true);
                box_blur(alpha, w, h, half, half, d, false);
            }
        } else {
            // W3C Filter Effects §feGaussianBlur even-d symmetric 3-pass sequence.
            let half = d / 2;
            box_blur(alpha, w, h, half, half - 1, d, true);
            box_blur(alpha, w, h, half - 1, half, d, true);
            box_blur(alpha, w, h, half, half, d + 1, true);
            box_blur(alpha, w, h, half, half - 1, d, false);
            box_blur(alpha, w, h, half - 1, half, d, false);
            box_blur(alpha, w, h, half, half, d + 1, false);
        }
    }
}

fn gaussian_1d(data: &mut [f32], w: usize, h: usize, kernel: &[f32], radius: usize, horizontal: bool) {
    if horizontal {
        let mut line = vec![0f32; w];
        let r = radius as isize;
        let len_i = w as isize;
        let interior_start = radius.min(w);
        let interior_end = w.saturating_sub(radius).max(interior_start);
        let k_center = kernel[radius];
        for l in 0..h {
            let base = l * w;
            line.copy_from_slice(&data[base..base + w]);
            let dst = &mut data[base..base + w];
            for i in 0..interior_start {
                let ii = i as isize;
                let lo = (ii - r).max(0);
                let hi = (ii + r).min(len_i - 1);
                let mut acc = 0.0f32;
                for j in lo..=hi {
                    acc += line[j as usize] * kernel[(j - ii + r) as usize];
                }
                dst[i] = acc;
            }
            // Symmetric kernel + 8-wide SIMD-friendly accumulation halves multiplications.
            let mut i = interior_start;
            while i + 8 <= interior_end {
                let c = &line[i..i + 8];
                let mut acc = [
                    c[0] * k_center,
                    c[1] * k_center,
                    c[2] * k_center,
                    c[3] * k_center,
                    c[4] * k_center,
                    c[5] * k_center,
                    c[6] * k_center,
                    c[7] * k_center,
                ];
                for k in 1..=radius {
                    let kw = kernel[radius - k];
                    let sl = &line[i - k..i - k + 8];
                    let sr = &line[i + k..i + k + 8];
                    for lane in 0..8 {
                        acc[lane] += (sl[lane] + sr[lane]) * kw;
                    }
                }
                dst[i..i + 8].copy_from_slice(&acc);
                i += 8;
            }
            for i in i..interior_end {
                let mut acc = line[i] * k_center;
                for k in 1..=radius {
                    acc += (line[i - k] + line[i + k]) * kernel[radius - k];
                }
                dst[i] = acc;
            }
            for i in interior_end..w {
                let ii = i as isize;
                let lo = (ii - r).max(0);
                let hi = (ii + r).min(len_i - 1);
                let mut acc = 0.0f32;
                for j in lo..=hi {
                    acc += line[j as usize] * kernel[(j - ii + r) as usize];
                }
                dst[i] = acc;
            }
        }
    } else {
        // Vertical pass directly along contiguous rows using a rolling ring buffer of
        // `kernel.len().min(h)` rows and symmetric kernel pairing.
        let klen = kernel.len();
        let ring_rows = klen.min(h);
        let mut ring = vec![0f32; ring_rows * w];
        for sy in 0..radius.min(h) {
            let slot = (sy % ring_rows) * w;
            ring[slot..slot + w].copy_from_slice(&data[sy * w..(sy + 1) * w]);
        }
        let h_i = h as isize;
        let k_center = kernel[radius];
        for y in 0..h {
            if y + radius < h {
                let sy = y + radius;
                let slot = (sy % ring_rows) * w;
                ring[slot..slot + w].copy_from_slice(&data[sy * w..(sy + 1) * w]);
            }
            let dst = &mut data[y * w..(y + 1) * w];
            let c_slot = (y % ring_rows) * w;
            let c_src = &ring[c_slot..c_slot + w];
            for (d, &s) in dst.iter_mut().zip(c_src.iter()) {
                *d = s * k_center;
            }
            let y_i = y as isize;
            for k in 1..=radius {
                let kw = kernel[radius - k];
                let up = y_i - k as isize;
                let dn = y_i + k as isize;
                match (up >= 0, dn < h_i) {
                    (true, true) => {
                        let s0 = ((up as usize) % ring_rows) * w;
                        let s1 = ((dn as usize) % ring_rows) * w;
                        let r0 = &ring[s0..s0 + w];
                        let r1 = &ring[s1..s1 + w];
                        for ((d, &a), &b) in dst.iter_mut().zip(r0.iter()).zip(r1.iter()) {
                            *d += (a + b) * kw;
                        }
                    }
                    (true, false) => {
                        let s0 = ((up as usize) % ring_rows) * w;
                        let r0 = &ring[s0..s0 + w];
                        for (d, &a) in dst.iter_mut().zip(r0.iter()) {
                            *d += a * kw;
                        }
                    }
                    (false, true) => {
                        let s1 = ((dn as usize) % ring_rows) * w;
                        let r1 = &ring[s1..s1 + w];
                        for (d, &b) in dst.iter_mut().zip(r1.iter()) {
                            *d += b * kw;
                        }
                    }
                    (false, false) => {}
                }
            }
        }
    }
}

fn colorize_subrect(
    alpha: &[f32],
    bw: usize,
    bh: usize,
    bx0: usize,
    by0: usize,
    pad: usize,
    w: usize,
    h: usize,
    shadow: &Shadow,
) -> ShadowSubrect {
    colorize_subrect_at(alpha, bw, bh, bx0, by0, (-(pad as isize), -(pad as isize)), w, h, shadow)
}

#[allow(clippy::too_many_arguments)]
fn colorize_subrect_at(
    alpha: &[f32],
    bw: usize,
    bh: usize,
    bx0: usize,
    by0: usize,
    src_origin: (isize, isize),
    w: usize,
    h: usize,
    shadow: &Shadow,
) -> ShadowSubrect {
    let c = shadow.color.premultiply().components;
    let cx0 = src_origin.0 + bx0 as isize;
    let cy0 = src_origin.1 + by0 as isize;
    let ox0 = cx0.max(0).min(w as isize) as usize;
    let oy0 = cy0.max(0).min(h as isize) as usize;
    let ox1 = (cx0 + bw as isize).max(0).min(w as isize) as usize;
    let oy1 = (cy0 + bh as isize).max(0).min(h as isize) as usize;
    if ox0 >= ox1 || oy0 >= oy1 {
        return ShadowSubrect { pixels: Vec::new(), x0: 0, y0: 0, w: 0, h: 0 };
    }
    let ow = ox1 - ox0;
    let oh = oy1 - oy0;
    let ax_off = (ox0 as isize - cx0) as usize;
    let mut out = vec![0u8; ow * oh * 4];
    let (cr, cg, cb, ca) = (c[0] * 255.0, c[1] * 255.0, c[2] * 255.0, c[3] * 255.0);
    for py in oy0..oy1 {
        let ay = (py as isize - cy0) as usize;
        let arow = &alpha[ay * bw + ax_off..ay * bw + ax_off + ow];
        let orow = &mut out[(py - oy0) * ow * 4..(py - oy0 + 1) * ow * 4];
        for (o, &a) in orow.chunks_exact_mut(4).zip(arow) {
            if a > 0.0 {
                let ac = a.min(1.0);
                o[0] = (cr * ac + 0.5) as u8;
                o[1] = (cg * ac + 0.5) as u8;
                o[2] = (cb * ac + 0.5) as u8;
                o[3] = (ca * ac + 0.5) as u8;
            }
        }
    }
    ShadowSubrect { pixels: out, x0: ox0, y0: oy0, w: ow, h: oh }
}

/// A box blur of window `[i - before, i + after]` divided by `d` along rows
/// (`horizontal`) or columns, with a running sum: O(pixels) whatever `d`.
/// Vertical pass runs row-major with a rolling sum row for sequential cache access and SIMD.
fn box_blur(data: &mut [f32], w: usize, h: usize, before: usize, after: usize, d: usize, horizontal: bool) {
    let inv_d = 1.0 / d as f32;
    if horizontal {
        let mut line = vec![0f32; w];
        for l in 0..h {
            let base = l * w;
            line.copy_from_slice(&data[base..base + w]);
            let dst = &mut data[base..base + w];
            let mut sum = 0f32;
            for &v in line.iter().take(after.min(w)) {
                sum += v;
            }
            for i in 0..w {
                if i + after < w {
                    sum += line[i + after];
                }
                if i > before {
                    sum -= line[i - before - 1];
                }
                dst[i] = sum * inv_d;
            }
        }
    } else {
        let src = data.to_vec();
        let mut sums = vec![0f32; w];
        for sy in 0..after.min(h) {
            let row = &src[sy * w..(sy + 1) * w];
            for (s, &v) in sums.iter_mut().zip(row.iter()) {
                *s += v;
            }
        }
        for y in 0..h {
            if y + after < h {
                let add_row = &src[(y + after) * w..(y + after + 1) * w];
                for (s, &v) in sums.iter_mut().zip(add_row.iter()) {
                    *s += v;
                }
            }
            if y > before {
                let sub_row = &src[(y - before - 1) * w..(y - before) * w];
                for (s, &v) in sums.iter_mut().zip(sub_row.iter()) {
                    *s -= v;
                }
            }
            let dst = &mut data[y * w..(y + 1) * w];
            for (out, &s) in dst.iter_mut().zip(sums.iter()) {
                *out = s * inv_d;
            }
        }
    }
}
