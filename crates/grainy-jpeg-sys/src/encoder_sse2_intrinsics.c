/* Portable C SSE2 intrinsics for libjpeg-turbo 2.1.5.1's 8-bit encoder.
 * Implements the exact fixed-point arithmetic of simd/x86_64/jccolor-sse2.asm,
 * jfdctint-sse2.asm, jquanti-sse2.asm, and jchuff-sse2.asm so x86-64 builds
 * without NASM produce byte-for-byte identical JPEGs at SIMD speed. */

#define JPEG_INTERNALS
#include "jinclude.h"
#include "jpeglib.h"
#include "jdct.h"
#include "jchuff.h"
#include <emmintrin.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#if defined(_MSC_VER)
#include <intrin.h>
#define GRAINY_BSWAP64(x) _byteswap_uint64(x)
static __inline int grainy_nbits_nonzero(unsigned int v) {
    unsigned long idx;
    _BitScanReverse(&idx, v);
    return (int)idx + 1;
}
static __inline unsigned int grainy_ctz64(uint64_t v) {
    unsigned long idx;
    _BitScanForward64(&idx, v);
    return (unsigned int)idx;
}
#else
#define GRAINY_BSWAP64(x) __builtin_bswap64(x)
static inline int grainy_nbits_nonzero(unsigned int v) {
    return 32 - __builtin_clz(v);
}
static inline unsigned int grainy_ctz64(uint64_t v) {
    return (unsigned int)__builtin_ctzll(v);
}
#endif

#define PACK_PAIR(lo, hi) \
    _mm_set1_epi32((int)(((uint32_t)(uint16_t)(int16_t)(hi) << 16) | (uint16_t)(int16_t)(lo)))

/* ---- 1. RGB -> YCbCr conversion (matches jccolor-sse2.asm / jccolext-sse2.asm) ---- */

