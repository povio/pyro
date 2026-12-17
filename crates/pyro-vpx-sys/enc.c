/* Thin C wrapper around libvpx's VP8/VP9 encoder API (`vpx/vpx_encoder.h`, `vpx/vp8cx.h`).
   Keeps struct layout and variadic `vpx_codec_control` type-checked against libvpx's headers. */
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#if defined(_WIN32)
#include <windows.h>
#else
#include <unistd.h>
#endif

#include "vpx/vp8cx.h"
#include "vpx/vpx_encoder.h"
#include "vpx/vpx_image.h"

typedef struct PyroVpxEncoder {
    vpx_codec_ctx_t ctx;
    vpx_codec_enc_cfg_t cfg;
    vpx_image_t img;
    int is_vp9;
    unsigned int width;
    unsigned int height;
    unsigned int bit_depth;
    int chroma_444;
    int rc_mode; /* 0 = VBR, 1 = CBR, 2 = Q */
    unsigned int temporal_layers;
    uint64_t frame_index;
    int last_quantizer;
    uint8_t *out_buf;
    size_t out_cap;
} PyroVpxEncoder;

static unsigned int online_cpus(void) {
#if defined(_WIN32)
    SYSTEM_INFO info;
    GetSystemInfo(&info);
    return info.dwNumberOfProcessors > 0 ? (unsigned int)info.dwNumberOfProcessors : 1;
#else
    long n = sysconf(_SC_NPROCESSORS_ONLN);
    return n > 0 ? (unsigned int)n : 1;
#endif
}

/* Encoder threads for a frame of `width` x `height` (one below 640 wide), never more than the machine has.
   VP9 splits the work by superblock rows (`VP9E_SET_ROW_MT`), and its real-time row-MT output is bit-exact whatever the
   thread count (`row_mt_bit_exact`), so it scales up to 4 / 6 / 8 / 12 threads from 640 / 1280 / 1920 / 4K.
   VP8 splits by macroblock rows and its mode decisions drift with the thread count (luma PSNR on noisy 1080p: -0.3 dB at
   2 threads, -0.7 dB at 4, -1 dB at 6 or more), so it keeps the browsers' real-time choice: 2 from 640, 4 from 1280. */
static unsigned int encoder_threads(int is_vp9, unsigned int width, unsigned int height) {
    unsigned int want = 1;
    if (is_vp9) {
        uint64_t pixels = (uint64_t)width * (uint64_t)height;
        if (pixels >= 3840ull * 2160ull) want = 12;
        else if (width >= 1920) want = 8;
        else if (width >= 1280) want = 6;
        else if (width >= 640) want = 4;
    } else {
        if (width >= 1280) want = 4;
        else if (width >= 640) want = 2;
    }
    unsigned int cpus = online_cpus();
    return want < cpus ? want : cpus;
}

static int pyro_vp9_tile_columns(unsigned int width) {
    if (width >= 2560u) return 3; /* 8 tile columns */
    if (width >= 1024u) return 2; /* 4 tile columns */
    if (width >= 512u) return 1;  /* 2 tile columns */
    return 0;
}

