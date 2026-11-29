/* -*- C++ -*-
 * Copyright 2019-2025 LibRaw LLC (info@libraw.org)
 *
 LibRaw is free software; you can redistribute it and/or modify
 it under the terms of the one of two licenses as you choose:

 1. GNU LESSER GENERAL PUBLIC LICENSE version 2.1
    (See file LICENSE.LGPL provided in LibRaw distribution archive for details).

 2. COMMON DEVELOPMENT AND DISTRIBUTION LICENSE (CDDL) Version 1.0
    (See file LICENSE.CDDL provided in LibRaw distribution archive for details).

 */

// Modified by the Grainy RS contributors on 2026-11-29 to skip unused
// histogram updates when no_auto_bright is set and parallelize pixel-independent
// convert_to_rgb_loop and scale_colors_loop via Rayon in LibRaw 0.22.1. This
// derivative retains the upstream license above. The original source is in
// vendor/LibRaw-0.22.1/src/postprocessing/postprocessing_utils.cpp.

#include <climits>
#include "internal/libraw_cxx_defs.h"

extern "C" void gr_parallel_for(int count, void (*body)(int, void*), void* ctx);

#define TBLN 65535

void LibRaw::exp_bef(float shift, float smooth)
{
  // params limits
  if (shift > 8)
    shift = 8;
  if (shift < 0.25)
    shift = 0.25;
  if (smooth < 0.0)
    smooth = 0.0;
  if (smooth > 1.0)
    smooth = 1.0;

  unsigned short *lut = (ushort *)malloc((TBLN + 1) * sizeof(unsigned short));

  if (shift <= 1.0)
  {
    for (int i = 0; i <= TBLN; i++)
      lut[i] = (unsigned short)((float)i * shift);
  }
  else
  {
    float x1, x2, y1, y2;

    float cstops = log(shift) / log(2.0f);
    float room = cstops * 2;
    float roomlin = powf(2.0f, room);
    x2 = (float)TBLN;
    x1 = (x2 + 1) / roomlin - 1;
    y1 = x1 * shift;
    y2 = x2 * (1 + (1 - smooth) * (shift - 1));
    float sq3x = powf(x1 * x1 * x2, 1.0f / 3.0f);
    float B = (y2 - y1 + shift * (3 * x1 - 3.0f * sq3x)) /
              (x2 + 2.0f * x1 - 3.0f * sq3x);
    float A = (shift - B) * 3.0f * powf(x1 * x1, 1.0f / 3.0f);
    float CC = y2 - A * powf(x2, 1.0f / 3.0f) - B * x2;
    for (int i = 0; i <= TBLN; i++)
    {
      float X = (float)i;
      float Y = A * powf(X, 1.0f / 3.0f) + B * X + CC;
      if (i < x1)
        lut[i] = (unsigned short)((float)i * shift);
      else
        lut[i] = Y < 0 ? 0 : (Y > TBLN ? TBLN : (unsigned short)(Y));
    }
  }
  for (int i = 0; i < S.height * S.width; i++)
  {
    imgdata.image[i][0] = lut[imgdata.image[i][0]];
    imgdata.image[i][1] = lut[imgdata.image[i][1]];
    imgdata.image[i][2] = lut[imgdata.image[i][2]];
    imgdata.image[i][3] = lut[imgdata.image[i][3]];
  }

  if (C.data_maximum <= TBLN)
    C.data_maximum = lut[C.data_maximum];
  if (C.maximum <= TBLN)
    C.maximum = lut[C.maximum];
  free(lut);
}

