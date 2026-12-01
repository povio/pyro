//! Raw declarations for the part of libvpx's decoder API that pyro-media uses (`vpx/vpx_decoder.h`,
//! `vpx/vpx_image.h`, `vpx/vpx_frame_buffer.h`). Written by hand, not generated, so no libclang is needed; the layouts are
//! compared with the C compiler's in this crate's tests (`layout.c`) and by `abi_matches()` at run time.
#![allow(non_camel_case_types)]

use std::os::raw::{c_char, c_int, c_long, c_uint, c_void};

/// `vpx_codec_err_t`.
pub type vpx_codec_err_t = c_int;
pub const VPX_CODEC_OK: vpx_codec_err_t = 0;

pub const VPX_IMG_FMT_PLANAR: c_int = 0x100;
pub const VPX_IMG_FMT_HIGHBITDEPTH: c_int = 0x800;
pub const VPX_IMG_FMT_I420: c_int = VPX_IMG_FMT_PLANAR | 2;
pub const VPX_IMG_FMT_I422: c_int = VPX_IMG_FMT_PLANAR | 5;
pub const VPX_IMG_FMT_I444: c_int = VPX_IMG_FMT_PLANAR | 6;
pub const VPX_IMG_FMT_I440: c_int = VPX_IMG_FMT_PLANAR | 7;
pub const VPX_IMG_FMT_I42016: c_int = VPX_IMG_FMT_I420 | VPX_IMG_FMT_HIGHBITDEPTH;

/// `vpx_color_space_t`.
pub const VPX_CS_UNKNOWN: c_int = 0;
pub const VPX_CS_BT_601: c_int = 1;
pub const VPX_CS_BT_709: c_int = 2;
pub const VPX_CS_SMPTE_170: c_int = 3;
pub const VPX_CS_SMPTE_240: c_int = 4;
pub const VPX_CS_BT_2020: c_int = 5;
pub const VPX_CS_SRGB: c_int = 7;
/// `vpx_color_range_t`: 0 studio range, 1 full range.
pub const VPX_CR_FULL_RANGE: c_int = 1;

/// `VPX_DECODER_ABI_VERSION` (`3 + VPX_CODEC_ABI_VERSION`, `VPX_CODEC_ABI_VERSION` = `4 + VPX_IMAGE_ABI_VERSION`).
pub const VPX_DECODER_ABI_VERSION: c_int = 3 + 4 + 5;

#[repr(C)]
pub struct vpx_codec_iface_t {
    _opaque: [u8; 0],
}
#[repr(C)]
pub struct vpx_codec_priv_t {
    _opaque: [u8; 0],
}

#[repr(C)]
pub struct vpx_codec_ctx_t {
    pub name: *const c_char,
    pub iface: *const vpx_codec_iface_t,
    pub err: vpx_codec_err_t,
    pub err_detail: *const c_char,
    pub init_flags: c_long,
    pub config: *const c_void,
    pub priv_: *mut vpx_codec_priv_t,
}