PyroVpxEncoder *pyro_vpx_enc_open(
    int is_vp9,
    unsigned int profile,
    unsigned int bit_depth,
    int chroma_444,
    unsigned int width,
    unsigned int height,
    unsigned int bitrate_kbps,
    unsigned int rc_mode,
    unsigned int temporal_layers
) {
    vpx_codec_iface_t *iface = is_vp9 ? vpx_codec_vp9_cx() : vpx_codec_vp8_cx();
    if (!iface) return NULL;

    PyroVpxEncoder *enc = (PyroVpxEncoder *)calloc(1, sizeof(PyroVpxEncoder));
    if (!enc) return NULL;

    if (vpx_codec_enc_config_default(iface, &enc->cfg, 0) != VPX_CODEC_OK) {
        free(enc);
        return NULL;
    }

    enc->is_vp9 = is_vp9;
    enc->width = width;
    enc->height = height;
    enc->bit_depth = bit_depth;
    enc->chroma_444 = chroma_444;
    enc->rc_mode = (int)rc_mode;
    enc->temporal_layers = temporal_layers;
    enc->last_quantizer = -1;

    if (bitrate_kbps < 1) bitrate_kbps = 1;
    if (bitrate_kbps > 1000000) bitrate_kbps = 1000000;

    enc->cfg.g_w = width;
    enc->cfg.g_h = height;
    enc->cfg.g_timebase.num = 1;
    enc->cfg.g_timebase.den = 1000000;
    enc->cfg.g_threads = encoder_threads(is_vp9, width, height);
    enc->cfg.g_lag_in_frames = 0;
    enc->cfg.g_pass = VPX_RC_ONE_PASS;
    enc->cfg.rc_dropframe_thresh = 0;
    enc->cfg.rc_resize_allowed = 0;
    enc->cfg.kf_mode = VPX_KF_AUTO;
    enc->cfg.kf_min_dist = 0;
    enc->cfg.kf_max_dist = 999999;
    enc->cfg.rc_target_bitrate = bitrate_kbps;
    enc->cfg.rc_undershoot_pct = 100;
    enc->cfg.rc_overshoot_pct = 100;
    enc->cfg.rc_end_usage = (rc_mode == 1) ? VPX_CBR : (rc_mode == 2) ? VPX_Q : VPX_VBR;
    if (rc_mode == 2) {
        enc->cfg.rc_min_quantizer = 0;
        enc->cfg.rc_max_quantizer = 63;
    } else if (is_vp9 && bit_depth > 8) {
        enc->cfg.rc_max_quantizer = 48;
    }

    vpx_codec_flags_t init_flags = 0;
    if (is_vp9) {
        enc->cfg.g_profile = profile;
        enc->cfg.g_bit_depth =
            (bit_depth == 12) ? VPX_BITS_12 : (bit_depth == 10) ? VPX_BITS_10 : VPX_BITS_8;
        enc->cfg.g_input_bit_depth = bit_depth;
        if (bit_depth > 8) {
            init_flags |= VPX_CODEC_USE_HIGHBITDEPTH;
        }
    }

    if (temporal_layers == 2) {
        enc->cfg.ss_number_layers = 1;
        enc->cfg.ts_number_layers = 2;
        enc->cfg.ts_periodicity = 2;
        enc->cfg.ts_layer_id[0] = 0;
        enc->cfg.ts_layer_id[1] = 1;
        enc->cfg.ts_rate_decimator[0] = 2;
        enc->cfg.ts_rate_decimator[1] = 1;
        unsigned int br0 = (bitrate_kbps * 60 + 99) / 100;
        if (br0 < 1) br0 = 1;
        enc->cfg.ts_target_bitrate[0] = br0;
        enc->cfg.ts_target_bitrate[1] = bitrate_kbps;
        enc->cfg.layer_target_bitrate[0] = br0;
        enc->cfg.layer_target_bitrate[1] = bitrate_kbps;
        enc->cfg.g_error_resilient = VPX_ERROR_RESILIENT_DEFAULT;
        if (is_vp9) {
            enc->cfg.temporal_layering_mode = VP9E_TEMPORAL_LAYERING_MODE_0101;
        }
    } else if (temporal_layers == 3) {
        enc->cfg.ss_number_layers = 1;
        enc->cfg.ts_number_layers = 3;
        enc->cfg.ts_periodicity = 4;
        enc->cfg.ts_layer_id[0] = 0;
        enc->cfg.ts_layer_id[1] = 2;
        enc->cfg.ts_layer_id[2] = 1;
        enc->cfg.ts_layer_id[3] = 2;
        enc->cfg.ts_rate_decimator[0] = 4;
        enc->cfg.ts_rate_decimator[1] = 2;
        enc->cfg.ts_rate_decimator[2] = 1;
        unsigned int br0 = (bitrate_kbps * 45 + 99) / 100;
        unsigned int br1 = (bitrate_kbps * 70 + 99) / 100;
        if (br0 < 1) br0 = 1;
        if (br1 < br0) br1 = br0;
        enc->cfg.ts_target_bitrate[0] = br0;
        enc->cfg.ts_target_bitrate[1] = br1;
        enc->cfg.ts_target_bitrate[2] = bitrate_kbps;
        enc->cfg.layer_target_bitrate[0] = br0;
        enc->cfg.layer_target_bitrate[1] = br1;
        enc->cfg.layer_target_bitrate[2] = bitrate_kbps;
        enc->cfg.g_error_resilient = VPX_ERROR_RESILIENT_DEFAULT;
        if (is_vp9) {
            enc->cfg.temporal_layering_mode = VP9E_TEMPORAL_LAYERING_MODE_0212;
        }
    }

    if (vpx_codec_enc_init(&enc->ctx, iface, &enc->cfg, init_flags) != VPX_CODEC_OK) {
        free(enc);
        return NULL;
    }

    /* Pre-populate invariant vpx_image_t fields once instead of memset+init every frame. */
    if (bit_depth > 8) {
        enc->img.fmt = chroma_444 ? VPX_IMG_FMT_I44416 : VPX_IMG_FMT_I42016;
        enc->img.bps = chroma_444 ? 48 : 24;
    } else {
        enc->img.fmt = chroma_444 ? VPX_IMG_FMT_I444 : VPX_IMG_FMT_I420;
        enc->img.bps = chroma_444 ? 24 : 12;
    }
    enc->img.cs = VPX_CS_BT_709;
    enc->img.range = VPX_CR_STUDIO_RANGE;
    enc->img.w = width;
    enc->img.h = height;
    enc->img.d_w = width;
    enc->img.d_h = height;
    enc->img.r_w = width;
    enc->img.r_h = height;
    enc->img.bit_depth = bit_depth;
    enc->img.x_chroma_shift = chroma_444 ? 0 : 1;
    enc->img.y_chroma_shift = chroma_444 ? 0 : 1;

    /* Fast real-time encoding: VP9 speed 9 + row-MT + tiles; VP8 speed 10 + token partitions. */
    vpx_codec_control(&enc->ctx, VP8E_SET_CPUUSED, is_vp9 ? 9 : 10);
    vpx_codec_control(&enc->ctx, VP8E_SET_ENABLEAUTOALTREF, 0u);
    vpx_codec_control(&enc->ctx, VP8E_SET_STATIC_THRESHOLD, 100u);

    if (is_vp9) {
        vpx_codec_control(&enc->ctx, VP9E_SET_COLOR_SPACE, VPX_CS_BT_709);
        vpx_codec_control(&enc->ctx, VP9E_SET_COLOR_RANGE, VPX_CR_STUDIO_RANGE);
        vpx_codec_control(&enc->ctx, VP9E_SET_TILE_COLUMNS, pyro_vp9_tile_columns(width));
        vpx_codec_control(&enc->ctx, VP9E_SET_FRAME_PARALLEL_DECODING, 1u);
        if (enc->cfg.g_threads > 1) {
            vpx_codec_control(&enc->ctx, VP9E_SET_ROW_MT, 1u);
        }
        if (bit_depth > 8) {
            vpx_codec_control(&enc->ctx, VP9E_SET_VALIDATE_HBD_INPUT, 0u);
        }
        if (temporal_layers > 1) {
            vpx_codec_control(&enc->ctx, VP9E_SET_SVC, 1);
        }
        if (rc_mode == 2) {
            vpx_codec_control(&enc->ctx, VP8E_SET_CQ_LEVEL, 32u);
        } else {
            /* Cyclic refresh AQ (3): standard WebRTC realtime setting. */
            vpx_codec_control(&enc->ctx, VP9E_SET_AQ_MODE, 3u);
        }
    } else {
        vp8e_token_partitions parts = VP8_ONE_TOKENPARTITION;
        if (enc->cfg.g_threads >= 8u) {
            parts = VP8_EIGHT_TOKENPARTITION;
        } else if (enc->cfg.g_threads >= 4u) {
            parts = VP8_FOUR_TOKENPARTITION;
        } else if (enc->cfg.g_threads >= 2u) {
            parts = VP8_TWO_TOKENPARTITION;
        }
        vpx_codec_control(&enc->ctx, VP8E_SET_TOKEN_PARTITIONS, parts);
    }

    return enc;
}

