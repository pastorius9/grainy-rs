//! OpenCV's separable linear filter on float32 images (`cv2.GaussianBlur` with `ksize=(0, 0)` and `cv2.sepFilter2D`
//! with symmetric kernels), reproducing the arithmetic of the AVX2 build the oracle runs (opencv-python 5.0 on an
//! FMA-capable x86-64): rows first, then columns, reflect-101 borders, float32 accumulation.
//!
//! Measured against cv2 (see the `cv_*` goldens), not read from OpenCV's source:
//! - rows, kernels of 3 or 5 taps: `s = (x[-1]+x[1])*k1; s = fma(x0, k0, s); s = fma(x[-2]+x[2], k2, s)` in the
//!   8-lane body, the same terms unfused in the scalar tail;
//! - rows, longer kernels: `s = fma(x[t], k[t], s)` over the taps in order from `s = 0` in the 8-lane body, unfused
//!   (`s = k0*x0; s += k[t]*x[t]`) in the tail;
//! - columns: `s = x0*k0; s = fma(x[-t]+x[t], k[t], s)` in the 8-lane body, unfused in the scalar tail.

use rayon::prelude::*;

use super::reflect101;

/// Lanes of the fused row body (AVX2, float32).
const ROW_LANES: usize = 8;

struct RowPass<'a> {
    src: &'a [f32],
    w: usize,
    cn: usize,
    k: &'a [f32],
    nz_taps: Option<&'a [(usize, f32)]>,
    left_idx: &'a [usize],
    right_idx: &'a [usize],
}

