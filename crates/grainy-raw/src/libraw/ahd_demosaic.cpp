/* -*- C++ -*-
 * Copyright 2019-2025 LibRaw LLC (info@libraw.org)
 *
 LibRaw uses code from dcraw.c -- Dave Coffin's raw photo decoder,
 dcraw.c is copyright 1997-2018 by Dave Coffin, dcoffin a cybercom o net.
 LibRaw do not use RESTRICTED code from dcraw.c

 LibRaw is free software; you can redistribute it and/or modify
 it under the terms of the one of two licenses as you choose:

 1. GNU LESSER GENERAL PUBLIC LICENSE version 2.1
    (See file LICENSE.LGPL provided in LibRaw distribution archive for details).

 2. COMMON DEVELOPMENT AND DISTRIBUTION LICENSE (CDDL) Version 1.0
    (See file LICENSE.CDDL provided in LibRaw distribution archive for details).

 */

// Modified by the Grainy RS contributors on 2026-11-29 to inline CIELab
// conversion for 3-channel sensors, dispatch tile rows via Rayon without
// OpenMP pool contention, and hoist homogeneity row pointers in LibRaw
// 0.22.1. This derivative retains the upstream license above. The original
// source is in vendor/LibRaw-0.22.1/src/demosaic/ahd_demosaic.cpp.

#include <atomic>
#include "internal/dcraw_defs.h"

extern "C" int gr_parallel_threads(int max_cap);
extern "C" void gr_parallel_for_slots(int count, int num_slots, void (*body)(int, int, void*), void* ctx);

/*
   Adaptive Homogeneity-Directed interpolation is based on
   the work of Keigo Hirakawa, Thomas Parks, and Paul Lee.
 */

void LibRaw::cielab(ushort rgb[3], short lab[3])
{
  int c, i, j, k;
  float r, xyz[3];
#ifdef LIBRAW_NOTHREADS
  static float cbrt[0x10000], xyz_cam[3][4];
#else
#define cbrt tls->ahd_data.cbrt
#define xyz_cam tls->ahd_data.xyz_cam
#endif

  if (!rgb)
  {
#ifndef LIBRAW_NOTHREADS
    if (cbrt[0] < -1.0f)
#endif
      for (i = 0; i < 0x10000; i++)
      {
        r = i / 65535.0f;
        cbrt[i] =
            r > 0.008856f ? pow(r, 1.f / 3.0f) : 7.787f * r + 16.f / 116.0f;
      }
    for (i = 0; i < 3; i++)
      for (j = 0; j < colors; j++)
        for (xyz_cam[i][j] = float( k = 0); k < 3; k++)
          xyz_cam[i][j] += float(LibRaw_constants::xyz_rgb[i][k] * rgb_cam[k][j] /
                           LibRaw_constants::d65_white[i]);
    return;
  }
  xyz[0] = xyz[1] = xyz[2] = 0.5;
  FORCC
  {
    xyz[0] += xyz_cam[0][c] * rgb[c];
    xyz[1] += xyz_cam[1][c] * rgb[c];
    xyz[2] += xyz_cam[2][c] * rgb[c];
  }
  xyz[0] = cbrt[CLIP((int)xyz[0])];
  xyz[1] = cbrt[CLIP((int)xyz[1])];
  xyz[2] = cbrt[CLIP((int)xyz[2])];
  lab[0] = short(64 * (116 * xyz[1] - 16));
  lab[1] = short(64 * 500 * (xyz[0] - xyz[1]));
  lab[2] = short(64 * 200 * (xyz[1] - xyz[2]));
#ifndef LIBRAW_NOTHREADS
#undef cbrt
#undef xyz_cam
#endif
}

