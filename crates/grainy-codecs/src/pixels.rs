use crate::{invalid, validate, Result};
use grainy_core::{parallel, Image, Plane};
use ndarray::{parallel::prelude::*, Array3, Axis};
use rayon::prelude::{ParallelSlice, ParallelSliceMut};
use std::sync::OnceLock;

/// Port of `engine.export_longest`'s integer or (width, height, fit) argument.
#[derive(Clone, Copy, Debug)]
pub enum SizeLimit {
    /// Longest side, without upscaling.
    Longest(usize),
    /// Box; zero means no limit on that axis, cover selects the larger scale.
    Box { width: usize, height: usize, cover: bool },
}

/// Port of `luma/engine.py export_longest`.
pub fn export_longest(shape: (usize, usize), limit: SizeLimit) -> Result<usize> {
    let (h, w) = shape;
    if h == 0 || w == 0 {
        return Err(invalid("empty image"));
    }
    match limit {
        SizeLimit::Longest(n) if n > 0 => Ok(n),
        SizeLimit::Longest(_) => Err(invalid("zero resize limit")),
        SizeLimit::Box { width, height, cover } => {
            let factors: Vec<f64> = [(width, w), (height, h)]
                .into_iter()
                .filter(|(n, _)| *n != 0)
                .map(|(n, s)| n as f64 / s as f64)
                .collect();
            if factors.is_empty() {
                return Ok(w.max(h));
            }
            let f = factors.into_iter().reduce(|a, b| if cover { a.max(b) } else { a.min(b) }).unwrap_or(1.);
            if f >= 1. {
                return Ok(w.max(h));
            }
            let side = w.max(h) as f64 * f;
            Ok((if cover { (side - 1e-6).ceil() } else { (side + 1e-6).floor() }).max(1.) as usize)
        }
    }
}

fn coefficients(input: usize, output: usize, lanczos: bool) -> Vec<(usize, Vec<f64>)> {
    let scale = input as f64 / output as f64;
    let filterscale = scale.max(1.);
    let support = if lanczos { 3. } else { 1. } * filterscale;
    (0..output)
        .map(|i| {
            let center = (i as f64 + 0.5) * scale;
            let start = ((center - support + 0.5) as isize).max(0) as usize;
            let end = ((center + support + 0.5) as usize).min(input);
            let mut weights: Vec<f64> = (start..end)
                .map(|x| {
                    let t = (x as f64 - center + 0.5) / filterscale;
                    if lanczos {
                        let sinc = |v: f64| {
                            if v == 0. {
                                1.
                            } else {
                                let v = v * std::f64::consts::PI;
                                v.sin() / v
                            }
                        };
                        if (-3. ..3.).contains(&t) {
                            sinc(t) * sinc(t / 3.)
                        } else {
                            0.
                        }
                    } else {
                        (1. - t.abs()).max(0.)
                    }
                })
                .collect();
            let total: f64 = weights.iter().sum();
            if total != 0. {
                for w in &mut weights {
                    *w /= total;
                }
            }
            (start, weights)
        })
        .collect()
}