static INLINE void rgb_ycc_16px_sse2(
    __m128i re, __m128i ro, __m128i ge, __m128i go, __m128i be, __m128i bo,
    JSAMPROW out0, JSAMPROW out1, JSAMPROW out2)
{
    const __m128i pw_f0299_f0337 = PACK_PAIR(19595, 38470 - 16384);
    const __m128i pw_f0114_f0250 = PACK_PAIR(7471, 16384);
    const __m128i pw_mf016_mf033 = PACK_PAIR(-11059, -21709);
    const __m128i pw_mf008_mf041 = PACK_PAIR(-5329, -27439);
    const __m128i pd_onehalfm1_cj = _mm_set1_epi32((1 << 15) - 1 + (CENTERJSAMPLE << 16));
    const __m128i pd_onehalf = _mm_set1_epi32(1 << 15);
    const __m128i zero = _mm_setzero_si128();

    __m128i rg_ol = _mm_unpacklo_epi16(ro, go);
    __m128i rg_oh = _mm_unpackhi_epi16(ro, go);
    __m128i y_ol = _mm_madd_epi16(rg_ol, pw_f0299_f0337);
    __m128i y_oh = _mm_madd_epi16(rg_oh, pw_f0299_f0337);
    __m128i cb_ol = _mm_madd_epi16(rg_ol, pw_mf016_mf033);
    __m128i cb_oh = _mm_madd_epi16(rg_oh, pw_mf016_mf033);

    __m128i b_ol = _mm_srli_epi32(_mm_unpacklo_epi16(zero, bo), 1);
    __m128i b_oh = _mm_srli_epi32(_mm_unpackhi_epi16(zero, bo), 1);
    cb_ol = _mm_srli_epi32(_mm_add_epi32(_mm_add_epi32(cb_ol, b_ol), pd_onehalfm1_cj), 16);
    cb_oh = _mm_srli_epi32(_mm_add_epi32(_mm_add_epi32(cb_oh, b_oh), pd_onehalfm1_cj), 16);
    __m128i cb_o = _mm_packs_epi32(cb_ol, cb_oh);

    __m128i rg_el = _mm_unpacklo_epi16(re, ge);
    __m128i rg_eh = _mm_unpackhi_epi16(re, ge);
    __m128i y_el = _mm_madd_epi16(rg_el, pw_f0299_f0337);
    __m128i y_eh = _mm_madd_epi16(rg_eh, pw_f0299_f0337);
    __m128i cb_el = _mm_madd_epi16(rg_el, pw_mf016_mf033);
    __m128i cb_eh = _mm_madd_epi16(rg_eh, pw_mf016_mf033);

    __m128i b_el = _mm_srli_epi32(_mm_unpacklo_epi16(zero, be), 1);
    __m128i b_eh = _mm_srli_epi32(_mm_unpackhi_epi16(zero, be), 1);
    cb_el = _mm_srli_epi32(_mm_add_epi32(_mm_add_epi32(cb_el, b_el), pd_onehalfm1_cj), 16);
    cb_eh = _mm_srli_epi32(_mm_add_epi32(_mm_add_epi32(cb_eh, b_eh), pd_onehalfm1_cj), 16);
    __m128i cb_e = _mm_packs_epi32(cb_el, cb_eh);
    _mm_storeu_si128((__m128i *)out1, _mm_or_si128(cb_e, _mm_slli_epi16(cb_o, 8)));

    __m128i bg_ol = _mm_unpacklo_epi16(bo, go);
    __m128i bg_oh = _mm_unpackhi_epi16(bo, go);
    y_ol = _mm_srli_epi32(_mm_add_epi32(_mm_add_epi32(_mm_madd_epi16(bg_ol, pw_f0114_f0250), y_ol), pd_onehalf), 16);
    y_oh = _mm_srli_epi32(_mm_add_epi32(_mm_add_epi32(_mm_madd_epi16(bg_oh, pw_f0114_f0250), y_oh), pd_onehalf), 16);
    __m128i y_o = _mm_packs_epi32(y_ol, y_oh);

    __m128i cr_ol = _mm_madd_epi16(bg_ol, pw_mf008_mf041);
    __m128i cr_oh = _mm_madd_epi16(bg_oh, pw_mf008_mf041);
    __m128i r_ol = _mm_srli_epi32(_mm_unpacklo_epi16(zero, ro), 1);
    __m128i r_oh = _mm_srli_epi32(_mm_unpackhi_epi16(zero, ro), 1);
    cr_ol = _mm_srli_epi32(_mm_add_epi32(_mm_add_epi32(cr_ol, r_ol), pd_onehalfm1_cj), 16);
    cr_oh = _mm_srli_epi32(_mm_add_epi32(_mm_add_epi32(cr_oh, r_oh), pd_onehalfm1_cj), 16);
    __m128i cr_o = _mm_packs_epi32(cr_ol, cr_oh);

    __m128i bg_el = _mm_unpacklo_epi16(be, ge);
    __m128i bg_eh = _mm_unpackhi_epi16(be, ge);
    y_el = _mm_srli_epi32(_mm_add_epi32(_mm_add_epi32(_mm_madd_epi16(bg_el, pw_f0114_f0250), y_el), pd_onehalf), 16);
    y_eh = _mm_srli_epi32(_mm_add_epi32(_mm_add_epi32(_mm_madd_epi16(bg_eh, pw_f0114_f0250), y_eh), pd_onehalf), 16);
    __m128i y_e = _mm_packs_epi32(y_el, y_eh);
    _mm_storeu_si128((__m128i *)out0, _mm_or_si128(y_e, _mm_slli_epi16(y_o, 8)));

    __m128i cr_el = _mm_madd_epi16(bg_el, pw_mf008_mf041);
    __m128i cr_eh = _mm_madd_epi16(bg_eh, pw_mf008_mf041);
    __m128i r_el = _mm_srli_epi32(_mm_unpacklo_epi16(zero, re), 1);
    __m128i r_eh = _mm_srli_epi32(_mm_unpackhi_epi16(zero, re), 1);
    cr_el = _mm_srli_epi32(_mm_add_epi32(_mm_add_epi32(cr_el, r_el), pd_onehalfm1_cj), 16);
    cr_eh = _mm_srli_epi32(_mm_add_epi32(_mm_add_epi32(cr_eh, r_eh), pd_onehalfm1_cj), 16);
    __m128i cr_e = _mm_packs_epi32(cr_el, cr_eh);
    _mm_storeu_si128((__m128i *)out2, _mm_or_si128(cr_e, _mm_slli_epi16(cr_o, 8)));
}

