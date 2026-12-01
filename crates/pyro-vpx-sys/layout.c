/* The layout of the libvpx structs src/lib.rs declares, as this target's C compiler lays them out: the crate's tests
   compare them with Rust's, so a field that moves in a new libvpx release (or a target with other padding) fails a test
   instead of corrupting memory. Nothing here is called; the archive member is dropped from a normal link. */
#include <stddef.h>

#include "vpx/vpx_decoder.h"
#include "vpx/vpx_frame_buffer.h"
#include "vpx/vpx_image.h"

const size_t pyro_vpx_layout[] = {
    sizeof(vpx_image_t),
    offsetof(vpx_image_t, fmt),
    offsetof(vpx_image_t, cs),
    offsetof(vpx_image_t, range),
    offsetof(vpx_image_t, w),
    offsetof(vpx_image_t, h),
    offsetof(vpx_image_t, bit_depth),
    offsetof(vpx_image_t, d_w),
    offsetof(vpx_image_t, d_h),
    offsetof(vpx_image_t, x_chroma_shift),
    offsetof(vpx_image_t, y_chroma_shift),
    offsetof(vpx_image_t, planes),
    offsetof(vpx_image_t, stride),
    offsetof(vpx_image_t, user_priv),
    offsetof(vpx_image_t, fb_priv),
    sizeof(vpx_codec_ctx_t),
    offsetof(vpx_codec_ctx_t, err),
    offsetof(vpx_codec_ctx_t, priv),
    sizeof(vpx_codec_dec_cfg_t),
    offsetof(vpx_codec_dec_cfg_t, threads),
    offsetof(vpx_codec_dec_cfg_t, w),
    offsetof(vpx_codec_dec_cfg_t, h),
    sizeof(vpx_codec_frame_buffer_t),
    offsetof(vpx_codec_frame_buffer_t, data),
    offsetof(vpx_codec_frame_buffer_t, size),
    offsetof(vpx_codec_frame_buffer_t, priv),
    VPX_DECODER_ABI_VERSION,
    VPX_IMG_FMT_I420,
    VPX_IMG_FMT_I42016,
    VPX_IMG_FMT_I444,
    VPX_IMG_FMT_HIGHBITDEPTH,
};
