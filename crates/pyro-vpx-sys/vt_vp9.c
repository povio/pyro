/* Hardware-accelerated VP9 decoder via macOS VideoToolbox (Apple Silicon Media Engine).
   Supports standard 8-bit (Profile 0) and 10-bit (Profile 2) 4:2:0 VP9 streams; callers
   fall back to libvpx for VP8, 4:4:4 / Profile 1 & 3, or unsupported hardware. */
#ifdef __APPLE__

#include <CoreFoundation/CoreFoundation.h>
#include <CoreMedia/CoreMedia.h>
#include <CoreVideo/CoreVideo.h>
#include <VideoToolbox/VideoToolbox.h>
#include <pthread.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

typedef struct PyroVtVp9Frame {
    const uint8_t *y_plane;
    const uint8_t *uv_plane;
    int y_stride;
    int uv_stride;
    unsigned int width;
    unsigned int height;
    int is_10bit;
    uint32_t pixel_format;
} PyroVtVp9Frame;

typedef struct PyroVtVp9Decoder {
    CMVideoFormatDescriptionRef fmt_desc;
    VTDecompressionSessionRef session;
    CVPixelBufferRef last_pb;
    int last_locked;
    OSStatus last_status;
    unsigned int width;
    unsigned int height;
    int is_10bit;
} PyroVtVp9Decoder;

static pthread_once_t g_vt_vp9_reg_once = PTHREAD_ONCE_INIT;

static void vt_vp9_register_once(void) {
    VTRegisterSupplementalVideoDecoderIfAvailable(kCMVideoCodecType_VP9);
}

int pyro_vt_vp9_is_supported(void) {
    pthread_once(&g_vt_vp9_reg_once, vt_vp9_register_once);
    return VTIsHardwareDecodeSupported(kCMVideoCodecType_VP9) ? 1 : 0;
}

static void vt_vp9_unlock_last(PyroVtVp9Decoder *dec) {
    if (dec->last_pb) {
        if (dec->last_locked) {
            CVPixelBufferUnlockBaseAddress(dec->last_pb, kCVPixelBufferLock_ReadOnly);
            dec->last_locked = 0;
        }
        CVPixelBufferRelease(dec->last_pb);
        dec->last_pb = NULL;
    }
}

static void vt_vp9_output_cb(
    void *decompressionOutputRefCon,
    void *sourceFrameRefCon,
    OSStatus status,
    VTDecodeInfoFlags infoFlags,
    CVImageBufferRef imageBuffer,
    CMTime presentationTimeStamp,
    CMTime presentationDuration
) {
    (void)sourceFrameRefCon;
    (void)infoFlags;
    (void)presentationTimeStamp;
    (void)presentationDuration;
    PyroVtVp9Decoder *dec = (PyroVtVp9Decoder *)decompressionOutputRefCon;
    dec->last_status = status;
    if (status == noErr && imageBuffer != NULL) {
        vt_vp9_unlock_last(dec);
        dec->last_pb = (CVPixelBufferRef)CVPixelBufferRetain(imageBuffer);
    }
}