static INLINE void deinterleave_3ch_16px(
    const unsigned char *in,
    __m128i *c0e, __m128i *c0o, __m128i *c1e, __m128i *c1o, __m128i *c2e, __m128i *c2o)
{
    __m128i a = _mm_loadu_si128((const __m128i *)(in + 0));
    __m128i f = _mm_loadu_si128((const __m128i *)(in + 16));
    __m128i b = _mm_loadu_si128((const __m128i *)(in + 32));
    __m128i zero = _mm_setzero_si128();

    __m128i g = _mm_srli_si128(a, 8);
    a = _mm_unpackhi_epi8(_mm_slli_si128(a, 8), f);
    f = _mm_unpackhi_epi8(_mm_slli_si128(f, 8), b);
    g = _mm_unpacklo_epi8(g, b);

    __m128i d = _mm_srli_si128(a, 8);
    a = _mm_unpackhi_epi8(_mm_slli_si128(a, 8), g);
    g = _mm_unpackhi_epi8(_mm_slli_si128(g, 8), f);
    d = _mm_unpacklo_epi8(d, f);

    __m128i e = _mm_srli_si128(a, 8);
    a = _mm_unpackhi_epi8(_mm_slli_si128(a, 8), d);
    d = _mm_unpackhi_epi8(_mm_slli_si128(d, 8), g);
    e = _mm_unpacklo_epi8(e, g);

    *c0e = _mm_unpacklo_epi8(a, zero);
    *c1e = _mm_unpackhi_epi8(a, zero);
    *c2e = _mm_unpacklo_epi8(e, zero);
    *c0o = _mm_unpackhi_epi8(e, zero);
    *c1o = _mm_unpacklo_epi8(d, zero);
    *c2o = _mm_unpackhi_epi8(d, zero);
}

static INLINE void rgb_ycc_scalar_tail(
    const unsigned char *in, int step, int ri, int gi, int bi,
    JSAMPROW out0, JSAMPROW out1, JSAMPROW out2, JDIMENSION count)
{
    for (JDIMENSION x = 0; x < count; ++x, in += step) {
        int r = in[ri], g = in[gi], b = in[bi];
        out0[x] = (JSAMPLE)((19595 * r + 38470 * g + 7471 * b + 32768) >> 16);
        out1[x] = (JSAMPLE)((-11059 * r - 21709 * g + 32768 * b + 32767 + (CENTERJSAMPLE << 16)) >> 16);
        out2[x] = (JSAMPLE)((32768 * r - 27439 * g - 5329 * b + 32767 + (CENTERJSAMPLE << 16)) >> 16);
    }
}

void grainy_jpeg_jsimd_rgb_ycc_convert_sse2(
    JDIMENSION img_width, JSAMPARRAY input_buf, JSAMPIMAGE output_buf,
    JDIMENSION output_row, int num_rows)
{
    if (img_width == 0 || num_rows <= 0) return;
    JSAMPARRAY out_y = output_buf[0] + output_row;
    JSAMPARRAY out_cb = output_buf[1] + output_row;
    JSAMPARRAY out_cr = output_buf[2] + output_row;

    for (int row = 0; row < num_rows; ++row) {
        const unsigned char *in = input_buf[row];
        JSAMPROW py = out_y[row], pcb = out_cb[row], pcr = out_cr[row];
        JDIMENSION rem = img_width;
        while (rem >= 16) {
            __m128i re, ro, ge, go, be, bo;
            deinterleave_3ch_16px(in, &re, &ro, &ge, &go, &be, &bo);
            rgb_ycc_16px_sse2(re, ro, ge, go, be, bo, py, pcb, pcr);
            in += 48;
            py += 16;
            pcb += 16;
            pcr += 16;
            rem -= 16;
        }
        if (rem > 0) {
            rgb_ycc_scalar_tail(in, 3, 0, 1, 2, py, pcb, pcr, rem);
        }
    }
}

