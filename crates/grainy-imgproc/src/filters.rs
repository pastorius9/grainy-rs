use ndarray::parallel::prelude::*;
use ndarray::{Array, Array1, Array3, ArrayViewMut3, Axis, Dimension};
use rayon::prelude::ParallelSliceMut;

use crate::array::{anchor, finish, generate, view};
use crate::border::{constant, index, sample};
use crate::{Border, Error, Pixel, Result};

/// Port of cv2.getGaussianKernel with CV_64F; includes OpenCV's small sigma<=0 kernels.
pub fn get_gaussian_kernel_f64(size: usize, sigma: f64) -> Result<Array1<f64>> {
    if size == 0 || size > i32::MAX as usize || !sigma.is_finite() {
        return Err(Error::Argument("kernel size must be positive and sigma finite"));
    }
    let fixed: &[f64] = if sigma <= 0.0 {
        match size {
            1 => &[1.0],
            3 => &[0.25, 0.5, 0.25],
            5 => &[0.0625, 0.25, 0.375, 0.25, 0.0625],
            7 => &[0.03125, 0.109375, 0.21875, 0.28125, 0.21875, 0.109375, 0.03125],
            9 => &[
                4.0 / 256.0,
                13.0 / 256.0,
                30.0 / 256.0,
                51.0 / 256.0,
                60.0 / 256.0,
                51.0 / 256.0,
                30.0 / 256.0,
                13.0 / 256.0,
                4.0 / 256.0,
            ],
            _ => &[],
        }
    } else {
        &[]
    };
    if !fixed.is_empty() {
        return Ok(Array1::from_vec(fixed.to_vec()));
    }
    let sigma = if sigma > 0.0 { sigma } else { size as f64 * 0.15 + 0.35 };
    let center = (size - 1) as f64 * 0.5;
    let mut values = Array1::from_shape_fn(size, |i| {
        let x = i as f64 - center;
        if x == 0.0 || (size.is_multiple_of(2) && (i == size / 2 || i + 1 == size / 2)) {
            1.0
        } else {
            (-0.5 * x * x / (sigma * sigma)).exp()
        }
    });
    let sum: f64 = values.sum();
    values.mapv_inplace(|x| x / sum);
    Ok(values)
}

/// Port of cv2.getGaussianKernel(..., cv2.CV_32F), used by luma/native_gpu.py.
pub fn get_gaussian_kernel(size: usize, sigma: f64) -> Result<Array1<f32>> {
    Ok(get_gaussian_kernel_f64(size, sigma)?.mapv(|x| x as f32))
}

fn filter_border(border: Border) -> Result<()> {
    if border == Border::Wrap {
        return Err(Error::Argument("OpenCV filters do not support BORDER_WRAP"));
    }
    Ok(())
}

/// Port of cv2.sepFilter2D with CV_32F input/output and correlation (kernels are not reversed).
/// `anchor=None` means the kernel center; delta is added after the column pass.
pub fn sep_filter_2d<D: Dimension>(
    src: &Array<f32, D>,
    kernel_x: &[f32],
    kernel_y: &[f32],
    at: Option<(usize, usize)>,
    delta: f64,
    border: Border,
) -> Result<Array<f32, D>> {
    sep_filter_2d_impl(src, kernel_x, kernel_y, at, delta, border, true)
}

/// Port of cv2.sepFilter2D with CV_32F input/output and correlation (kernels are not reversed).
/// `anchor=None` means the kernel center; delta is added after the column pass.
fn sep_filter_2d_impl<D: Dimension>(
    src: &Array<f32, D>,
    kernel_x: &[f32],
    kernel_y: &[f32],
    at: Option<(usize, usize)>,
    delta: f64,
    border: Border,
    exact: bool,
) -> Result<Array<f32, D>> {
    let src3 = view(src)?;
    filter_border(border)?;
    let (ax, ay) = anchor((kernel_x.len(), kernel_y.len()), at)?;
    if !delta.is_finite() || kernel_x.iter().chain(kernel_y).any(|x| !x.is_finite()) {
        return Err(Error::Argument("finite kernels and delta required"));
    }
    let (h, w, c) = src3.dim();
    let symmetric_x = symmetry(kernel_x, ax);
    let symmetric_y = symmetry(kernel_y, ay);
    if exact && symmetric_x == 1 && symmetric_y == 1 && border == Border::Reflect101 && delta == 0.0 {
        let std_src = src3.as_standard_layout();
        let data = crate::exact::separable_slice(
            std_src.as_slice().unwrap_or(&[]),
            h,
            w,
            c,
            kernel_x,
            kernel_y,
        );
        let out = Array3::from_shape_vec((h, w, c), data).map_err(|_| Error::Shape("separable output shape"))?;
        return finish(out, src.ndim());
    }
    let horizontal = generate(h, w, c, |y, x, c| {
        dot(kernel_x, ax, symmetric_x, |i| sample(src3, y as i64, x as i64 + i as i64 - ax as i64, c, border))
    });
    let sum_x: f32 = kernel_x.iter().sum();
    let out = generate(h, w, c, |y, x, c| {
        dot(kernel_y, ay, symmetric_y, |i| {
            index(y as i64 + i as i64 - ay as i64, h, border)
                .map_or(constant(border, c) * sum_x, |j| horizontal[[j, x, c]])
        }) + delta as f32
    });
    finish(out, src.ndim())
}

fn symmetry(k: &[f32], anchor: usize) -> i8 {
    let centered = k.len() % 2 == 1 && anchor == k.len() / 2;
    if centered && k.iter().eq(k.iter().rev()) {
        1
    } else if centered && k.iter().zip(k.iter().rev()).all(|(&a, &b)| a == -b) {
        -1
    } else {
        0
    }
}