fn resize(a: &Image, longest: usize, lanczos: bool, hdr: bool, clip_input: bool) -> Result<Image> {
    let _timing = grainy_core::timing::Span::new(if lanczos { "export.resize" } else { "load.resize" });
    if !clip_input {
        validate(a)?;
    }
    if longest == 0 {
        return Err(invalid("zero resize limit"));
    }
    let (h, w, c) = a.dim();
    if h.max(w) <= longest {
        return Ok(if clip_input { a.mapv(|v| v.clamp(0., 1.)) } else { a.clone() });
    }
    let factor = longest as f64 / h.max(w) as f64;
    let ow = (w as f64 * factor).round_ties_even().max(1.) as usize;
    let oh = (h as f64 * factor).round_ties_even().max(1.) as usize;
    // Pillow's float resampler accumulates in double and rounds to float after each separable pass.
    let horizontal = coefficients(w, ow, lanczos);
    let vertical = coefficients(h, oh, lanczos);
    let src_std = a.as_standard_layout();
    let src_slice = src_std.as_slice().ok_or_else(|| invalid("noncontiguous resize input"))?;
    let in_row_len = w * c;
    let temp_row_len = ow * c;
    let mut temp = vec![0.0_f32; h * temp_row_len];
    temp.par_chunks_mut(temp_row_len)
        .zip(src_slice.par_chunks(in_row_len))
        .for_each(|(out_row, in_row)| {
            if c == 3 {
                if clip_input {
                    for (x, (start, ws)) in horizontal.iter().enumerate() {
                        let (mut v0, mut v1, mut v2) = (0.0_f64, 0.0_f64, 0.0_f64);
                        let base = *start * 3;
                        for (i, &weight) in ws.iter().enumerate() {
                            let p = base + i * 3;
                            v0 += in_row[p].clamp(0.0, 1.0) as f64 * weight;
                            v1 += in_row[p + 1].clamp(0.0, 1.0) as f64 * weight;
                            v2 += in_row[p + 2].clamp(0.0, 1.0) as f64 * weight;
                        }
                        let o = x * 3;
                        out_row[o] = v0 as f32;
                        out_row[o + 1] = v1 as f32;
                        out_row[o + 2] = v2 as f32;
                    }
                } else {
                    for (x, (start, ws)) in horizontal.iter().enumerate() {
                        let (mut v0, mut v1, mut v2) = (0.0_f64, 0.0_f64, 0.0_f64);
                        let base = *start * 3;
                        for (i, &weight) in ws.iter().enumerate() {
                            let p = base + i * 3;
                            v0 += in_row[p] as f64 * weight;
                            v1 += in_row[p + 1] as f64 * weight;
                            v2 += in_row[p + 2] as f64 * weight;
                        }
                        let o = x * 3;
                        out_row[o] = v0 as f32;
                        out_row[o + 1] = v1 as f32;
                        out_row[o + 2] = v2 as f32;
                    }
                }
            } else {
                for (x, (start, ws)) in horizontal.iter().enumerate() {
                    for k in 0..c {
                        let mut v = 0.0_f64;
                        for (i, &weight) in ws.iter().enumerate() {
                            let s = in_row[(*start + i) * c + k];
                            let s = if clip_input { s.clamp(0.0, 1.0) } else { s };
                            v += s as f64 * weight;
                        }
                        out_row[x * c + k] = v as f32;
                    }
                }
            }
        });
    let mut out = vec![0.0_f32; oh * temp_row_len];
    let band_rows = (parallel::TILE_PIXELS / ow).max(1);
    out.par_chunks_mut(band_rows * temp_row_len).enumerate().for_each(|(band, out_band)| {
        let first = band * band_rows;
        let mut accum = vec![0.0_f64; temp_row_len];
        for (dy, out_row) in out_band.chunks_exact_mut(temp_row_len).enumerate() {
            let (start, ws) = &vertical[first + dy];
            accum.fill(0.0);
            for (i, &weight) in ws.iter().enumerate() {
                let t_row = &temp[(*start + i) * temp_row_len..(*start + i + 1) * temp_row_len];
                for (acc, &tv) in accum.iter_mut().zip(t_row) {
                    *acc += tv as f64 * weight;
                }
            }
            if lanczos {
                if hdr {
                    for (dst, &v) in out_row.iter_mut().zip(&accum) {
                        *dst = (v as f32).max(0.0);
                    }
                } else {
                    for (dst, &v) in out_row.iter_mut().zip(&accum) {
                        *dst = (v as f32).clamp(0.0, 1.0);
                    }
                }
            } else {
                for (dst, &v) in out_row.iter_mut().zip(&accum) {
                    *dst = v as f32;
                }
            }
        }
    });
    Array3::from_shape_vec((oh, ow, c), out).map_err(crate::codec)
}

/// Port of `luma/engine.py resize_float`: Pillow float bilinear, identity when no reduction is needed.
pub fn resize_float(a: &Image, longest: usize) -> Result<Image> {
    resize(a, longest, false, false, false)
}
/// Port of `luma/engine.py resize_export`: Pillow float Lanczos-3, clipped only when resized.
pub fn resize_export(a: &Image, longest: usize, hdr: bool) -> Result<Image> {
    resize(a, longest, true, hdr, false)
}
/// Lanczos-3 export resize for already-validated finite SDR pixels, clamping input samples to `[0, 1]`
/// on the fly to avoid cloning the full-resolution frame before downscaling.
pub(crate) fn resize_export_clipped(a: &Image, longest: usize, hdr: bool) -> Result<Image> {
    resize(a, longest, true, hdr, true)
}