int pyro_vpx_enc_encode(
    PyroVpxEncoder *enc,
    const uint8_t *y_plane,
    const uint8_t *u_plane,
    const uint8_t *v_plane,
    int y_stride,
    int uv_stride,
    int64_t pts,
    unsigned long duration,
    int force_key,
    int quantizer, /* -1 = none, 0..255 for VP9 quantizer mode */
    const uint8_t **out_data,
    size_t *out_len,
    int *out_is_key,
    uint8_t *out_temporal_layer
) {
    if (!enc || !y_plane || !u_plane || !v_plane) return -1;

    enc->img.planes[0] = (unsigned char *)y_plane;
    enc->img.planes[1] = (unsigned char *)u_plane;
    enc->img.planes[2] = (unsigned char *)v_plane;
    enc->img.stride[0] = y_stride;
    enc->img.stride[1] = uv_stride;
    enc->img.stride[2] = uv_stride;

    if (enc->rc_mode == 2 && quantizer >= 0) {
        unsigned int q = (unsigned int)((quantizer * 63 + 127) / 255);
        if (q > 63) q = 63;
        if ((int)q != enc->last_quantizer) {
            if (enc->is_vp9) {
                /* VP9 VPX_Q mode uses cq_level directly (min=0, max=63); avoid calling
                   vpx_codec_enc_config_set + VP8E_SET_CQ_LEVEL which runs vp9_change_config twice. */
                vpx_codec_control(&enc->ctx, VP8E_SET_CQ_LEVEL, q);
            } else {
                enc->cfg.rc_min_quantizer = q;
                enc->cfg.rc_max_quantizer = q;
                vpx_codec_enc_config_set(&enc->ctx, &enc->cfg);
            }
            enc->last_quantizer = (int)q;
        }
    }

    vpx_enc_frame_flags_t flags = 0;
    if (force_key || enc->frame_index == 0) {
        flags |= VPX_EFLAG_FORCE_KF;
        enc->frame_index = 0;
    }

    unsigned int tl = 0;
    if (enc->temporal_layers > 1 && enc->cfg.ts_periodicity > 0) {
        unsigned int pos = (unsigned int)(enc->frame_index % enc->cfg.ts_periodicity);
        tl = enc->cfg.ts_layer_id[pos];
        if (enc->is_vp9) {
            vpx_svc_layer_id_t lid;
            memset(&lid, 0, sizeof(lid));
            lid.spatial_layer_id = 0;
            lid.temporal_layer_id = (int)tl;
            lid.temporal_layer_id_per_spatial[0] = (int)tl;
            vpx_codec_control(&enc->ctx, VP9E_SET_SVC_LAYER_ID, &lid);
        } else if (!(flags & VPX_EFLAG_FORCE_KF)) {
            if (enc->temporal_layers == 2) {
                if (tl == 0) {
                    flags |= VP8_EFLAG_NO_REF_GF | VP8_EFLAG_NO_REF_ARF
                           | VP8_EFLAG_NO_UPD_GF | VP8_EFLAG_NO_UPD_ARF;
                } else {
                    flags |= VP8_EFLAG_NO_REF_GF | VP8_EFLAG_NO_REF_ARF
                           | VP8_EFLAG_NO_UPD_LAST | VP8_EFLAG_NO_UPD_GF | VP8_EFLAG_NO_UPD_ARF
                           | VP8_EFLAG_NO_UPD_ENTROPY;
                }
            } else if (enc->temporal_layers == 3) {
                if (pos == 0) {
                    flags |= VP8_EFLAG_NO_REF_GF | VP8_EFLAG_NO_REF_ARF
                           | VP8_EFLAG_NO_UPD_GF | VP8_EFLAG_NO_UPD_ARF;
                } else if (pos == 2) {
                    flags |= VP8_EFLAG_NO_REF_GF | VP8_EFLAG_NO_REF_ARF
                           | VP8_EFLAG_NO_UPD_LAST | VP8_EFLAG_NO_UPD_ARF
                           | VP8_EFLAG_NO_UPD_ENTROPY;
                } else if (pos == 1) {
                    flags |= VP8_EFLAG_NO_REF_GF | VP8_EFLAG_NO_REF_ARF
                           | VP8_EFLAG_NO_UPD_LAST | VP8_EFLAG_NO_UPD_GF | VP8_EFLAG_NO_UPD_ARF
                           | VP8_EFLAG_NO_UPD_ENTROPY;
                } else {
                    flags |= VP8_EFLAG_NO_REF_ARF
                           | VP8_EFLAG_NO_UPD_LAST | VP8_EFLAG_NO_UPD_GF | VP8_EFLAG_NO_UPD_ARF
                           | VP8_EFLAG_NO_UPD_ENTROPY;
                }
            }
        }
    }

    if (duration == 0) duration = 1;
    if (vpx_codec_encode(&enc->ctx, &enc->img, pts, duration, flags, VPX_DL_REALTIME) != VPX_CODEC_OK) {
        return -2;
    }

    const uint8_t *first_buf = NULL;
    size_t total = 0;
    int multi_pkt = 0;
    int is_key = 0;
    vpx_codec_iter_t iter = NULL;
    const vpx_codec_cx_pkt_t *pkt;
    while ((pkt = vpx_codec_get_cx_data(&enc->ctx, &iter)) != NULL) {
        if (pkt->kind != VPX_CODEC_CX_FRAME_PKT) continue;
        if (pkt->data.frame.flags & VPX_FRAME_IS_KEY) is_key = 1;
        if (!multi_pkt && total == 0) {
            first_buf = (const uint8_t *)pkt->data.frame.buf;
            total = pkt->data.frame.sz;
            continue;
        }
        size_t need = total + pkt->data.frame.sz;
        if (need > enc->out_cap) {
            size_t cap = enc->out_cap ? enc->out_cap * 2 : 4096;
            while (cap < need) cap *= 2;
            uint8_t *next = (uint8_t *)realloc(enc->out_buf, cap);
            if (!next) return -3;
            enc->out_buf = next;
            enc->out_cap = cap;
        }
        if (!multi_pkt) {
            memcpy(enc->out_buf, first_buf, total);
            multi_pkt = 1;
        }
        memcpy(enc->out_buf + total, pkt->data.frame.buf, pkt->data.frame.sz);
        total += pkt->data.frame.sz;
    }
    if (total == 0) return -4;

    enc->frame_index++;
    *out_data = multi_pkt ? enc->out_buf : first_buf;
    *out_len = total;
    *out_is_key = is_key;
    *out_temporal_layer = (uint8_t)tl;
    return 0;
}

void pyro_vpx_enc_close(PyroVpxEncoder *enc) {
    if (!enc) return;
    vpx_codec_destroy(&enc->ctx);
    free(enc->out_buf);
    free(enc);
}
