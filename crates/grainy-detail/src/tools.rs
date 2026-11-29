//! The detail tools of luma/processing.py: `blur`, `detail_tools` (noise reduction, dehaze, texture, defringe)
//! and `sharpen`. float32 throughout, Python float scalars applied as float32 (numpy's weak scalars).

use grainy_core::{Image, Plane, Settings};
use ndarray::{Axis, Zip};
use rayon::prelude::*;

use crate::cv;
use crate::noise::{self, WAVELET_BINS};
use crate::np::{self, clip, dot3, LUMA};

/// Port of luma/processing.py `blur`: `cv2.GaussianBlur(a, (0, 0), max(0.05, sigma))` with reflect-101 borders.
pub fn blur(a: &Image, sigma: f64) -> Image {
    grainy_imgproc::gaussian_blur(a, (0, 0), sigma.max(0.05), 0.0, grainy_imgproc::Border::Reflect101)
        .unwrap_or_else(|_| a.as_standard_layout().into_owned())
}

/// The detail tool radius in original pixels: `2·round(3·pixel_scale) + 1` (Python's round half to even).
fn diameter(pixel_scale: f64) -> usize {
    2 * (3.0 * pixel_scale).round_ties_even().max(0.0) as usize + 1
}

/// The `detail_version` the oracle reads with `s.get('detail_version', 1)`.
pub(crate) fn detail_version(s: &Settings) -> i64 {
    match s.0.get("detail_version") {
        Some(_) => s.i64("detail_version"),
        None => 1,
    }
}

/// The `wavelet_profiles` a local adjustment passes in its settings (`s.get('wavelet_profiles')`), if any.
fn settings_profiles(s: &Settings) -> Option<Vec<[f32; WAVELET_BINS]>> {
    let rows = s.0.get("wavelet_profiles")?.as_array()?;
    rows.iter()
        .map(|row| {
            let values = row.as_array()?;
            let mut out = [0f32; WAVELET_BINS];
            for (slot, v) in out.iter_mut().zip(values) {
                *slot = v.as_f64()? as f32;
            }
            Some(out)
        })
        .collect()
}

fn apply_lab_nr(a: &Image, s: &Settings, noise_luma: f64, noise_color: f64, pixel_scale: f64) -> Image {
    let mut lab = grainy_color::rgb_to_lab(a);
    // Colour first: its guide is the original luminance.
    if noise_color != 0.0 {
        noise::chroma_guided(&mut lab, noise_color, pixel_scale);
    }
    if noise_luma != 0.0 {
        let lightness = lab.index_axis(Axis(2), 0).to_owned();
        let filtered = if detail_version(s) >= 4 {
            let profiles = settings_profiles(s);
            noise::luma_wavelet_v4(&lightness, noise_luma, pixel_scale, profiles.as_deref())
        } else if detail_version(s) >= 3 {
            let profiles = settings_profiles(s);
            noise::luma_wavelet(&lightness, noise_luma, pixel_scale, profiles.as_deref())
        } else {
            noise::luma_noise_reduction(&lightness, noise_luma, pixel_scale)
        };
        lab.index_axis_mut(Axis(2), 0).assign(&filtered);
    }
    grainy_color::lab_to_rgb(&lab)
}

/// Port of luma/processing.py `detail_tools`: luminance and colour noise reduction (in Lab), dehaze, texture and
/// defringe, then a clip to [0, 1]. Radii are measured in original pixels (`pixel_scale` < 1 for reduced
/// previews).
pub fn detail_tools(a: &Image, s: &Settings, pixel_scale: f64) -> Image {
    let d = diameter(pixel_scale);
    let ai_amount = s.f64("ai_denoise");
    let noise_luma = s.f64("noise_luma");
    let noise_color = s.f64("noise_color");
    let run_lab_nr = d > 1 && (noise_luma != 0.0 || noise_color != 0.0);
    let mut a = if ai_amount > 0.0 {
        let denoised = crate::ai_denoise::apply(a, ai_amount, pixel_scale);
        if run_lab_nr {
            apply_lab_nr(&denoised, s, noise_luma, noise_color, pixel_scale)
        } else {
            denoised
        }
    } else if run_lab_nr {
        apply_lab_nr(a, s, noise_luma, noise_color, pixel_scale)
    } else {
        a.as_standard_layout().into_owned()
    };
    let v4 = detail_version(s) >= 4;
    let dehaze = s.f64("dehaze");
    if dehaze != 0.0 {
        if v4 {
            crate::laplacian::guided_dehaze(&mut a, dehaze, d);
        } else {
            let strength = (dehaze / 100.0 * 0.8) as f32;
            let darkest = a.map_axis(Axis(2), |p| np::minimum(np::minimum(p[0], p[1]), p[2]));
            let dark = cv::erode(&darkest, d);
            Zip::from(a.rows_mut()).and(&dark).par_for_each(|mut p, &dk| {
                let transmission = clip(1.0 - strength * dk, 0.2, 1.8);
                p.mapv_inplace(|v| (v - 1.0) / transmission + 1.0);
            });
        }
    }
    let texture = s.f64("texture");
    if texture != 0.0 {
        if v4 {
            crate::laplacian::edge_aware_texture(&mut a, texture, pixel_scale);
        } else {
            let blurred = blur(&a, 1.3 * pixel_scale);
            let t = texture as f32;
            Zip::from(&mut a).and(&blurred).par_for_each(|v, &b| *v += (*v - b) * t / 100.0);
        }
    }
    let defringe = s.f64("defringe");
    if defringe != 0.0 {
        let maximum: Plane = a.map_axis(Axis(2), |p| np::maximum(np::maximum(p[0], p[1]), p[2]));
        let edge = cv::laplacian(&maximum);
        let ps2 = (pixel_scale * pixel_scale) as f32;
        let amount = defringe as f32;
        Zip::from(a.rows_mut()).and(&edge).par_for_each(|mut p, &e| {
            let purple = (p[0] + p[2]) / 2.0 - p[1];
            let edge = e.abs() * ps2;
            let weight = clip(purple * 6.0, 0.0, 1.0) * clip(edge * 3.0, 0.0, 1.0) * amount / 100.0;
            let mean = (p[0] + p[1] + p[2]) / 3.0;
            let keep = 1.0 - weight;
            p.mapv_inplace(|v| v * keep + mean * weight);
        });
    }
    if let Some(slice) = a.as_slice_mut() {
        slice.par_chunks_mut(65536 * 3).for_each(|chunk| {
            for v in chunk {
                *v = clip(*v, 0.0, 1.0);
            }
        });
    } else {
        a.mapv_inplace(|v| clip(v, 0.0, 1.0));
    }
    a
}

