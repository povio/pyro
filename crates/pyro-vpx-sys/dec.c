/* Thin C wrappers around libvpx's variadic `vpx_codec_control` for VP9 decoder
   performance controls (keeps control IDs and argument types checked against
   libvpx's headers). */
#include "vpx/vp8dx.h"
#include "vpx/vpx_decoder.h"

vpx_codec_err_t pyro_vpx_dec_set_row_mt(vpx_codec_ctx_t *ctx, int enabled) {
    if (!ctx) return VPX_CODEC_INVALID_PARAM;
    return vpx_codec_control(ctx, VP9D_SET_ROW_MT, enabled ? 1 : 0);
}

vpx_codec_err_t pyro_vpx_dec_set_loop_filter_opt(vpx_codec_ctx_t *ctx, int enabled) {
    if (!ctx) return VPX_CODEC_INVALID_PARAM;
    return vpx_codec_control(ctx, VP9D_SET_LOOP_FILTER_OPT, enabled ? 1 : 0);
}