void LibRaw::convert_to_rgb_loop(float out_cam[3][4])
{
  // When no_auto_bright is set, LibRaw never reads output_data.histogram.
  if (O.no_auto_bright)
  {
    if (libraw_internal_data.internal_output_params.raw_color)
      return;
    const int h = S.height;
    const int w = S.width;
    const int band = 64;
    const int chunks = (h + band - 1) / band;
    if (imgdata.idata.colors == 3)
    {
      struct Rgb3Ctx {
        ushort (*image)[4];
        int h, w, band;
        float m00, m01, m02, m10, m11, m12, m20, m21, m22;
      } ctx {
        imgdata.image, h, w, band,
        out_cam[0][0], out_cam[0][1], out_cam[0][2],
        out_cam[1][0], out_cam[1][1], out_cam[1][2],
        out_cam[2][0], out_cam[2][1], out_cam[2][2]
      };
      auto run = [](int idx, void* raw_ctx) {
        auto* c = static_cast<Rgb3Ctx*>(raw_ctx);
        const int r0_row = idx * c->band;
        const int r1_row = r0_row + c->band < c->h ? r0_row + c->band : c->h;
        for (int row = r0_row; row < r1_row; row++)
        {
          ushort *img = c->image[(size_t)row * c->w];
          for (int col = 0; col < c->w; col++, img += 4)
          {
            const float r0 = img[0], r1 = img[1], r2 = img[2];
            const float o0 = c->m00 * r0 + c->m01 * r1 + c->m02 * r2;
            const float o1 = c->m10 * r0 + c->m11 * r1 + c->m12 * r2;
            const float o2 = c->m20 * r0 + c->m21 * r1 + c->m22 * r2;
            img[0] = CLIP((int)o0);
            img[1] = CLIP((int)o1);
            img[2] = CLIP((int)o2);
          }
        }
      };
      gr_parallel_for(chunks, run, &ctx);
      return;
    }
    if (imgdata.idata.colors == 4)
    {
      struct Rgb4Ctx {
        ushort (*image)[4];
        int h, w, band;
        float m00, m01, m02, m03, m10, m11, m12, m13, m20, m21, m22, m23;
      } ctx {
        imgdata.image, h, w, band,
        out_cam[0][0], out_cam[0][1], out_cam[0][2], out_cam[0][3],
        out_cam[1][0], out_cam[1][1], out_cam[1][2], out_cam[1][3],
        out_cam[2][0], out_cam[2][1], out_cam[2][2], out_cam[2][3]
      };
      auto run = [](int idx, void* raw_ctx) {
        auto* c = static_cast<Rgb4Ctx*>(raw_ctx);
        const int r0_row = idx * c->band;
        const int r1_row = r0_row + c->band < c->h ? r0_row + c->band : c->h;
        for (int row = r0_row; row < r1_row; row++)
        {
          ushort *img = c->image[(size_t)row * c->w];
          for (int col = 0; col < c->w; col++, img += 4)
          {
            const float r0 = img[0], r1 = img[1], r2 = img[2], r3 = img[3];
            const float o0 = c->m00 * r0 + c->m01 * r1 + c->m02 * r2 + c->m03 * r3;
            const float o1 = c->m10 * r0 + c->m11 * r1 + c->m12 * r2 + c->m13 * r3;
            const float o2 = c->m20 * r0 + c->m21 * r1 + c->m22 * r2 + c->m23 * r3;
            img[0] = CLIP((int)o0);
            img[1] = CLIP((int)o1);
            img[2] = CLIP((int)o2);
          }
        }
      };
      gr_parallel_for(chunks, run, &ctx);
      return;
    }
    return;
  }

  int row, col, c;
  float out[3];
  ushort *img;
  memset(libraw_internal_data.output_data.histogram, 0,
         sizeof(int) * LIBRAW_HISTOGRAM_SIZE * 4);
  if (libraw_internal_data.internal_output_params.raw_color)
  {
    for (img = imgdata.image[0], row = 0; row < S.height; row++)
    {
      for (col = 0; col < S.width; col++, img += 4)
      {
        for (c = 0; c < imgdata.idata.colors; c++)
        {
          libraw_internal_data.output_data.histogram[c][img[c] >> 3]++;
        }
      }
    }
  }
  else if (imgdata.idata.colors == 3)
  {
    for (img = imgdata.image[0], row = 0; row < S.height; row++)
    {
      for (col = 0; col < S.width; col++, img += 4)
      {
        out[0] = out_cam[0][0] * img[0] + out_cam[0][1] * img[1] +
                 out_cam[0][2] * img[2];
        out[1] = out_cam[1][0] * img[0] + out_cam[1][1] * img[1] +
                 out_cam[1][2] * img[2];
        out[2] = out_cam[2][0] * img[0] + out_cam[2][1] * img[1] +
                 out_cam[2][2] * img[2];
        img[0] = CLIP((int)out[0]);
        img[1] = CLIP((int)out[1]);
        img[2] = CLIP((int)out[2]);
        libraw_internal_data.output_data.histogram[0][img[0] >> 3]++;
        libraw_internal_data.output_data.histogram[1][img[1] >> 3]++;
        libraw_internal_data.output_data.histogram[2][img[2] >> 3]++;
      }
    }
  }
  else if (imgdata.idata.colors == 4)
  {
    for (img = imgdata.image[0], row = 0; row < S.height; row++)
    {
      for (col = 0; col < S.width; col++, img += 4)
      {
        out[0] = out_cam[0][0] * img[0] + out_cam[0][1] * img[1] +
                 out_cam[0][2] * img[2] + out_cam[0][3] * img[3];
        out[1] = out_cam[1][0] * img[0] + out_cam[1][1] * img[1] +
                 out_cam[1][2] * img[2] + out_cam[1][3] * img[3];
        out[2] = out_cam[2][0] * img[0] + out_cam[2][1] * img[1] +
                 out_cam[2][2] * img[2] + out_cam[2][3] * img[3];
        img[0] = CLIP((int)out[0]);
        img[1] = CLIP((int)out[1]);
        img[2] = CLIP((int)out[2]);
        libraw_internal_data.output_data.histogram[0][img[0] >> 3]++;
        libraw_internal_data.output_data.histogram[1][img[1] >> 3]++;
        libraw_internal_data.output_data.histogram[2][img[2] >> 3]++;
        libraw_internal_data.output_data.histogram[3][img[3] >> 3]++;
      }
    }
  }
}

