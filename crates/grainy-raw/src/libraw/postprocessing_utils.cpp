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
// convert_to_rgb_loop and scale_colors_loop in LibRaw 0.22.1. This derivative
// retains the upstream license above. The original source is in
// vendor/LibRaw-0.22.1/src/postprocessing/postprocessing_utils.cpp.

#include <climits>
#include "internal/libraw_cxx_defs.h"

extern "C" int gr_omp_threads();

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
#ifdef LIBRAW_USE_OPENMP
    const int workers = gr_omp_threads();
#endif
    if (imgdata.idata.colors == 3)
    {
      const float m00 = out_cam[0][0], m01 = out_cam[0][1], m02 = out_cam[0][2];
      const float m10 = out_cam[1][0], m11 = out_cam[1][1], m12 = out_cam[1][2];
      const float m20 = out_cam[2][0], m21 = out_cam[2][1], m22 = out_cam[2][2];
#ifdef LIBRAW_USE_OPENMP
#pragma omp parallel for num_threads(workers) schedule(static) if(workers > 1 && h >= 64)
#endif
      for (int row = 0; row < h; row++)
      {
        ushort *img = imgdata.image[(size_t)row * w];
        for (int col = 0; col < w; col++, img += 4)
        {
          const float r0 = img[0], r1 = img[1], r2 = img[2];
          const float o0 = m00 * r0 + m01 * r1 + m02 * r2;
          const float o1 = m10 * r0 + m11 * r1 + m12 * r2;
          const float o2 = m20 * r0 + m21 * r1 + m22 * r2;
          img[0] = CLIP((int)o0);
          img[1] = CLIP((int)o1);
          img[2] = CLIP((int)o2);
        }
      }
      return;
    }
    if (imgdata.idata.colors == 4)
    {
      const float m00 = out_cam[0][0], m01 = out_cam[0][1], m02 = out_cam[0][2], m03 = out_cam[0][3];
      const float m10 = out_cam[1][0], m11 = out_cam[1][1], m12 = out_cam[1][2], m13 = out_cam[1][3];
      const float m20 = out_cam[2][0], m21 = out_cam[2][1], m22 = out_cam[2][2], m23 = out_cam[2][3];
#ifdef LIBRAW_USE_OPENMP
#pragma omp parallel for num_threads(workers) schedule(static) if(workers > 1 && h >= 64)
#endif
      for (int row = 0; row < h; row++)
      {
        ushort *img = imgdata.image[(size_t)row * w];
        for (int col = 0; col < w; col++, img += 4)
        {
          const float r0 = img[0], r1 = img[1], r2 = img[2], r3 = img[3];
          const float o0 = m00 * r0 + m01 * r1 + m02 * r2 + m03 * r3;
          const float o1 = m10 * r0 + m11 * r1 + m12 * r2 + m13 * r3;
          const float o2 = m20 * r0 + m21 * r1 + m22 * r2 + m23 * r3;
          img[0] = CLIP((int)o0);
          img[1] = CLIP((int)o1);
          img[2] = CLIP((int)o2);
        }
      }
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
  const float s0 = scale_mul[0], s1 = scale_mul[1], s2 = scale_mul[2], s3 = scale_mul[3];
#ifdef LIBRAW_USE_OPENMP
  const int workers = gr_omp_threads();
#endif

  if (C.cblack[4] && C.cblack[5])
  {
    const unsigned cb4 = C.cblack[4];
    const unsigned cb5 = C.cblack[5];
    const unsigned iw = S.iwidth;
#ifdef LIBRAW_USE_OPENMP
#pragma omp parallel for num_threads(workers) schedule(static) if(workers > 1 && size >= 65536)
#endif
    for (int i = 0; i < size; i++)
    {
      const unsigned ui = (unsigned)i;
      const unsigned pat = C.cblack[6 + (ui / iw % cb4) * cb5 + (ui % iw % cb5)];
      ushort *p = imgdata.image[ui];
      for (unsigned c = 0; c < 4; c++)
      {
        int val = p[c];
        if (!val) continue;
        val -= pat;
        val -= C.cblack[c];
        val = int(val * scale_mul[c]);
        p[c] = CLIP(val);
      }
    }
  }
  else if (C.cblack[0] || C.cblack[1] || C.cblack[2] || C.cblack[3])
  {
    const unsigned b0 = C.cblack[0], b1 = C.cblack[1], b2 = C.cblack[2], b3 = C.cblack[3];
#ifdef LIBRAW_USE_OPENMP
#pragma omp parallel for num_threads(workers) schedule(static) if(workers > 1 && size >= 65536)
#endif
    for (int i = 0; i < size; i++)
    {
      ushort *p = imgdata.image[i];
      if (int val = p[0]) { val -= b0; p[0] = CLIP(int(val * s0)); }
      if (int val = p[1]) { val -= b1; p[1] = CLIP(int(val * s1)); }
      if (int val = p[2]) { val -= b2; p[2] = CLIP(int(val * s2)); }
      if (int val = p[3]) { val -= b3; p[3] = CLIP(int(val * s3)); }
    }
  }
  else // BL is zero
  {
#ifdef LIBRAW_USE_OPENMP
#pragma omp parallel for num_threads(workers) schedule(static) if(workers > 1 && size >= 65536)
#endif
    for (int i = 0; i < size; i++)
    {
      ushort *p = imgdata.image[i];
      p[0] = CLIP(int(int(p[0]) * s0));
      p[1] = CLIP(int(int(p[1]) * s1));
      p[2] = CLIP(int(int(p[2]) * s2));
      p[3] = CLIP(int(int(p[3]) * s3));
    }
  }
}