/// Port of `luma/engine.py _dither_tile`: NumPy PCG64 seed 1905, float32 TPDF, 256×256.
pub fn dither_tile() -> &'static Plane {
    static TILE: OnceLock<Plane> = OnceLock::new();
    TILE.get_or_init(|| {
        // SeedSequence(1905) expanded state, verified by gen_codecs.py against NumPy.
        let mut state: u128 = 148955313848161859251057375211882031232;
        let inc: u128 = 202992800449934853642521897101836953157;
        let mut pending = None;
        let mut random = || {
            let word = if let Some(v) = pending.take() {
                v
            } else {
                state = state.wrapping_mul(47026247687942121848144207491837523525).wrapping_add(inc);
                let hi = (state >> 64) as u64;
                let raw = (hi ^ state as u64).rotate_right((hi >> 58) as u32);
                pending = Some((raw >> 32) as u32);
                raw as u32
            };
            (word >> 8) as f32 * (1.0 / 16777216.0)
        };
        let mut tile = Plane::from_shape_fn((256, 256), |_| random());
        for v in &mut tile {
            *v -= random();
        }
        tile
    })
}

/// Port of `luma/engine.py _quantize8_dithered`, exact float32 operations and truncating cast.
pub fn quantize8_dithered(a: &Image) -> Result<Array3<u8>> {
    validate(a)?;
    let tile = dither_tile();
    quantize_rows(a, |y, x, v| {
        let noise = if v <= 0. || v >= 1. { 0. } else { tile[[y % 256, x % 256]] };
        let scaled = v * 255.;
        let scaled = scaled + 0.5;
        let scaled = scaled + noise;
        scaled.clamp(0., 255.5) as u8
    })
}
fn quantize_rows<T: Copy + Default + Send>(a: &Image, f: impl Fn(usize, usize, f32) -> T + Sync) -> Result<Array3<T>> {
    let (h, w, c) = a.dim();
    let row_len = w * c;
    let mut out = vec![T::default(); h * row_len];
    if let Some(src) = a.as_slice() {
        out.par_chunks_mut(row_len)
            .zip(src.par_chunks(row_len))
            .enumerate()
            .for_each(|(y, (dst_row, src_row))| {
                for (x, (dst_px, src_px)) in dst_row.chunks_exact_mut(c).zip(src_row.chunks_exact(c)).enumerate() {
                    for (d, &v) in dst_px.iter_mut().zip(src_px) {
                        *d = f(y, x, v);
                    }
                }
            });
    } else {
        out.par_chunks_mut(row_len).enumerate().for_each(|(y, dst_row)| {
            for (x, dst_px) in dst_row.chunks_exact_mut(c).enumerate() {
                for (k, d) in dst_px.iter_mut().enumerate() {
                    *d = f(y, x, a[[y, x, k]]);
                }
            }
        });
    }
    Array3::from_shape_vec((h, w, c), out).map_err(crate::codec)
}
// NumPy's integer conversion wraps instead of Rust's saturating float-to-unsigned cast.
fn wrapped(v: f32, modulus: f64) -> u32 {
    ((v as f64).trunc().rem_euclid(modulus)) as u32
}
/// Port of `luma/engine.py _quantize(result, 255, uint8)`. Keeps the caller's pixels immutable.
pub fn quantize8(a: &Image) -> Result<Array3<u8>> {
    validate(a)?;
    quantize_rows(a, |_, _, v| wrapped(v * 255. + 0.5, 256.) as u8)
}
/// Convert validated, finite samples directly to the clipped RGB bytes used by JPEG export.
pub(crate) fn jpeg_rgb8(a: &Image) -> Vec<u8> {
    // A saturating cast yields the same bytes as clipping to [0, 1] before scaling and rounding.
    let scale = |v: &f32| (*v * 255. + 0.5) as u8;
    match a.as_slice() {
        Some(slice) => slice.par_iter().with_min_len(parallel::TILE_PIXELS).map(scale).collect(),
        None => a.iter().map(scale).collect(),
    }
}