PyroVtVp9Decoder *pyro_vt_vp9_open(
    unsigned int width,
    unsigned int height,
    unsigned int profile,
    unsigned int bit_depth,
    int full_range,
    int color_space
) {
    if (width == 0 || height == 0) return NULL;
    if (profile != 0 && profile != 2) return NULL;
    if (bit_depth != 8 && bit_depth != 10) return NULL;
    if (!pyro_vt_vp9_is_supported()) return NULL;

    /* ISO/IEC 14496-12 VPCodecConfigurationBox (`vpcC`) v1 payload (12 bytes). */
    uint8_t primaries = 1; /* BT.709 */
    uint8_t transfer = 1;  /* BT.709 */
    uint8_t matrix = 1;    /* BT.709 */
    if (color_space == 1 || color_space == 3) {
        /* BT.601 / SMPTE-170 */
        primaries = 6;
        transfer = 6;
        matrix = 6;
    } else if (color_space == 5) {
        /* BT.2020 */
        primaries = 9;
        transfer = 14;
        matrix = 9;
    }

    uint8_t vpcc[12];
    vpcc[0] = 1; /* version */
    vpcc[1] = 0; /* flags[0] */
    vpcc[2] = 0; /* flags[1] */
    vpcc[3] = 0; /* flags[2] */
    vpcc[4] = (uint8_t)profile;
    vpcc[5] = 51; /* level 5.1 */
    vpcc[6] = (uint8_t)(((bit_depth & 0x0f) << 4) | (1u << 1) | (full_range ? 1u : 0u));
    vpcc[7] = primaries;
    vpcc[8] = transfer;
    vpcc[9] = matrix;
    vpcc[10] = 0; /* codecInitializationDataSize MSB */
    vpcc[11] = 0; /* codecInitializationDataSize LSB */

    CFDataRef vpcc_data = CFDataCreate(kCFAllocatorDefault, vpcc, sizeof(vpcc));
    if (!vpcc_data) return NULL;

    const void *atom_keys[] = { CFSTR("vpcC") };
    const void *atom_vals[] = { vpcc_data };
    CFDictionaryRef atoms = CFDictionaryCreate(
        kCFAllocatorDefault,
        atom_keys,
        atom_vals,
        1,
        &kCFTypeDictionaryKeyCallBacks,
        &kCFTypeDictionaryValueCallBacks
    );
    CFRelease(vpcc_data);
    if (!atoms) return NULL;

    const void *ext_keys[] = {
        kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms,
        kCMFormatDescriptionExtension_FullRangeVideo,
    };
    const void *ext_vals[] = {
        atoms,
        full_range ? kCFBooleanTrue : kCFBooleanFalse,
    };
    CFDictionaryRef extensions = CFDictionaryCreate(
        kCFAllocatorDefault,
        ext_keys,
        ext_vals,
        2,
        &kCFTypeDictionaryKeyCallBacks,
        &kCFTypeDictionaryValueCallBacks
    );
    CFRelease(atoms);
    if (!extensions) return NULL;

    CMVideoFormatDescriptionRef fmt_desc = NULL;
    OSStatus st = CMVideoFormatDescriptionCreate(
        kCFAllocatorDefault,
        kCMVideoCodecType_VP9,
        (int32_t)width,
        (int32_t)height,
        extensions,
        &fmt_desc
    );
    CFRelease(extensions);
    if (st != noErr || !fmt_desc) return NULL;

    const void *spec_keys[] = {
        kVTVideoDecoderSpecification_EnableHardwareAcceleratedVideoDecoder,
        kVTVideoDecoderSpecification_RequireHardwareAcceleratedVideoDecoder,
    };
    const void *spec_vals[] = {
        kCFBooleanTrue,
        kCFBooleanTrue,
    };
    CFDictionaryRef decoder_spec = CFDictionaryCreate(
        kCFAllocatorDefault,
        spec_keys,
        spec_vals,
        2,
        &kCFTypeDictionaryKeyCallBacks,
        &kCFTypeDictionaryValueCallBacks
    );

    OSType pix_fmt;
    if (bit_depth == 10) {
        pix_fmt = full_range
            ? kCVPixelFormatType_420YpCbCr10BiPlanarFullRange
            : kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange;
    } else {
        pix_fmt = full_range
            ? kCVPixelFormatType_420YpCbCr8BiPlanarFullRange
            : kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange;
    }
    CFNumberRef pix_fmt_num = CFNumberCreate(kCFAllocatorDefault, kCFNumberSInt32Type, &pix_fmt);
    const void *dst_keys[] = { kCVPixelBufferPixelFormatTypeKey };
    const void *dst_vals[] = { pix_fmt_num };
    CFDictionaryRef dst_attrs = CFDictionaryCreate(
        kCFAllocatorDefault,
        dst_keys,
        dst_vals,
        1,
        &kCFTypeDictionaryKeyCallBacks,
        &kCFTypeDictionaryValueCallBacks
    );
    if (pix_fmt_num) CFRelease(pix_fmt_num);

    PyroVtVp9Decoder *dec = (PyroVtVp9Decoder *)calloc(1, sizeof(PyroVtVp9Decoder));
    if (!dec) {
        if (decoder_spec) CFRelease(decoder_spec);
        if (dst_attrs) CFRelease(dst_attrs);
        CFRelease(fmt_desc);
        return NULL;
    }
    dec->fmt_desc = fmt_desc;
    dec->width = width;
    dec->height = height;
    dec->is_10bit = (bit_depth == 10) ? 1 : 0;

    VTDecompressionOutputCallbackRecord cb;
    cb.decompressionOutputCallback = vt_vp9_output_cb;
    cb.decompressionOutputRefCon = dec;

    st = VTDecompressionSessionCreate(
        kCFAllocatorDefault,
        fmt_desc,
        decoder_spec,
        dst_attrs,
        &cb,
        &dec->session
    );
    if (decoder_spec) CFRelease(decoder_spec);
    if (dst_attrs) CFRelease(dst_attrs);

    if (st != noErr || !dec->session) {
        CFRelease(fmt_desc);
        free(dec);
        return NULL;
    }
    return dec;
}