static void rgb_ycc_generic(
    JDIMENSION img_width, JSAMPARRAY input_buf, JSAMPIMAGE output_buf,
    JDIMENSION output_row, int num_rows, int step, int ri, int gi, int bi)
{
    if (img_width == 0 || num_rows <= 0) return;
    for (int row = 0; row < num_rows; ++row) {
        rgb_ycc_scalar_tail(
            input_buf[row], step, ri, gi, bi,
            output_buf[0][output_row + row],
            output_buf[1][output_row + row],
            output_buf[2][output_row + row],
            img_width);
    }
}

void grainy_jpeg_jsimd_extbgr_ycc_convert_sse2(
    JDIMENSION w, JSAMPARRAY in, JSAMPIMAGE out, JDIMENSION row, int n) {
    rgb_ycc_generic(w, in, out, row, n, 3, 2, 1, 0);
}
void grainy_jpeg_jsimd_extrgbx_ycc_convert_sse2(
    JDIMENSION w, JSAMPARRAY in, JSAMPIMAGE out, JDIMENSION row, int n) {
    rgb_ycc_generic(w, in, out, row, n, 4, 0, 1, 2);
}
void grainy_jpeg_jsimd_extbgrx_ycc_convert_sse2(
    JDIMENSION w, JSAMPARRAY in, JSAMPIMAGE out, JDIMENSION row, int n) {
    rgb_ycc_generic(w, in, out, row, n, 4, 2, 1, 0);
}
void grainy_jpeg_jsimd_extxbgr_ycc_convert_sse2(
    JDIMENSION w, JSAMPARRAY in, JSAMPIMAGE out, JDIMENSION row, int n) {
    rgb_ycc_generic(w, in, out, row, n, 4, 3, 2, 1);
}
void grainy_jpeg_jsimd_extxrgb_ycc_convert_sse2(
    JDIMENSION w, JSAMPARRAY in, JSAMPIMAGE out, JDIMENSION row, int n) {
    rgb_ycc_generic(w, in, out, row, n, 4, 1, 2, 3);
}

/* ---- 2. Sample conversion and quantization (matches jquanti-sse2.asm) ---- */

void grainy_jpeg_jsimd_convsamp_sse2(
    JSAMPARRAY sample_data, JDIMENSION start_col, DCTELEM *workspace)
{
    const __m128i zero = _mm_setzero_si128();
    const __m128i bias = _mm_set1_epi16((short)-CENTERJSAMPLE);
    for (int r = 0; r < DCTSIZE; ++r) {
        __m128i s = _mm_loadl_epi64((const __m128i *)(sample_data[r] + start_col));
        __m128i w = _mm_add_epi16(_mm_unpacklo_epi8(s, zero), bias);
        _mm_storeu_si128((__m128i *)(workspace + r * DCTSIZE), w);
    }
}