fn dot<F: Fn(usize) -> f32>(k: &[f32], anchor: usize, symmetry: i8, get: F) -> f32 {
    // OpenCV's symmetric filter path accumulates pairs from the center outward.
    if symmetry == 1 {
        let mut value = get(anchor) * k[anchor];
        for i in 1..=anchor {
            value += (get(anchor - i) + get(anchor + i)) * k[anchor + i];
        }
        value
    } else if symmetry == -1 {
        let mut value = 0.0;
        for i in 1..=anchor {
            value += (get(anchor + i) - get(anchor - i)) * k[anchor + i];
        }
        value
    } else {
        let mut value = 0.0;
        for (i, &weight) in k.iter().enumerate() {
            value += get(i) * weight;
        }
        value
    }
}

/// Port of cv2.GaussianBlur for float32 planes/images. Zero kernel dimensions use
/// cvRound(sigma*8+1)|1; sigma_y<=0 inherits sigma_x; nonpositive sigma uses size.
pub fn gaussian_blur<D: Dimension>(
    src: &Array<f32, D>,
    size: (usize, usize),
    sigma_x: f64,
    sigma_y: f64,
    border: Border,
) -> Result<Array<f32, D>> {
    gaussian_blur_impl(src, size, sigma_x, sigma_y, border, true)
}

/// Port of cv2.GaussianBlur for float32 planes/images. Zero kernel dimensions use
/// cvRound(sigma*8+1)|1; sigma_y<=0 inherits sigma_x; nonpositive sigma uses size.
fn gaussian_blur_impl<D: Dimension>(
    src: &Array<f32, D>,
    size: (usize, usize),
    sigma_x: f64,
    sigma_y: f64,
    border: Border,
    exact: bool,
) -> Result<Array<f32, D>> {
    let a = view(src)?;
    if !sigma_x.is_finite() || !sigma_y.is_finite() {
        return Err(Error::Argument("finite Gaussian sigma required"));
    }
    filter_border(border)?;
    let sy = if sigma_y <= 0.0 { sigma_x } else { sigma_y };
    let resolve = |n: usize, s: f64| -> Result<usize> {
        let n = if n == 0 {
            if s <= 0.0 || s * 8.0 + 1.0 >= i32::MAX as f64 {
                return Err(Error::Argument("positive bounded sigma required for automatic kernel"));
            }
            ((s * 8.0 + 1.0).round_ties_even() as usize) | 1
        } else {
            n
        };
        if n % 2 == 0 {
            return Err(Error::Argument("GaussianBlur kernel dimensions must be odd"));
        }
        Ok(n)
    };
    let mut kw = resolve(size.0, sigma_x)?;
    let mut kh = resolve(size.1, sy)?;
    if !matches!(border, Border::Constant(_) | Border::ConstantChannels(_)) {
        if a.shape()[1] == 1 {
            kw = 1;
        }
        if a.shape()[0] == 1 {
            kh = 1;
        }
    }
    if kw == 1 && kh == 1 {
        return Ok(src.clone());
    }
    let kx = get_gaussian_kernel(kw, sigma_x)?;
    let ky = get_gaussian_kernel(kh, sy)?;
    sep_filter_2d_impl(src, &kx.to_vec(), &ky.to_vec(), None, 0.0, border, exact)
}

struct BoxRowSpec<'a> {
    w: usize,
    c: usize,
    kw: usize,
    ax: usize,
    border: Border,
    cvals: &'a [f64],
}