int pyro_vt_vp9_decode(
    PyroVtVp9Decoder *dec,
    const uint8_t *data,
    size_t len,
    PyroVtVp9Frame *out_frame
) {
    if (!dec || !data || len == 0 || !out_frame) return -1;
    vt_vp9_unlock_last(dec);
    dec->last_status = noErr;

    CMBlockBufferRef block_buf = NULL;
    OSStatus st = CMBlockBufferCreateWithMemoryBlock(
        kCFAllocatorDefault,
        (void *)data,
        len,
        kCFAllocatorNull,
        NULL,
        0,
        len,
        0,
        &block_buf
    );
    if (st != noErr || !block_buf) return -2;

    CMSampleBufferRef sample_buf = NULL;
    st = CMSampleBufferCreateReady(
        kCFAllocatorDefault,
        block_buf,
        dec->fmt_desc,
        1,
        0,
        NULL,
        1,
        &len,
        &sample_buf
    );
    CFRelease(block_buf);
    if (st != noErr || !sample_buf) return -3;

    VTDecodeInfoFlags info_flags = 0;
    /* flags = 0: synchronous decode, callback fires before return. */
    st = VTDecompressionSessionDecodeFrame(dec->session, sample_buf, 0, NULL, &info_flags);
    CFRelease(sample_buf);
    if (st != noErr || dec->last_status != noErr) return -4;

    if (!dec->last_pb) {
        /* Hidden / alt-ref frame with no shown output. */
        memset(out_frame, 0, sizeof(*out_frame));
        return 1;
    }

    if (CVPixelBufferLockBaseAddress(dec->last_pb, kCVPixelBufferLock_ReadOnly) != kCVReturnSuccess) {
        vt_vp9_unlock_last(dec);
        return -5;
    }
    dec->last_locked = 1;

    out_frame->y_plane = (const uint8_t *)CVPixelBufferGetBaseAddressOfPlane(dec->last_pb, 0);
    out_frame->uv_plane = (const uint8_t *)CVPixelBufferGetBaseAddressOfPlane(dec->last_pb, 1);
    out_frame->y_stride = (int)CVPixelBufferGetBytesPerRowOfPlane(dec->last_pb, 0);
    out_frame->uv_stride = (int)CVPixelBufferGetBytesPerRowOfPlane(dec->last_pb, 1);
    out_frame->width = (unsigned int)CVPixelBufferGetWidth(dec->last_pb);
    out_frame->height = (unsigned int)CVPixelBufferGetHeight(dec->last_pb);
    out_frame->is_10bit = dec->is_10bit;
    out_frame->pixel_format = (uint32_t)CVPixelBufferGetPixelFormatType(dec->last_pb);
    return 0;
}

void pyro_vt_vp9_close(PyroVtVp9Decoder *dec) {
    if (!dec) return;
    if (dec->session) {
        VTDecompressionSessionWaitForAsynchronousFrames(dec->session);
        VTDecompressionSessionInvalidate(dec->session);
        CFRelease(dec->session);
    }
    vt_vp9_unlock_last(dec);
    if (dec->fmt_desc) CFRelease(dec->fmt_desc);
    free(dec);
}

#endif /* __APPLE__ */