void grainy_jpeg_jsimd_quantize_sse2(
    JCOEFPTR coef_block, DCTELEM *divisors, DCTELEM *workspace)
{
    const DCTELEM *recip = divisors;
    const DCTELEM *corr = divisors + DCTSIZE2;
    const DCTELEM *scale = divisors + DCTSIZE2 * 2;
    for (int i = 0; i < DCTSIZE2; i += 8) {
        __m128i v = _mm_loadu_si128((const __m128i *)(workspace + i));
        __m128i sign = _mm_srai_epi16(v, 15);
        __m128i a = _mm_sub_epi16(_mm_xor_si128(v, sign), sign);
        a = _mm_add_epi16(a, _mm_loadu_si128((const __m128i *)(corr + i)));
        a = _mm_mulhi_epu16(a, _mm_loadu_si128((const __m128i *)(recip + i)));
        a = _mm_mulhi_epu16(a, _mm_loadu_si128((const __m128i *)(scale + i)));
        a = _mm_sub_epi16(_mm_xor_si128(a, sign), sign);
        _mm_storeu_si128((__m128i *)(coef_block + i), a);
    }
}

/* ---- 3. Accurate integer FDCT (matches jfdctint-sse2.asm bit-for-bit) ---- */

static INLINE void transpose_8x8_epi16(__m128i r[8]) {
    __m128i t0 = _mm_unpacklo_epi16(r[0], r[1]);
    __m128i t1 = _mm_unpackhi_epi16(r[0], r[1]);
    __m128i t2 = _mm_unpacklo_epi16(r[2], r[3]);
    __m128i t3 = _mm_unpackhi_epi16(r[2], r[3]);
    __m128i t4 = _mm_unpacklo_epi16(r[4], r[5]);
    __m128i t5 = _mm_unpackhi_epi16(r[4], r[5]);
    __m128i t6 = _mm_unpacklo_epi16(r[6], r[7]);
    __m128i t7 = _mm_unpackhi_epi16(r[6], r[7]);

    __m128i s0 = _mm_unpacklo_epi32(t0, t2);
    __m128i s1 = _mm_unpackhi_epi32(t0, t2);
    __m128i s2 = _mm_unpacklo_epi32(t1, t3);
    __m128i s3 = _mm_unpackhi_epi32(t1, t3);
    __m128i s4 = _mm_unpacklo_epi32(t4, t6);
    __m128i s5 = _mm_unpackhi_epi32(t4, t6);
    __m128i s6 = _mm_unpacklo_epi32(t5, t7);
    __m128i s7 = _mm_unpackhi_epi32(t5, t7);

    r[0] = _mm_unpacklo_epi64(s0, s4);
    r[1] = _mm_unpackhi_epi64(s0, s4);
    r[2] = _mm_unpacklo_epi64(s1, s5);
    r[3] = _mm_unpackhi_epi64(s1, s5);
    r[4] = _mm_unpacklo_epi64(s2, s6);
    r[5] = _mm_unpackhi_epi64(s2, s6);
    r[6] = _mm_unpacklo_epi64(s3, s7);
    r[7] = _mm_unpackhi_epi64(s3, s7);
}

