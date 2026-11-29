#include <jxl/encode.h>
#include <jxl/thread_parallel_runner.h>
#include <stdint.h>

typedef int (*WriteChunk)(void *, const uint8_t *, size_t);

/* Rust retains all input slices and the output vector until this call returns. */
int grainy_jxl_encode(const void *pixels, size_t len, uint32_t width, uint32_t height,
                      int bits, float distance, size_t threads, const uint8_t *icc, size_t icc_len,
                      const uint8_t *exif, size_t exif_len, const uint8_t *xmp, size_t xmp_len,
                      WriteChunk write_chunk, void *out) {
    int result = -1;
    JxlEncoder *enc = JxlEncoderCreate(NULL);
    if (!enc) return result;
    void *runner = JxlThreadParallelRunnerCreate(NULL, threads);
    if (!runner) goto done;
    if (JxlEncoderSetParallelRunner(enc, JxlThreadParallelRunner, runner) != JXL_ENC_SUCCESS) goto done;
    JxlBasicInfo info;
    JxlEncoderInitBasicInfo(&info);
    info.xsize = width;
    info.ysize = height;
    info.bits_per_sample = bits;
    info.uses_original_profile = distance == 0;
    if (JxlEncoderSetBasicInfo(enc, &info) != JXL_ENC_SUCCESS) goto done;
    if (icc_len) {
        if (JxlEncoderSetICCProfile(enc, icc, icc_len) != JXL_ENC_SUCCESS) goto done;
    } else {
        JxlColorEncoding color;
        JxlColorEncodingSetToSRGB(&color, JXL_FALSE);
        color.rendering_intent = JXL_RENDERING_INTENT_RELATIVE;
        if (JxlEncoderSetColorEncoding(enc, &color) != JXL_ENC_SUCCESS) goto done;
    }
    if (exif_len || xmp_len) {
        if (JxlEncoderUseBoxes(enc) != JXL_ENC_SUCCESS) goto done;
        if (exif_len && JxlEncoderAddBox(enc, "Exif", exif, exif_len, JXL_FALSE) != JXL_ENC_SUCCESS) goto done;
        if (xmp_len && JxlEncoderAddBox(enc, "xml ", xmp, xmp_len, JXL_FALSE) != JXL_ENC_SUCCESS) goto done;
    }
    JxlEncoderFrameSettings *frame = JxlEncoderFrameSettingsCreate(enc, NULL);
    if (!frame) goto done;
    if (distance == 0) {
        /* The upstream fast lossless path supports both native sample depths. */
        if (JxlEncoderSetFrameLossless(frame, JXL_TRUE) != JXL_ENC_SUCCESS ||
            JxlEncoderFrameSettingsSetOption(frame, JXL_ENC_FRAME_SETTING_EFFORT, 1) != JXL_ENC_SUCCESS) goto done;
    } else if (JxlEncoderSetFrameDistance(frame, distance) != JXL_ENC_SUCCESS) goto done;
    const JxlPixelFormat format = {3, bits == 8 ? JXL_TYPE_UINT8 : JXL_TYPE_UINT16, JXL_NATIVE_ENDIAN, 0};
    if (JxlEncoderAddImageFrame(frame, &format, pixels, len) != JXL_ENC_SUCCESS) goto done;
    JxlEncoderCloseInput(enc);
    for (;;) {
        uint8_t buffer[65536];
        uint8_t *next = buffer;
        size_t remaining = sizeof(buffer);
        JxlEncoderStatus status = JxlEncoderProcessOutput(enc, &next, &remaining);
        if (status != JXL_ENC_SUCCESS && status != JXL_ENC_NEED_MORE_OUTPUT) goto done;
        if (!write_chunk(out, buffer, sizeof(buffer) - remaining)) goto done;
        if (status == JXL_ENC_SUCCESS) break;
    }
    result = 0;
done:
    if (result != 0 && JxlEncoderGetError(enc)) result = (int)JxlEncoderGetError(enc);
    JxlEncoderDestroy(enc);
    if (runner) JxlThreadParallelRunnerDestroy(runner);
    return result;
}