#[inline(always)]
fn row_pass_band(p: &RowPass<'_>, dst_band: &mut [f32], first_row: usize) {
    let RowPass { src, w, cn, k, nz_taps, left_idx, right_idx } = *p;
    let n = k.len();
    let r = n / 2;
    let width = w * cn;
    let body = width / ROW_LANES * ROW_LANES;
    let r_cn = r * cn;
    let mut ext = vec![0f32; (w + 2 * r) * cn];
    for (dy, dst) in dst_band.chunks_exact_mut(width).enumerate() {
        let y = first_row + dy;
        let row = &src[y * width..(y + 1) * width];
        for (i, &src_off) in left_idx.iter().enumerate() {
            ext[i * cn..(i + 1) * cn].copy_from_slice(&row[src_off..src_off + cn]);
        }
        ext[r_cn..r_cn + width].copy_from_slice(row);
        let right_base = r_cn + width;
        for (i, &src_off) in right_idx.iter().enumerate() {
            ext[right_base + i * cn..right_base + (i + 1) * cn].copy_from_slice(&row[src_off..src_off + cn]);
        }

        if n <= 5 {
            let k0 = k[r];
            let k1 = k[r + 1];
            let off_m1 = (r - 1) * cn;
            let off_0 = r_cn;
            let off_p1 = (r + 1) * cn;
            if n == 5 {
                let k2 = k[r + 2];
                let off_m2 = (r - 2) * cn;
                let off_p2 = (r + 2) * cn;
                let mut i = 0;
                while i < body {
                    let mut out8 = [0f32; 8];
                    let s_m2 = &ext[i + off_m2..i + off_m2 + 8];
                    let s_m1 = &ext[i + off_m1..i + off_m1 + 8];
                    let s_0 = &ext[i + off_0..i + off_0 + 8];
                    let s_p1 = &ext[i + off_p1..i + off_p1 + 8];
                    let s_p2 = &ext[i + off_p2..i + off_p2 + 8];
                    for lane in 0..8 {
                        let s = s_0[lane].mul_add(k0, (s_m1[lane] + s_p1[lane]) * k1);
                        out8[lane] = (s_m2[lane] + s_p2[lane]).mul_add(k2, s);
                    }
                    dst[i..i + 8].copy_from_slice(&out8);
                    i += 8;
                }
                for (j, slot) in dst[body..width].iter_mut().enumerate() {
                    let i = body + j;
                    let a1 = ext[i + off_m1] + ext[i + off_p1];
                    let a2 = ext[i + off_m2] + ext[i + off_p2];
                    *slot = (k0 * ext[i + off_0] + k1 * a1) + k2 * a2;
                }
            } else {
                let mut i = 0;
                while i < body {
                    let mut out8 = [0f32; 8];
                    let s_m1 = &ext[i + off_m1..i + off_m1 + 8];
                    let s_0 = &ext[i + off_0..i + off_0 + 8];
                    let s_p1 = &ext[i + off_p1..i + off_p1 + 8];
                    for lane in 0..8 {
                        out8[lane] = s_0[lane].mul_add(k0, (s_m1[lane] + s_p1[lane]) * k1);
                    }
                    dst[i..i + 8].copy_from_slice(&out8);
                    i += 8;
                }
                for (j, slot) in dst[body..width].iter_mut().enumerate() {
                    let i = body + j;
                    let a1 = ext[i + off_m1] + ext[i + off_p1];
                    *slot = k0 * ext[i + off_0] + k1 * a1;
                }
            }
        } else {
            let mut i = 0;
            if let Some(taps) = nz_taps {
                while i < body {
                    let mut acc = [0f32; 8];
                    for &(off, kt) in taps {
                        let s = &ext[i + off..i + off + 8];
                        for lane in 0..8 {
                            acc[lane] = s[lane].mul_add(kt, acc[lane]);
                        }
                    }
                    dst[i..i + 8].copy_from_slice(&acc);
                    i += 8;
                }
            } else {
                while i < body {
                    let mut acc = [0f32; 8];
                    for (t, &kt) in k.iter().enumerate() {
                        let s = &ext[i + t * cn..i + t * cn + 8];
                        for lane in 0..8 {
                            acc[lane] = s[lane].mul_add(kt, acc[lane]);
                        }
                    }
                    dst[i..i + 8].copy_from_slice(&acc);
                    i += 8;
                }
            }
            for (j, slot) in dst[body..width].iter_mut().enumerate() {
                let i = body + j;
                let mut s = k[0] * ext[i];
                for (t, &kt) in k.iter().enumerate().skip(1) {
                    s += kt * ext[i + t * cn];
                }
                *slot = s;
            }
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
fn row_pass_band_avx2(p: &RowPass<'_>, dst_band: &mut [f32], first_row: usize) {
    row_pass_band(p, dst_band, first_row);
}

#[allow(unsafe_code)]
fn dispatch_row_band(use_avx2: bool, p: &RowPass<'_>, dst_band: &mut [f32], first_row: usize) {
    #[cfg(target_arch = "x86_64")]
    if use_avx2 {
        // SAFETY: `use_avx2` was verified with `is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma")`.
        unsafe {
            row_pass_band_avx2(p, dst_band, first_row);
        }
        return;
    }
    let _ = use_avx2;
    row_pass_band(p, dst_band, first_row);
}

pub(super) fn row_pass_slice(src: &[f32], h: usize, w: usize, cn: usize, k: &[f32]) -> Vec<f32> {
    let n = k.len();
    let r = n / 2;
    let width = w * cn;
    let mut out = vec![0f32; h * width];
    if width == 0 || h == 0 {
        return out;
    }
    let left_idx: Vec<usize> = (0..r).map(|i| reflect101(i as isize - r as isize, w) * cn).collect();
    let right_idx: Vec<usize> = (0..r).map(|i| reflect101((w + i) as isize, w) * cn).collect();
    let nz_vec: Vec<(usize, f32)> =
        k.iter().enumerate().filter(|(_, &v)| v != 0.0).map(|(t, &v)| (t * cn, v)).collect();
    let nz_taps = (n > 5
        && nz_vec.len() * 2 < n
        && k.iter().all(|&v| v >= 0.0)
        && src.par_chunks(65536).all(|chunk| chunk.iter().all(|v| v.is_finite())))
    .then_some(nz_vec.as_slice());

    #[cfg(target_arch = "x86_64")]
    let use_avx2 = std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("fma");
    #[cfg(not(target_arch = "x86_64"))]
    let use_avx2 = false;

    let band_rows = if h * w < grainy_core::parallel::MIN_PIXELS {
        h.max(1)
    } else {
        (grainy_core::parallel::TILE_PIXELS / w.max(1)).clamp(1, h.max(1))
    };
    let pass = RowPass { src, w, cn, k, nz_taps, left_idx: &left_idx, right_idx: &right_idx };
    out.par_chunks_mut(band_rows * width).enumerate().for_each(|(band, dst_band)| {
        let first_row = band * band_rows;
        dispatch_row_band(use_avx2, &pass, dst_band, first_row);
    });
    out
}

struct ColPass<'a> {
    src: &'a [f32],
    h: usize,
    width: usize,
    k: &'a [f32],
    nz_col: Option<&'a [(usize, f32)]>,
}

#[inline(always)]
fn column_pass_band(p: &ColPass<'_>, dst_band: &mut [f32], first_row: usize) {
    let ColPass { src, h, width, k, nz_col } = *p;
    let n = k.len();
    let r = n / 2;
    let kr = k[r];
    let body = width / ROW_LANES * ROW_LANES;
    let body64 = width / 64 * 64;
    let mut row_offs = vec![0usize; n];

    for (dy, dst) in dst_band.chunks_exact_mut(width).enumerate() {
        let y = first_row + dy;
        for (t, off) in row_offs.iter_mut().enumerate() {
            *off = reflect101(y as isize + t as isize - r as isize, h) * width;
        }
        let centre = &src[row_offs[r]..row_offs[r] + width];
        let mut i = 0;
        if let Some(taps) = nz_col {
            while i < body64 {
                let mut acc = [0f32; 64];
                let c = &centre[i..i + 64];
                for j in 0..64 {
                    acc[j] = c[j] * kr;
                }
                for &(t, kt) in taps {
                    let top = &src[row_offs[r - t] + i..row_offs[r - t] + i + 64];
                    let bot = &src[row_offs[r + t] + i..row_offs[r + t] + i + 64];
                    for j in 0..64 {
                        acc[j] = (top[j] + bot[j]).mul_add(kt, acc[j]);
                    }
                }
                dst[i..i + 64].copy_from_slice(&acc);
                i += 64;
            }
            while i < body {
                let mut acc = [0f32; 8];
                let c = &centre[i..i + 8];
                for j in 0..8 {
                    acc[j] = c[j] * kr;
                }
                for &(t, kt) in taps {
                    let top = &src[row_offs[r - t] + i..row_offs[r - t] + i + 8];
                    let bot = &src[row_offs[r + t] + i..row_offs[r + t] + i + 8];
                    for j in 0..8 {
                        acc[j] = (top[j] + bot[j]).mul_add(kt, acc[j]);
                    }
                }
                dst[i..i + 8].copy_from_slice(&acc);
                i += 8;
            }
        } else {
            while i < body64 {
                let mut acc = [0f32; 64];
                let c = &centre[i..i + 64];
                for j in 0..64 {
                    acc[j] = c[j] * kr;
                }
                for t in 1..=r {
                    let kt = k[r + t];
                    let top = &src[row_offs[r - t] + i..row_offs[r - t] + i + 64];
                    let bot = &src[row_offs[r + t] + i..row_offs[r + t] + i + 64];
                    for j in 0..64 {
                        acc[j] = (top[j] + bot[j]).mul_add(kt, acc[j]);
                    }
                }
                dst[i..i + 64].copy_from_slice(&acc);
                i += 64;
            }
            while i < body {
                let mut acc = [0f32; 8];
                let c = &centre[i..i + 8];
                for j in 0..8 {
                    acc[j] = c[j] * kr;
                }
                for t in 1..=r {
                    let kt = k[r + t];
                    let top = &src[row_offs[r - t] + i..row_offs[r - t] + i + 8];
                    let bot = &src[row_offs[r + t] + i..row_offs[r + t] + i + 8];
                    for j in 0..8 {
                        acc[j] = (top[j] + bot[j]).mul_add(kt, acc[j]);
                    }
                }
                dst[i..i + 8].copy_from_slice(&acc);
                i += 8;
            }
        }

        for (j, slot) in dst[body..width].iter_mut().enumerate() {
            let idx = body + j;
            let mut s = centre[idx] * kr;
            for t in 1..=r {
                s += (src[row_offs[r + t] + idx] + src[row_offs[r - t] + idx]) * k[r + t];
            }
            *slot = s;
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
fn column_pass_band_avx2(p: &ColPass<'_>, dst_band: &mut [f32], first_row: usize) {
    column_pass_band(p, dst_band, first_row);
}

#[allow(unsafe_code)]
fn dispatch_col_band(use_avx2: bool, p: &ColPass<'_>, dst_band: &mut [f32], first_row: usize) {
    #[cfg(target_arch = "x86_64")]
    if use_avx2 {
        // SAFETY: `use_avx2` was verified with `is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma")`.
        unsafe {
            column_pass_band_avx2(p, dst_band, first_row);
        }
        return;
    }
    let _ = use_avx2;
    column_pass_band(p, dst_band, first_row);
}

pub(super) fn column_pass_slice(src: &[f32], h: usize, w: usize, cn: usize, k: &[f32]) -> Vec<f32> {
    let n = k.len();
    let r = n / 2;
    let width = w * cn;
    let mut out = vec![0f32; h * width];
    if width == 0 || h == 0 {
        return out;
    }
    let nz_vec: Vec<(usize, f32)> = (1..=r).filter(|&t| k[r + t] != 0.0).map(|t| (t, k[r + t])).collect();
    let nz_col = (r >= 4
        && nz_vec.len() * 2 < r
        && src.par_chunks(65536).all(|chunk| chunk.iter().all(|v| v.is_finite() && v.to_bits() != 0x8000_0000)))
    .then_some(nz_vec.as_slice());

    #[cfg(target_arch = "x86_64")]
    let use_avx2 = std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("fma");
    #[cfg(not(target_arch = "x86_64"))]
    let use_avx2 = false;

    let band_rows = if h * w < grainy_core::parallel::MIN_PIXELS {
        h.max(1)
    } else {
        (grainy_core::parallel::TILE_PIXELS / w.max(1)).clamp(1, h.max(1))
    };
    let pass = ColPass { src, h, width, k, nz_col };
    out.par_chunks_mut(band_rows * width).enumerate().for_each(|(band, dst_band)| {
        let first_row = band * band_rows;
        dispatch_col_band(use_avx2, &pass, dst_band, first_row);
    });
    out
}