#define FDCT_PASS(r, pass2) do { \
    const __m128i pw_f130_f054   = PACK_PAIR(4433 + 6270, 4433); \
    const __m128i pw_f054_mf130  = PACK_PAIR(4433, 4433 - 15137); \
    const __m128i pw_mf078_f117  = PACK_PAIR(9633 - 16069, 9633); \
    const __m128i pw_f117_f078   = PACK_PAIR(9633, 9633 - 3196); \
    const __m128i pw_mf060_mf089 = PACK_PAIR(2446 - 7373, -7373); \
    const __m128i pw_mf089_f060  = PACK_PAIR(-7373, 12299 - 7373); \
    const __m128i pw_mf050_mf256 = PACK_PAIR(16819 - 20995, -20995); \
    const __m128i pw_mf256_f050  = PACK_PAIR(-20995, 25172 - 20995); \
    const int descale = (pass2) ? 15 : 11; \
    const __m128i pd_round = _mm_set1_epi32(1 << (descale - 1)); \
    __m128i tmp0 = _mm_add_epi16(r[0], r[7]); \
    __m128i tmp7 = _mm_sub_epi16(r[0], r[7]); \
    __m128i tmp1 = _mm_add_epi16(r[1], r[6]); \
    __m128i tmp6 = _mm_sub_epi16(r[1], r[6]); \
    __m128i tmp2 = _mm_add_epi16(r[2], r[5]); \
    __m128i tmp5 = _mm_sub_epi16(r[2], r[5]); \
    __m128i tmp3 = _mm_add_epi16(r[3], r[4]); \
    __m128i tmp4 = _mm_sub_epi16(r[3], r[4]); \
    /* Even part */ \
    __m128i tmp10 = _mm_add_epi16(tmp0, tmp3); \
    __m128i tmp13 = _mm_sub_epi16(tmp0, tmp3); \
    __m128i tmp11 = _mm_add_epi16(tmp1, tmp2); \
    __m128i tmp12 = _mm_sub_epi16(tmp1, tmp2); \
    if (pass2) { \
        const __m128i pw_r2 = _mm_set1_epi16(2); \
        r[0] = _mm_srai_epi16(_mm_add_epi16(_mm_add_epi16(tmp10, tmp11), pw_r2), 2); \
        r[4] = _mm_srai_epi16(_mm_add_epi16(_mm_sub_epi16(tmp10, tmp11), pw_r2), 2); \
    } else { \
        r[0] = _mm_slli_epi16(_mm_add_epi16(tmp10, tmp11), 2); \
        r[4] = _mm_slli_epi16(_mm_sub_epi16(tmp10, tmp11), 2); \
    } \
    { \
        __m128i p_lo = _mm_unpacklo_epi16(tmp13, tmp12); \
        __m128i p_hi = _mm_unpackhi_epi16(tmp13, tmp12); \
        __m128i d2l = _mm_srai_epi32(_mm_add_epi32(_mm_madd_epi16(p_lo, pw_f130_f054), pd_round), descale); \
        __m128i d2h = _mm_srai_epi32(_mm_add_epi32(_mm_madd_epi16(p_hi, pw_f130_f054), pd_round), descale); \
        __m128i d6l = _mm_srai_epi32(_mm_add_epi32(_mm_madd_epi16(p_lo, pw_f054_mf130), pd_round), descale); \
        __m128i d6h = _mm_srai_epi32(_mm_add_epi32(_mm_madd_epi16(p_hi, pw_f054_mf130), pd_round), descale); \
        r[2] = _mm_packs_epi32(d2l, d2h); \
        r[6] = _mm_packs_epi32(d6l, d6h); \
    } \
    /* Odd part */ \
    { \
        __m128i z3 = _mm_add_epi16(tmp4, tmp6); \
        __m128i z4 = _mm_add_epi16(tmp5, tmp7); \
        __m128i z_lo = _mm_unpacklo_epi16(z3, z4); \
        __m128i z_hi = _mm_unpackhi_epi16(z3, z4); \
        __m128i z3l = _mm_madd_epi16(z_lo, pw_mf078_f117); \
        __m128i z3h = _mm_madd_epi16(z_hi, pw_mf078_f117); \
        __m128i z4l = _mm_madd_epi16(z_lo, pw_f117_f078); \
        __m128i z4h = _mm_madd_epi16(z_hi, pw_f117_f078); \
        __m128i a_lo = _mm_unpacklo_epi16(tmp4, tmp7); \
        __m128i a_hi = _mm_unpackhi_epi16(tmp4, tmp7); \
        __m128i d7l = _mm_srai_epi32(_mm_add_epi32(_mm_add_epi32(_mm_madd_epi16(a_lo, pw_mf060_mf089), z3l), pd_round), descale); \
        __m128i d7h = _mm_srai_epi32(_mm_add_epi32(_mm_add_epi32(_mm_madd_epi16(a_hi, pw_mf060_mf089), z3h), pd_round), descale); \
        __m128i d1l = _mm_srai_epi32(_mm_add_epi32(_mm_add_epi32(_mm_madd_epi16(a_lo, pw_mf089_f060), z4l), pd_round), descale); \
        __m128i d1h = _mm_srai_epi32(_mm_add_epi32(_mm_add_epi32(_mm_madd_epi16(a_hi, pw_mf089_f060), z4h), pd_round), descale); \
        r[7] = _mm_packs_epi32(d7l, d7h); \
        r[1] = _mm_packs_epi32(d1l, d1h); \
        __m128i b_lo = _mm_unpacklo_epi16(tmp5, tmp6); \
        __m128i b_hi = _mm_unpackhi_epi16(tmp5, tmp6); \
        __m128i d5l = _mm_srai_epi32(_mm_add_epi32(_mm_add_epi32(_mm_madd_epi16(b_lo, pw_mf050_mf256), z4l), pd_round), descale); \
        __m128i d5h = _mm_srai_epi32(_mm_add_epi32(_mm_add_epi32(_mm_madd_epi16(b_hi, pw_mf050_mf256), z4h), pd_round), descale); \
        __m128i d3l = _mm_srai_epi32(_mm_add_epi32(_mm_add_epi32(_mm_madd_epi16(b_lo, pw_mf256_f050), z3l), pd_round), descale); \
        __m128i d3h = _mm_srai_epi32(_mm_add_epi32(_mm_add_epi32(_mm_madd_epi16(b_hi, pw_mf256_f050), z3h), pd_round), descale); \
        r[5] = _mm_packs_epi32(d5l, d5h); \
        r[3] = _mm_packs_epi32(d3l, d3h); \
    } \
} while (0)