impl vpx_codec_ctx_t {
    pub const fn zeroed() -> Self {
        Self {
            name: std::ptr::null(),
            iface: std::ptr::null(),
            err: 0,
            err_detail: std::ptr::null(),
            init_flags: 0,
            config: std::ptr::null(),
            priv_: std::ptr::null_mut(),
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct vpx_codec_dec_cfg_t {
    pub threads: c_uint,
    pub w: c_uint,
    pub h: c_uint,
}

#[repr(C)]
pub struct vpx_image_t {
    pub fmt: c_int,
    pub cs: c_int,
    pub range: c_int,
    pub w: c_uint,
    pub h: c_uint,
    pub bit_depth: c_uint,
    pub d_w: c_uint,
    pub d_h: c_uint,
    pub r_w: c_uint,
    pub r_h: c_uint,
    pub x_chroma_shift: c_uint,
    pub y_chroma_shift: c_uint,
    pub planes: [*mut u8; 4],
    pub stride: [c_int; 4],
    pub bps: c_int,
    pub user_priv: *mut c_void,
    pub img_data: *mut u8,
    pub img_data_owner: c_int,
    pub self_allocd: c_int,
    pub fb_priv: *mut c_void,
}

#[repr(C)]
pub struct vpx_codec_frame_buffer_t {
    pub data: *mut u8,
    pub size: usize,
    pub priv_: *mut c_void,
}

pub type vpx_codec_iter_t = *const c_void;
pub type vpx_get_frame_buffer_cb_fn_t = unsafe extern "C" fn(*mut c_void, usize, *mut vpx_codec_frame_buffer_t) -> c_int;
pub type vpx_release_frame_buffer_cb_fn_t = unsafe extern "C" fn(*mut c_void, *mut vpx_codec_frame_buffer_t) -> c_int;

extern "C" {
    pub fn vpx_codec_vp8_dx() -> *const vpx_codec_iface_t;
    pub fn vpx_codec_vp9_dx() -> *const vpx_codec_iface_t;
    pub fn vpx_codec_dec_init_ver(
        ctx: *mut vpx_codec_ctx_t,
        iface: *const vpx_codec_iface_t,
        cfg: *const vpx_codec_dec_cfg_t,
        flags: c_long,
        ver: c_int,
    ) -> vpx_codec_err_t;
    pub fn vpx_codec_decode(
        ctx: *mut vpx_codec_ctx_t,
        data: *const u8,
        data_sz: c_uint,
        user_priv: *mut c_void,
        deadline: c_long,
    ) -> vpx_codec_err_t;
    pub fn vpx_codec_get_frame(ctx: *mut vpx_codec_ctx_t, iter: *mut vpx_codec_iter_t) -> *mut vpx_image_t;
    pub fn vpx_codec_destroy(ctx: *mut vpx_codec_ctx_t) -> vpx_codec_err_t;
    pub fn vpx_codec_error(ctx: *const vpx_codec_ctx_t) -> *const c_char;
    pub fn vpx_codec_set_frame_buffer_functions(
        ctx: *mut vpx_codec_ctx_t,
        get: vpx_get_frame_buffer_cb_fn_t,
        release: vpx_release_frame_buffer_cb_fn_t,
        priv_: *mut c_void,
    ) -> vpx_codec_err_t;
}

/// Opaque encoder wrapper defined in `enc.c`.
#[repr(C)]
pub struct PyroVpxEncoder {
    _opaque: [u8; 0],
}

extern "C" {
    pub fn pyro_vpx_enc_open(
        is_vp9: c_int,
        profile: c_uint,
        bit_depth: c_uint,
        chroma_444: c_int,
        width: c_uint,
        height: c_uint,
        bitrate_kbps: c_uint,
        rc_mode: c_uint,
        temporal_layers: c_uint,
    ) -> *mut PyroVpxEncoder;
    pub fn pyro_vpx_enc_encode(
        enc: *mut PyroVpxEncoder,
        y_plane: *const u8,
        u_plane: *const u8,
        v_plane: *const u8,
        y_stride: c_int,
        uv_stride: c_int,
        pts: i64,
        duration: std::os::raw::c_ulong,
        force_key: c_int,
        quantizer: c_int,
        out_data: *mut *const u8,
        out_len: *mut usize,
        out_is_key: *mut c_int,
        out_temporal_layer: *mut u8,
    ) -> c_int;
    pub fn pyro_vpx_enc_close(enc: *mut PyroVpxEncoder);
}

extern "C" {
    /// `layout.c`: sizes, offsets and constants of the structs above, in the order of `layout_of_rust`.
    static pyro_vpx_layout: [usize; 31];
}

/// The same numbers as `layout.c` computes, from the Rust declarations.
fn layout_of_rust() -> [usize; 31] {
    use std::mem::{offset_of, size_of};
    [
        size_of::<vpx_image_t>(),
        offset_of!(vpx_image_t, fmt),
        offset_of!(vpx_image_t, cs),
        offset_of!(vpx_image_t, range),
        offset_of!(vpx_image_t, w),
        offset_of!(vpx_image_t, h),
        offset_of!(vpx_image_t, bit_depth),
        offset_of!(vpx_image_t, d_w),
        offset_of!(vpx_image_t, d_h),
        offset_of!(vpx_image_t, x_chroma_shift),
        offset_of!(vpx_image_t, y_chroma_shift),
        offset_of!(vpx_image_t, planes),
        offset_of!(vpx_image_t, stride),
        offset_of!(vpx_image_t, user_priv),
        offset_of!(vpx_image_t, fb_priv),
        size_of::<vpx_codec_ctx_t>(),
        offset_of!(vpx_codec_ctx_t, err),
        offset_of!(vpx_codec_ctx_t, priv_),
        size_of::<vpx_codec_dec_cfg_t>(),
        offset_of!(vpx_codec_dec_cfg_t, threads),
        offset_of!(vpx_codec_dec_cfg_t, w),
        offset_of!(vpx_codec_dec_cfg_t, h),
        size_of::<vpx_codec_frame_buffer_t>(),
        offset_of!(vpx_codec_frame_buffer_t, data),
        offset_of!(vpx_codec_frame_buffer_t, size),
        offset_of!(vpx_codec_frame_buffer_t, priv_),
        VPX_DECODER_ABI_VERSION as usize,
        VPX_IMG_FMT_I420 as usize,
        VPX_IMG_FMT_I42016 as usize,
        VPX_IMG_FMT_I444 as usize,
        VPX_IMG_FMT_HIGHBITDEPTH as usize,
    ]
}

/// True when the declarations above match the linked libvpx's headers. Decoders check it before the first use.
pub fn abi_matches() -> bool {
    // SAFETY: a constant table in the linked archive.
    let c = unsafe { std::ptr::addr_of!(pyro_vpx_layout).read() };
    c == layout_of_rust()
}

#[cfg(test)]
mod tests {
    #[test]
    fn declarations_match_the_c_headers() {
        assert!(super::abi_matches(), "C: {:?}\nRust: {:?}", unsafe { std::ptr::addr_of!(super::pyro_vpx_layout).read() }, super::layout_of_rust());
    }
}