void LibRaw::ahd_interpolate_green_h_and_v(
    int top, int left, ushort (*out_rgb)[LIBRAW_AHD_TILE][LIBRAW_AHD_TILE][3])
{
  int row, col;
  int c, val;
  ushort(*pix)[4];
  const int rowlimit = MIN(top + LIBRAW_AHD_TILE, height - 2);
  const int collimit = MIN(left + LIBRAW_AHD_TILE, width - 2);

  for (row = top; row < rowlimit; row++)
  {
    col = left + (FC(row, left) & 1);
    for (c = FC(row, col); col < collimit; col += 2)
    {
      pix = image + row * width + col;
      val =
          ((pix[-1][1] + pix[0][c] + pix[1][1]) * 2 - pix[-2][c] - pix[2][c]) >>
          2;
      out_rgb[0][row - top][col - left][1] = ULIM(val, pix[-1][1], pix[1][1]);
      val = ((pix[-width][1] + pix[0][c] + pix[width][1]) * 2 -
             pix[-2 * width][c] - pix[2 * width][c]) >>
            2;
      out_rgb[1][row - top][col - left][1] =
          ULIM(val, pix[-width][1], pix[width][1]);
    }
  }
}
void LibRaw::ahd_interpolate_r_and_b_in_rgb_and_convert_to_cielab(
    int top, int left, ushort (*inout_rgb)[LIBRAW_AHD_TILE][3],
    short (*out_lab)[LIBRAW_AHD_TILE][3])
{
  unsigned row, col;
  int c, val;
  ushort(*pix)[4];
  ushort(*rix)[3];
  short(*lix)[3];
  const unsigned num_pix_per_row = 4 * width;
  const unsigned rowlimit = MIN(top + LIBRAW_AHD_TILE - 1, height - 3);
  const unsigned collimit = MIN(left + LIBRAW_AHD_TILE - 1, width - 3);
  ushort *pix_above;
  ushort *pix_below;
  int t1, t2;

#ifndef LIBRAW_NOTHREADS
  const bool fast_lab = (colors == 3);
  const float m00 = tls->ahd_data.xyz_cam[0][0], m01 = tls->ahd_data.xyz_cam[0][1], m02 = tls->ahd_data.xyz_cam[0][2];
  const float m10 = tls->ahd_data.xyz_cam[1][0], m11 = tls->ahd_data.xyz_cam[1][1], m12 = tls->ahd_data.xyz_cam[1][2];
  const float m20 = tls->ahd_data.xyz_cam[2][0], m21 = tls->ahd_data.xyz_cam[2][1], m22 = tls->ahd_data.xyz_cam[2][2];
  const float *lab_curve = tls->ahd_data.cbrt;
#endif

  for (row = top + 1; row < rowlimit; row++)
  {
    pix = image + row * width + left;
    rix = &inout_rgb[row - top][0];
    lix = &out_lab[row - top][0];

    for (col = left + 1; col < collimit; col++)
    {
      pix++;
      pix_above = &pix[0][0] - num_pix_per_row;
      pix_below = &pix[0][0] + num_pix_per_row;
      rix++;
      lix++;

      c = 2 - FC(row, col);

      if (c == 1)
      {
        c = FC(row + 1, col);
        t1 = 2 - c;
        val = pix[0][1] +
              ((pix[-1][t1] + pix[1][t1] - rix[-1][1] - rix[1][1]) >> 1);
        rix[0][t1] = CLIP(val);
        val =
            pix[0][1] + ((pix_above[c] + pix_below[c] -
                          rix[-LIBRAW_AHD_TILE][1] - rix[LIBRAW_AHD_TILE][1]) >>
                         1);
      }
      else
      {
        t1 = -4 + c; /* -4+c: pixel of color c to the left */
        t2 = 4 + c;  /* 4+c: pixel of color c to the right */
        val = rix[0][1] +
              ((pix_above[t1] + pix_above[t2] + pix_below[t1] + pix_below[t2] -
                rix[-LIBRAW_AHD_TILE - 1][1] - rix[-LIBRAW_AHD_TILE + 1][1] -
                rix[+LIBRAW_AHD_TILE - 1][1] - rix[+LIBRAW_AHD_TILE + 1][1] +
                1) >>
               2);
      }
      rix[0][c] = CLIP(val);
      c = FC(row, col);
      rix[0][c] = pix[0][c];
#ifndef LIBRAW_NOTHREADS
      if (fast_lab)
      {
        const float r0 = rix[0][0], r1 = rix[0][1], r2 = rix[0][2];
        float x0 = 0.5f; x0 += m00 * r0; x0 += m01 * r1; x0 += m02 * r2;
        float x1 = 0.5f; x1 += m10 * r0; x1 += m11 * r1; x1 += m12 * r2;
        float x2 = 0.5f; x2 += m20 * r0; x2 += m21 * r1; x2 += m22 * r2;
        const float c0 = lab_curve[CLIP((int)x0)];
        const float c1 = lab_curve[CLIP((int)x1)];
        const float c2 = lab_curve[CLIP((int)x2)];
        lix[0][0] = short(64 * (116 * c1 - 16));
        lix[0][1] = short(64 * 500 * (c0 - c1));
        lix[0][2] = short(64 * 200 * (c1 - c2));
      }
      else
#endif
      {
        cielab(rix[0], lix[0]);
      }
    }
  }
}
void LibRaw::ahd_interpolate_r_and_b_and_convert_to_cielab(
    int top, int left, ushort (*inout_rgb)[LIBRAW_AHD_TILE][LIBRAW_AHD_TILE][3],
    short (*out_lab)[LIBRAW_AHD_TILE][LIBRAW_AHD_TILE][3])
{
  int direction;
  for (direction = 0; direction < 2; direction++)
  {
    ahd_interpolate_r_and_b_in_rgb_and_convert_to_cielab(
        top, left, inout_rgb[direction], out_lab[direction]);
  }
}