/// Port of luma/processing.py `sharpen`: unsharp mask of `radius·pixel_scale`, residual thresholded by `detail`
/// (below 100), limited to edges by `masking` (Sobel magnitude of the luminance), added `amount/65` times.
/// `luminance` (detail_version ≥ 2) adds the residual's luminance to all three channels.
pub fn sharpen(
    a: &Image,
    amount: f64,
    radius: f64,
    detail: f64,
    masking: f64,
    pixel_scale: f64,
    luminance: bool,
) -> Image {
    let mut blurred = blur(a, radius * pixel_scale);
    let (h, w, _) = a.dim();
    let amount = amount as f32;
    let threshold = (detail < 100.0).then(|| ((1.0 - detail / 100.0) * 0.012).max(1e-6) as f32);
    if masking == 0.0 {
        let a_std = a.as_standard_layout();
        if let (Some(src), Some(dst)) = (a_std.as_slice(), blurred.as_slice_mut()) {
            dst.par_chunks_mut(65536 * 3).zip(src.par_chunks(65536 * 3)).for_each(|(b_chunk, a_chunk)| {
                for (b, p) in b_chunk.as_chunks_mut::<3>().0.iter_mut().zip(a_chunk.as_chunks::<3>().0) {
                    let d = [p[0] - b[0], p[1] - b[1], p[2] - b[2]];
                    if luminance {
                        let mut r0 = dot3(&d, &LUMA);
                        if let Some(th) = threshold {
                            r0 *= clip(r0.abs() / th, 0.0, 1.0);
                        }
                        let delta = r0 * amount / 65.0;
                        b[0] = p[0] + delta;
                        b[1] = p[1] + delta;
                        b[2] = p[2] + delta;
                    } else {
                        for c in 0..3 {
                            let mut rc = d[c];
                            if let Some(th) = threshold {
                                rc *= clip(rc.abs() / th, 0.0, 1.0);
                            }
                            b[c] = p[c] + rc * amount / 65.0;
                        }
                    }
                }
            });
            return blurred;
        }
    }
    // The residual: three channels, or one (its luminance) broadcast to all three.
    let channels = if luminance { 1 } else { 3 };
    let mut residual = Image::zeros((h, w, channels));
    Zip::from(residual.rows_mut()).and(a.rows()).and(blurred.rows()).par_for_each(|mut r, p, b| {
        let d = [p[0] - b[0], p[1] - b[1], p[2] - b[2]];
        if luminance {
            r[0] = dot3(&d, &LUMA);
        } else {
            r.iter_mut().zip(d).for_each(|(slot, v)| *slot = v);
        }
    });
    if let Some(th) = threshold {
        if let Some(slice) = residual.as_slice_mut() {
            slice.par_chunks_mut(65536 * channels).for_each(|chunk| {
                for v in chunk {
                    *v *= clip(v.abs() / th, 0.0, 1.0);
                }
            });
        } else {
            residual.mapv_inplace(|v| v * clip(v.abs() / th, 0.0, 1.0));
        }
    }
    if masking != 0.0 {
        let gray: Plane = a.map_axis(Axis(2), |p| dot3(&[p[0], p[1], p[2]], &LUMA));
        let gx = cv::sobel_x(&gray);
        let gy = cv::sobel_y(&gray);
        let ps = pixel_scale as f32;
        let limit = (0.002 + masking / 200.0) as f32;
        Zip::from(residual.rows_mut()).and(&gx).and(&gy).par_for_each(|mut r, &x, &y| {
            let edge = x.hypot(y) * ps;
            let m = clip(edge / limit, 0.0, 1.0);
            r.mapv_inplace(|v| v * m);
        });
    }
    let mut out = a.as_standard_layout().into_owned();
    Zip::from(out.rows_mut()).and(residual.rows()).par_for_each(|mut p, r| {
        for (c, v) in p.iter_mut().enumerate() {
            let rc = if luminance { r[0] } else { r[c] };
            *v += rc * amount / 65.0;
        }
    });
    out
}