fn dither_byte(v: f32, noise: f32) -> u8 {
    if v <= 0. {
        0
    } else if v >= 1. {
        255
    } else {
        // Keep the float32 multiplication and both additions in the oracle's order.
        (v * 255. + 0.5 + noise) as u8
    }
}

/// Convert finite image samples with the deterministic 256x256 TPDF tile, in logical row order.
pub(crate) fn jpeg_dithered8(a: &Image) -> Vec<u8> {
    use rayon::prelude::ParallelSliceMut;
    let (_, width, channels) = a.dim();
    let tile = dither_tile();
    let mut output = vec![0; a.len()];
    output.par_chunks_mut(width * channels).zip(a.axis_iter(Axis(0)).into_par_iter()).enumerate().for_each(
        |(y, (dst, row))| {
            let noise = tile.row(y % 256);
            if let Some(src) = row.as_slice() {
                for (x, (input, output)) in src.chunks_exact(channels).zip(dst.chunks_exact_mut(channels)).enumerate() {
                    let n = noise[x % 256];
                    for (dst, v) in output.iter_mut().zip(input) {
                        *dst = dither_byte(*v, n);
                    }
                }
            } else {
                for (x, (input, output)) in row.outer_iter().zip(dst.chunks_exact_mut(channels)).enumerate() {
                    let n = noise[x % 256];
                    for (dst, v) in output.iter_mut().zip(input) {
                        *dst = dither_byte(*v, n);
                    }
                }
            }
        },
    );
    output
}

/// Port of `luma/engine.py _quantize(result, 65535, uint16)`. Keeps the caller's pixels immutable.
pub fn quantize16(a: &Image) -> Result<Array3<u16>> {
    validate(a)?;
    quantize_rows(a, |_, _, v| wrapped(v * 65535. + 0.5, 65536.) as u16)
}

#[inline(always)]
fn clipped_u16(v: f32) -> u16 {
    (v.clamp(0.0, 1.0) * 65535.0 + 0.5) as u16
}

/// Convert validated, finite samples directly to clipped 16-bit samples (`[0, 1]` -> `0..=65535`).
pub(crate) fn direct_quantize16(a: &Image) -> Vec<u16> {
    let _timing = grainy_core::timing::Span::new("export.quantize16");
    match a.as_slice() {
        Some(slice) => slice.par_iter().with_min_len(parallel::TILE_PIXELS).map(|&v| clipped_u16(v)).collect(),
        None => a.iter().map(|&v| clipped_u16(v)).collect(),
    }
}

/// Convert validated, finite samples directly to big-endian 16-bit bytes (for PNG 16-bit).
pub(crate) fn direct_quantize16_be_bytes(a: &Image) -> Vec<u8> {
    let _timing = grainy_core::timing::Span::new("export.quantize16");
    let mut out = vec![0u8; a.len() * 2];
    match a.as_slice() {
        Some(slice) => {
            out.par_chunks_mut(parallel::TILE_PIXELS * 2)
                .zip(slice.par_chunks(parallel::TILE_PIXELS))
                .for_each(|(dst, src)| {
                    for (pair, &v) in dst.as_chunks_mut::<2>().0.iter_mut().zip(src) {
                        *pair = clipped_u16(v).to_be_bytes();
                    }
                });
        }
        None => {
            for (pair, &v) in out.as_chunks_mut::<2>().0.iter_mut().zip(a.iter()) {
                *pair = clipped_u16(v).to_be_bytes();
            }
        }
    }
    out
}