void LibRaw::scale_colors_loop(float scale_mul[4])
{
  const unsigned usize = S.iheight * S.iwidth;
  const int size = usize <= (unsigned)INT_MAX ? (int)usize : INT_MAX;
  const int chunk = 65536;
  const int chunks = (size + chunk - 1) / chunk;

  if (C.cblack[4] && C.cblack[5])
  {
    struct PatCtx {
      ushort (*image)[4];
      const unsigned* cblack;
      const float* scale_mul;
      unsigned cb4, cb5, iw;
      int size, chunk;
    } ctx { imgdata.image, C.cblack, scale_mul, C.cblack[4], C.cblack[5], S.iwidth, size, chunk };
    auto run = [](int idx, void* raw_ctx) {
      auto* c = static_cast<PatCtx*>(raw_ctx);
      const int start = idx * c->chunk;
      const int end = start + c->chunk < c->size ? start + c->chunk : c->size;
      for (int i = start; i < end; i++)
      {
        const unsigned ui = (unsigned)i;
        const unsigned pat = c->cblack[6 + (ui / c->iw % c->cb4) * c->cb5 + (ui % c->iw % c->cb5)];
        ushort *p = c->image[ui];
        for (unsigned ch = 0; ch < 4; ch++)
        {
          int val = p[ch];
          if (!val) continue;
          val -= pat;
          val -= c->cblack[ch];
          val = int(val * c->scale_mul[ch]);
          p[ch] = CLIP(val);
        }
      }
    };
    gr_parallel_for(chunks, run, &ctx);
  }
  else if (C.cblack[0] || C.cblack[1] || C.cblack[2] || C.cblack[3])
  {
    struct BlCtx {
      ushort (*image)[4];
      unsigned b0, b1, b2, b3;
      float s0, s1, s2, s3;
      int size, chunk;
    } ctx {
      imgdata.image, C.cblack[0], C.cblack[1], C.cblack[2], C.cblack[3],
      scale_mul[0], scale_mul[1], scale_mul[2], scale_mul[3], size, chunk
    };
    auto run = [](int idx, void* raw_ctx) {
      auto* c = static_cast<BlCtx*>(raw_ctx);
      const int start = idx * c->chunk;
      const int end = start + c->chunk < c->size ? start + c->chunk : c->size;
      for (int i = start; i < end; i++)
      {
        ushort *p = c->image[i];
        if (int val = p[0]) { val -= c->b0; p[0] = CLIP(int(val * c->s0)); }
        if (int val = p[1]) { val -= c->b1; p[1] = CLIP(int(val * c->s1)); }
        if (int val = p[2]) { val -= c->b2; p[2] = CLIP(int(val * c->s2)); }
        if (int val = p[3]) { val -= c->b3; p[3] = CLIP(int(val * c->s3)); }
      }
    };
    gr_parallel_for(chunks, run, &ctx);
  }
  else // BL is zero
  {
    struct ZeroCtx {
      ushort (*image)[4];
      float s0, s1, s2, s3;
      int size, chunk;
    } ctx {
      imgdata.image, scale_mul[0], scale_mul[1], scale_mul[2], scale_mul[3], size, chunk
    };
    auto run = [](int idx, void* raw_ctx) {
      auto* c = static_cast<ZeroCtx*>(raw_ctx);
      const int start = idx * c->chunk;
      const int end = start + c->chunk < c->size ? start + c->chunk : c->size;
      for (int i = start; i < end; i++)
      {
        ushort *p = c->image[i];
        p[0] = CLIP(int(int(p[0]) * c->s0));
        p[1] = CLIP(int(int(p[1]) * c->s1));
        p[2] = CLIP(int(int(p[2]) * c->s2));
        p[3] = CLIP(int(int(p[3]) * c->s3));
      }
    };
    gr_parallel_for(chunks, run, &ctx);
  }
}