void grainy_jpeg_jsimd_fdct_islow_sse2(DCTELEM *data)
{
    __m128i r[8];
    for (int i = 0; i < 8; ++i) {
        r[i] = _mm_loadu_si128((const __m128i *)(data + i * 8));
    }
    transpose_8x8_epi16(r);
    FDCT_PASS(r, 0);
    transpose_8x8_epi16(r);
    FDCT_PASS(r, 1);
    for (int i = 0; i < 8; ++i) {
        _mm_storeu_si128((__m128i *)(data + i * 8), r[i]);
    }
}

/* ---- 4. Huffman block encoder (matches jchuff.c / jchuff-sse2.asm working_state ABI) ---- */

typedef struct {
    union {
        size_t c;
        unsigned long long simd;
    } put_buffer;
    int free_bits;
    int last_dc_val[MAX_COMPS_IN_SCAN];
} grainy_savable_state;

typedef struct {
    JOCTET *next_output_byte;
    size_t free_in_buffer;
    grainy_savable_state cur;
    j_compress_ptr cinfo;
    int simd;
} grainy_working_state;

static const unsigned char ZIGZAG_AC[64] = {
     1,  8, 16,  9,  2,  3, 10, 17,
    24, 32, 25, 18, 11,  4,  5, 12,
    19, 26, 33, 40, 48, 41, 34, 27,
    20, 13,  6,  7, 14, 21, 28, 35,
    42, 49, 56, 57, 50, 43, 36, 29,
    22, 15, 23, 30, 37, 44, 51, 58,
    59, 52, 45, 38, 31, 39, 46, 53,
    60, 61, 54, 47, 55, 62, 63,  0
};

#define PUT_BITS_64(code_val, nbits_val) do { \
    uint64_t _c = (uint64_t)(uint32_t)(code_val); \
    int _n = (int)(nbits_val); \
    free_bits -= _n; \
    if (free_bits > 0) { \
        put_buffer = (put_buffer << _n) | _c; \
    } else { \
        int _fill = _n + free_bits; \
        int _rem = -free_bits; \
        uint64_t _word = (_fill ? (put_buffer << _fill) : put_buffer) | (_c >> _rem); \
        put_buffer = _c; \
        free_bits += 64; \
        __m128i _v = _mm_cvtsi64_si128((long long)_word); \
        int _ff = _mm_movemask_epi8(_mm_cmpeq_epi8(_v, all_ff)) & 0xFF; \
        uint64_t _be = GRAINY_BSWAP64(_word); \
        if (_ff == 0) { \
            memcpy(buffer, &_be, 8); \
            buffer += 8; \
        } else { \
            for (int _bi = 0; _bi < 8; ++_bi) { \
                JOCTET _byte = (JOCTET)(_be & 0xFF); \
                _be >>= 8; \
                *buffer++ = _byte; \
                if (_byte == 0xFF) *buffer++ = 0; \
            } \
        } \
    } \
} while (0)