/// Convert validated, finite samples directly to native-endian 16-bit bytes (for JPEG XL).
pub(crate) fn direct_quantize16_ne_bytes(a: &Image) -> Vec<u8> {
    let _timing = grainy_core::timing::Span::new("export.quantize16");
    let mut out = vec![0u8; a.len() * 2];
    match a.as_slice() {
        Some(slice) => {
            out.par_chunks_mut(parallel::TILE_PIXELS * 2)
                .zip(slice.par_chunks(parallel::TILE_PIXELS))
                .for_each(|(dst, src)| {
                    for (pair, &v) in dst.as_chunks_mut::<2>().0.iter_mut().zip(src) {
                        *pair = clipped_u16(v).to_ne_bytes();
                    }
                });
        }
        None => {
            for (pair, &v) in out.as_chunks_mut::<2>().0.iter_mut().zip(a.iter()) {
                *pair = clipped_u16(v).to_ne_bytes();
            }
        }
    }
    out
}

/// Port of `luma/engine.py _neutral_gray`: select green only if every channel is neutral within tolerance.
pub fn neutral_gray(a: &Image, tolerance: f32) -> Option<Image> {
    neutral_gray_using(a, tolerance, |v| v)
}

/// Detect neutral RGB after the clamp used for SDR JPEG export.
pub(crate) fn jpeg_neutral_gray(a: &Image, tolerance: f32) -> Option<Image> {
    neutral_gray_using(a, tolerance, |v| v.clamp(0., 1.))
}

fn neutral_gray_using(a: &Image, tolerance: f32, sample: impl Fn(f32) -> f32) -> Option<Image> {
    let (h, w, c) = a.dim();
    if c != 3 || h == 0 || w == 0 || !tolerance.is_finite() || tolerance < 0. {
        return None;
    }
    for row in a.outer_iter() {
        for p in row.outer_iter() {
            let g = sample(p[1]);
            let r = (sample(p[0]) - g).abs();
            let b = (sample(p[2]) - g).abs();
            if !(r <= tolerance && b <= tolerance) {
                return None;
            }
        }
    }
    Some(Image::from_shape_fn((h, w, 1), |(y, x, _)| sample(a[[y, x, 1]])))
}

/// Port of `luma/engine.py jxl_distance` (including out-of-range finite qualities).
pub fn jxl_distance(quality: f64) -> Result<f64> {
    if !quality.is_finite() {
        return Err(invalid("non-finite quality"));
    }
    Ok(if quality >= 30. { 0.1 + (100. - quality) * 0.09 } else { 6.4 + (30. - quality).powi(2) * 2.5 / 900. })
}