#[inline(always)]
fn box_row_general(src_row: &[f32], dst_row: &mut [f64], spec: &BoxRowSpec<'_>) {
    let BoxRowSpec { w, c, kw, ax, border, cvals } = *spec;
    let fetch = |xi: i64, ch: usize| -> f64 {
        match index(xi, w, border) {
            Some(u) => src_row[u * c + ch] as f64,
            None => cvals[ch],
        }
    };
    if kw == 1 {
        for (d, &s) in dst_row.iter_mut().zip(src_row) {
            *d = s as f64;
        }
        return;
    }
    if kw == 3 || kw == 5 {
        let interior_start = ax.min(w);
        let interior_end = w.saturating_sub(kw - ax).max(interior_start).min(w);
        for x in 0..interior_start {
            for ch in 0..c {
                let mut sum = 0.0_f64;
                for k in 0..kw {
                    sum += fetch(x as i64 + k as i64 - ax as i64, ch);
                }
                dst_row[x * c + ch] = sum;
            }
        }
        if kw == 3 {
            if c == 1 {
                for (x, d) in dst_row.iter_mut().enumerate().take(interior_end).skip(interior_start) {
                    let b = x - ax;
                    *d = ((0.0_f64 + src_row[b] as f64) + src_row[b + 1] as f64) + src_row[b + 2] as f64;
                }
            } else if c == 3 {
                for x in interior_start..interior_end {
                    let b = (x - ax) * 3;
                    let o = x * 3;
                    dst_row[o] = ((0.0_f64 + src_row[b] as f64) + src_row[b + 3] as f64) + src_row[b + 6] as f64;
                    dst_row[o + 1] = ((0.0_f64 + src_row[b + 1] as f64) + src_row[b + 4] as f64) + src_row[b + 7] as f64;
                    dst_row[o + 2] = ((0.0_f64 + src_row[b + 2] as f64) + src_row[b + 5] as f64) + src_row[b + 8] as f64;
                }
            } else {
                for x in interior_start..interior_end {
                    let b = (x - ax) * c;
                    let o = x * c;
                    for ch in 0..c {
                        dst_row[o + ch] = ((0.0_f64 + src_row[b + ch] as f64) + src_row[b + c + ch] as f64)
                            + src_row[b + 2 * c + ch] as f64;
                    }
                }
            }
        } else if c == 1 {
            for (x, d) in dst_row.iter_mut().enumerate().take(interior_end).skip(interior_start) {
                let b = x - ax;
                *d = ((((0.0_f64 + src_row[b] as f64) + src_row[b + 1] as f64) + src_row[b + 2] as f64)
                    + src_row[b + 3] as f64)
                    + src_row[b + 4] as f64;
            }
        } else if c == 3 {
            for x in interior_start..interior_end {
                let b = (x - ax) * 3;
                let o = x * 3;
                for ch in 0..3 {
                    dst_row[o + ch] = ((((0.0_f64 + src_row[b + ch] as f64) + src_row[b + 3 + ch] as f64)
                        + src_row[b + 6 + ch] as f64)
                        + src_row[b + 9 + ch] as f64)
                        + src_row[b + 12 + ch] as f64;
                }
            }
        } else {
            for x in interior_start..interior_end {
                let b = (x - ax) * c;
                let o = x * c;
                for ch in 0..c {
                    let mut sum = 0.0_f64;
                    for k in 0..5 {
                        sum += src_row[b + k * c + ch] as f64;
                    }
                    dst_row[o + ch] = sum;
                }
            }
        }
        for x in interior_end..w {
            for ch in 0..c {
                let mut sum = 0.0_f64;
                for k in 0..kw {
                    sum += fetch(x as i64 + k as i64 - ax as i64, ch);
                }
                dst_row[x * c + ch] = sum;
            }
        }
        return;
    }

    let last = w - 1;
    let left_end = ax.min(last);
    let right_start = w.saturating_sub(kw - ax).max(left_end).min(last);
    if c == 1 {
        let mut s = 0.0_f64;
        for k in 0..kw {
            s += fetch(k as i64 - ax as i64, 0);
        }
        for (x, d) in dst_row.iter_mut().enumerate().take(left_end) {
            *d = s;
            s += fetch(x as i64 + kw as i64 - ax as i64, 0) - fetch(x as i64 - ax as i64, 0);
        }
        if left_end < right_start {
            let add_s = &src_row[left_end + kw - ax..right_start + kw - ax];
            let rem_s = &src_row[left_end - ax..right_start - ax];
            let out_s = &mut dst_row[left_end..right_start];
            for ((d, &a), &r) in out_s.iter_mut().zip(add_s).zip(rem_s) {
                *d = s;
                s += a as f64 - r as f64;
            }
        }
        for (x, d) in dst_row.iter_mut().enumerate().take(last).skip(right_start) {
            *d = s;
            s += fetch(x as i64 + kw as i64 - ax as i64, 0) - fetch(x as i64 - ax as i64, 0);
        }
        dst_row[last] = s;
    } else if c == 3 {
        let (mut s0, mut s1, mut s2) = (0.0_f64, 0.0_f64, 0.0_f64);
        for k in 0..kw {
            let xi = k as i64 - ax as i64;
            s0 += fetch(xi, 0);
            s1 += fetch(xi, 1);
            s2 += fetch(xi, 2);
        }
        for x in 0..left_end {
            let o = x * 3;
            dst_row[o] = s0;
            dst_row[o + 1] = s1;
            dst_row[o + 2] = s2;
            let add_i = x as i64 + kw as i64 - ax as i64;
            let rem_i = x as i64 - ax as i64;
            s0 += fetch(add_i, 0) - fetch(rem_i, 0);
            s1 += fetch(add_i, 1) - fetch(rem_i, 1);
            s2 += fetch(add_i, 2) - fetch(rem_i, 2);
        }
        if left_end < right_start {
            let add_s = &src_row[(left_end + kw - ax) * 3..(right_start + kw - ax) * 3];
            let rem_s = &src_row[(left_end - ax) * 3..(right_start - ax) * 3];
            let out_s = &mut dst_row[left_end * 3..right_start * 3];
            for ((d, a), r) in out_s
                .as_chunks_mut::<3>()
                .0
                .iter_mut()
                .zip(add_s.as_chunks::<3>().0)
                .zip(rem_s.as_chunks::<3>().0)
            {
                d[0] = s0;
                d[1] = s1;
                d[2] = s2;
                s0 += a[0] as f64 - r[0] as f64;
                s1 += a[1] as f64 - r[1] as f64;
                s2 += a[2] as f64 - r[2] as f64;
            }
        }
        for x in right_start..last {
            let o = x * 3;
            dst_row[o] = s0;
            dst_row[o + 1] = s1;
            dst_row[o + 2] = s2;
            let add_i = x as i64 + kw as i64 - ax as i64;
            let rem_i = x as i64 - ax as i64;
            s0 += fetch(add_i, 0) - fetch(rem_i, 0);
            s1 += fetch(add_i, 1) - fetch(rem_i, 1);
            s2 += fetch(add_i, 2) - fetch(rem_i, 2);
        }
        let o = last * 3;
        dst_row[o] = s0;
        dst_row[o + 1] = s1;
        dst_row[o + 2] = s2;
    } else {
        let mut sums = vec![0.0_f64; c];
        for k in 0..kw {
            let xi = k as i64 - ax as i64;
            for (ch, slot) in sums.iter_mut().enumerate() {
                *slot += fetch(xi, ch);
            }
        }
        for x in 0..last {
            let o = x * c;
            dst_row[o..o + c].copy_from_slice(&sums);
            let add_i = x as i64 + kw as i64 - ax as i64;
            let rem_i = x as i64 - ax as i64;
            for (ch, slot) in sums.iter_mut().enumerate() {
                *slot += fetch(add_i, ch) - fetch(rem_i, ch);
            }
        }
        dst_row[last * c..last * c + c].copy_from_slice(&sums);
    }
}

