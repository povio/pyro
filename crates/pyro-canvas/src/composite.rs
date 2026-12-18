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
    apply_with_shadow_subrect_clipped(
        dst,
        shadow,
        src,
        src_origin,
        src_stride,
        width,
        height,
        bounds,
        None,
        alpha,
        op,
        mask,
    );
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_with_shadow_subrect_clipped(
    dst: &mut [u8],
    shadow: &ShadowSubrect,
    src: &[u8],
    src_origin: (usize, usize),
    src_stride: usize,
    width: usize,
    height: usize,
    bounds: (usize, usize, usize, usize),
    clip_rect: Option<(usize, usize, usize, usize)>,
    alpha: f32,
    op: Composite,
    mask: Option<&[u8]>,
) {
    let (cx0, cy0, cx1, cy1) = match clip_rect {
        Some((rx0, ry0, rx1, ry1)) => (rx0.min(width), ry0.min(height), rx1.min(width), ry1.min(height)),
        None => (0, 0, width, height),
    };
    if cx0 >= cx1 || cy0 >= cy1 {
        return;
    }
    if is_porter_duff(op) && bounded(op) && mask.is_none() {
        if shadow.w > 0 && shadow.h > 0 {
            let sh_bounds = (
                shadow.x0.min(width),
                shadow.y0.min(height),
                (shadow.x0 + shadow.w).min(width),
                (shadow.y0 + shadow.h).min(height),
            );
            apply_subrect_clipped(
                dst,
                &shadow.pixels,
                (shadow.x0, shadow.y0),
                shadow.w,
                width,
                height,
                sh_bounds,
                clip_rect,
                alpha,
                op,
                None,
            );
        }
        apply_subrect_clipped(dst, src, src_origin, src_stride, width, height, bounds, clip_rect, alpha, op, None);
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
        (bx0.max(cx0), by0.max(cy0), bx1.min(cx1), by1.min(cy1))
    } else {
        (cx0, cy0, cx1, cy1)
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
pub(crate) fn is_porter_duff(op: Composite) -> bool {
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
    apply_subrect_clipped(dst, src, src_origin, src_stride, width, height, bounds, None, alpha, op, mask);
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_subrect_clipped(
    dst: &mut [u8],
    src: &[u8],
    src_origin: (usize, usize),
    src_stride: usize,
    width: usize,
    height: usize,
    bounds: (usize, usize, usize, usize),
    clip_rect: Option<(usize, usize, usize, usize)>,
    alpha: f32,
    op: Composite,
    mask: Option<&[u8]>,
) {
    if op == Composite::Destination {
        return;
    }
    let (cx0, cy0, cx1, cy1) = match clip_rect {
        Some((rx0, ry0, rx1, ry1)) => (rx0.min(width), ry0.min(height), rx1.min(width), ry1.min(height)),
        None => (0, 0, width, height),
    };
    if cx0 >= cx1 || cy0 >= cy1 {
        return;
    }
    let skip_transparent = bounded(op);
    let (x0, y0, x1, y1) = if skip_transparent {
        (bounds.0.max(cx0), bounds.1.max(cy0), bounds.2.min(cx1), bounds.3.min(cy1))
    } else {
        (cx0, cy0, cx1, cy1)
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
        if let Some(m) = mask {
            #[cfg(target_arch = "aarch64")]
            {
                for y in y0..y1 {
                    let d_off = y * width;
                    let s_start = ((y - src_oy) * src_stride + (x0 - src_ox)) * 4;
                    let d_row = &mut dst[(d_off + x0) * 4..(d_off + x1) * 4];
                    let s_row = &src[s_start..s_start + (x1 - x0) * 4];
                    let m_row = &m[d_off + x0..d_off + x1];
                    porter_duff_masked_row_aarch64(d_row, s_row, m_row, alpha_u32 as u8, alpha_full, op);
                }
                return;
            }
        } else {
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
                        let d_off = y * width;
                        let s_start = ((y - src_oy) * src_stride + (x0 - src_ox)) * 4;
                        let d_row = &mut dst[(d_off + x0) * 4..(d_off + x1) * 4];
                        let s_row = &src[s_start..s_start + (x1 - x0) * 4];
                        for (d, s) in d_row.chunks_exact_mut(4).zip(s_row.chunks_exact(4)) {
                            if s[3] != 0 {
                                d.fill(0);
                            }
                        }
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
    if is_integer_separable(op) {
        let alpha_full = (alpha - 1.0).abs() < 1e-6;
        let alpha_u8 = (alpha.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        if let Some(m) = mask {
            for y in y0..y1 {
                let d_off = y * width;
                let s_start = ((y - src_oy) * src_stride + (x0 - src_ox)) * 4;
                let d_row = &mut dst[(d_off + x0) * 4..(d_off + x1) * 4];
                let s_row = &src[s_start..s_start + (x1 - x0) * 4];
                let m_row = &m[d_off + x0..d_off + x1];
                integer_separable_masked_row_aarch64(d_row, s_row, m_row, alpha_u8, alpha_full, op);
            }
        } else {
            for y in y0..y1 {
                let d_off = y * width;
                let s_start = ((y - src_oy) * src_stride + (x0 - src_ox)) * 4;
                let d_row = &mut dst[(d_off + x0) * 4..(d_off + x1) * 4];
                let s_row = &src[s_start..s_start + (x1 - x0) * 4];
                integer_separable_row_aarch64(d_row, s_row, alpha_u8, alpha_full, op);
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

/// Clears every pixel inside `clip` `(cx0..cx1, cy0..cy1)` that lies outside `(x0..x1, y0..y1)`.
#[allow(clippy::too_many_arguments)]
fn clear_outside_rect_in_clip(
    dst: &mut [u8],
    width: usize,
    clip: (usize, usize, usize, usize),
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
) {
    let (cx0, cy0, cx1, cy1) = clip;
    if cx0 >= cx1 || cy0 >= cy1 {
        return;
    }
    if x0 >= x1 || y0 >= y1 {
        for y in cy0..cy1 {
            dst[(y * width + cx0) * 4..(y * width + cx1) * 4].fill(0);
        }
        return;
    }
    for y in cy0..y0 {
        dst[(y * width + cx0) * 4..(y * width + cx1) * 4].fill(0);
    }
    for y in y1..cy1 {
        dst[(y * width + cx0) * 4..(y * width + cx1) * 4].fill(0);
    }
    if x0 > cx0 || x1 < cx1 {
        for y in y0..y1 {
            let base = y * width * 4;
            if x0 > cx0 {
                dst[base + cx0 * 4..base + x0 * 4].fill(0);
            }
            if x1 < cx1 {
                dst[base + x1 * 4..base + cx1 * 4].fill(0);
            }
        }
    }
}

/// Composites a constant premultiplied color `src_premul` (with `alpha` and `op`) directly onto
/// an integer rectangle `bounds` of `dst` (`width` by `height`), clipped to `clip`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn fill_solid_rect_clipped(
    dst: &mut [u8],
    width: usize,
    height: usize,
    bounds: (usize, usize, usize, usize),
    clip: (usize, usize, usize, usize),
    src_premul: [u8; 4],
    alpha: f32,
    op: Composite,
) {
    if op == Composite::Destination {
        return;
    }
    let cx0 = clip.0.min(width);
    let cy0 = clip.1.min(height);
    let cx1 = clip.2.min(width);
    let cy1 = clip.3.min(height);
    if cx0 >= cx1 || cy0 >= cy1 {
        return;
    }
    let x0 = bounds.0.max(cx0).min(cx1);
    let y0 = bounds.1.max(cy0).min(cy1);
    let x1 = bounds.2.max(cx0).min(cx1);
    let y1 = bounds.3.max(cy0).min(cy1);
    if !bounded(op) {
        clear_outside_rect_in_clip(dst, width, (cx0, cy0, cx1, cy1), x0, y0, x1, y1);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
    } else if x0 >= x1 || y0 >= y1 {
        return;
    }
    if is_porter_duff(op) {
        let alpha_full = (alpha - 1.0).abs() < 1e-6;
        let sp = if alpha_full {
            src_premul
        } else {
            let alpha_u32 = (alpha.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
            [
                div255(u32::from(src_premul[0]) * alpha_u32),
                div255(u32::from(src_premul[1]) * alpha_u32),
                div255(u32::from(src_premul[2]) * alpha_u32),
                div255(u32::from(src_premul[3]) * alpha_u32),
            ]
        };
        if bounded(op) && sp[3] == 0 {
            return;
        }
        match op {
            Composite::Copy => {
                let px = u32::from_ne_bytes(sp);
                for y in y0..y1 {
                    let row = &mut dst[(y * width + x0) * 4..(y * width + x1) * 4];
                    bytemuck::cast_slice_mut::<u8, u32>(row).fill(px);
                }
                return;
            }
            Composite::Clear => {
                for y in y0..y1 {
                    dst[(y * width + x0) * 4..(y * width + x1) * 4].fill(0);
                }
                return;
            }
            Composite::SourceOver => {
                if sp[3] == 255 {
                    let px = u32::from_ne_bytes(sp);
                    for y in y0..y1 {
                        let row = &mut dst[(y * width + x0) * 4..(y * width + x1) * 4];
                        bytemuck::cast_slice_mut::<u8, u32>(row).fill(px);
                    }
                    return;
                }
                for y in y0..y1 {
                    let row = &mut dst[(y * width + x0) * 4..(y * width + x1) * 4];
                    source_over_solid_row(row, sp);
                }
                return;
            }
            Composite::Lighter | Composite::PlusLighter => {
                for y in y0..y1 {
                    let row = &mut dst[(y * width + x0) * 4..(y * width + x1) * 4];
                    lighter_solid_row(row, sp);
                }
                return;
            }
            _ => {
                for y in y0..y1 {
                    let row = &mut dst[(y * width + x0) * 4..(y * width + x1) * 4];
                    porter_duff_solid_row(row, sp, op);
                }
                return;
            }
        }
    }
    if is_integer_separable(op) {
        let alpha_full = (alpha - 1.0).abs() < 1e-6;
        let sp = if alpha_full {
            src_premul
        } else {
            let alpha_u32 = (alpha.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
            [
                div255(u32::from(src_premul[0]) * alpha_u32),
                div255(u32::from(src_premul[1]) * alpha_u32),
                div255(u32::from(src_premul[2]) * alpha_u32),
                div255(u32::from(src_premul[3]) * alpha_u32),
            ]
        };
        if sp[3] == 0 {
            return;
        }
        #[cfg(target_arch = "aarch64")]
        {
            for y in y0..y1 {
                let row = &mut dst[(y * width + x0) * 4..(y * width + x1) * 4];
                integer_separable_solid_row_aarch64(row, sp, op);
            }
            return;
        }
    }
    let s_f = [
        unit(src_premul[0]) * alpha,
        unit(src_premul[1]) * alpha,
        unit(src_premul[2]) * alpha,
        unit(src_premul[3]) * alpha,
    ];
    if bounded(op) && src_premul[3] == 0 {
        return;
    }
    #[cfg(target_arch = "aarch64")]
    if is_fast_separable(op) {
        for y in y0..y1 {
            let row = &mut dst[(y * width + x0) * 4..(y * width + x1) * 4];
            separable_blend_solid_row_aarch64(row, s_f, op);
        }
        return;
    }
    for y in y0..y1 {
        let row = &mut dst[(y * width + x0) * 4..(y * width + x1) * 4];
        for d in row.chunks_exact_mut(4) {
            let dv = [unit(d[0]), unit(d[1]), unit(d[2]), unit(d[3])];
            let out = pixel(s_f, dv, op);
            d[0] = byte(out[0]);
            d[1] = byte(out[1]);
            d[2] = byte(out[2]);
            d[3] = byte(out[3]);
        }
    }
}

/// Blits a `copy_w` by `copy_h` rectangle from `(src_x, src_y)` in `src` (stride `src_w`) onto
/// `(dst_x, dst_y)` in `dst` (`dst_w` by `dst_h`), clipped to `clip`, using `alpha` and `op`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn blit_rect_clipped(
    dst: &mut [u8],
    dst_w: usize,
    dst_h: usize,
    dst_xy: (usize, usize),
    clip: (usize, usize, usize, usize),
    src: &[u8],
    src_w: usize,
    src_xy: (usize, usize),
    copy_w: usize,
    copy_h: usize,
    alpha: f32,
    op: Composite,
) {
    if op == Composite::Destination {
        return;
    }
    let cx0 = clip.0.min(dst_w);
    let cy0 = clip.1.min(dst_h);
    let cx1 = clip.2.min(dst_w);
    let cy1 = clip.3.min(dst_h);
    if cx0 >= cx1 || cy0 >= cy1 {
        return;
    }
    let dx0 = dst_xy.0.max(cx0).min(cx1);
    let dy0 = dst_xy.1.max(cy0).min(cy1);
    let dx1 = (dst_xy.0 + copy_w).max(cx0).min(cx1);
    let dy1 = (dst_xy.1 + copy_h).max(cy0).min(cy1);
    if !bounded(op) {
        clear_outside_rect_in_clip(dst, dst_w, (cx0, cy0, cx1, cy1), dx0, dy0, dx1, dy1);
        if dx0 >= dx1 || dy0 >= dy1 {
            return;
        }
    } else if dx0 >= dx1 || dy0 >= dy1 {
        return;
    }
    let bw = dx1 - dx0;
    let sx0 = src_xy.0 + (dx0 - dst_xy.0);
    let sy0 = src_xy.1 + (dy0 - dst_xy.1);
    if is_porter_duff(op) {
        let alpha_full = (alpha - 1.0).abs() < 1e-6;
        let alpha_u32 = (alpha.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
        match op {
            Composite::Copy if alpha_full => {
                for row in 0..(dy1 - dy0) {
                    let d_off = ((dy0 + row) * dst_w + dx0) * 4;
                    let s_off = ((sy0 + row) * src_w + sx0) * 4;
                    dst[d_off..d_off + bw * 4].copy_from_slice(&src[s_off..s_off + bw * 4]);
                }
                return;
            }
            Composite::Clear if alpha_full => {
                for row in 0..(dy1 - dy0) {
                    let d_off = ((dy0 + row) * dst_w + dx0) * 4;
                    dst[d_off..d_off + bw * 4].fill(0);
                }
                return;
            }
            Composite::SourceOver if alpha_full => {
                for row in 0..(dy1 - dy0) {
                    let d_off = ((dy0 + row) * dst_w + dx0) * 4;
                    let s_off = ((sy0 + row) * src_w + sx0) * 4;
                    source_over_row(&mut dst[d_off..d_off + bw * 4], &src[s_off..s_off + bw * 4]);
                }
                return;
            }
            Composite::Lighter | Composite::PlusLighter if alpha_full => {
                for row in 0..(dy1 - dy0) {
                    let d_off = ((dy0 + row) * dst_w + dx0) * 4;
                    let s_off = ((sy0 + row) * src_w + sx0) * 4;
                    lighter_row(&mut dst[d_off..d_off + bw * 4], &src[s_off..s_off + bw * 4]);
                }
                return;
            }
            _ => {
                #[cfg(target_arch = "aarch64")]
                if op != Composite::Copy && op != Composite::Clear && op != Composite::Lighter && op != Composite::PlusLighter {
                    for row in 0..(dy1 - dy0) {
                        let d_off = ((dy0 + row) * dst_w + dx0) * 4;
                        let s_off = ((sy0 + row) * src_w + sx0) * 4;
                        porter_duff_row_aarch64(
                            &mut dst[d_off..d_off + bw * 4],
                            &src[s_off..s_off + bw * 4],
                            alpha_u32 as u8,
                            alpha_full,
                            op,
                        );
                    }
                    return;
                }
            }
        }
        let skip_transparent = bounded(op);
        for row in 0..(dy1 - dy0) {
            let d_off = ((dy0 + row) * dst_w + dx0) * 4;
            let s_off = ((sy0 + row) * src_w + sx0) * 4;
            let d_row = &mut dst[d_off..d_off + bw * 4];
            let s_row = &src[s_off..s_off + bw * 4];
            for (d, s) in d_row.chunks_exact_mut(4).zip(s_row.chunks_exact(4)) {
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
        return;
    }
    #[cfg(target_arch = "aarch64")]
    if is_integer_separable(op) {
        let alpha_full = (alpha - 1.0).abs() < 1e-6;
        let alpha_u8 = (alpha.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        for row in 0..(dy1 - dy0) {
            let d_off = ((dy0 + row) * dst_w + dx0) * 4;
            let s_off = ((sy0 + row) * src_w + sx0) * 4;
            integer_separable_row_aarch64(
                &mut dst[d_off..d_off + bw * 4],
                &src[s_off..s_off + bw * 4],
                alpha_u8,
                alpha_full,
                op,
            );
        }
        return;
    }
    #[cfg(target_arch = "aarch64")]
    if is_fast_separable(op) {
        for row in 0..(dy1 - dy0) {
            let d_off = ((dy0 + row) * dst_w + dx0) * 4;
            let s_off = ((sy0 + row) * src_w + sx0) * 4;
            separable_blend_row_aarch64(&mut dst[d_off..d_off + bw * 4], &src[s_off..s_off + bw * 4], alpha, op);
        }
        return;
    }
    let skip_transparent = bounded(op);
    for row in 0..(dy1 - dy0) {
        let d_off = ((dy0 + row) * dst_w + dx0) * 4;
        let s_off = ((sy0 + row) * src_w + sx0) * 4;
        let d_row = &mut dst[d_off..d_off + bw * 4];
        let s_row = &src[s_off..s_off + bw * 4];
        for (d, s) in d_row.chunks_exact_mut(4).zip(s_row.chunks_exact(4)) {
            if skip_transparent && s[3] == 0 {
                continue;
            }
            let sv = [unit(s[0]) * alpha, unit(s[1]) * alpha, unit(s[2]) * alpha, unit(s[3]) * alpha];
            let dv = [unit(d[0]), unit(d[1]), unit(d[2]), unit(d[3])];
            let out = pixel(sv, dv, op);
            d[0] = byte(out[0]);
            d[1] = byte(out[1]);
            d[2] = byte(out[2]);
            d[3] = byte(out[3]);
        }
    }
}

#[inline]
fn source_over_solid_row(d_row: &mut [u8], sp: [u8; 4]) {
    let mut offset = 0;
    #[cfg(target_arch = "aarch64")]
    {
        let chunks = d_row.len() / 64;
        if chunks > 0 {
            // SAFETY: `chunks * 64 <= d_row.len()`, pointer valid for 64-byte reads/writes.
            unsafe {
                source_over_solid_row_neon(d_row.as_mut_ptr(), chunks, sp);
            }
            offset = chunks * 64;
        }
    }
    let inv = u32::from(255 - sp[3]);
    for d in d_row[offset..].chunks_exact_mut(4) {
        d[0] = sp[0].saturating_add(div255(u32::from(d[0]) * inv));
        d[1] = sp[1].saturating_add(div255(u32::from(d[1]) * inv));
        d[2] = sp[2].saturating_add(div255(u32::from(d[2]) * inv));
        d[3] = sp[3].saturating_add(div255(u32::from(d[3]) * inv));
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn source_over_solid_row_neon(mut dst: *mut u8, chunks: usize, sp: [u8; 4]) {
    use std::arch::aarch64::*;
    #[target_feature(enable = "neon")]
    #[inline]
    unsafe fn blend_16(d: uint8x16_t, s: uint8x16_t, inv: uint8x8_t, c128: uint16x8_t) -> uint8x16_t {
        let t_lo = vaddq_u16(vmull_u8(vget_low_u8(d), inv), c128);
        let r_lo = vshrn_n_u16::<8>(vaddq_u16(t_lo, vshrq_n_u16::<8>(t_lo)));
        let t_hi = vaddq_u16(vmull_u8(vget_high_u8(d), inv), c128);
        let r_hi = vshrn_n_u16::<8>(vaddq_u16(t_hi, vshrq_n_u16::<8>(t_hi)));
        vqaddq_u8(s, vcombine_u8(r_lo, r_hi))
    }
    unsafe {
        let s = vreinterpretq_u8_u32(vdupq_n_u32(u32::from_ne_bytes(sp)));
        let inv = vdup_n_u8(255 - sp[3]);
        let c128 = vdupq_n_u16(128);
        for _ in 0..chunks {
            let d0 = vld1q_u8(dst);
            let d1 = vld1q_u8(dst.add(16));
            let d2 = vld1q_u8(dst.add(32));
            let d3 = vld1q_u8(dst.add(48));
            vst1q_u8(dst, blend_16(d0, s, inv, c128));
            vst1q_u8(dst.add(16), blend_16(d1, s, inv, c128));
            vst1q_u8(dst.add(32), blend_16(d2, s, inv, c128));
            vst1q_u8(dst.add(48), blend_16(d3, s, inv, c128));
            dst = dst.add(64);
        }
    }
}

#[inline]
fn lighter_solid_row(d_row: &mut [u8], sp: [u8; 4]) {
    let mut offset = 0;
    #[cfg(target_arch = "aarch64")]
    {
        let chunks = d_row.len() / 64;
        if chunks > 0 {
            // SAFETY: `chunks * 64 <= d_row.len()`, pointer valid for 64-byte reads/writes.
            unsafe {
                lighter_solid_row_neon(d_row.as_mut_ptr(), chunks, sp);
            }
            offset = chunks * 64;
        }
    }
    for d in d_row[offset..].chunks_exact_mut(4) {
        d[0] = d[0].saturating_add(sp[0]);
        d[1] = d[1].saturating_add(sp[1]);
        d[2] = d[2].saturating_add(sp[2]);
        d[3] = d[3].saturating_add(sp[3]);
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn lighter_solid_row_neon(mut dst: *mut u8, chunks: usize, sp: [u8; 4]) {
    use std::arch::aarch64::*;
    unsafe {
        let s = vreinterpretq_u8_u32(vdupq_n_u32(u32::from_ne_bytes(sp)));
        for _ in 0..chunks {
            vst1q_u8(dst, vqaddq_u8(vld1q_u8(dst), s));
            vst1q_u8(dst.add(16), vqaddq_u8(vld1q_u8(dst.add(16)), s));
            vst1q_u8(dst.add(32), vqaddq_u8(vld1q_u8(dst.add(32)), s));
            vst1q_u8(dst.add(48), vqaddq_u8(vld1q_u8(dst.add(48)), s));
            dst = dst.add(64);
        }
    }
}

#[inline]
fn porter_duff_solid_row(d_row: &mut [u8], sp: [u8; 4], op: Composite) {
    let mut offset = 0;
    #[cfg(target_arch = "aarch64")]
    {
        let chunks = d_row.len() / 64;
        if chunks > 0 {
            // SAFETY: `chunks * 64 <= d_row.len()`, pointer valid for 64-byte reads/writes.
            unsafe {
                porter_duff_solid_row_neon(d_row.as_mut_ptr(), chunks, sp, op);
            }
            offset = chunks * 64;
        }
    }
    for d in d_row[offset..].chunks_exact_mut(4) {
        let out = pixel_u8(sp, [d[0], d[1], d[2], d[3]], op);
        d.copy_from_slice(&out);
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn porter_duff_solid_row_neon(mut dst: *mut u8, chunks: usize, sp: [u8; 4], op: Composite) {
    use std::arch::aarch64::*;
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
        let c128 = vdupq_n_u16(128);
        let max_val = vdupq_n_u16(65025);
        let s0 = vdupq_n_u8(sp[0]);
        let s1 = vdupq_n_u8(sp[1]);
        let s2 = vdupq_n_u8(sp[2]);
        let sa = vdupq_n_u8(sp[3]);
        let inv_sa = vdupq_n_u8(255 - sp[3]);
        for _ in 0..chunks {
            let d = vld4q_u8(dst);
            let da = d.3;
            let (fa, fb) = match op {
                Composite::SourceIn => (da, v0_q8),
                Composite::SourceOut => (vsubq_u8(v255_q8, da), v0_q8),
                Composite::SourceAtop => (da, inv_sa),
                Composite::DestinationOver => (vsubq_u8(v255_q8, da), v255_q8),
                Composite::DestinationIn => (v0_q8, sa),
                Composite::DestinationOut => (v0_q8, inv_sa),
                Composite::DestinationAtop => (vsubq_u8(v255_q8, da), sa),
                Composite::Xor => (vsubq_u8(v255_q8, da), inv_sa),
                _ => unreachable!(),
            };
            let out = uint8x16x4_t(
                blend_chan_vec(s0, d.0, fa, fb, c128, max_val),
                blend_chan_vec(s1, d.1, fa, fb, c128, max_val),
                blend_chan_vec(s2, d.2, fa, fb, c128, max_val),
                blend_chan_vec(sa, d.3, fa, fb, c128, max_val),
            );
            vst4q_u8(dst, out);
            dst = dst.add(64);
        }
    }
}

#[cfg(target_arch = "aarch64")]
#[inline]
fn separable_blend_solid_row_aarch64(d_row: &mut [u8], s_f: [f32; 4], op: Composite) {
    let mut offset = 0;
    let chunks = d_row.len() / 32;
    if chunks > 0 {
        // SAFETY: `chunks * 32 <= d_row.len()`, pointer valid for 32-byte reads/writes.
        unsafe {
            separable_blend_solid_row_neon(d_row.as_mut_ptr(), chunks, s_f, op);
        }
        offset = chunks * 32;
    }
    for d in d_row[offset..].chunks_exact_mut(4) {
        let dv = [unit(d[0]), unit(d[1]), unit(d[2]), unit(d[3])];
        let out = blend(s_f, dv, op);
        d[0] = byte(out[0]);
        d[1] = byte(out[1]);
        d[2] = byte(out[2]);
        d[3] = byte(out[3]);
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn separable_blend_solid_row_neon(mut dst: *mut u8, chunks: usize, s_f: [f32; 4], op: Composite) {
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
    unsafe {
        let inv255 = vdupq_n_f32(1.0 / 255.0);
        let zero = vdupq_n_f32(0.0);
        let one = vdupq_n_f32(1.0);
        let two = vdupq_n_f32(2.0);
        let v255 = vdupq_n_f32(255.0);
        let half = vdupq_n_f32(0.5);
        let sr = vdupq_n_f32(s_f[0]);
        let sg = vdupq_n_f32(s_f[1]);
        let sb = vdupq_n_f32(s_f[2]);
        let sa = vdupq_n_f32(s_f[3]);
        let inv_sa = vdupq_n_f32(1.0 - s_f[3]);

        for _ in 0..chunks {
            let d = vld4_u8(dst);
            let (dr_lo, dr_hi) = load_f32x4(d.0, inv255);
            let (dg_lo, dg_hi) = load_f32x4(d.1, inv255);
            let (db_lo, db_hi) = load_f32x4(d.2, inv255);
            let (da_lo, da_hi) = load_f32x4(d.3, inv255);
            let inv_da_lo = vsubq_f32(one, da_lo);
            let inv_da_hi = vsubq_f32(one, da_hi);

            let or_lo = blend_chan_neon(sr, dr_lo, sa, da_lo, inv_sa, inv_da_lo, two, op);
            let or_hi = blend_chan_neon(sr, dr_hi, sa, da_hi, inv_sa, inv_da_hi, two, op);
            let og_lo = blend_chan_neon(sg, dg_lo, sa, da_lo, inv_sa, inv_da_lo, two, op);
            let og_hi = blend_chan_neon(sg, dg_hi, sa, da_hi, inv_sa, inv_da_hi, two, op);
            let ob_lo = blend_chan_neon(sb, db_lo, sa, da_lo, inv_sa, inv_da_lo, two, op);
            let ob_hi = blend_chan_neon(sb, db_hi, sa, da_hi, inv_sa, inv_da_hi, two, op);
            let oa_lo = vfmaq_f32(sa, da_lo, inv_sa);
            let oa_hi = vfmaq_f32(sa, da_hi, inv_sa);

            let out = uint8x8x4_t(
                store_u8x8(or_lo, or_hi, zero, one, v255, half),
                store_u8x8(og_lo, og_hi, zero, one, v255, half),
                store_u8x8(ob_lo, ob_hi, zero, one, v255, half),
                store_u8x8(oa_lo, oa_hi, zero, one, v255, half),
            );
            vst4_u8(dst, out);
            dst = dst.add(32);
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
        c128: uint16x8_t,
    ) -> uint8x16_t {
        let t_lo = vaddq_u16(vmull_u8(vget_low_u8(dc), vget_low_u8(inv)), c128);
        let r_lo = vshrn_n_u16::<8>(vaddq_u16(t_lo, vshrq_n_u16::<8>(t_lo)));
        let t_hi = vaddq_u16(vmull_u8(vget_high_u8(dc), vget_high_u8(inv)), c128);
        let r_hi = vshrn_n_u16::<8>(vaddq_u16(t_hi, vshrq_n_u16::<8>(t_hi)));
        vqaddq_u8(sc, vcombine_u8(r_lo, r_hi))
    }

    unsafe {
        let v255_q8 = vdupq_n_u8(255);
        let c128 = vdupq_n_u16(128);

        for _ in 0..chunks {
            let s = vld4q_u8(src);
            if vmaxvq_u8(s.3) != 0 {
                if vminvq_u8(s.3) == 255 {
                    vst4q_u8(dst, s);
                } else {
                    let d = vld4q_u8(dst);
                    let inv = vsubq_u8(v255_q8, s.3);
                    let out = uint8x16x4_t(
                        blend_chan(s.0, d.0, inv, c128),
                        blend_chan(s.1, d.1, inv, c128),
                        blend_chan(s.2, d.2, inv, c128),
                        blend_chan(s.3, d.3, inv, c128),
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
fn is_integer_separable(op: Composite) -> bool {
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
#[target_feature(enable = "neon")]
#[inline]
unsafe fn div255_u16x16_neon(
    x_lo: std::arch::aarch64::uint16x8_t,
    x_hi: std::arch::aarch64::uint16x8_t,
    c128: std::arch::aarch64::uint16x8_t,
    max_val: std::arch::aarch64::uint16x8_t,
) -> std::arch::aarch64::uint8x16_t {
    use std::arch::aarch64::*;
    let t_lo = vaddq_u16(vminq_u16(x_lo, max_val), c128);
    let r_lo = vshrn_n_u16::<8>(vaddq_u16(t_lo, vshrq_n_u16::<8>(t_lo)));
    let t_hi = vaddq_u16(vminq_u16(x_hi, max_val), c128);
    let r_hi = vshrn_n_u16::<8>(vaddq_u16(t_hi, vshrq_n_u16::<8>(t_hi)));
    vcombine_u8(r_lo, r_hi)
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
#[inline]
#[allow(clippy::too_many_arguments)]
unsafe fn integer_sep_chan_neon(
    sc: std::arch::aarch64::uint8x16_t,
    dc: std::arch::aarch64::uint8x16_t,
    sa: std::arch::aarch64::uint8x16_t,
    da: std::arch::aarch64::uint8x16_t,
    inv_sa: std::arch::aarch64::uint8x16_t,
    inv_da: std::arch::aarch64::uint8x16_t,
    v255: std::arch::aarch64::uint8x16_t,
    c128: std::arch::aarch64::uint16x8_t,
    max_val: std::arch::aarch64::uint16x8_t,
    op: Composite,
) -> std::arch::aarch64::uint8x16_t {
    use std::arch::aarch64::*;
    unsafe {
        let (sc_lo, sc_hi) = (vget_low_u8(sc), vget_high_u8(sc));
        let (dc_lo, dc_hi) = (vget_low_u8(dc), vget_high_u8(dc));
        match op {
            Composite::Screen => {
                let inv_sc = vsubq_u8(v255, sc);
                let t_lo = vaddq_u16(vmull_u8(dc_lo, vget_low_u8(inv_sc)), c128);
                let r_lo = vshrn_n_u16::<8>(vaddq_u16(t_lo, vshrq_n_u16::<8>(t_lo)));
                let t_hi = vaddq_u16(vmull_u8(dc_hi, vget_high_u8(inv_sc)), c128);
                let r_hi = vshrn_n_u16::<8>(vaddq_u16(t_hi, vshrq_n_u16::<8>(t_hi)));
                vqaddq_u8(sc, vcombine_u8(r_lo, r_hi))
            }
            Composite::Exclusion => {
                let inv_sc = vsubq_u8(v255, sc);
                let inv_dc = vsubq_u8(v255, dc);
                let x_lo = vqaddq_u16(vmull_u8(sc_lo, vget_low_u8(inv_dc)), vmull_u8(dc_lo, vget_low_u8(inv_sc)));
                let x_hi = vqaddq_u16(vmull_u8(sc_hi, vget_high_u8(inv_dc)), vmull_u8(dc_hi, vget_high_u8(inv_sc)));
                div255_u16x16_neon(x_lo, x_hi, c128, max_val)
            }
            Composite::Multiply => {
                let base_lo = vqaddq_u16(vmull_u8(sc_lo, vget_low_u8(inv_da)), vmull_u8(dc_lo, vget_low_u8(inv_sa)));
                let base_hi = vqaddq_u16(vmull_u8(sc_hi, vget_high_u8(inv_da)), vmull_u8(dc_hi, vget_high_u8(inv_sa)));
                let x_lo = vqaddq_u16(base_lo, vmull_u8(sc_lo, dc_lo));
                let x_hi = vqaddq_u16(base_hi, vmull_u8(sc_hi, dc_hi));
                div255_u16x16_neon(x_lo, x_hi, c128, max_val)
            }
            Composite::Darken => {
                let base_lo = vqaddq_u16(vmull_u8(sc_lo, vget_low_u8(inv_da)), vmull_u8(dc_lo, vget_low_u8(inv_sa)));
                let base_hi = vqaddq_u16(vmull_u8(sc_hi, vget_high_u8(inv_da)), vmull_u8(dc_hi, vget_high_u8(inv_sa)));
                let m_lo = vminq_u16(vmull_u8(sc_lo, vget_low_u8(da)), vmull_u8(dc_lo, vget_low_u8(sa)));
                let m_hi = vminq_u16(vmull_u8(sc_hi, vget_high_u8(da)), vmull_u8(dc_hi, vget_high_u8(sa)));
                div255_u16x16_neon(vqaddq_u16(base_lo, m_lo), vqaddq_u16(base_hi, m_hi), c128, max_val)
            }
            Composite::Lighten => {
                let base_lo = vqaddq_u16(vmull_u8(sc_lo, vget_low_u8(inv_da)), vmull_u8(dc_lo, vget_low_u8(inv_sa)));
                let base_hi = vqaddq_u16(vmull_u8(sc_hi, vget_high_u8(inv_da)), vmull_u8(dc_hi, vget_high_u8(inv_sa)));
                let m_lo = vmaxq_u16(vmull_u8(sc_lo, vget_low_u8(da)), vmull_u8(dc_lo, vget_low_u8(sa)));
                let m_hi = vmaxq_u16(vmull_u8(sc_hi, vget_high_u8(da)), vmull_u8(dc_hi, vget_high_u8(sa)));
                div255_u16x16_neon(vqaddq_u16(base_lo, m_lo), vqaddq_u16(base_hi, m_hi), c128, max_val)
            }
            Composite::Difference => {
                let base_lo = vqaddq_u16(vmull_u8(sc_lo, vget_low_u8(inv_da)), vmull_u8(dc_lo, vget_low_u8(inv_sa)));
                let base_hi = vqaddq_u16(vmull_u8(sc_hi, vget_high_u8(inv_da)), vmull_u8(dc_hi, vget_high_u8(inv_sa)));
                let m_lo = vabdq_u16(vmull_u8(dc_lo, vget_low_u8(sa)), vmull_u8(sc_lo, vget_low_u8(da)));
                let m_hi = vabdq_u16(vmull_u8(dc_hi, vget_high_u8(sa)), vmull_u8(sc_hi, vget_high_u8(da)));
                div255_u16x16_neon(vqaddq_u16(base_lo, m_lo), vqaddq_u16(base_hi, m_hi), c128, max_val)
            }
            _ => unreachable!(),
        }
    }
}

#[cfg(target_arch = "aarch64")]
#[inline]
fn integer_separable_solid_row_aarch64(d_row: &mut [u8], sp: [u8; 4], op: Composite) {
    let mut offset = 0;
    let chunks = d_row.len() / 64;
    if chunks > 0 {
        // SAFETY: `chunks * 64 <= d_row.len()`, pointer valid for 64-byte reads/writes.
        unsafe {
            integer_separable_solid_row_neon(d_row.as_mut_ptr(), chunks, sp, op);
        }
        offset = chunks * 64;
    }
    let s_f = [unit(sp[0]), unit(sp[1]), unit(sp[2]), unit(sp[3])];
    for d in d_row[offset..].chunks_exact_mut(4) {
        let dv = [unit(d[0]), unit(d[1]), unit(d[2]), unit(d[3])];
        let out = blend(s_f, dv, op);
        d[0] = byte(out[0]);
        d[1] = byte(out[1]);
        d[2] = byte(out[2]);
        d[3] = byte(out[3]);
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn integer_separable_solid_row_neon(mut dst: *mut u8, chunks: usize, sp: [u8; 4], op: Composite) {
    use std::arch::aarch64::*;
    unsafe {
        let v255 = vdupq_n_u8(255);
        let c128 = vdupq_n_u16(128);
        let max_val = vdupq_n_u16(65025);
        let sr = vdupq_n_u8(sp[0]);
        let sg = vdupq_n_u8(sp[1]);
        let sb = vdupq_n_u8(sp[2]);
        let sa = vdupq_n_u8(sp[3]);
        let inv_sa = vdupq_n_u8(255 - sp[3]);
        for _ in 0..chunks {
            let d = vld4q_u8(dst);
            let da = d.3;
            let inv_da = vsubq_u8(v255, da);
            let or = integer_sep_chan_neon(sr, d.0, sa, da, inv_sa, inv_da, v255, c128, max_val, op);
            let og = integer_sep_chan_neon(sg, d.1, sa, da, inv_sa, inv_da, v255, c128, max_val, op);
            let ob = integer_sep_chan_neon(sb, d.2, sa, da, inv_sa, inv_da, v255, c128, max_val, op);
            let t_lo = vaddq_u16(vmull_u8(vget_low_u8(da), vget_low_u8(inv_sa)), c128);
            let r_lo = vshrn_n_u16::<8>(vaddq_u16(t_lo, vshrq_n_u16::<8>(t_lo)));
            let t_hi = vaddq_u16(vmull_u8(vget_high_u8(da), vget_high_u8(inv_sa)), c128);
            let r_hi = vshrn_n_u16::<8>(vaddq_u16(t_hi, vshrq_n_u16::<8>(t_hi)));
            let oa = vqaddq_u8(sa, vcombine_u8(r_lo, r_hi));
            vst4q_u8(dst, uint8x16x4_t(or, og, ob, oa));
            dst = dst.add(64);
        }
    }
}

#[cfg(target_arch = "aarch64")]
#[inline]
fn integer_separable_row_aarch64(d_row: &mut [u8], s_row: &[u8], alpha_u8: u8, alpha_full: bool, op: Composite) {
    let mut offset = 0;
    let chunks = d_row.len() / 64;
    if chunks > 0 {
        // SAFETY: `chunks * 64 <= d_row.len() == s_row.len()`, pointers valid for 64-byte reads/writes.
        unsafe {
            integer_separable_row_neon(d_row.as_mut_ptr(), s_row.as_ptr(), chunks, alpha_u8, alpha_full, op);
        }
        offset = chunks * 64;
    }
    let alpha = f32::from(alpha_u8) * (1.0 / 255.0);
    for (d, s) in d_row[offset..].chunks_exact_mut(4).zip(s_row[offset..].chunks_exact(4)) {
        if s[3] == 0 {
            continue;
        }
        let sv = if alpha_full {
            [unit(s[0]), unit(s[1]), unit(s[2]), unit(s[3])]
        } else {
            [unit(s[0]) * alpha, unit(s[1]) * alpha, unit(s[2]) * alpha, unit(s[3]) * alpha]
        };
        let dv = [unit(d[0]), unit(d[1]), unit(d[2]), unit(d[3])];
        let out = blend(sv, dv, op);
        for k in 0..4 {
            d[k] = byte(out[k]);
        }
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn integer_separable_row_neon(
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
    unsafe {
        let v255 = vdupq_n_u8(255);
        let c128 = vdupq_n_u16(128);
        let max_val = vdupq_n_u16(65025);
        let alpha_8 = vdup_n_u8(alpha_u8);
        for _ in 0..chunks {
            let mut s = vld4q_u8(src);
            if vmaxvq_u8(s.3) != 0 {
                if !alpha_full {
                    s.0 = scale_chan(s.0, alpha_8, c128);
                    s.1 = scale_chan(s.1, alpha_8, c128);
                    s.2 = scale_chan(s.2, alpha_8, c128);
                    s.3 = scale_chan(s.3, alpha_8, c128);
                }
                let d = vld4q_u8(dst);
                let sa = s.3;
                let da = d.3;
                let inv_sa = vsubq_u8(v255, sa);
                let inv_da = vsubq_u8(v255, da);
                let or = integer_sep_chan_neon(s.0, d.0, sa, da, inv_sa, inv_da, v255, c128, max_val, op);
                let og = integer_sep_chan_neon(s.1, d.1, sa, da, inv_sa, inv_da, v255, c128, max_val, op);
                let ob = integer_sep_chan_neon(s.2, d.2, sa, da, inv_sa, inv_da, v255, c128, max_val, op);
                let t_lo = vaddq_u16(vmull_u8(vget_low_u8(da), vget_low_u8(inv_sa)), c128);
                let r_lo = vshrn_n_u16::<8>(vaddq_u16(t_lo, vshrq_n_u16::<8>(t_lo)));
                let t_hi = vaddq_u16(vmull_u8(vget_high_u8(da), vget_high_u8(inv_sa)), c128);
                let r_hi = vshrn_n_u16::<8>(vaddq_u16(t_hi, vshrq_n_u16::<8>(t_hi)));
                let oa = vqaddq_u8(sa, vcombine_u8(r_lo, r_hi));
                vst4q_u8(dst, uint8x16x4_t(or, og, ob, oa));
            }
            src = src.add(64);
            dst = dst.add(64);
        }
    }
}

#[cfg(target_arch = "aarch64")]
#[inline]
fn porter_duff_masked_row_aarch64(
    d_row: &mut [u8],
    s_row: &[u8],
    m_row: &[u8],
    alpha_u8: u8,
    alpha_full: bool,
    op: Composite,
) {
    let mut offset = 0usize;
    let chunks = m_row.len() / 16;
    if chunks > 0 {
        // SAFETY: `chunks * 16 <= m_row.len()`, `chunks * 64 <= d_row.len() == s_row.len()`.
        unsafe {
            porter_duff_masked_row_neon(d_row.as_mut_ptr(), s_row.as_ptr(), m_row.as_ptr(), chunks, alpha_u8, alpha_full, op);
        }
        offset = chunks * 16;
    }
    let alpha_u32 = u32::from(alpha_u8);
    let skip_transparent = bounded(op);
    for (i, (d, s)) in d_row[offset * 4..].chunks_exact_mut(4).zip(s_row[offset * 4..].chunks_exact(4)).enumerate() {
        let m = m_row[offset + i];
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

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn porter_duff_masked_row_neon(
    mut dst: *mut u8,
    mut src: *const u8,
    mut mask: *const u8,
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
            let m = vld1q_u8(mask);
            if vmaxvq_u8(m) != 0 {
                let mut s = vld4q_u8(src);
                if !(skip_transparent && vmaxvq_u8(s.3) == 0) {
                    let s_zero = vceqq_u8(s.3, v0_q8);
                    if !alpha_full {
                        s.0 = scale_chan(s.0, alpha_8, c128);
                        s.1 = scale_chan(s.1, alpha_8, c128);
                        s.2 = scale_chan(s.2, alpha_8, c128);
                        s.3 = scale_chan(s.3, alpha_8, c128);
                    }
                    let d = vld4q_u8(dst);
                    let out = match op {
                        Composite::Copy => s,
                        Composite::Clear => uint8x16x4_t(
                            vbslq_u8(s_zero, d.0, v0_q8),
                            vbslq_u8(s_zero, d.1, v0_q8),
                            vbslq_u8(s_zero, d.2, v0_q8),
                            vbslq_u8(s_zero, d.3, v0_q8),
                        ),
                        Composite::Lighter | Composite::PlusLighter => uint8x16x4_t(
                            vqaddq_u8(s.0, d.0),
                            vqaddq_u8(s.1, d.1),
                            vqaddq_u8(s.2, d.2),
                            vqaddq_u8(s.3, d.3),
                        ),
                        _ => {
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
                            uint8x16x4_t(
                                blend_chan_vec(s.0, d.0, fa, fb, c128, max_val),
                                blend_chan_vec(s.1, d.1, fa, fb, c128, max_val),
                                blend_chan_vec(s.2, d.2, fa, fb, c128, max_val),
                                blend_chan_vec(s.3, d.3, fa, fb, c128, max_val),
                            )
                        }
                    };
                    if vminvq_u8(m) == 255 {
                        vst4q_u8(dst, out);
                    } else {
                        let inv_m = vsubq_u8(v255_q8, m);
                        let res = uint8x16x4_t(
                            blend_chan_vec(out.0, d.0, m, inv_m, c128, max_val),
                            blend_chan_vec(out.1, d.1, m, inv_m, c128, max_val),
                            blend_chan_vec(out.2, d.2, m, inv_m, c128, max_val),
                            blend_chan_vec(out.3, d.3, m, inv_m, c128, max_val),
                        );
                        vst4q_u8(dst, res);
                    }
                }
            }
            src = src.add(64);
            dst = dst.add(64);
            mask = mask.add(16);
        }
    }
}

#[cfg(target_arch = "aarch64")]
#[inline]
fn integer_separable_masked_row_aarch64(
    d_row: &mut [u8],
    s_row: &[u8],
    m_row: &[u8],
    alpha_u8: u8,
    alpha_full: bool,
    op: Composite,
) {
    let mut offset = 0usize;
    let chunks = m_row.len() / 16;
    if chunks > 0 {
        // SAFETY: `chunks * 16 <= m_row.len()`, `chunks * 64 <= d_row.len() == s_row.len()`.
        unsafe {
            integer_separable_masked_row_neon(
                d_row.as_mut_ptr(),
                s_row.as_ptr(),
                m_row.as_ptr(),
                chunks,
                alpha_u8,
                alpha_full,
                op,
            );
        }
        offset = chunks * 16;
    }
    let alpha = f32::from(alpha_u8) * (1.0 / 255.0);
    for (i, (d, s)) in d_row[offset * 4..].chunks_exact_mut(4).zip(s_row[offset * 4..].chunks_exact(4)).enumerate() {
        let m = m_row[offset + i];
        if m == 0 || s[3] == 0 {
            continue;
        }
        let sv = if alpha_full {
            [unit(s[0]), unit(s[1]), unit(s[2]), unit(s[3])]
        } else {
            [unit(s[0]) * alpha, unit(s[1]) * alpha, unit(s[2]) * alpha, unit(s[3]) * alpha]
        };
        let dv = [unit(d[0]), unit(d[1]), unit(d[2]), unit(d[3])];
        let out = blend(sv, dv, op);
        if m == 255 {
            for k in 0..4 {
                d[k] = byte(out[k]);
            }
        } else {
            let mf = unit(m);
            for k in 0..4 {
                d[k] = byte(dv[k] + (out[k] - dv[k]) * mf);
            }
        }
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn integer_separable_masked_row_neon(
    mut dst: *mut u8,
    mut src: *const u8,
    mut mask: *const u8,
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
    unsafe fn lerp_chan(
        oc: uint8x16_t,
        dc: uint8x16_t,
        m: uint8x16_t,
        inv_m: uint8x16_t,
        c128: uint16x8_t,
        max_val: uint16x8_t,
    ) -> uint8x16_t {
        let x_lo = vqaddq_u16(vmull_u8(vget_low_u8(oc), vget_low_u8(m)), vmull_u8(vget_low_u8(dc), vget_low_u8(inv_m)));
        let x_hi = vqaddq_u16(vmull_u8(vget_high_u8(oc), vget_high_u8(m)), vmull_u8(vget_high_u8(dc), vget_high_u8(inv_m)));
        unsafe { div255_u16x16_neon(x_lo, x_hi, c128, max_val) }
    }
    unsafe {
        let v255 = vdupq_n_u8(255);
        let c128 = vdupq_n_u16(128);
        let max_val = vdupq_n_u16(65025);
        let alpha_8 = vdup_n_u8(alpha_u8);
        for _ in 0..chunks {
            let m = vld1q_u8(mask);
            if vmaxvq_u8(m) != 0 {
                let mut s = vld4q_u8(src);
                if vmaxvq_u8(s.3) != 0 {
                    if !alpha_full {
                        s.0 = scale_chan(s.0, alpha_8, c128);
                        s.1 = scale_chan(s.1, alpha_8, c128);
                        s.2 = scale_chan(s.2, alpha_8, c128);
                        s.3 = scale_chan(s.3, alpha_8, c128);
                    }
                    let d = vld4q_u8(dst);
                    let sa = s.3;
                    let da = d.3;
                    let inv_sa = vsubq_u8(v255, sa);
                    let inv_da = vsubq_u8(v255, da);
                    let or = integer_sep_chan_neon(s.0, d.0, sa, da, inv_sa, inv_da, v255, c128, max_val, op);
                    let og = integer_sep_chan_neon(s.1, d.1, sa, da, inv_sa, inv_da, v255, c128, max_val, op);
                    let ob = integer_sep_chan_neon(s.2, d.2, sa, da, inv_sa, inv_da, v255, c128, max_val, op);
                    let t_lo = vaddq_u16(vmull_u8(vget_low_u8(da), vget_low_u8(inv_sa)), c128);
                    let r_lo = vshrn_n_u16::<8>(vaddq_u16(t_lo, vshrq_n_u16::<8>(t_lo)));
                    let t_hi = vaddq_u16(vmull_u8(vget_high_u8(da), vget_high_u8(inv_sa)), c128);
                    let r_hi = vshrn_n_u16::<8>(vaddq_u16(t_hi, vshrq_n_u16::<8>(t_hi)));
                    let oa = vqaddq_u8(sa, vcombine_u8(r_lo, r_hi));
                    if vminvq_u8(m) == 255 {
                        vst4q_u8(dst, uint8x16x4_t(or, og, ob, oa));
                    } else {
                        let inv_m = vsubq_u8(v255, m);
                        let res = uint8x16x4_t(
                            lerp_chan(or, d.0, m, inv_m, c128, max_val),
                            lerp_chan(og, d.1, m, inv_m, c128, max_val),
                            lerp_chan(ob, d.2, m, inv_m, c128, max_val),
                            lerp_chan(oa, d.3, m, inv_m, c128, max_val),
                        );
                        vst4q_u8(dst, res);
                    }
                }
            }
            src = src.add(64);
            dst = dst.add(64);
            mask = mask.add(16);
        }
    }
}

#[inline]
fn is_fast_separable(op: Composite) -> bool {
    matches!(
        op,
        Composite::Multiply
            | Composite::Screen
            | Composite::Overlay
            | Composite::Darken
            | Composite::Lighten
            | Composite::HardLight
            | Composite::Difference
            | Composite::Exclusion
    )
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
#[inline]
unsafe fn blend_chan_neon(
    sc: std::arch::aarch64::float32x4_t,
    dc: std::arch::aarch64::float32x4_t,
    sa: std::arch::aarch64::float32x4_t,
    da: std::arch::aarch64::float32x4_t,
    inv_sa: std::arch::aarch64::float32x4_t,
    inv_da: std::arch::aarch64::float32x4_t,
    two: std::arch::aarch64::float32x4_t,
    op: Composite,
) -> std::arch::aarch64::float32x4_t {
    use std::arch::aarch64::*;
    match op {
        Composite::Multiply => vfmaq_f32(vfmaq_f32(vmulq_f32(sc, dc), sc, inv_da), dc, inv_sa),
        Composite::Screen => vfmsq_f32(vaddq_f32(sc, dc), sc, dc),
        Composite::Overlay => {
            let lo = vmulq_f32(two, vmulq_f32(sc, dc));
            let hi = vfmsq_f32(vmulq_f32(sa, da), vmulq_f32(two, vsubq_f32(da, dc)), vsubq_f32(sa, sc));
            let mask = vcgtq_f32(vmulq_f32(two, dc), da);
            let m = vbslq_f32(mask, hi, lo);
            vfmaq_f32(vfmaq_f32(m, sc, inv_da), dc, inv_sa)
        }
        Composite::HardLight => {
            let lo = vmulq_f32(two, vmulq_f32(sc, dc));
            let hi = vfmsq_f32(vmulq_f32(sa, da), vmulq_f32(two, vsubq_f32(da, dc)), vsubq_f32(sa, sc));
            let mask = vcgtq_f32(vmulq_f32(two, sc), sa);
            let m = vbslq_f32(mask, hi, lo);
            vfmaq_f32(vfmaq_f32(m, sc, inv_da), dc, inv_sa)
        }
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
        Composite::Exclusion => vfmsq_f32(vaddq_f32(sc, dc), vmulq_f32(two, sc), dc),
        _ => unreachable!(),
    }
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

                let or_lo = blend_chan_neon(sr_lo, dr_lo, sa_lo, da_lo, inv_sa_lo, inv_da_lo, two, op);
                let or_hi = blend_chan_neon(sr_hi, dr_hi, sa_hi, da_hi, inv_sa_hi, inv_da_hi, two, op);
                let og_lo = blend_chan_neon(sg_lo, dg_lo, sa_lo, da_lo, inv_sa_lo, inv_da_lo, two, op);
                let og_hi = blend_chan_neon(sg_hi, dg_hi, sa_hi, da_hi, inv_sa_hi, inv_da_hi, two, op);
                let ob_lo = blend_chan_neon(sb_lo, db_lo, sa_lo, da_lo, inv_sa_lo, inv_da_lo, two, op);
                let ob_hi = blend_chan_neon(sb_hi, db_hi, sa_hi, da_hi, inv_sa_hi, inv_da_hi, two, op);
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
            let c = if let Some(mr) = m_row {
                u32::from(div255(u32::from(c) * u32::from(mr[i])))
            } else {
                u32::from(c)
            };
            match c {
                0 => {}
                255 => d.fill(0),
                c => {
                    let inv = 255 - c;
                    for v in d.iter_mut() {
                        *v = div255(u32::from(*v) * inv);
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
        Composite::Overlay => {
            let inv_da = 1.0 - da;
            let inv_sa = 1.0 - sa;
            let sa_da = sa * da;
            let ch = |sc: f32, dc: f32| {
                let m = if 2.0 * dc <= da { 2.0 * sc * dc } else { sa_da - 2.0 * (da - dc) * (sa - sc) };
                sc * inv_da + dc * inv_sa + m
            };
            return [ch(s[0], d[0]), ch(s[1], d[1]), ch(s[2], d[2]), out_a];
        }
        Composite::HardLight => {
            let inv_da = 1.0 - da;
            let inv_sa = 1.0 - sa;
            let sa_da = sa * da;
            let ch = |sc: f32, dc: f32| {
                let m = if 2.0 * sc <= sa { 2.0 * sc * dc } else { sa_da - 2.0 * (da - dc) * (sa - sc) };
                sc * inv_da + dc * inv_sa + m
            };
            return [ch(s[0], d[0]), ch(s[1], d[1]), ch(s[2], d[2]), out_a];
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
            let inv = 1.0 / p[3];
            [p[0] * inv, p[1] * inv, p[2] * inv]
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

/// Tight bounding box of non-zero alpha pixels within `src` (`sw` stride) inside `(sx0..sx1, sy0..sy1)`.
fn find_alpha_bbox(
    src: &[u8],
    sw: usize,
    sx0: usize,
    sy0: usize,
    sx1: usize,
    sy1: usize,
) -> Option<(usize, usize, usize, usize)> {
    if sx0 >= sx1 || sy0 >= sy1 {
        return None;
    }
    let row_has_alpha = |y: usize, x0: usize, x1: usize| -> bool {
        let row = &src[(y * sw + x0) * 4..(y * sw + x1) * 4];
        let u32s = bytemuck::cast_slice::<u8, u32>(row);
        const A_MASK: u32 = u32::from_ne_bytes([0, 0, 0, 255]);
        let mut i = 0;
        let n = u32s.len();
        while i + 4 <= n {
            if ((u32s[i] | u32s[i + 1] | u32s[i + 2] | u32s[i + 3]) & A_MASK) != 0 {
                return true;
            }
            i += 4;
        }
        while i < n {
            if (u32s[i] & A_MASK) != 0 {
                return true;
            }
            i += 1;
        }
        false
    };
    let mut min_y = sy0;
    while min_y < sy1 && !row_has_alpha(min_y, sx0, sx1) {
        min_y += 1;
    }
    if min_y >= sy1 {
        return None;
    }
    let mut max_y = sy1;
    while max_y > min_y + 1 && !row_has_alpha(max_y - 1, sx0, sx1) {
        max_y -= 1;
    }
    let mut min_x = sx1;
    let mut max_x = sx0;
    for y in min_y..max_y {
        let row_base = y * sw * 4;
        let mut lx = sx0;
        while lx < min_x {
            if src[row_base + lx * 4 + 3] != 0 {
                min_x = lx;
                break;
            }
            lx += 1;
        }
        let mut rx = sx1;
        while rx > max_x {
            if src[row_base + (rx - 1) * 4 + 3] != 0 {
                max_x = rx;
                break;
            }
            rx -= 1;
        }
        if min_x == sx0 && max_x == sx1 {
            break;
        }
    }
    if min_x < max_x {
        Some((min_x, min_y, max_x, max_y))
    } else {
        None
    }
}

struct BlurScratch {
    alpha: Vec<f32>,
    tmp: Vec<f32>,
    sum_row: Vec<f32>,
}

thread_local! {
    static BLUR_SCRATCH: std::cell::RefCell<BlurScratch> = const {
        std::cell::RefCell::new(BlurScratch { alpha: Vec::new(), tmp: Vec::new(), sum_row: Vec::new() })
    };
}

/// Cap retained thread-local blur scratch to 1M f32s (4 MiB) per buffer.
const BLUR_SCRATCH_MAX_ELEMS: usize = 1 << 20;

fn with_blur_scratch<R>(len: usize, f: impl FnOnce(&mut [f32], &mut [f32], &mut Vec<f32>) -> R) -> R {
    BLUR_SCRATCH.with(|cell| {
        let mut s = cell.borrow_mut();
        s.alpha.clear();
        s.alpha.resize(len, 0.0);
        if s.tmp.len() < len {
            s.tmp.resize(len, 0.0);
        }
        let BlurScratch { alpha, tmp, sum_row } = &mut *s;
        let res = f(&mut alpha[..len], &mut tmp[..len], sum_row);
        if s.alpha.capacity() > BLUR_SCRATCH_MAX_ELEMS {
            s.alpha = Vec::new();
        }
        if s.tmp.capacity() > BLUR_SCRATCH_MAX_ELEMS {
            s.tmp = Vec::new();
        }
        if s.sum_row.capacity() > 65536 {
            s.sum_row = Vec::new();
        }
        res
    })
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

    let Some((min_x, min_y, max_x, max_y)) = find_alpha_bbox(src, w, 0, 0, w, h) else {
        return ShadowSubrect { pixels: Vec::new(), x0: 0, y0: 0, w: 0, h: 0 };
    };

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
    let active_y0 = (min_y as i64 + pad_i + oy - by0 as i64).clamp(0, bh as i64) as usize;
    let active_y1 = (max_y as i64 + pad_i + oy - by0 as i64).clamp(0, bh as i64) as usize;
    with_blur_scratch(bw * bh, |alpha, tmp, sum_row| {
        let lx_start = (min_x as i64 + pad_i + ox - bx0 as i64).clamp(0, bw as i64) as usize;
        let lx_end = (max_x as i64 + pad_i + ox - bx0 as i64).clamp(0, bw as i64) as usize;
        if lx_start < lx_end {
            for ly in active_y0..active_y1 {
                let sy = ((by0 + ly) as i64 - pad_i - oy) as usize;
                let srow = &src[sy * w * 4..(sy + 1) * w * 4];
                let sx_start = ((bx0 + lx_start) as i64 - pad_i - ox) as usize;
                let arow = &mut alpha[ly * bw + lx_start..ly * bw + lx_end];
                let ssub = &srow[sx_start * 4..(sx_start + (lx_end - lx_start)) * 4];
                extract_alpha_row(arow, ssub);
            }
        }
        blur(alpha, tmp, sum_row, bw, bh, active_y0, active_y1, sigma);
        colorize_subrect(alpha, bw, bh, bx0, by0, pad, w, h, shadow)
    })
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

/// Pure-u8 zero-blur shadow colorization (avoids all f32 scratch buffers and float conversions).
#[allow(clippy::too_many_arguments)]
fn shadow_no_blur_at(
    src: &[u8],
    sw: usize,
    min_x: usize,
    min_y: usize,
    max_x: usize,
    max_y: usize,
    src_origin: (isize, isize),
    w: usize,
    h: usize,
    shadow: &Shadow,
) -> ShadowSubrect {
    let cx0 = src_origin.0 + min_x as isize;
    let cy0 = src_origin.1 + min_y as isize;
    let ox0 = cx0.max(0).min(w as isize) as usize;
    let oy0 = cy0.max(0).min(h as isize) as usize;
    let ox1 = (src_origin.0 + max_x as isize).max(0).min(w as isize) as usize;
    let oy1 = (src_origin.1 + max_y as isize).max(0).min(h as isize) as usize;
    if ox0 >= ox1 || oy0 >= oy1 {
        return ShadowSubrect { pixels: Vec::new(), x0: 0, y0: 0, w: 0, h: 0 };
    }
    let ow = ox1 - ox0;
    let oh = oy1 - oy0;
    let sx_off = (ox0 as isize - src_origin.0) as usize;
    let sy_off = (oy0 as isize - src_origin.1) as usize;
    let c = shadow.color.premultiply().to_rgba8().to_u8_array();
    let mut out = vec![0u8; ow * oh * 4];
    for row in 0..oh {
        let srow = &src[((sy_off + row) * sw + sx_off) * 4..((sy_off + row) * sw + sx_off + ow) * 4];
        let orow = &mut out[row * ow * 4..(row + 1) * ow * 4];
        colorize_alpha_u8_row(orow, srow, c);
    }
    ShadowSubrect { pixels: out, x0: ox0, y0: oy0, w: ow, h: oh }
}

#[inline]
fn colorize_alpha_u8_row(orow: &mut [u8], srow: &[u8], c: [u8; 4]) {
    let mut off = 0usize;
    #[cfg(target_arch = "aarch64")]
    {
        let chunks = orow.len() / 64;
        if chunks > 0 {
            // SAFETY: `chunks * 64 <= orow.len() == srow.len()`.
            unsafe {
                colorize_alpha_u8_row_neon(orow.as_mut_ptr(), srow.as_ptr(), chunks, c);
            }
            off = chunks * 64;
        }
    }
    let (c0, c1, c2, c3) = (u32::from(c[0]), u32::from(c[1]), u32::from(c[2]), u32::from(c[3]));
    for (o, s) in orow[off..].chunks_exact_mut(4).zip(srow[off..].chunks_exact(4)) {
        let a = u32::from(s[3]);
        if a != 0 {
            o[0] = div255(c0 * a);
            o[1] = div255(c1 * a);
            o[2] = div255(c2 * a);
            o[3] = div255(c3 * a);
        }
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn colorize_alpha_u8_row_neon(mut dst: *mut u8, mut src: *const u8, chunks: usize, c: [u8; 4]) {
    use std::arch::aarch64::*;
    #[target_feature(enable = "neon")]
    #[inline]
    unsafe fn scale(a: uint8x16_t, ck: uint8x8_t, c128: uint16x8_t) -> uint8x16_t {
        let t_lo = vaddq_u16(vmull_u8(vget_low_u8(a), ck), c128);
        let r_lo = vshrn_n_u16::<8>(vaddq_u16(t_lo, vshrq_n_u16::<8>(t_lo)));
        let t_hi = vaddq_u16(vmull_u8(vget_high_u8(a), ck), c128);
        let r_hi = vshrn_n_u16::<8>(vaddq_u16(t_hi, vshrq_n_u16::<8>(t_hi)));
        vcombine_u8(r_lo, r_hi)
    }
    unsafe {
        let c0 = vdup_n_u8(c[0]);
        let c1 = vdup_n_u8(c[1]);
        let c2 = vdup_n_u8(c[2]);
        let c3 = vdup_n_u8(c[3]);
        let c128 = vdupq_n_u16(128);
        for _ in 0..chunks {
            let s = vld4q_u8(src);
            if vmaxvq_u8(s.3) != 0 {
                let a = s.3;
                let out = uint8x16x4_t(
                    scale(a, c0, c128),
                    scale(a, c1, c128),
                    scale(a, c2, c128),
                    scale(a, c3, c128),
                );
                vst4q_u8(dst, out);
            }
            src = src.add(64);
            dst = dst.add(64);
        }
    }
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

/// Computes the shadow of an already-rendered source subrect `src` (`sw` by `sh`, placed at
/// `src_origin` in device space), adding `reach` zero-padding around its non-zero alpha bbox so
/// the blur extends smoothly outside `src` without requiring a second `vello_cpu` rasterization.
#[allow(clippy::too_many_arguments)]
pub(crate) fn shadow_from_padded_src(
    src: &[u8],
    sw: usize,
    sh: usize,
    src_origin: (isize, isize),
    w: usize,
    h: usize,
    shadow: &Shadow,
) -> ShadowSubrect {
    let sigma = shadow.blur / 2.0;
    let Some((min_x, min_y, max_x, max_y)) = find_alpha_bbox(src, sw, 0, 0, sw, sh) else {
        return ShadowSubrect { pixels: Vec::new(), x0: 0, y0: 0, w: 0, h: 0 };
    };
    if !(sigma > 0.0) {
        return shadow_no_blur_at(src, sw, min_x, min_y, max_x, max_y, src_origin, w, h, shadow);
    }
    let reach = blur_reach(sigma, w.max(h));
    let bw = (max_x - min_x) + 2 * reach;
    let bh = (max_y - min_y) + 2 * reach;
    let buf_origin = (src_origin.0 + min_x as isize - reach as isize, src_origin.1 + min_y as isize - reach as isize);
    // Early out if blurred shadow lies completely outside the canvas.
    if buf_origin.0 + bw as isize <= 0
        || buf_origin.1 + bh as isize <= 0
        || buf_origin.0 >= w as isize
        || buf_origin.1 >= h as isize
    {
        return ShadowSubrect { pixels: Vec::new(), x0: 0, y0: 0, w: 0, h: 0 };
    }
    let active_y0 = reach;
    let active_y1 = reach + (max_y - min_y);
    let lx0 = reach;
    let lx1 = reach + (max_x - min_x);
    with_blur_scratch(bw * bh, |alpha, tmp, sum_row| {
        for ly in active_y0..active_y1 {
            let sy = min_y + (ly - reach);
            let srow = &src[(sy * sw + min_x) * 4..(sy * sw + max_x) * 4];
            let arow = &mut alpha[ly * bw + lx0..ly * bw + lx1];
            extract_alpha_row(arow, srow);
        }
        blur(alpha, tmp, sum_row, bw, bh, active_y0, active_y1, sigma);
        colorize_subrect_at(alpha, bw, bh, 0, 0, buf_origin, w, h, shadow)
    })
}

/// Separable 1D outer-product shadow blur + direct compositing for a solid integer axis-aligned
/// rectangle `[sx0, sx1) x [sy0, sy1)` (already shifted by `shadow.offset`) of alpha `src_alpha`
/// onto `dst` (`w` by `h`), clipped to `clip`, for bounded Porter-Duff `op`.
/// Runs in `O((ow + oh) * r + ow * oh)` with zero `vello_cpu` renders and zero 2D blur buffers.
#[allow(clippy::too_many_arguments)]
pub(crate) fn shadow_solid_rect_apply(
    dst: &mut [u8],
    w: usize,
    h: usize,
    shifted_rect: (i64, i64, i64, i64),
    clip: (usize, usize, usize, usize),
    src_alpha: f32,
    global_alpha: f32,
    op: Composite,
    shadow: &Shadow,
) {
    if op == Composite::Destination || !(src_alpha > 0.0) {
        return;
    }
    let (sx0, sy0, sx1, sy1) = shifted_rect;
    if sx0 >= sx1 || sy0 >= sy1 {
        return;
    }
    let (cx0, cy0, cx1, cy1) = (clip.0.min(w), clip.1.min(h), clip.2.min(w), clip.3.min(h));
    if cx0 >= cx1 || cy0 >= cy1 {
        return;
    }
    let sigma = shadow.blur / 2.0;
    if !(sigma > 0.0) {
        let ox0 = sx0.clamp(cx0 as i64, cx1 as i64) as usize;
        let oy0 = sy0.clamp(cy0 as i64, cy1 as i64) as usize;
        let ox1 = sx1.clamp(cx0 as i64, cx1 as i64) as usize;
        let oy1 = sy1.clamp(cy0 as i64, cy1 as i64) as usize;
        if ox0 >= ox1 || oy0 >= oy1 {
            return;
        }
        let sp = shadow.color.multiply_alpha(src_alpha).premultiply().to_rgba8().to_u8_array();
        fill_solid_rect_clipped(dst, w, h, (ox0, oy0, ox1, oy1), (cx0, cy0, cx1, cy1), sp, global_alpha, op);
        return;
    }
    let reach = blur_reach(sigma, w.max(h)) as i64;
    let ox0 = (sx0 - reach).clamp(cx0 as i64, cx1 as i64) as usize;
    let oy0 = (sy0 - reach).clamp(cy0 as i64, cy1 as i64) as usize;
    let ox1 = (sx1 + reach).clamp(cx0 as i64, cx1 as i64) as usize;
    let oy1 = (sy1 + reach).clamp(cy0 as i64, cy1 as i64) as usize;
    if ox0 >= ox1 || oy0 >= oy1 {
        return;
    }
    let ow = ox1 - ox0;
    let oh = oy1 - oy0;
    let mut hx = vec![0.0f32; ow];
    let mut hy = vec![0.0f32; oh];
    if sigma <= 32.0 {
        let radius = (sigma * 3.0).ceil().max(1.0) as usize;
        let inv_2s2 = 1.0 / (2.0 * sigma * sigma);
        let klen = 2 * radius + 1;
        let mut cdf = [0.0f64; 195]; // max klen = 193 => klen + 1 = 194
        let mut sum = 0.0f64;
        for i in 0..klen {
            let d = i as isize - radius as isize;
            sum += (-((d * d) as f64) * inv_2s2).exp();
            cdf[i + 1] = sum;
        }
        let inv_sum = 1.0 / sum;
        for v in &mut cdf[1..=klen] {
            *v *= inv_sum;
        }
        let r = radius as i64;
        for (i, slot) in hx.iter_mut().enumerate() {
            let x = ox0 as i64 + i as i64;
            let d_lo = (sx0 - x).max(-r);
            let d_hi = (sx1 - 1 - x).min(r);
            if d_lo <= d_hi {
                *slot = (cdf[(d_hi + r + 1) as usize] - cdf[(d_lo + r) as usize]) as f32;
            }
        }
        for (i, slot) in hy.iter_mut().enumerate() {
            let y = oy0 as i64 + i as i64;
            let d_lo = (sy0 - y).max(-r);
            let d_hi = (sy1 - 1 - y).min(r);
            if d_lo <= d_hi {
                *slot = (cdf[(d_hi + r + 1) as usize] - cdf[(d_lo + r) as usize]) as f32;
            }
        }
    } else {
        let d = blur_box(sigma, w.max(h));
        let pad = (d * 3 / 2 + 2) as i64;
        let blur_1d_interval = |out: &mut [f32], o0: i64, s0: i64, s1: i64| {
            let olen = out.len();
            let b0 = o0 - pad;
            let blen = olen + (2 * pad) as usize;
            let mut a = vec![0.0f32; blen];
            let mut b = vec![0.0f32; blen];
            let fill0 = (s0 - b0).clamp(0, blen as i64) as usize;
            let fill1 = (s1 - b0).clamp(0, blen as i64) as usize;
            a[fill0..fill1].fill(1.0);
            let half = d / 2;
            if d % 2 == 1 {
                box_blur_horiz(&a, &mut b, blen, 0, 1, half, half, d);
                box_blur_horiz(&b, &mut a, blen, 0, 1, half, half, d);
                box_blur_horiz(&a, &mut b, blen, 0, 1, half, half, d);
            } else {
                box_blur_horiz(&a, &mut b, blen, 0, 1, half, half - 1, d);
                box_blur_horiz(&b, &mut a, blen, 0, 1, half - 1, half, d);
                box_blur_horiz(&a, &mut b, blen, 0, 1, half, half, d + 1);
            }
            out.copy_from_slice(&b[pad as usize..pad as usize + olen]);
        };
        blur_1d_interval(&mut hx, ox0 as i64, sx0, sx1);
        blur_1d_interval(&mut hy, oy0 as i64, sy0, sy1);
    }

    let alpha_full = (global_alpha - 1.0).abs() < 1e-6;
    let alpha_u8 = (global_alpha.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
    let c_base = shadow.color.premultiply().components;
    // Fast fused NEON path for `SourceOver` (no row buffer needed!).
    #[cfg(target_arch = "aarch64")]
    if op == Composite::SourceOver {
        let ga = if alpha_full { 1.0 } else { f32::from(alpha_u8) * (1.0 / 255.0) };
        let scale = src_alpha * ga;
        let c = [c_base[0] * scale, c_base[1] * scale, c_base[2] * scale, c_base[3] * scale];
        // Trim leading/trailing zeros and identify any constant `hx == 1.0` solid interior span.
        let mut nz0 = 0usize;
        while nz0 < ow && !(hx[nz0] > 0.0) {
            nz0 += 1;
        }
        let mut nz1 = ow;
        while nz1 > nz0 && !(hx[nz1 - 1] > 0.0) {
            nz1 -= 1;
        }
        if nz0 >= nz1 {
            return;
        }
        let mut mid0 = nz0;
        while mid0 < nz1 && hx[mid0] < 1.0 - 1e-6 {
            mid0 += 1;
        }
        let mut mid1 = mid0;
        while mid1 < nz1 && hx[mid1] >= 1.0 - 1e-6 {
            mid1 += 1;
        }
        let has_mid = mid1 - mid0 >= 16;
        for (ry, &wy) in hy.iter().enumerate() {
            if !(wy > 0.0) {
                continue;
            }
            let row_c = [c[0] * wy, c[1] * wy, c[2] * wy, c[3] * wy];
            let d_off = ((oy0 + ry) * w + ox0) * 4;
            let drow = &mut dst[d_off..d_off + ow * 4];
            if has_mid {
                if nz0 < mid0 {
                    source_over_outer_product_row_aarch64(&mut drow[nz0 * 4..mid0 * 4], &hx[nz0..mid0], row_c);
                }
                let sp = [byte(row_c[0]), byte(row_c[1]), byte(row_c[2]), byte(row_c[3])];
                if sp[3] != 0 {
                    if sp[3] == 255 {
                        let px = u32::from_ne_bytes(sp);
                        bytemuck::cast_slice_mut::<u8, u32>(&mut drow[mid0 * 4..mid1 * 4]).fill(px);
                    } else {
                        source_over_solid_row(&mut drow[mid0 * 4..mid1 * 4], sp);
                    }
                }
                if mid1 < nz1 {
                    source_over_outer_product_row_aarch64(&mut drow[mid1 * 4..nz1 * 4], &hx[mid1..nz1], row_c);
                }
            } else {
                source_over_outer_product_row_aarch64(&mut drow[nz0 * 4..nz1 * 4], &hx[nz0..nz1], row_c);
            }
        }
        return;
    }
    // General bounded Porter-Duff path: colorize one row into L1-resident scratch and apply.
    let mut row_buf = vec![0u8; ow * 4];
    let c = [c_base[0] * src_alpha, c_base[1] * src_alpha, c_base[2] * src_alpha, c_base[3] * src_alpha];
    for (ry, &wy) in hy.iter().enumerate() {
        if !(wy > 0.0) {
            continue;
        }
        let row_c = [c[0] * wy, c[1] * wy, c[2] * wy, c[3] * wy];
        row_buf.fill(0);
        colorize_row(&mut row_buf, &hx, row_c);
        let d_off = ((oy0 + ry) * w + ox0) * 4;
        let drow = &mut dst[d_off..d_off + ow * 4];
        match op {
            Composite::SourceOver if alpha_full => source_over_row(drow, &row_buf),
            Composite::Lighter | Composite::PlusLighter if alpha_full => lighter_row(drow, &row_buf),
            _ => {
                #[cfg(target_arch = "aarch64")]
                if op != Composite::Copy && op != Composite::Clear && op != Composite::Lighter && op != Composite::PlusLighter {
                    porter_duff_row_aarch64(drow, &row_buf, alpha_u8, alpha_full, op);
                    continue;
                }
                let alpha_u32 = u32::from(alpha_u8);
                for (d, s) in drow.chunks_exact_mut(4).zip(row_buf.chunks_exact(4)) {
                    if s[3] == 0 {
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
        }
    }
}

#[cfg(target_arch = "aarch64")]
#[inline]
fn source_over_outer_product_row_aarch64(drow: &mut [u8], hx: &[f32], row_c: [f32; 4]) {
    let mut off = 0usize;
    let chunks = hx.len() / 16;
    if chunks > 0 {
        // SAFETY: `chunks * 16 <= hx.len()`, `chunks * 64 <= drow.len()`.
        unsafe {
            source_over_outer_product_row_neon(drow.as_mut_ptr(), hx.as_ptr(), chunks, row_c);
        }
        off = chunks * 16;
    }
    for (d, &wx) in drow[off * 4..].chunks_exact_mut(4).zip(&hx[off..]) {
        if wx > 0.0 {
            let sa = byte(row_c[3] * wx);
            if sa == 0 {
                continue;
            }
            let s0 = byte(row_c[0] * wx);
            let s1 = byte(row_c[1] * wx);
            let s2 = byte(row_c[2] * wx);
            let inv = u32::from(255 - sa);
            d[0] = s0.saturating_add(div255(u32::from(d[0]) * inv));
            d[1] = s1.saturating_add(div255(u32::from(d[1]) * inv));
            d[2] = s2.saturating_add(div255(u32::from(d[2]) * inv));
            d[3] = sa.saturating_add(div255(u32::from(d[3]) * inv));
        }
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn source_over_outer_product_row_neon(mut dst: *mut u8, mut hx: *const f32, chunks: usize, row_c: [f32; 4]) {
    use std::arch::aarch64::*;
    #[target_feature(enable = "neon")]
    #[inline]
    unsafe fn pack_chan(
        a0: float32x4_t,
        a1: float32x4_t,
        a2: float32x4_t,
        a3: float32x4_t,
        ck: float32x4_t,
        half: float32x4_t,
        v255: float32x4_t,
    ) -> uint8x16_t {
        let q0 = vqmovn_u32(vcvtq_u32_f32(vaddq_f32(vminq_f32(vmulq_f32(a0, ck), v255), half)));
        let q1 = vqmovn_u32(vcvtq_u32_f32(vaddq_f32(vminq_f32(vmulq_f32(a1, ck), v255), half)));
        let q2 = vqmovn_u32(vcvtq_u32_f32(vaddq_f32(vminq_f32(vmulq_f32(a2, ck), v255), half)));
        let q3 = vqmovn_u32(vcvtq_u32_f32(vaddq_f32(vminq_f32(vmulq_f32(a3, ck), v255), half)));
        vcombine_u8(vqmovn_u16(vcombine_u16(q0, q1)), vqmovn_u16(vcombine_u16(q2, q3)))
    }
    #[target_feature(enable = "neon")]
    #[inline]
    unsafe fn blend_chan(sc: uint8x16_t, dc: uint8x16_t, inv: uint8x16_t, c128: uint16x8_t) -> uint8x16_t {
        let t_lo = vaddq_u16(vmull_u8(vget_low_u8(dc), vget_low_u8(inv)), c128);
        let r_lo = vshrn_n_u16::<8>(vaddq_u16(t_lo, vshrq_n_u16::<8>(t_lo)));
        let t_hi = vaddq_u16(vmull_u8(vget_high_u8(dc), vget_high_u8(inv)), c128);
        let r_hi = vshrn_n_u16::<8>(vaddq_u16(t_hi, vshrq_n_u16::<8>(t_hi)));
        vqaddq_u8(sc, vcombine_u8(r_lo, r_hi))
    }
    unsafe {
        let zero = vdupq_n_f32(0.0);
        let half = vdupq_n_f32(0.5);
        let v255_f = vdupq_n_f32(255.0);
        let v255_q8 = vdupq_n_u8(255);
        let c128 = vdupq_n_u16(128);
        let c3 = vdupq_n_f32(row_c[3].clamp(0.0, 1.0) * 255.0);
        if row_c[0] == 0.0 && row_c[1] == 0.0 && row_c[2] == 0.0 {
            let z8 = vdupq_n_u8(0);
            for _ in 0..chunks {
                let a0 = vmaxq_f32(vld1q_f32(hx), zero);
                let a1 = vmaxq_f32(vld1q_f32(hx.add(4)), zero);
                let a2 = vmaxq_f32(vld1q_f32(hx.add(8)), zero);
                let a3 = vmaxq_f32(vld1q_f32(hx.add(12)), zero);
                let sa = pack_chan(a0, a1, a2, a3, c3, half, v255_f);
                if vmaxvq_u8(sa) != 0 {
                    if vminvq_u8(sa) == 255 {
                        vst4q_u8(dst, uint8x16x4_t(z8, z8, z8, sa));
                    } else {
                        let d = vld4q_u8(dst);
                        let inv = vsubq_u8(v255_q8, sa);
                        let out = uint8x16x4_t(
                            blend_chan(z8, d.0, inv, c128),
                            blend_chan(z8, d.1, inv, c128),
                            blend_chan(z8, d.2, inv, c128),
                            blend_chan(sa, d.3, inv, c128),
                        );
                        vst4q_u8(dst, out);
                    }
                }
                hx = hx.add(16);
                dst = dst.add(64);
            }
            return;
        }
        let c0 = vdupq_n_f32(row_c[0].clamp(0.0, 1.0) * 255.0);
        let c1 = vdupq_n_f32(row_c[1].clamp(0.0, 1.0) * 255.0);
        let c2 = vdupq_n_f32(row_c[2].clamp(0.0, 1.0) * 255.0);
        for _ in 0..chunks {
            let a0 = vmaxq_f32(vld1q_f32(hx), zero);
            let a1 = vmaxq_f32(vld1q_f32(hx.add(4)), zero);
            let a2 = vmaxq_f32(vld1q_f32(hx.add(8)), zero);
            let a3 = vmaxq_f32(vld1q_f32(hx.add(12)), zero);
            let sa = pack_chan(a0, a1, a2, a3, c3, half, v255_f);
            if vmaxvq_u8(sa) != 0 {
                let s0 = pack_chan(a0, a1, a2, a3, c0, half, v255_f);
                let s1 = pack_chan(a0, a1, a2, a3, c1, half, v255_f);
                let s2 = pack_chan(a0, a1, a2, a3, c2, half, v255_f);
                if vminvq_u8(sa) == 255 {
                    vst4q_u8(dst, uint8x16x4_t(s0, s1, s2, sa));
                } else {
                    let d = vld4q_u8(dst);
                    let inv = vsubq_u8(v255_q8, sa);
                    let out = uint8x16x4_t(
                        blend_chan(s0, d.0, inv, c128),
                        blend_chan(s1, d.1, inv, c128),
                        blend_chan(s2, d.2, inv, c128),
                        blend_chan(sa, d.3, inv, c128),
                    );
                    vst4q_u8(dst, out);
                }
            }
            hx = hx.add(16);
            dst = dst.add(64);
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
    let Some((min_x, min_y, max_x, max_y)) = find_alpha_bbox(src, sw, sx0, sy0, sx1, sy1) else {
        return ShadowSubrect { pixels: Vec::new(), x0: 0, y0: 0, w: 0, h: 0 };
    };
    if !(sigma > 0.0) {
        return shadow_no_blur_at(src, sw, min_x, min_y, max_x, max_y, src_origin, w, h, shadow);
    }
    let reach = blur_reach(sigma, w.max(h).max(sw).max(sh));
    let bx0 = min_x.saturating_sub(reach);
    let by0 = min_y.saturating_sub(reach);
    let bx1 = (max_x + reach).min(sw);
    let by1 = (max_y + reach).min(sh);
    let bw = bx1 - bx0;
    let bh = by1 - by0;
    let active_y0 = min_y - by0;
    let active_y1 = max_y - by0;
    let lx0 = min_x - bx0;
    let lx1 = max_x - bx0;
    with_blur_scratch(bw * bh, |alpha, tmp, sum_row| {
        for ly in active_y0..active_y1 {
            let srow = &src[((by0 + ly) * sw + min_x) * 4..((by0 + ly) * sw + max_x) * 4];
            let arow = &mut alpha[ly * bw + lx0..ly * bw + lx1];
            extract_alpha_row(arow, srow);
        }
        blur(alpha, tmp, sum_row, bw, bh, active_y0, active_y1, sigma);
        colorize_subrect_at(alpha, bw, bh, bx0, by0, src_origin, w, h, shadow)
    })
}

#[inline]
fn extract_alpha_row(arow: &mut [f32], srow: &[u8]) {
    let mut off = 0usize;
    #[cfg(target_arch = "aarch64")]
    {
        let chunks = arow.len() / 16;
        if chunks > 0 {
            // SAFETY: `chunks * 16 <= arow.len()`, `chunks * 64 <= srow.len()`.
            unsafe {
                extract_alpha_row_neon(arow.as_mut_ptr(), srow.as_ptr(), chunks);
            }
            off = chunks * 16;
        }
    }
    for (a, p) in arow[off..].iter_mut().zip(srow[off * 4..].chunks_exact(4)) {
        *a = unit(p[3]);
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn extract_alpha_row_neon(mut dst: *mut f32, mut src: *const u8, chunks: usize) {
    use std::arch::aarch64::*;
    unsafe {
        let inv255 = vdupq_n_f32(1.0 / 255.0);
        for _ in 0..chunks {
            let px = vld4q_u8(src);
            let lo16 = vmovl_u8(vget_low_u8(px.3));
            let hi16 = vmovl_high_u8(px.3);
            vst1q_f32(dst, vmulq_f32(vcvtq_f32_u32(vmovl_u16(vget_low_u16(lo16))), inv255));
            vst1q_f32(dst.add(4), vmulq_f32(vcvtq_f32_u32(vmovl_high_u16(lo16)), inv255));
            vst1q_f32(dst.add(8), vmulq_f32(vcvtq_f32_u32(vmovl_u16(vget_low_u16(hi16))), inv255));
            vst1q_f32(dst.add(12), vmulq_f32(vcvtq_f32_u32(vmovl_high_u16(hi16)), inv255));
            src = src.add(64);
            dst = dst.add(16);
        }
    }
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

#[allow(clippy::too_many_arguments)]
fn blur(
    alpha: &mut [f32],
    tmp: &mut [f32],
    sum_row: &mut Vec<f32>,
    w: usize,
    h: usize,
    active_y0: usize,
    active_y1: usize,
    sigma: f64,
) {
    if !(sigma > 0.0) || w == 0 || h == 0 || active_y0 >= active_y1 {
        return;
    }
    // Exact separable 1D Gaussian blur for moderate sigmas (matches HTML Canvas
    // shadowBlur Gaussian spec without triple-box-blur quantization error).
    // For `sigma >= 4.0`, a Gaussian is band-limited below `1e-8` at half resolution, so
    // variance-compensated 2x (or 4x for `sigma >= 8.0`) box downsample + exact Gaussian +
    // bilinear upsample produces <= 1/255 error with 8x–64x fewer operations.
    if sigma <= 32.0 {
        if sigma >= 16.0 && w >= 64 && h >= 64 {
            let (w1, h1) = ((w + 1) / 2, (h + 1) / 2);
            let (w2, h2) = ((w1 + 1) / 2, (h1 + 1) / 2);
            let len1 = w1 * h1;
            let len2 = w2 * h2;
            let (d1, rest) = tmp.split_at_mut(len1);
            let (d2, t2) = rest.split_at_mut(len2);
            let (ay0_1, ay1_1) = downsample_2x(alpha, w, h, active_y0, active_y1, d1, w1, h1);
            let (ay0_2, ay1_2) = downsample_2x(d1, w1, h1, ay0_1, ay1_1, d2, w2, h2);
            let sigma_d = (sigma * sigma - 5.0).sqrt() * 0.25;
            gaussian_blur_direct(d2, &mut t2[..len2], w2, h2, ay0_2, ay1_2, sigma_d);
            upsample_2x(d2, w2, h2, d1, w1, h1, sum_row);
            upsample_2x(d1, w1, h1, alpha, w, h, sum_row);
            return;
        }
        if sigma >= 4.0 && w >= 32 && h >= 32 {
            let (w1, h1) = ((w + 1) / 2, (h + 1) / 2);
            let len1 = w1 * h1;
            let (d1, t1) = tmp.split_at_mut(len1);
            let (ay0_1, ay1_1) = downsample_2x(alpha, w, h, active_y0, active_y1, d1, w1, h1);
            let sigma_d = (sigma * sigma - 1.0).sqrt() * 0.5;
            gaussian_blur_direct(d1, &mut t1[..len1], w1, h1, ay0_1, ay1_1, sigma_d);
            upsample_2x(d1, w1, h1, alpha, w, h, sum_row);
            return;
        }
        gaussian_blur_direct(alpha, tmp, w, h, active_y0, active_y1, sigma);
        return;
    }
    let d = blur_box(sigma, w.max(h));
    if d > 0 {
        let half = d / 2;
        if d % 2 == 1 {
            // 3 horizontal passes on active rows only (H and V commute): alpha -> tmp -> alpha -> tmp.
            box_blur_horiz(alpha, tmp, w, active_y0, active_y1, half, half, d);
            box_blur_horiz(tmp, alpha, w, active_y0, active_y1, half, half, d);
            box_blur_horiz(alpha, tmp, w, active_y0, active_y1, half, half, d);
            if active_y0 > 0 {
                tmp[..active_y0 * w].fill(0.0);
            }
            if active_y1 < h {
                tmp[active_y1 * w..h * w].fill(0.0);
            }
            // 3 row-major vertical passes: tmp -> alpha -> tmp -> alpha.
            box_blur_vert(tmp, alpha, sum_row, w, h, half, half, d);
            box_blur_vert(alpha, tmp, sum_row, w, h, half, half, d);
            box_blur_vert(tmp, alpha, sum_row, w, h, half, half, d);
        } else {
            // W3C Filter Effects §feGaussianBlur even-d symmetric 3-pass sequence.
            box_blur_horiz(alpha, tmp, w, active_y0, active_y1, half, half - 1, d);
            box_blur_horiz(tmp, alpha, w, active_y0, active_y1, half - 1, half, d);
            box_blur_horiz(alpha, tmp, w, active_y0, active_y1, half, half, d + 1);
            if active_y0 > 0 {
                tmp[..active_y0 * w].fill(0.0);
            }
            if active_y1 < h {
                tmp[active_y1 * w..h * w].fill(0.0);
            }
            box_blur_vert(tmp, alpha, sum_row, w, h, half, half - 1, d);
            box_blur_vert(alpha, tmp, sum_row, w, h, half - 1, half, d);
            box_blur_vert(tmp, alpha, sum_row, w, h, half, half, d + 1);
        }
    }
}

/// Direct separable symmetric 1D Gaussian blur (`alpha -> tmp -> alpha`).
fn gaussian_blur_direct(
    alpha: &mut [f32],
    tmp: &mut [f32],
    w: usize,
    h: usize,
    active_y0: usize,
    active_y1: usize,
    sigma: f64,
) {
    let radius = (sigma * 3.0).ceil().max(1.0) as usize;
    let inv_2s2 = 1.0 / (2.0 * sigma * sigma);
    let mut kernel = [0.0f32; 98]; // max radius = ceil(32*3) = 96 -> half kernel = 97
    let mut sum = 1.0f64;
    kernel[0] = 1.0;
    for k in 1..=radius {
        let v = (-((k * k) as f64) * inv_2s2).exp();
        kernel[k] = v as f32;
        sum += 2.0 * v;
    }
    let inv_sum = (1.0 / sum) as f32;
    let half_k = &mut kernel[..=radius];
    for k in half_k.iter_mut() {
        *k *= inv_sum;
    }
    gaussian_horiz(alpha, tmp, w, active_y0, active_y1, half_k);
    gaussian_vert(tmp, alpha, w, h, active_y0, active_y1, half_k);
}

/// 2x2 box downsample (zero-padded outside bounds) preserving center alignment; returns active row range.
#[allow(clippy::too_many_arguments)]
fn downsample_2x(
    src: &[f32],
    sw: usize,
    sh: usize,
    active_y0: usize,
    active_y1: usize,
    dst: &mut [f32],
    dw: usize,
    dh: usize,
) -> (usize, usize) {
    let ay0 = (active_y0 / 2).min(dh);
    let ay1 = active_y1.div_ceil(2).min(dh);
    if ay0 > 0 {
        dst[..ay0 * dw].fill(0.0);
    }
    if ay1 < dh {
        dst[ay1 * dw..dh * dw].fill(0.0);
    }
    let pairs_x = sw / 2;
    let has_odd_x = (sw & 1) != 0;
    for dy in ay0..ay1 {
        let sy0 = dy * 2;
        let drow = &mut dst[dy * dw..(dy + 1) * dw];
        let r0 = &src[sy0 * sw..(sy0 + 1) * sw];
        if sy0 + 1 < sh {
            let r1 = &src[(sy0 + 1) * sw..(sy0 + 2) * sw];
            for dx in 0..pairs_x {
                let x = dx * 2;
                drow[dx] = 0.25 * (r0[x] + r0[x + 1] + r1[x] + r1[x + 1]);
            }
            if has_odd_x {
                drow[pairs_x] = 0.25 * (r0[sw - 1] + r1[sw - 1]);
            }
        } else {
            for dx in 0..pairs_x {
                let x = dx * 2;
                drow[dx] = 0.25 * (r0[x] + r0[x + 1]);
            }
            if has_odd_x {
                drow[pairs_x] = 0.25 * r0[sw - 1];
            }
        }
    }
    (ay0, ay1)
}

/// 2x bilinear upsample (0.75 / 0.25 tent filter matching 2x2 box pixel centers, zero outside bounds).
#[allow(clippy::too_many_arguments)]
fn upsample_2x(
    src: &[f32],
    sw: usize,
    sh: usize,
    dst: &mut [f32],
    dw: usize,
    dh: usize,
    row_tmp: &mut Vec<f32>,
) {
    row_tmp.clear();
    row_tmp.resize(sw, 0.0);
    let r = &mut row_tmp[..sw];
    for dy in 0..dh {
        let sy = dy / 2;
        let cur = &src[sy * sw..(sy + 1) * sw];
        let nbr = if (dy & 1) == 0 {
            sy.checked_sub(1).map(|y| &src[y * sw..(y + 1) * sw])
        } else if sy + 1 < sh {
            Some(&src[(sy + 1) * sw..(sy + 2) * sw])
        } else {
            None
        };
        if let Some(nb) = nbr {
            for ((out, &c), &n) in r.iter_mut().zip(cur.iter()).zip(nb.iter()) {
                *out = 0.75 * c + 0.25 * n;
            }
        } else {
            r.copy_from_slice(cur);
        }
        let drow = &mut dst[dy * dw..(dy + 1) * dw];
        drow[0] = r[0];
        let mut x = 1usize;
        for i in 0..sw.saturating_sub(1) {
            let a = r[i];
            let b = r[i + 1];
            drow[x] = 0.75 * a + 0.25 * b;
            drow[x + 1] = 0.25 * a + 0.75 * b;
            x += 2;
        }
        if x < dw {
            drow[x] = r[sw - 1];
        }
    }
}

/// Horizontal symmetric Gaussian pass: `src[active_y0..active_y1]` -> `dst[active_y0..active_y1]`.
/// `half_k[0]` is center weight, `half_k[k]` is weight at distance `k` (`1..=radius`).
fn gaussian_horiz(src: &[f32], dst: &mut [f32], w: usize, active_y0: usize, active_y1: usize, half_k: &[f32]) {
    let radius = half_k.len() - 1;
    let interior_start = radius.min(w);
    let interior_end = w.saturating_sub(radius).max(interior_start);
    let kw0 = half_k[0];
    for y in active_y0..active_y1 {
        let base = y * w;
        let srow = &src[base..base + w];
        let drow = &mut dst[base..base + w];
        for i in 0..interior_start {
            let mut acc = srow[i] * kw0;
            let max_left = i.min(radius);
            let max_right = (w - 1 - i).min(radius);
            let both = max_left.min(max_right);
            for k in 1..=both {
                acc += (srow[i - k] + srow[i + k]) * half_k[k];
            }
            for k in (both + 1)..=max_left {
                acc += srow[i - k] * half_k[k];
            }
            for k in (both + 1)..=max_right {
                acc += srow[i + k] * half_k[k];
            }
            drow[i] = acc;
        }
        let mut i = interior_start;
        #[cfg(target_arch = "aarch64")]
        {
            if i + 16 <= interior_end {
                let blocks = (interior_end - i) / 16;
                // SAFETY: `i >= radius`, `i + blocks*16 + radius <= w`.
                unsafe {
                    gaussian_horiz_interior16_neon(srow.as_ptr(), drow.as_mut_ptr(), i, blocks, half_k);
                }
                i += blocks * 16;
            }
            if i + 8 <= interior_end {
                // SAFETY: `i >= radius`, `i + 8 + radius <= w`.
                unsafe {
                    gaussian_horiz_interior_neon(srow.as_ptr(), drow.as_mut_ptr(), i, 1, half_k);
                }
                i += 8;
            }
        }
        #[cfg(not(target_arch = "aarch64"))]
        while i + 8 <= interior_end {
            let mut acc = [0.0f32; 8];
            let sc = &srow[i..i + 8];
            for lane in 0..8 {
                acc[lane] = sc[lane] * kw0;
            }
            for (k, &kw) in half_k.iter().enumerate().skip(1) {
                let sl = &srow[i - k..i - k + 8];
                let sr = &srow[i + k..i + k + 8];
                for lane in 0..8 {
                    acc[lane] += (sl[lane] + sr[lane]) * kw;
                }
            }
            drow[i..i + 8].copy_from_slice(&acc);
            i += 8;
        }
        for x in i..interior_end {
            let mut acc = srow[x] * kw0;
            for (k, &kw) in half_k.iter().enumerate().skip(1) {
                acc += (srow[x - k] + srow[x + k]) * kw;
            }
            drow[x] = acc;
        }
        for i in interior_end..w {
            let mut acc = srow[i] * kw0;
            let max_left = i.min(radius);
            let max_right = (w - 1 - i).min(radius);
            let both = max_left.min(max_right);
            for k in 1..=both {
                acc += (srow[i - k] + srow[i + k]) * half_k[k];
            }
            for k in (both + 1)..=max_left {
                acc += srow[i - k] * half_k[k];
            }
            for k in (both + 1)..=max_right {
                acc += srow[i + k] * half_k[k];
            }
            drow[i] = acc;
        }
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn gaussian_horiz_interior16_neon(
    srow: *const f32,
    drow: *mut f32,
    start: usize,
    blocks: usize,
    half_k: &[f32],
) {
    use std::arch::aarch64::*;
    unsafe {
        let kw0 = vdupq_n_f32(half_k[0]);
        let radius = half_k.len() - 1;
        let mut x = start;
        for _ in 0..blocks {
            let mut a0 = vmulq_f32(vld1q_f32(srow.add(x)), kw0);
            let mut a1 = vmulq_f32(vld1q_f32(srow.add(x + 4)), kw0);
            let mut a2 = vmulq_f32(vld1q_f32(srow.add(x + 8)), kw0);
            let mut a3 = vmulq_f32(vld1q_f32(srow.add(x + 12)), kw0);
            for k in 1..=radius {
                let kw = vdupq_n_f32(*half_k.get_unchecked(k));
                let pl = srow.add(x - k);
                let pr = srow.add(x + k);
                a0 = vfmaq_f32(a0, vaddq_f32(vld1q_f32(pl), vld1q_f32(pr)), kw);
                a1 = vfmaq_f32(a1, vaddq_f32(vld1q_f32(pl.add(4)), vld1q_f32(pr.add(4))), kw);
                a2 = vfmaq_f32(a2, vaddq_f32(vld1q_f32(pl.add(8)), vld1q_f32(pr.add(8))), kw);
                a3 = vfmaq_f32(a3, vaddq_f32(vld1q_f32(pl.add(12)), vld1q_f32(pr.add(12))), kw);
            }
            let dp = drow.add(x);
            vst1q_f32(dp, a0);
            vst1q_f32(dp.add(4), a1);
            vst1q_f32(dp.add(8), a2);
            vst1q_f32(dp.add(12), a3);
            x += 16;
        }
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn gaussian_horiz_interior_neon(
    srow: *const f32,
    drow: *mut f32,
    start: usize,
    blocks: usize,
    half_k: &[f32],
) {
    use std::arch::aarch64::*;
    unsafe {
        let kw0 = vdupq_n_f32(half_k[0]);
        let radius = half_k.len() - 1;
        let mut x = start;
        for _ in 0..blocks {
            let mut a0 = vmulq_f32(vld1q_f32(srow.add(x)), kw0);
            let mut a1 = vmulq_f32(vld1q_f32(srow.add(x + 4)), kw0);
            for k in 1..=radius {
                let kw = vdupq_n_f32(*half_k.get_unchecked(k));
                let l0 = vld1q_f32(srow.add(x - k));
                let r0 = vld1q_f32(srow.add(x + k));
                let l1 = vld1q_f32(srow.add(x + 4 - k));
                let r1 = vld1q_f32(srow.add(x + 4 + k));
                a0 = vfmaq_f32(a0, vaddq_f32(l0, r0), kw);
                a1 = vfmaq_f32(a1, vaddq_f32(l1, r1), kw);
            }
            vst1q_f32(drow.add(x), a0);
            vst1q_f32(drow.add(x + 4), a1);
            x += 8;
        }
    }
}

/// Vertical symmetric Gaussian pass: reads only `src[active_y0..active_y1]` -> writes `dst[0..h]`.
/// Streams contiguous source rows sequentially into an L1-resident destination strip so hardware
/// prefetchers stay saturated while halving multiplications via Gaussian symmetry.
fn gaussian_vert(
    src: &[f32],
    dst: &mut [f32],
    w: usize,
    h: usize,
    active_y0: usize,
    active_y1: usize,
    half_k: &[f32],
) {
    let radius = half_k.len() - 1;
    let r_i = radius as isize;
    let kw0 = half_k[0];
    let mut pairs: [(usize, usize, f32); 96] = [(0, 0, 0.0); 96];
    let mut singles: [(usize, f32); 96] = [(0, 0.0); 96];
    for y in 0..h {
        let drow = &mut dst[y * w..(y + 1) * w];
        let y_i = y as isize;
        let lo = (y_i - r_i).max(active_y0 as isize);
        let hi = (y_i + r_i).min(active_y1 as isize - 1);
        if lo > hi {
            drow.fill(0.0);
            continue;
        }
        let has_center = y >= active_y0 && y < active_y1;
        let mut npairs = 0usize;
        let mut nsingles = 0usize;
        for k in 1..=radius {
            let kw = half_k[k];
            let has_up = y >= active_y0 + k && y - k < active_y1;
            let has_dn = y + k >= active_y0 && y + k < active_y1;
            match (has_up, has_dn) {
                (true, true) => {
                    pairs[npairs] = ((y - k) * w, (y + k) * w, kw);
                    npairs += 1;
                }
                (true, false) => {
                    singles[nsingles] = ((y - k) * w, kw);
                    nsingles += 1;
                }
                (false, true) => {
                    singles[nsingles] = ((y + k) * w, kw);
                    nsingles += 1;
                }
                (false, false) => {}
            }
        }
        // Tile horizontally in L1-sized strips (512 f32s = 2 KiB) so `drow` stays hot in L1
        // even for very wide canvases while inner loops remain long and sequential.
        const STRIP: usize = 512;
        let mut x0 = 0usize;
        while x0 < w {
            let x1 = (x0 + STRIP).min(w);
            let len = x1 - x0;
            let dstrip = &mut drow[x0..x1];
            if has_center {
                let sc = &src[y * w + x0..y * w + x1];
                for (d, &s) in dstrip.iter_mut().zip(sc.iter()) {
                    *d = s * kw0;
                }
            } else {
                dstrip.fill(0.0);
            }
            #[cfg(target_arch = "aarch64")]
            {
                let vec_len = len & !15;
                if vec_len > 0 {
                    // SAFETY: `x0 + vec_len <= w`, all row offsets are within `active_y0..active_y1 <= h`.
                    unsafe {
                        gaussian_vert_strip_neon(
                            src.as_ptr().add(x0),
                            dstrip.as_mut_ptr(),
                            vec_len / 16,
                            &pairs[..npairs],
                            &singles[..nsingles],
                        );
                    }
                }
                if vec_len < len {
                    let dtail = &mut dstrip[vec_len..];
                    for &(u_off, d_off, kw) in &pairs[..npairs] {
                        let su = &src[u_off + x0 + vec_len..u_off + x1];
                        let sd = &src[d_off + x0 + vec_len..d_off + x1];
                        for ((d, &vu), &vd) in dtail.iter_mut().zip(su.iter()).zip(sd.iter()) {
                            *d += (vu + vd) * kw;
                        }
                    }
                    for &(s_off, kw) in &singles[..nsingles] {
                        let ss = &src[s_off + x0 + vec_len..s_off + x1];
                        for (d, &vs) in dtail.iter_mut().zip(ss.iter()) {
                            *d += vs * kw;
                        }
                    }
                }
            }
            #[cfg(not(target_arch = "aarch64"))]
            {
                for &(u_off, d_off, kw) in &pairs[..npairs] {
                    let su = &src[u_off + x0..u_off + x1];
                    let sd = &src[d_off + x0..d_off + x1];
                    for ((d, &vu), &vd) in dstrip.iter_mut().zip(su.iter()).zip(sd.iter()) {
                        *d += (vu + vd) * kw;
                    }
                }
                for &(s_off, kw) in &singles[..nsingles] {
                    let ss = &src[s_off + x0..s_off + x1];
                    for (d, &vs) in dstrip.iter_mut().zip(ss.iter()) {
                        *d += vs * kw;
                    }
                }
            }
            x0 = x1;
        }
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn gaussian_vert_strip_neon(
    src_col: *const f32,
    dst: *mut f32,
    blocks: usize,
    pairs: &[(usize, usize, f32)],
    singles: &[(usize, f32)],
) {
    use std::arch::aarch64::*;
    unsafe {
        let mut p_chunks = pairs.chunks_exact(4);
        for chunk in p_chunks.by_ref() {
            let (u0, d0_off, k0) = chunk[0];
            let (u1, d1_off, k1) = chunk[1];
            let (u2, d2_off, k2) = chunk[2];
            let (u3, d3_off, k3) = chunk[3];
            let kw0 = vdupq_n_f32(k0);
            let kw1 = vdupq_n_f32(k1);
            let kw2 = vdupq_n_f32(k2);
            let kw3 = vdupq_n_f32(k3);
            let mut pu0 = src_col.add(u0);
            let mut pd0 = src_col.add(d0_off);
            let mut pu1 = src_col.add(u1);
            let mut pd1 = src_col.add(d1_off);
            let mut pu2 = src_col.add(u2);
            let mut pd2 = src_col.add(d2_off);
            let mut pu3 = src_col.add(u3);
            let mut pd3 = src_col.add(d3_off);
            let mut dp = dst;
            for _ in 0..blocks {
                let mut a0 = vld1q_f32(dp);
                let mut a1 = vld1q_f32(dp.add(4));
                let mut a2 = vld1q_f32(dp.add(8));
                let mut a3 = vld1q_f32(dp.add(12));

                a0 = vfmaq_f32(a0, vaddq_f32(vld1q_f32(pu0), vld1q_f32(pd0)), kw0);
                a1 = vfmaq_f32(a1, vaddq_f32(vld1q_f32(pu0.add(4)), vld1q_f32(pd0.add(4))), kw0);
                a2 = vfmaq_f32(a2, vaddq_f32(vld1q_f32(pu0.add(8)), vld1q_f32(pd0.add(8))), kw0);
                a3 = vfmaq_f32(a3, vaddq_f32(vld1q_f32(pu0.add(12)), vld1q_f32(pd0.add(12))), kw0);

                a0 = vfmaq_f32(a0, vaddq_f32(vld1q_f32(pu1), vld1q_f32(pd1)), kw1);
                a1 = vfmaq_f32(a1, vaddq_f32(vld1q_f32(pu1.add(4)), vld1q_f32(pd1.add(4))), kw1);
                a2 = vfmaq_f32(a2, vaddq_f32(vld1q_f32(pu1.add(8)), vld1q_f32(pd1.add(8))), kw1);
                a3 = vfmaq_f32(a3, vaddq_f32(vld1q_f32(pu1.add(12)), vld1q_f32(pd1.add(12))), kw1);

                a0 = vfmaq_f32(a0, vaddq_f32(vld1q_f32(pu2), vld1q_f32(pd2)), kw2);
                a1 = vfmaq_f32(a1, vaddq_f32(vld1q_f32(pu2.add(4)), vld1q_f32(pd2.add(4))), kw2);
                a2 = vfmaq_f32(a2, vaddq_f32(vld1q_f32(pu2.add(8)), vld1q_f32(pd2.add(8))), kw2);
                a3 = vfmaq_f32(a3, vaddq_f32(vld1q_f32(pu2.add(12)), vld1q_f32(pd2.add(12))), kw2);

                a0 = vfmaq_f32(a0, vaddq_f32(vld1q_f32(pu3), vld1q_f32(pd3)), kw3);
                a1 = vfmaq_f32(a1, vaddq_f32(vld1q_f32(pu3.add(4)), vld1q_f32(pd3.add(4))), kw3);
                a2 = vfmaq_f32(a2, vaddq_f32(vld1q_f32(pu3.add(8)), vld1q_f32(pd3.add(8))), kw3);
                a3 = vfmaq_f32(a3, vaddq_f32(vld1q_f32(pu3.add(12)), vld1q_f32(pd3.add(12))), kw3);

                vst1q_f32(dp, a0);
                vst1q_f32(dp.add(4), a1);
                vst1q_f32(dp.add(8), a2);
                vst1q_f32(dp.add(12), a3);

                pu0 = pu0.add(16);
                pd0 = pd0.add(16);
                pu1 = pu1.add(16);
                pd1 = pd1.add(16);
                pu2 = pu2.add(16);
                pd2 = pd2.add(16);
                pu3 = pu3.add(16);
                pd3 = pd3.add(16);
                dp = dp.add(16);
            }
        }
        for &(u_off, d_off, kw_s) in p_chunks.remainder() {
            let kw = vdupq_n_f32(kw_s);
            let mut pu = src_col.add(u_off);
            let mut pd = src_col.add(d_off);
            let mut dp = dst;
            for _ in 0..blocks {
                let d0 = vfmaq_f32(vld1q_f32(dp), vaddq_f32(vld1q_f32(pu), vld1q_f32(pd)), kw);
                let d1 = vfmaq_f32(vld1q_f32(dp.add(4)), vaddq_f32(vld1q_f32(pu.add(4)), vld1q_f32(pd.add(4))), kw);
                let d2 = vfmaq_f32(vld1q_f32(dp.add(8)), vaddq_f32(vld1q_f32(pu.add(8)), vld1q_f32(pd.add(8))), kw);
                let d3 = vfmaq_f32(vld1q_f32(dp.add(12)), vaddq_f32(vld1q_f32(pu.add(12)), vld1q_f32(pd.add(12))), kw);
                vst1q_f32(dp, d0);
                vst1q_f32(dp.add(4), d1);
                vst1q_f32(dp.add(8), d2);
                vst1q_f32(dp.add(12), d3);
                pu = pu.add(16);
                pd = pd.add(16);
                dp = dp.add(16);
            }
        }
        for &(s_off, kw_s) in singles {
            let kw = vdupq_n_f32(kw_s);
            let mut ps = src_col.add(s_off);
            let mut dp = dst;
            for _ in 0..blocks {
                vst1q_f32(dp, vfmaq_f32(vld1q_f32(dp), vld1q_f32(ps), kw));
                vst1q_f32(dp.add(4), vfmaq_f32(vld1q_f32(dp.add(4)), vld1q_f32(ps.add(4)), kw));
                vst1q_f32(dp.add(8), vfmaq_f32(vld1q_f32(dp.add(8)), vld1q_f32(ps.add(8)), kw));
                vst1q_f32(dp.add(12), vfmaq_f32(vld1q_f32(dp.add(12)), vld1q_f32(ps.add(12)), kw));
                ps = ps.add(16);
                dp = dp.add(16);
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
    for py in oy0..oy1 {
        let ay = (py as isize - cy0) as usize;
        let arow = &alpha[ay * bw + ax_off..ay * bw + ax_off + ow];
        let orow = &mut out[(py - oy0) * ow * 4..(py - oy0 + 1) * ow * 4];
        colorize_row(orow, arow, c);
    }
    ShadowSubrect { pixels: out, x0: ox0, y0: oy0, w: ow, h: oh }
}

#[inline]
fn colorize_row(orow: &mut [u8], arow: &[f32], c: [f32; 4]) {
    let mut off = 0usize;
    #[cfg(target_arch = "aarch64")]
    {
        let chunks = arow.len() / 16;
        if chunks > 0 {
            // SAFETY: `chunks * 16 <= arow.len()`, `chunks * 64 <= orow.len()`.
            unsafe {
                colorize_row_neon(orow.as_mut_ptr(), arow.as_ptr(), chunks, c);
            }
            off = chunks * 16;
        }
    }
    for (o, &a) in orow[off * 4..].chunks_exact_mut(4).zip(&arow[off..]) {
        if a > 0.0 {
            o[0] = byte(c[0] * a);
            o[1] = byte(c[1] * a);
            o[2] = byte(c[2] * a);
            o[3] = byte(c[3] * a);
        }
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn colorize_row_neon(mut dst: *mut u8, mut src: *const f32, chunks: usize, c: [f32; 4]) {
    use std::arch::aarch64::*;
    #[target_feature(enable = "neon")]
    #[inline]
    unsafe fn pack_chan(
        a0: float32x4_t,
        a1: float32x4_t,
        a2: float32x4_t,
        a3: float32x4_t,
        ck: float32x4_t,
        half: float32x4_t,
        v255: float32x4_t,
    ) -> uint8x16_t {
        let q0 = vqmovn_u32(vcvtq_u32_f32(vaddq_f32(vminq_f32(vmulq_f32(a0, ck), v255), half)));
        let q1 = vqmovn_u32(vcvtq_u32_f32(vaddq_f32(vminq_f32(vmulq_f32(a1, ck), v255), half)));
        let q2 = vqmovn_u32(vcvtq_u32_f32(vaddq_f32(vminq_f32(vmulq_f32(a2, ck), v255), half)));
        let q3 = vqmovn_u32(vcvtq_u32_f32(vaddq_f32(vminq_f32(vmulq_f32(a3, ck), v255), half)));
        let lo = vqmovn_u16(vcombine_u16(q0, q1));
        let hi = vqmovn_u16(vcombine_u16(q2, q3));
        vcombine_u8(lo, hi)
    }
    unsafe {
        let zero = vdupq_n_f32(0.0);
        let half = vdupq_n_f32(0.5);
        let v255 = vdupq_n_f32(255.0);
        let c3 = vdupq_n_f32(c[3].clamp(0.0, 1.0) * 255.0);
        if c[0] == 0.0 && c[1] == 0.0 && c[2] == 0.0 {
            let z8 = vdupq_n_u8(0);
            for _ in 0..chunks {
                let a0 = vmaxq_f32(vld1q_f32(src), zero);
                let a1 = vmaxq_f32(vld1q_f32(src.add(4)), zero);
                let a2 = vmaxq_f32(vld1q_f32(src.add(8)), zero);
                let a3 = vmaxq_f32(vld1q_f32(src.add(12)), zero);
                let sa = pack_chan(a0, a1, a2, a3, c3, half, v255);
                vst4q_u8(dst, uint8x16x4_t(z8, z8, z8, sa));
                src = src.add(16);
                dst = dst.add(64);
            }
            return;
        }
        let c0 = vdupq_n_f32(c[0].clamp(0.0, 1.0) * 255.0);
        let c1 = vdupq_n_f32(c[1].clamp(0.0, 1.0) * 255.0);
        let c2 = vdupq_n_f32(c[2].clamp(0.0, 1.0) * 255.0);
        for _ in 0..chunks {
            let a0 = vmaxq_f32(vld1q_f32(src), zero);
            let a1 = vmaxq_f32(vld1q_f32(src.add(4)), zero);
            let a2 = vmaxq_f32(vld1q_f32(src.add(8)), zero);
            let a3 = vmaxq_f32(vld1q_f32(src.add(12)), zero);
            let out = uint8x16x4_t(
                pack_chan(a0, a1, a2, a3, c0, half, v255),
                pack_chan(a0, a1, a2, a3, c1, half, v255),
                pack_chan(a0, a1, a2, a3, c2, half, v255),
                pack_chan(a0, a1, a2, a3, c3, half, v255),
            );
            vst4q_u8(dst, out);
            src = src.add(16);
            dst = dst.add(64);
        }
    }
}

/// Horizontal box blur of window `[i - before, i + after]` divided by `d` on `active_y0..active_y1`.
#[allow(clippy::too_many_arguments)]
fn box_blur_horiz(
    src: &[f32],
    dst: &mut [f32],
    w: usize,
    active_y0: usize,
    active_y1: usize,
    before: usize,
    after: usize,
    d: usize,
) {
    let inv_d = 1.0 / d as f32;
    let lead_end = (before + 1).min(w);
    let mid_end = w.saturating_sub(after).max(lead_end);
    for y in active_y0..active_y1 {
        let base = y * w;
        let s = &src[base..base + w];
        let out = &mut dst[base..base + w];
        let mut sum = 0.0f32;
        for &v in s.iter().take(after.min(w)) {
            sum += v;
        }
        for i in 0..lead_end {
            if i + after < w {
                sum += s[i + after];
            }
            out[i] = sum * inv_d;
        }
        for i in lead_end..mid_end {
            sum += s[i + after] - s[i - before - 1];
            out[i] = sum * inv_d;
        }
        for i in mid_end..w {
            if i + after < w {
                sum += s[i + after];
            }
            if i > before {
                sum -= s[i - before - 1];
            }
            out[i] = sum * inv_d;
        }
    }
}

/// Row-major vertical box blur of window `[y - before, y + after]` divided by `d`.
/// Inner loops run over contiguous `x` so LLVM / NEON vectorize cleanly with zero cache thrash.
#[allow(clippy::too_many_arguments)]
fn box_blur_vert(
    src: &[f32],
    dst: &mut [f32],
    sum_row: &mut Vec<f32>,
    w: usize,
    h: usize,
    before: usize,
    after: usize,
    d: usize,
) {
    let inv_d = 1.0 / d as f32;
    sum_row.clear();
    sum_row.resize(w, 0.0);
    let sr = &mut sum_row[..w];
    for sy in 0..after.min(h) {
        let row = &src[sy * w..(sy + 1) * w];
        for (acc, &v) in sr.iter_mut().zip(row.iter()) {
            *acc += v;
        }
    }
    for y in 0..h {
        let add_row = if y + after < h { Some(&src[(y + after) * w..(y + after + 1) * w]) } else { None };
        let sub_row = if y > before { Some(&src[(y - before - 1) * w..(y - before) * w]) } else { None };
        let out = &mut dst[y * w..(y + 1) * w];
        match (add_row, sub_row) {
            (Some(a), Some(b)) => {
                for ((acc, o), (&va, &vb)) in sr.iter_mut().zip(out.iter_mut()).zip(a.iter().zip(b.iter())) {
                    *acc += va - vb;
                    *o = *acc * inv_d;
                }
            }
            (Some(a), None) => {
                for ((acc, o), &va) in sr.iter_mut().zip(out.iter_mut()).zip(a.iter()) {
                    *acc += va;
                    *o = *acc * inv_d;
                }
            }
            (None, Some(b)) => {
                for ((acc, o), &vb) in sr.iter_mut().zip(out.iter_mut()).zip(b.iter()) {
                    *acc -= vb;
                    *o = *acc * inv_d;
                }
            }
            (None, None) => {
                for (&acc, o) in sr.iter().zip(out.iter_mut()) {
                    *o = acc * inv_d;
                }
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn test_multiscale_blur_max_diff_u8(input: &[f32], w: usize, h: usize, sigma: f64) -> u8 {
    let mut fast = input.to_vec();
    let mut tmp = vec![0.0f32; w * h];
    let mut sum_row = Vec::new();
    blur(&mut fast, &mut tmp, &mut sum_row, w, h, 0, h, sigma);

    let mut direct = input.to_vec();
    let mut tmp2 = vec![0.0f32; w * h];
    gaussian_blur_direct(&mut direct, &mut tmp2, w, h, 0, h, sigma);

    fast.iter()
        .zip(&direct)
        .map(|(&a, &b)| byte(a).abs_diff(byte(b)))
        .max()
        .unwrap_or(0)
}

#[cfg(test)]
pub(crate) fn test_apply_scalar_ref(dst: &mut [u8], src: &[u8], alpha: f32, op: Composite, mask: &[u8]) {
    let skip_transparent = bounded(op);
    if is_porter_duff(op) {
        let alpha_full = (alpha - 1.0).abs() < 1e-6;
        let alpha_u32 = (alpha.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
        for (i, (d, s)) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)).enumerate() {
            let m = mask[i];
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
    } else {
        for (i, (d, s)) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)).enumerate() {
            let m = mask[i];
            if m == 0 || (skip_transparent && s[3] == 0) {
                continue;
            }
            let sv = [unit(s[0]) * alpha, unit(s[1]) * alpha, unit(s[2]) * alpha, unit(s[3]) * alpha];
            let dv = [unit(d[0]), unit(d[1]), unit(d[2]), unit(d[3])];
            let out = pixel(sv, dv, op);
            if m == 255 {
                for k in 0..4 {
                    d[k] = byte(out[k]);
                }
            } else {
                let mf = unit(m);
                for k in 0..4 {
                    d[k] = byte(dv[k] + (out[k] - dv[k]) * mf);
                }
            }
        }
    }
}