void LibRaw::ahd_interpolate_build_homogeneity_map(
    int top, int left, short (*lab)[LIBRAW_AHD_TILE][LIBRAW_AHD_TILE][3],
    char (*out_homogeneity_map)[LIBRAW_AHD_TILE][2])
{
  int row, col;
  int tr;
  int direction;
  int i;
  short(*lix)[3];
  short(*lixs[2])[3];
  short *adjacent_lix;
  unsigned ldiff[2][4], abdiff[2][4], leps, abeps;
  static const int dir[4] = {-1, 1, -LIBRAW_AHD_TILE, LIBRAW_AHD_TILE};
  const int rowlimit = MIN(top + LIBRAW_AHD_TILE - 2, height - 4);
  const int collimit = MIN(left + LIBRAW_AHD_TILE - 2, width - 4);
  int homogeneity;
  char(*homogeneity_map_p)[2];

  memset(out_homogeneity_map, 0, 2 * LIBRAW_AHD_TILE * LIBRAW_AHD_TILE);

  for (row = top + 2; row < rowlimit; row++)
  {
    tr = row - top;
    homogeneity_map_p = &out_homogeneity_map[tr][1];
    for (direction = 0; direction < 2; direction++)
    {
      lixs[direction] = &lab[direction][tr][1];
    }

    for (col = left + 2; col < collimit; col++)
    {
      homogeneity_map_p++;

      for (direction = 0; direction < 2; direction++)
      {
        lix = ++lixs[direction];
        for (i = 0; i < 4; i++)
        {
          adjacent_lix = lix[dir[i]];
          ldiff[direction][i] = ABS(lix[0][0] - adjacent_lix[0]);
          abdiff[direction][i] = SQR(lix[0][1] - adjacent_lix[1]) +
                                 SQR(lix[0][2] - adjacent_lix[2]);
        }
      }
      leps = MIN(MAX(ldiff[0][0], ldiff[0][1]), MAX(ldiff[1][2], ldiff[1][3]));
      abeps =
          MIN(MAX(abdiff[0][0], abdiff[0][1]), MAX(abdiff[1][2], abdiff[1][3]));
      for (direction = 0; direction < 2; direction++)
      {
        homogeneity = 0;
        for (i = 0; i < 4; i++)
        {
          if (ldiff[direction][i] <= leps && abdiff[direction][i] <= abeps)
          {
            homogeneity++;
          }
        }
        homogeneity_map_p[0][direction] = homogeneity;
      }
    }
  }
}
void LibRaw::ahd_interpolate_combine_homogeneous_pixels(
    int top, int left, ushort (*rgb)[LIBRAW_AHD_TILE][LIBRAW_AHD_TILE][3],
    char (*homogeneity_map)[LIBRAW_AHD_TILE][2])
{
  const int rowlimit = MIN(top + LIBRAW_AHD_TILE - 3, height - 5);
  const int collimit = MIN(left + LIBRAW_AHD_TILE - 3, width - 5);

  for (int row = top + 3; row < rowlimit; row++)
  {
    const int tr = row - top;
    ushort(*pix)[4] = &image[row * width + left + 2];
    ushort(*rix0)[3] = &rgb[0][tr][2];
    ushort(*rix1)[3] = &rgb[1][tr][2];
    const char (*hm_prev)[2] = homogeneity_map[tr - 1];
    const char (*hm_curr)[2] = homogeneity_map[tr];
    const char (*hm_next)[2] = homogeneity_map[tr + 1];

    for (int col = left + 3; col < collimit; col++)
    {
      const int tc = col - left;
      pix++;
      rix0++;
      rix1++;

      const int hm0 =
          hm_prev[tc - 1][0] + hm_prev[tc][0] + hm_prev[tc + 1][0] +
          hm_curr[tc - 1][0] + hm_curr[tc][0] + hm_curr[tc + 1][0] +
          hm_next[tc - 1][0] + hm_next[tc][0] + hm_next[tc + 1][0];
      const int hm1 =
          hm_prev[tc - 1][1] + hm_prev[tc][1] + hm_prev[tc + 1][1] +
          hm_curr[tc - 1][1] + hm_curr[tc][1] + hm_curr[tc + 1][1] +
          hm_next[tc - 1][1] + hm_next[tc][1] + hm_next[tc + 1][1];

      if (hm0 != hm1)
      {
        const ushort *src = (hm1 > hm0) ? rix1[0] : rix0[0];
        pix[0][0] = src[0];
        pix[0][1] = src[1];
        pix[0][2] = src[2];
      }
      else
      {
        pix[0][0] = (rix0[0][0] + rix1[0][0]) >> 1;
        pix[0][1] = (rix0[0][1] + rix1[0][1]) >> 1;
        pix[0][2] = (rix0[0][2] + rix1[0][2]) >> 1;
      }
    }
  }
}
void LibRaw::ahd_interpolate()
{
    std::atomic<int> terminate_flag{0};
    cielab(0, 0);
    border_interpolate(5);

    const int tile_step = LIBRAW_AHD_TILE - 6;
    const int tile_rows = (height > 7) ? ((height - 8) / tile_step + 1) : 0;
    if (tile_rows <= 0)
        return;
    const int buffer_count = MIN(gr_parallel_threads(tile_rows), tile_rows);

    size_t buffer_size = 26 * LIBRAW_AHD_TILE * LIBRAW_AHD_TILE; /* 1664 kB */
    char** buffers = malloc_omp_buffers(buffer_count, buffer_size);

    auto interpolate_row = [&](int row_idx, int slot) {
        const int top = 2 + row_idx * tile_step;
        if (slot == 0 && callbacks.progress_cb)
        {
            int rr = (*callbacks.progress_cb)(callbacks.progresscb_data,
                LIBRAW_PROGRESS_INTERPOLATE,
                top - 2, height - 7);
            if (rr)
                terminate_flag.store(1, std::memory_order_relaxed);
        }

        char* buffer = buffers[slot];
        ushort(*rgb)[LIBRAW_AHD_TILE][LIBRAW_AHD_TILE][3];
        short(*lab)[LIBRAW_AHD_TILE][LIBRAW_AHD_TILE][3];
        char(*homo)[LIBRAW_AHD_TILE][2];

        rgb = (ushort(*)[LIBRAW_AHD_TILE][LIBRAW_AHD_TILE][3])buffer;
        lab = (short(*)[LIBRAW_AHD_TILE][LIBRAW_AHD_TILE][3])(
            buffer + 12 * LIBRAW_AHD_TILE * LIBRAW_AHD_TILE);
        homo = (char(*)[LIBRAW_AHD_TILE][2])(buffer + 24 * LIBRAW_AHD_TILE *
            LIBRAW_AHD_TILE);

        for (int left = 2; !terminate_flag.load(std::memory_order_relaxed) && (left < width - 5);
            left += LIBRAW_AHD_TILE - 6)
        {
            ahd_interpolate_green_h_and_v(top, left, rgb);
            ahd_interpolate_r_and_b_and_convert_to_cielab(top, left, rgb, lab);
            ahd_interpolate_build_homogeneity_map(top, left, lab, homo);
            ahd_interpolate_combine_homogeneous_pixels(top, left, rgb, homo);
        }
    };

    using RowFn = decltype(interpolate_row);
    auto run_row = [](int row_idx, int slot, void* raw_ctx) {
        (*static_cast<RowFn*>(raw_ctx))(row_idx, slot);
    };

    gr_parallel_for_slots(tile_rows, buffer_count, run_row, &interpolate_row);

    free_omp_buffers(buffers, buffer_count);

    if (terminate_flag.load(std::memory_order_relaxed))
        throw LIBRAW_EXCEPTION_CANCELLED_BY_CALLBACK;
}