#[inline(always)]
fn box_vert_step(out_slice: &mut [f32], sums_slice: &mut [f64], add_slice: &[f64], rem_slice: &[f64], scale: f64) {
    for (((o, s), &a), &r) in out_slice.iter_mut().zip(sums_slice.iter_mut()).zip(add_slice).zip(rem_slice) {
        let total = *s + a;
        *o = (total * scale) as f32;
        *s = total - r;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
fn box_vert_step_avx2(out_slice: &mut [f32], sums_slice: &mut [f64], add_slice: &[f64], rem_slice: &[f64], scale: f64) {
    box_vert_step(out_slice, sums_slice, add_slice, rem_slice, scale);
}

#[allow(unsafe_code)]
#[inline(always)]
fn dispatch_box_vert_step(
    use_avx2: bool,
    out_slice: &mut [f32],
    sums_slice: &mut [f64],
    add_slice: &[f64],
    rem_slice: &[f64],
    scale: f64,
) {
    #[cfg(target_arch = "x86_64")]
    if use_avx2 {
        // SAFETY: `use_avx2` was verified with `is_x86_feature_detected!("avx2")`.
        unsafe {
            box_vert_step_avx2(out_slice, sums_slice, add_slice, rem_slice, scale);
        }
        return;
    }
    let _ = use_avx2;
    box_vert_step(out_slice, sums_slice, add_slice, rem_slice, scale);
}

/// Reusable scratch buffers for [`box_filter_into`], eliminating repeated large OS allocations
/// and page faults across consecutive box filters of the same frame shape.
#[derive(Default)]
pub struct BoxFilterScratch {
    ring: Vec<f64>,
    sums: Vec<f64>,
    const_row: Vec<f64>,
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
fn box_row_general_avx2(src_row: &[f32], dst_row: &mut [f64], spec: &BoxRowSpec<'_>) {
    box_row_general(src_row, dst_row, spec);
}

#[allow(unsafe_code)]
#[inline(always)]
fn dispatch_box_row(use_avx2: bool, src_row: &[f32], dst_row: &mut [f64], spec: &BoxRowSpec<'_>) {
    #[cfg(target_arch = "x86_64")]
    if use_avx2 {
        // SAFETY: `use_avx2` was verified with `is_x86_feature_detected!("avx2")`.
        unsafe {
            box_row_general_avx2(src_row, dst_row, spec);
        }
        return;
    }
    let _ = use_avx2;
    box_row_general(src_row, dst_row, spec);
}

/// Port of cv2.boxFilter(..., ddepth=-1) on float32, including unnormalized sums
/// and the noncentral (0,0) anchor used by luma/dust_texture.py.
pub fn box_filter<D: Dimension>(
    src: &Array<f32, D>,
    size: (usize, usize),
    at: Option<(usize, usize)>,
    normalize: bool,
    border: Border,
) -> Result<Array<f32, D>> {
    let a = view(src)?;
    let (h, w, c) = a.dim();
    let mut out_vec = vec![0.0_f32; h * w * c];
    let mut scratch = BoxFilterScratch::default();
    box_filter_slice(src, &mut out_vec, size, at, normalize, border, &mut scratch)?;
    let out = Array3::from_shape_vec((h, w, c), out_vec).map_err(|_| Error::Shape("box_filter output shape"))?;
    finish(out, src.ndim())
}

/// Same as [`box_filter`], writing directly into an existing contiguous destination buffer
/// (`h * w * c` elements) and reusing `scratch` across repeated calls.
pub fn box_filter_into<D: Dimension>(
    src: &Array<f32, D>,
    dst: &mut [f32],
    size: (usize, usize),
    at: Option<(usize, usize)>,
    normalize: bool,
    border: Border,
    scratch: &mut BoxFilterScratch,
) -> Result<()> {
    box_filter_slice(src, dst, size, at, normalize, border, scratch)
}

fn box_filter_slice<D: Dimension>(
    src: &Array<f32, D>,
    out_vec: &mut [f32],
    size: (usize, usize),
    at: Option<(usize, usize)>,
    normalize: bool,
    border: Border,
    scratch: &mut BoxFilterScratch,
) -> Result<()> {
    let _timing = grainy_core::timing::Span::new("imgproc.box_filter");
    let a = view(src)?;
    filter_border(border)?;
    let (ax, ay) = anchor(size, at)?;
    let (h, w, c) = a.dim();
    let row_len = w * c;
    if out_vec.len() != h * row_len {
        return Err(Error::Shape("box_filter destination length mismatch"));
    }
    let src_std = a.as_standard_layout();
    let src_slice = src_std.as_slice().ok_or(Error::Shape("noncontiguous box_filter input"))?;
    let cvals: Vec<f64> = (0..c).map(|ch| constant(border, ch) as f64).collect();
    let scale = if normalize { 1.0 / (size.0 as f64 * size.1 as f64) } else { 1.0 };
    let needs_const_row = matches!(border, Border::Constant(_) | Border::ConstantChannels(_));
    if needs_const_row {
        scratch.const_row.clear();
        scratch.const_row.reserve(row_len);
        for _ in 0..w {
            for &cv in &cvals {
                scratch.const_row.push(cv * size.0 as f64);
            }
        }
    }

    #[cfg(target_arch = "x86_64")]
    let use_avx2 = std::arch::is_x86_feature_detected!("avx2");
    #[cfg(not(target_arch = "x86_64"))]
    let use_avx2 = false;

    let chunk_rows = (64 * 1024 * 1024 / (row_len * 8).max(1)).clamp(128, 512);
    let use_ring = h > chunk_rows + size.1;
    let ring_rows = if use_ring { size.1 + chunk_rows } else { h };
    let ring_len = ring_rows * row_len;
    if scratch.ring.len() < ring_len {
        scratch.ring.resize(ring_len, 0.0);
    }
    let ring = &mut scratch.ring[..ring_len];
    let mut computed_up_to = 0usize;

    let row_spec = BoxRowSpec { w, c, kw: size.0, ax, border, cvals: &cvals };
    let compute_rows = |ring: &mut [f64], start: usize, end: usize| {
        if start >= end {
            return;
        }
        let parallel = (end - start) * w >= 32 * 1024;
        let fill = |slice: &mut [f64], first_y: usize| {
            if parallel {
                slice.par_chunks_mut(row_len).enumerate().for_each(|(dy, dst_row)| {
                    let y = first_y + dy;
                    let src_row = &src_slice[y * row_len..(y + 1) * row_len];
                    dispatch_box_row(use_avx2, src_row, dst_row, &row_spec);
                });
            } else {
                for (dy, dst_row) in slice.chunks_exact_mut(row_len).enumerate() {
                    let y = first_y + dy;
                    let src_row = &src_slice[y * row_len..(y + 1) * row_len];
                    dispatch_box_row(use_avx2, src_row, dst_row, &row_spec);
                }
            }
        };
        if !use_ring {
            fill(&mut ring[start * row_len..end * row_len], start);
        } else {
            let slot0 = start % ring_rows;
            let count = end - start;
            let n1 = count.min(ring_rows - slot0);
            fill(&mut ring[slot0 * row_len..(slot0 + n1) * row_len], start);
            if n1 < count {
                let n2 = count - n1;
                fill(&mut ring[0..n2 * row_len], start + n1);
            }
        }
    };

    let init_indices: Vec<Option<usize>> = (0..size.1 - 1).map(|k| index(k as i64 - ay as i64, h, border)).collect();
    if let Some(max_init) = init_indices.iter().flatten().copied().max() {
        let target = max_init + 1;
        if target > computed_up_to {
            compute_rows(ring, computed_up_to, target);
            computed_up_to = target;
        }
    }
    scratch.sums.resize(row_len, 0.0);
    scratch.sums[..row_len].fill(0.0);
    let sums = &mut scratch.sums[..row_len];
    let const_row = &scratch.const_row;
    for &idx in &init_indices {
        let row = match idx {
            Some(r) => {
                let slot = if use_ring { r % ring_rows } else { r };
                &ring[slot * row_len..(slot + 1) * row_len]
            }
            None => const_row,
        };
        for (s, &v) in sums.iter_mut().zip(row) {
            *s += v;
        }
    }

    let num_strips = if h * w >= grainy_core::parallel::MIN_PIXELS && w >= 512 {
        (w / 256).clamp(1, 16)
    } else {
        1
    };
    let strip_w = w.div_ceil(num_strips);
    let strip_len = strip_w * c;
    let step = if use_ring { chunk_rows } else { h.max(1) };

    let mut y0 = 0;
    while y0 < h {
        let y1 = (y0 + step).min(h);
        let pairs: Vec<(Option<usize>, Option<usize>)> = (y0..y1)
            .map(|y| (index(y as i64 + size.1 as i64 - 1 - ay as i64, h, border), index(y as i64 - ay as i64, h, border)))
            .collect();
        if let Some(max_needed) = pairs.iter().flat_map(|&(a_y, r_y)| [a_y, r_y]).flatten().max() {
            let target = max_needed + 1;
            if target > computed_up_to {
                compute_rows(ring, computed_up_to, target);
                computed_up_to = target;
            }
        }
        let rows_in_chunk = y1 - y0;
        let out_chunk = &mut out_vec[y0 * row_len..y1 * row_len];
        if num_strips == 1 || rows_in_chunk < 4 {
            for (dy, &(add_y, rem_y)) in pairs.iter().enumerate() {
                let add_row = match add_y {
                    Some(r) => {
                        let slot = if use_ring { r % ring_rows } else { r };
                        &ring[slot * row_len..(slot + 1) * row_len]
                    }
                    None => const_row,
                };
                let rem_row = match rem_y {
                    Some(r) => {
                        let slot = if use_ring { r % ring_rows } else { r };
                        &ring[slot * row_len..(slot + 1) * row_len]
                    }
                    None => const_row,
                };
                let out_row = &mut out_chunk[dy * row_len..(dy + 1) * row_len];
                dispatch_box_vert_step(use_avx2, out_row, sums, add_row, rem_row, scale);
            }
        } else {
            let mut out_view = ArrayViewMut3::from_shape((rows_in_chunk, w, c), out_chunk)
                .map_err(|_| Error::Shape("box_filter output chunk shape"))?;
            sums.par_chunks_mut(strip_len)
                .zip(out_view.axis_chunks_iter_mut(Axis(1), strip_w).into_par_iter())
                .enumerate()
                .for_each(|(s_idx, (s_chunk, mut out_strip))| {
                    let col_off = s_idx * strip_len;
                    let len = s_chunk.len();
                    for (dy, &(add_y, rem_y)) in pairs.iter().enumerate() {
                        let add_row = match add_y {
                            Some(r) => {
                                let slot = if use_ring { r % ring_rows } else { r };
                                &ring[slot * row_len + col_off..slot * row_len + col_off + len]
                            }
                            None => &const_row[col_off..col_off + len],
                        };
                        let rem_row = match rem_y {
                            Some(r) => {
                                let slot = if use_ring { r % ring_rows } else { r };
                                &ring[slot * row_len + col_off..slot * row_len + col_off + len]
                            }
                            None => &const_row[col_off..col_off + len],
                        };
                        let mut row_view = out_strip.index_axis_mut(Axis(0), dy);
                        if let Some(dst) = row_view.as_slice_mut() {
                            dispatch_box_vert_step(use_avx2, dst, s_chunk, add_row, rem_row, scale);
                        }
                    }
                });
        }
        y0 = y1;
    }

    Ok(())
}

/// Port of cv2.blur: normalized CV_32F box filtering.
pub fn blur<D: Dimension>(
    src: &Array<f32, D>,
    size: (usize, usize),
    at: Option<(usize, usize)>,
    border: Border,
) -> Result<Array<f32, D>> {
    box_filter(src, size, at, true, border)
}

/// Exact order-preserving bijection between IEEE-754 `f32` (`f32::total_cmp`) and signed `i32`.
#[inline(always)]
fn f32_to_sortable(v: f32) -> i32 {
    let b = v.to_bits() as i32;
    b ^ (((b >> 31) as u32) >> 1) as i32
}

#[inline(always)]
fn sortable_to_f32(s: i32) -> f32 {
    let b = s ^ (((s >> 31) as u32) >> 1) as i32;
    f32::from_bits(b as u32)
}

#[inline(always)]
fn sort2_i32(a: i32, b: i32) -> (i32, i32) {
    (a.min(b), a.max(b))
}

#[inline(always)]
fn sort4_i32(mut a: i32, mut b: i32, mut c: i32, mut d: i32) -> [i32; 4] {
    (a, b) = sort2_i32(a, b);
    (c, d) = sort2_i32(c, d);
    (a, c) = sort2_i32(a, c);
    (b, d) = sort2_i32(b, d);
    (b, c) = sort2_i32(b, c);
    [a, b, c, d]
}

#[inline(always)]
fn sort5_i32(mut a: i32, mut b: i32, mut c: i32, mut d: i32, mut e: i32) -> [i32; 5] {
    (a, b) = sort2_i32(a, b);
    (d, e) = sort2_i32(d, e);
    (c, e) = sort2_i32(c, e);
    (c, d) = sort2_i32(c, d);
    (a, d) = sort2_i32(a, d);
    (a, c) = sort2_i32(a, c);
    (b, e) = sort2_i32(b, e);
    (b, d) = sort2_i32(b, d);
    (b, c) = sort2_i32(b, c);
    [a, b, c, d, e]
}

#[inline(always)]
fn median5_from_sorted_cols(
    c0: [i32; 5],
    c1: [i32; 5],
    c2: [i32; 5],
    c3: [i32; 5],
    c4: [i32; 5],
) -> i32 {
    let r0 = sort5_i32(c0[0], c1[0], c2[0], c3[0], c4[0]);
    let r1 = sort5_i32(c0[1], c1[1], c2[1], c3[1], c4[1]);
    let r2 = sort5_i32(c0[2], c1[2], c2[2], c3[2], c4[2]);
    let r3 = sort5_i32(c0[3], c1[3], c2[3], c3[3], c4[3]);
    let r4 = sort5_i32(c0[4], c1[4], c2[4], c3[4], c4[4]);
    let m = sort5_i32(r4[0], r3[1], r2[2], r1[3], r0[4]);
    let u = sort4_i32(r3[0], r2[1], r1[2], r0[3]);
    let l = sort4_i32(r4[1], r3[2], r2[3], r1[4]);
    let (a0, b0) = sort2_i32(u[0], l[3]);
    let (a1, b1) = sort2_i32(u[1], l[2]);
    let (a2, b2) = sort2_i32(u[2], l[1]);
    let (a3, b3) = sort2_i32(u[3], l[0]);
    let a = sort4_i32(a0, a1, a2, a3);
    let b = sort4_i32(b0, b1, b2, b3);
    a[1]
        .max(a[2].min(m[4]))
        .max(a[3].min(m[3]))
        .max(b[0].min(m[2]))
        .max(b[1].min(m[1]))
        .max(b[2].min(m[0]))
}

#[inline(always)]
fn median5_band_inner<T: Pixel>(src: &[T], dst_band: &mut [T], first_row: usize, h: usize, w: usize, c: usize) {
    let row_len = w * c;
    let pad_w = w + 4;
    let mut k0 = vec![0i32; pad_w];
    let mut k1 = vec![0i32; pad_w];
    let mut k2 = vec![0i32; pad_w];
    let mut k3 = vec![0i32; pad_w];
    let mut k4 = vec![0i32; pad_w];

    for (dy, dst_row) in dst_band.chunks_exact_mut(row_len).enumerate() {
        let y = first_row + dy;
        let y0 = y.saturating_sub(2);
        let y1 = y.saturating_sub(1);
        let y2 = y;
        let y3 = (y + 1).min(h - 1);
        let y4 = (y + 2).min(h - 1);
        let s0 = &src[y0 * row_len..(y0 + 1) * row_len];
        let s1 = &src[y1 * row_len..(y1 + 1) * row_len];
        let s2 = &src[y2 * row_len..(y2 + 1) * row_len];
        let s3 = &src[y3 * row_len..(y3 + 1) * row_len];
        let s4 = &src[y4 * row_len..(y4 + 1) * row_len];

        for ch in 0..c {
            if c == 1 {
                for x in 0..w {
                    let s = sort5_i32(
                        f32_to_sortable(s0[x].float()),
                        f32_to_sortable(s1[x].float()),
                        f32_to_sortable(s2[x].float()),
                        f32_to_sortable(s3[x].float()),
                        f32_to_sortable(s4[x].float()),
                    );
                    k0[x + 2] = s[0];
                    k1[x + 2] = s[1];
                    k2[x + 2] = s[2];
                    k3[x + 2] = s[3];
                    k4[x + 2] = s[4];
                }
            } else {
                for x in 0..w {
                    let idx = x * c + ch;
                    let s = sort5_i32(
                        f32_to_sortable(s0[idx].float()),
                        f32_to_sortable(s1[idx].float()),
                        f32_to_sortable(s2[idx].float()),
                        f32_to_sortable(s3[idx].float()),
                        f32_to_sortable(s4[idx].float()),
                    );
                    k0[x + 2] = s[0];
                    k1[x + 2] = s[1];
                    k2[x + 2] = s[2];
                    k3[x + 2] = s[3];
                    k4[x + 2] = s[4];
                }
            }
            for arr in [&mut k0, &mut k1, &mut k2, &mut k3, &mut k4] {
                let left = arr[2];
                let right = arr[w + 1];
                arr[0] = left;
                arr[1] = left;
                arr[w + 2] = right;
                arr[w + 3] = right;
            }
            if c == 1 {
                let mut x = 0;
                let body = w / 8 * 8;
                while x < body {
                    let mut out8 = [0i32; 8];
                    for (lane, slot) in out8.iter_mut().enumerate() {
                        let i = x + lane;
                        let col0 = [k0[i], k1[i], k2[i], k3[i], k4[i]];
                        let col1 = [k0[i + 1], k1[i + 1], k2[i + 1], k3[i + 1], k4[i + 1]];
                        let col2 = [k0[i + 2], k1[i + 2], k2[i + 2], k3[i + 2], k4[i + 2]];
                        let col3 = [k0[i + 3], k1[i + 3], k2[i + 3], k3[i + 3], k4[i + 3]];
                        let col4 = [k0[i + 4], k1[i + 4], k2[i + 4], k3[i + 4], k4[i + 4]];
                        *slot = median5_from_sorted_cols(col0, col1, col2, col3, col4);
                    }
                    for lane in 0..8 {
                        dst_row[x + lane] = T::from_float(sortable_to_f32(out8[lane]));
                    }
                    x += 8;
                }
                for x in body..w {
                    let col0 = [k0[x], k1[x], k2[x], k3[x], k4[x]];
                    let col1 = [k0[x + 1], k1[x + 1], k2[x + 1], k3[x + 1], k4[x + 1]];
                    let col2 = [k0[x + 2], k1[x + 2], k2[x + 2], k3[x + 2], k4[x + 2]];
                    let col3 = [k0[x + 3], k1[x + 3], k2[x + 3], k3[x + 3], k4[x + 3]];
                    let col4 = [k0[x + 4], k1[x + 4], k2[x + 4], k3[x + 4], k4[x + 4]];
                    dst_row[x] = T::from_float(sortable_to_f32(median5_from_sorted_cols(col0, col1, col2, col3, col4)));
                }
            } else {
                for x in 0..w {
                    let col0 = [k0[x], k1[x], k2[x], k3[x], k4[x]];
                    let col1 = [k0[x + 1], k1[x + 1], k2[x + 1], k3[x + 1], k4[x + 1]];
                    let col2 = [k0[x + 2], k1[x + 2], k2[x + 2], k3[x + 2], k4[x + 2]];
                    let col3 = [k0[x + 3], k1[x + 3], k2[x + 3], k3[x + 3], k4[x + 3]];
                    let col4 = [k0[x + 4], k1[x + 4], k2[x + 4], k3[x + 4], k4[x + 4]];
                    dst_row[x * c + ch] =
                        T::from_float(sortable_to_f32(median5_from_sorted_cols(col0, col1, col2, col3, col4)));
                }
            }
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
fn median5_band_avx2<T: Pixel>(src: &[T], dst_band: &mut [T], first_row: usize, h: usize, w: usize, c: usize) {
    median5_band_inner(src, dst_band, first_row, h, w, c);
}

#[allow(unsafe_code)]
fn dispatch_median5_band<T: Pixel>(
    use_avx2: bool,
    src: &[T],
    dst_band: &mut [T],
    first_row: usize,
    h: usize,
    w: usize,
    c: usize,
) {
    #[cfg(target_arch = "x86_64")]
    if use_avx2 {
        // SAFETY: `use_avx2` was verified with `is_x86_feature_detected!("avx2")`.
        unsafe {
            median5_band_avx2(src, dst_band, first_row, h, w, c);
        }
        return;
    }
    let _ = use_avx2;
    median5_band_inner(src, dst_band, first_row, h, w, c);
}

/// Port of cv2.medianBlur with BORDER_REPLICATE. CV_32F supports sizes 1,3,5;
/// CV_8U supports positive odd sizes.
pub fn median_blur<T: Pixel, D: Dimension>(src: &Array<T, D>, size: usize) -> Result<Array<T, D>> {
    let a = view(src)?;
    if size == 0 || size.is_multiple_of(2) || size > 255 || (!T::IS_U8 && size > 5) {
        return Err(Error::Argument("median size must be odd; float32 supports at most 5, uint8 at most 255"));
    }
    if size == 1 {
        return Ok(src.clone());
    }
    let (h, w, c) = a.dim();
    if size == 5 {
        let src_std = a.as_standard_layout();
        let src_slice = src_std.as_slice().ok_or(Error::Shape("noncontiguous median_blur input"))?;
        let row_len = w * c;
        let mut out_vec = vec![T::default(); h * row_len];
        #[cfg(target_arch = "x86_64")]
        let use_avx2 = std::arch::is_x86_feature_detected!("avx2");
        #[cfg(not(target_arch = "x86_64"))]
        let use_avx2 = false;
        let band_rows = if h * w < grainy_core::parallel::MIN_PIXELS {
            h.max(1)
        } else {
            (grainy_core::parallel::TILE_PIXELS / w.max(1)).clamp(1, h.max(1))
        };
        out_vec.par_chunks_mut(band_rows * row_len).enumerate().for_each(|(band, dst_band)| {
            let first_row = band * band_rows;
            dispatch_median5_band(use_avx2, src_slice, dst_band, first_row, h, w, c);
        });
        let out = Array3::from_shape_vec((h, w, c), out_vec).map_err(|_| Error::Shape("median_blur output shape"))?;
        return finish(out, src.ndim());
    }
    let radius = (size / 2) as i64;
    let out = generate(h, w, c, |y, x, ch| {
        let mut small = [0.0f32; 25];
        let mut large = if size > 5 { vec![0.0; size * size] } else { Vec::new() };
        let values = if size <= 5 { &mut small[..size * size] } else { &mut large[..] };
        let mut index = 0;
        for dy in -radius..=radius {
            for dx in -radius..=radius {
                values[index] = sample(a, y as i64 + dy, x as i64 + dx, ch, Border::Replicate);
                index += 1;
            }
        }
        let middle = values.len() / 2;
        values.select_nth_unstable_by(middle, f32::total_cmp);
        T::from_float(values[middle])
    });
    finish(out, src.ndim())
}

fn derivative(size: usize, order: usize) -> Vec<f32> {
    let mut k = vec![1.0];
    for i in 0..size - 1 {
        let mut next = vec![0.0; k.len() + 1];
        for (j, &v) in k.iter().enumerate() {
            next[j] += if i < order { -v } else { v };
            next[j + 1] += v;
        }
        k = next;
    }
    k
}

/// Port of cv2.Sobel with CV_32F output, odd sizes 1..31, scale and delta.
pub fn sobel<D: Dimension>(
    src: &Array<f32, D>,
    dx: usize,
    dy: usize,
    size: usize,
    scale: f64,
    delta: f64,
    border: Border,
) -> Result<Array<f32, D>> {
    if size == 0
        || size.is_multiple_of(2)
        || size > 31
        || (dx == 0 && dy == 0)
        || dx >= size.max(3)
        || dy >= size.max(3)
        || !scale.is_finite()
    {
        return Err(Error::Argument("invalid Sobel derivative order, size, or scale"));
    }
    if size == 3 && dx + dy == 1 && border == Border::Reflect101 && delta == 0.0 {
        let a = view(src)?;
        let mut out = a.to_owned();
        if scale == 1.0 {
            for c in 0..a.dim().2 {
                let p = a.index_axis(ndarray::Axis(2), c).to_owned();
                let p = if dx == 1 { crate::exact::deriv::sobel_x(&p) } else { crate::exact::deriv::sobel_y(&p) };
                out.index_axis_mut(ndarray::Axis(2), c).assign(&p);
            }
        } else {
            out = crate::exact::scaled_deriv::sobel(&crate::exact::Mat::from_image(&out), dx == 1, scale).into_image();
        }
        return finish(out, src.ndim());
    }
    let mut kx = derivative(if size == 1 && dx > 0 { 3 } else { size }, dx);
    let mut ky = derivative(if size == 1 && dy > 0 { 3 } else { size }, dy);
    let scaled = if dx == 0 { &mut kx } else { &mut ky };
    for v in scaled {
        *v = (*v as f64 * scale) as f32;
    }
    sep_filter_2d(src, &kx, &ky, None, delta, border)
}

/// Port of cv2.integral on float32 with CV_64F output, including the leading zero row/column.
pub fn integral<D: Dimension>(src: &Array<f32, D>) -> Result<Array<f64, D>> {
    let a = view(src)?;
    let (h, w, c) = a.dim();
    crate::array::shape(h + 1, w + 1, c)?;
    let mut out = Array3::<f64>::zeros((h + 1, w + 1, c));
    for y in 0..h {
        for ch in 0..c {
            let mut sum = 0.0;
            for x in 0..w {
                sum += a[[y, x, ch]] as f64;
                out[[y + 1, x + 1, ch]] = out[[y, x + 1, ch]] + sum;
            }
        }
    }
    finish(out, src.ndim())
}

/// Port of cv2.integral(..., sdepth=cv2.CV_32S) on uint8, as in luma/dust_texture.py.
/// Accumulation wraps at 32 bits, matching OpenCV's signed integral buffer.
pub fn integral_u8<D: Dimension>(src: &Array<u8, D>) -> Result<Array<i32, D>> {
    let a = view(src)?;
    let (h, w, c) = a.dim();
    crate::array::shape(h + 1, w + 1, c)?;
    let mut out = Array3::<i32>::zeros((h + 1, w + 1, c));
    for y in 0..h {
        for ch in 0..c {
            let mut sum = 0i32;
            for x in 0..w {
                sum = sum.wrapping_add(a[[y, x, ch]] as i32);
                out[[y + 1, x + 1, ch]] = out[[y, x + 1, ch]].wrapping_add(sum);
            }
        }
    }
    finish(out, src.ndim())
}

/// Port of cv2.magnitude on float32 (sqrt(x*x+y*y), not rescaled hypot).
pub fn magnitude<D: Dimension>(x: &Array<f32, D>, y: &Array<f32, D>) -> Result<Array<f32, D>> {
    let a = view(x)?;
    let b = view(y)?;
    if a.dim() != b.dim() {
        return Err(Error::Shape("magnitude inputs must have equal shapes"));
    }
    let (h, w, c) = a.dim();
    finish(
        generate(h, w, c, |j, i, ch| (a[[j, i, ch]] * a[[j, i, ch]] + b[[j, i, ch]] * b[[j, i, ch]]).sqrt()),
        x.ndim(),
    )
}

/// Port of cv2.GaussianBlur with the historical unfused accumulation.
/// Kept only for dust texture donor selection: switching rounding changes its frozen repair results.
pub fn gaussian_blur_unfused<D: Dimension>(
    src: &Array<f32, D>,
    size: (usize, usize),
    sigma_x: f64,
    sigma_y: f64,
    border: Border,
) -> Result<Array<f32, D>> {
    gaussian_blur_impl(src, size, sigma_x, sigma_y, border, false)
}

/// `cv2.magnitude(x, y)` as OpenCV computes it without IPP (see the module notes).
pub fn magnitude_values(x: &[f32], y: &[f32]) -> Vec<f32> {
    x.iter().zip(y).map(|(&a, &b)| a.mul_add(a, b * b).sqrt()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ndarray::{Array2, Array3};

    #[test]
    fn box_filter_into_reuses_scratch_and_matches_box_filter() {
        let mut scratch = BoxFilterScratch::default();
        for &(h, w, c, k) in &[(13, 19, 1, 3), (25, 31, 3, 5), (96, 128, 1, 17), (160, 600, 3, 17)] {
            let src = Array3::from_shape_fn((h, w, c), |(y, x, ch)| {
                ((y * 37 + x * 13 + ch * 7) % 251) as f32 * 0.01 - 1.2
            });
            for &border in &[Border::Reflect101, Border::Replicate, Border::Constant(0.25)] {
                let expected = box_filter(&src, (k, k), None, true, border).unwrap();
                let mut dst = vec![-99.0_f32; h * w * c];
                box_filter_into(&src, &mut dst, (k, k), None, true, border, &mut scratch).unwrap();
                assert_eq!(dst.as_slice(), expected.as_slice().unwrap());
            }
        }
    }

    #[test]
    fn median5_matches_total_cmp_on_special_floats_and_small_shapes() {
        let specials = [-f32::INFINITY, -10.5, -0.0, 0.0, 1e-30, 1.0, f32::INFINITY, f32::NAN, -f32::NAN];
        for &(h, w) in &[(1, 1), (2, 3), (5, 7), (11, 19)] {
            let src = Array2::from_shape_fn((h, w), |(y, x)| specials[(y * 7 + x * 3) % specials.len()]);
            let actual = median_blur(&src, 5).unwrap();
            for y in 0..h {
                for x in 0..w {
                    let mut vals = Vec::with_capacity(25);
                    for dy in -2..=2_isize {
                        let yy = (y as isize + dy).clamp(0, h as isize - 1) as usize;
                        for dx in -2..=2_isize {
                            let xx = (x as isize + dx).clamp(0, w as isize - 1) as usize;
                            vals.push(src[[yy, xx]]);
                        }
                    }
                    vals.sort_by(f32::total_cmp);
                    assert_eq!(actual[[y, x]].to_bits(), vals[12].to_bits(), "mismatch at ({y},{x}) for {h}x{w}");
                }
            }
        }
    }
}