pub(crate) fn box_bytes(kind: &[u8; 4], payload: &[u8]) -> Result<Vec<u8>> {
    let len =
        u32::try_from(payload.len()).ok().and_then(|n| n.checked_add(8)).ok_or_else(|| invalid("box exceeds 4 GiB"))?;
    let mut out = len.to_be_bytes().to_vec();
    out.extend(kind);
    out.extend(payload);
    Ok(out)
}
/// Port of `luma/engine.py _jxl_container`: bare codestream or exact Exif/XML BMFF boxes.
pub fn jxl_container(codestream: &[u8], exif: Option<&[u8]>, xmp: Option<&[u8]>) -> Result<Vec<u8>> {
    let exif = exif.filter(|v| !v.is_empty());
    let xmp = xmp.filter(|v| !v.is_empty());
    if exif.is_none() && xmp.is_none() {
        return Ok(codestream.to_vec());
    }
    let jxlc_len = u32::try_from(codestream.len())
        .ok()
        .and_then(|n| n.checked_add(8))
        .ok_or_else(|| invalid("box exceeds 4 GiB"))?;
    let extra = exif.map_or(0, |e| e.len() + 16) + xmp.map_or(0, |x| x.len() + 16) + 64;
    let mut out = Vec::with_capacity(codestream.len() + extra);
    out.extend_from_slice(b"\0\0\0\x0cJXL \r\n\x87\n");
    out.extend(box_bytes(b"ftyp", b"jxl \0\0\0\0jxl ")?);
    if let Some(data) = exif {
        let mut p = Vec::with_capacity(4 + data.len());
        p.extend_from_slice(&[0; 4]);
        p.extend_from_slice(data.strip_prefix(b"Exif\0\0").unwrap_or(data));
        out.extend(box_bytes(b"Exif", &p)?);
    }
    if let Some(data) = xmp {
        out.extend(box_bytes(b"xml ", data)?);
    }
    out.extend_from_slice(&jxlc_len.to_be_bytes());
    out.extend_from_slice(b"jxlc");
    out.extend_from_slice(codestream);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jpeg_rgb8_matches_clipped_quantization_on_rounding_boundaries_and_strided_pixels() {
        let mut values = vec![-f32::MAX, -2., -0.5, -0., 0., f32::EPSILON, 1., 1.5, f32::MAX];
        for byte in 0..256 {
            let midpoint = (byte as f32 + 0.5) / 255.;
            values.extend([midpoint.next_down(), midpoint, midpoint.next_up()]);
        }
        let image = Image::from_shape_vec((1, values.len() / 3, 3), values).unwrap();
        let strided = image.clone().slice_move(ndarray::s![.., ..;-2, ..;-1]);
        for frame in [&image, &strided] {
            let reference = quantize8(&frame.mapv(|v| v.clamp(0., 1.))).unwrap();
            assert_eq!(jpeg_rgb8(frame), reference.into_raw_vec_and_offset().0);
        }
    }
    #[test]
    fn jpeg_auto_gray_and_dither_match_clipped_pixels_across_tile_boundaries() {
        let gray = Image::from_shape_fn((259, 263, 3), |(y, x, c)| match (x + y) % 4 {
            0 => -1. - c as f32,
            1 => 2. + c as f32,
            2 => 0.5 + c as f32 * 0.00003,
            _ => ((x + y) % 255) as f32 / 255.,
        });
        let mut color = gray.clone();
        color[[258, 262, 0]] = 0.;
        color[[258, 262, 1]] = 1.;
        assert!(jpeg_neutral_gray(&gray, 1e-4).is_some());
        assert!(jpeg_neutral_gray(&color, 1e-4).is_none());
        let reversed = color.clone().slice_move(ndarray::s![..;-1, ..;-1, ..;-1]);
        for a in [&gray, &color, &reversed] {
            let clipped = a.mapv(|v| v.clamp(0., 1.));
            assert_eq!(jpeg_neutral_gray(a, 1e-4), neutral_gray(&clipped, 1e-4));
            let reference = quantize8_dithered(&clipped).unwrap();
            assert_eq!(jpeg_dithered8(a), reference.into_raw_vec_and_offset().0);
        }
    }

    #[test]
    fn direct_quantize16_and_clipped_resize_match_reference() {
        let mut values = vec![-f32::MAX, -1.0, -0.0, 0.0, f32::EPSILON, 1.0, 1.5, f32::MAX];
        for sample in [0u16, 1, 127, 128, 32767, 32768, 65534, 65535] {
            let mid = (sample as f32 + 0.5) / 65535.0;
            values.extend([mid.next_down(), mid, mid.next_up()]);
        }
        while !values.len().is_multiple_of(3) {
            values.push(0.25);
        }
        let image = Image::from_shape_vec((1, values.len() / 3, 3), values).unwrap();
        let strided = image.clone().slice_move(ndarray::s![.., ..;-2, ..;-1]);
        for frame in [&image, &strided] {
            let clipped = frame.mapv(|v| v.clamp(0.0, 1.0));
            let reference = quantize16(&clipped).unwrap().into_raw_vec_and_offset().0;
            assert_eq!(direct_quantize16(frame), reference);
            let ref_be: Vec<u8> = reference.iter().flat_map(|v| v.to_be_bytes()).collect();
            let ref_ne: Vec<u8> = reference.iter().flat_map(|v| v.to_ne_bytes()).collect();
            assert_eq!(direct_quantize16_be_bytes(frame), ref_be);
            assert_eq!(direct_quantize16_ne_bytes(frame), ref_ne);
        }
        let big = Image::from_shape_fn((64, 96, 3), |(y, x, c)| {
            ((y * 17 + x * 31 + c * 7) % 120) as f32 / 100.0 - 0.1
        });
        let expected = resize_export(&big.mapv(|v| v.clamp(0.0, 1.0)), 32, false).unwrap();
        let actual = resize_export_clipped(&big, 32, false).unwrap();
        assert_eq!(actual.mapv(f32::to_bits), expected.mapv(f32::to_bits));
    }
}