JOCTET *grainy_jpeg_jsimd_huff_encode_one_block_sse2(
    void *state_ptr, JOCTET *buffer, JCOEFPTR block, int last_dc_val,
    c_derived_tbl *dctbl, c_derived_tbl *actbl)
{
    grainy_working_state *state = (grainy_working_state *)state_ptr;
    uint64_t put_buffer = (uint64_t)state->cur.put_buffer.simd;
    int free_bits = state->cur.free_bits;
    const __m128i zero = _mm_setzero_si128();
    const __m128i all_ff = _mm_set1_epi8((char)-1);

    /* Gather the 63 AC coefficients in zigzag order and build a 64-bit nonzero mask. */
    int16_t zz[64];
    for (int i = 0; i < 63; ++i) {
        zz[i] = block[ZIGZAG_AC[i]];
    }
    zz[63] = 0;

    uint64_t nz = 0;
    for (int g = 0; g < 4; ++g) {
        __m128i v0 = _mm_loadu_si128((const __m128i *)(zz + g * 16));
        __m128i v1 = _mm_loadu_si128((const __m128i *)(zz + g * 16 + 8));
        __m128i z0 = _mm_cmpeq_epi16(v0, zero);
        __m128i z1 = _mm_cmpeq_epi16(v1, zero);
        uint32_t m = (uint32_t)(~_mm_movemask_epi8(_mm_packs_epi16(z0, z1)) & 0xFFFF);
        nz |= ((uint64_t)m) << (g * 16);
    }
    nz &= 0x7FFFFFFFFFFFFFFFULL;

    /* Encode DC difference. */
    int diff = (int)block[0] - last_dc_val;
    int sign = diff >> 31;
    int abs_dc = (diff ^ sign) - sign;
    if (abs_dc == 0) {
        PUT_BITS_64(dctbl->ehufco[0], dctbl->ehufsi[0]);
    } else {
        int nbits = grainy_nbits_nonzero((unsigned int)abs_dc);
        unsigned int bits = (unsigned int)(diff + sign) & ((1u << nbits) - 1u);
        unsigned int code = (dctbl->ehufco[nbits] << nbits) | bits;
        PUT_BITS_64(code, (int)dctbl->ehufsi[nbits] + nbits);
    }

    /* Encode AC coefficients by jumping directly to each set bit in `nz`. */
    int pos = 0;
    const unsigned int zrl_code = actbl->ehufco[0xF0];
    const int zrl_size = (int)actbl->ehufsi[0xF0];
    while (nz != 0) {
        unsigned int tz = grainy_ctz64(nz);
        int run = (int)tz - pos;
        while (run >= 16) {
            PUT_BITS_64(zrl_code, zrl_size);
            run -= 16;
        }
        int val = (int)zz[tz];
        int s = val >> 31;
        int av = (val ^ s) - s;
        int nbits = grainy_nbits_nonzero((unsigned int)av);
        int sym = (run << 4) | nbits;
        unsigned int bits = (unsigned int)(val + s) & ((1u << nbits) - 1u);
        unsigned int code = (actbl->ehufco[sym] << nbits) | bits;
        PUT_BITS_64(code, (int)actbl->ehufsi[sym] + nbits);
        pos = (int)tz + 1;
        nz &= nz - 1;
    }

    if (pos < 63) {
        PUT_BITS_64(actbl->ehufco[0], actbl->ehufsi[0]);
    }

    state->cur.put_buffer.simd = put_buffer;
    state->cur.free_bits = free_bits;
    return buffer;
}
