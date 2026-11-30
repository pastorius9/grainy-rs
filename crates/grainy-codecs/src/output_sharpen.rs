//! Post-resize output sharpening for screen, matte paper and glossy paper.
//!
//! Runs after resizing and before watermarking/encoding. Uses luminance-only unsharp masking with
//! gentle noise coring and monotonic halo compression so Low < Standard < High holds strictly
//! without introducing colour fringes or hard clipping halos.

use grainy_core::export::{OutputSharpen, SharpenAmount, SharpenMedia};
use grainy_core::Image;
use rayon::prelude::*;

use crate::{codec, Result};

const LUMA_R: f32 = 0.2126;
const LUMA_G: f32 = 0.7152;
const LUMA_B: f32 = 0.0722;

/// Compute `(sigma_px, gain)` for output sharpening given the final output dimensions and settings.
///
/// Screen radius scales gently with output pixel size. Paper radii scale with output resolution
/// (PPI) and gently with output dimensions; matte paper uses a wider radius and stronger gain
/// than glossy paper to compensate for higher dot gain and ink absorption.
pub fn sharpen_params(width: usize, height: usize, sharpen: &OutputSharpen) -> (f64, f64) {
    if !sharpen.is_enabled() {
        return (0.0, 0.0);
    }
    let long_edge = width.max(height).max(1) as f64;
    let short_edge = width.min(height).max(1) as f64;
    let ppi = f64::from(sharpen.resolution_ppi.clamp(72, 1200));
    let size_factor = (long_edge / 2400.0).clamp(0.5, 1.5).powf(0.25);
    match sharpen.media {
        SharpenMedia::None => (0.0, 0.0),
        SharpenMedia::Screen => {
            let sigma = (0.45 + 0.22 * (long_edge / 600.0).max(1.0).ln()).clamp(0.45, 1.35);
            let gain = match sharpen.amount {
                SharpenAmount::Low => 0.35,
                SharpenAmount::Standard => 0.65,
                SharpenAmount::High => 1.05,
            };
            (sigma, gain)
        }
        SharpenMedia::GlossyPaper => {
            let sigma = ((ppi / 220.0) * size_factor).clamp(0.50, 4.0).min((short_edge * 0.12).max(0.50));
            let gain = match sharpen.amount {
                SharpenAmount::Low => 0.60,
                SharpenAmount::Standard => 1.00,
                SharpenAmount::High => 1.50,
            };
            (sigma, gain)
        }
        SharpenMedia::MattePaper => {
            let sigma = ((ppi / 160.0) * size_factor).clamp(0.65, 5.0).min((short_edge * 0.15).max(0.65));
            let gain = match sharpen.amount {
                SharpenAmount::Low => 0.85,
                SharpenAmount::Standard => 1.35,
                SharpenAmount::High => 1.95,
            };
            (sigma, gain)
        }
    }
}

#[inline]
fn cored_delta(residual: f32, gain: f32) -> f32 {
    const THRESHOLD: f32 = 0.004;
    const HALO_KNEE: f32 = 0.30;
    let cored = residual * (residual.abs() / THRESHOLD).clamp(0.0, 1.0);
    let raw = cored * gain;
    // Strictly monotonic soft compression so Low < Standard < High everywhere while taming halos.
    raw / (1.0 + raw.abs() / HALO_KNEE)
}

/// Apply post-resize output sharpening to an RGB image.
/// For SDR (`!hdr`), `image` is gamma-encoded in `[0, 1]` (or unclipped if `clip_input`).
/// For HDR (`hdr`), `image` is scene-linear RGB in `[0, +inf)`; sharpening operates in a smooth
/// perceptual log-luminance domain and rescales RGB proportionally to preserve chromaticity and
/// HDR highlight headroom.
pub fn apply_output_sharpen(image: &Image, sharpen: &OutputSharpen, hdr: bool, clip_input: bool) -> Result<Image> {
    if !sharpen.is_enabled() {
        return Ok(if clip_input { image.mapv(|v| v.clamp(0.0, 1.0)) } else { image.clone() });
    }
    let _timing = grainy_core::timing::Span::new("export.output_sharpen");
    let (h, w, c) = image.dim();
    if c != 3 || h == 0 || w == 0 {
        return Ok(image.clone());
    }
    let (sigma, gain) = sharpen_params(w, h, sharpen);
    if sigma <= 0.0 || gain <= 0.0 {
        return Ok(image.clone());
    }
    let src_std = image.as_standard_layout();
    let src = src_std.as_slice().ok_or_else(|| crate::invalid("noncontiguous sharpen input"))?;
    let gain32 = gain as f32;

    if hdr {
        let log_scale = 17.0_f32.ln();
        let mut perc = vec![0.0_f32; h * w];
        perc.par_chunks_mut(w).zip(src.par_chunks(w * 3)).for_each(|(p_row, rgb_row)| {
            for (dst, px) in p_row.iter_mut().zip(rgb_row.as_chunks::<3>().0) {
                let y = (LUMA_R * px[0].max(0.0) + LUMA_G * px[1].max(0.0) + LUMA_B * px[2].max(0.0)).max(0.0);
                *dst = (1.0 + y * 16.0).ln() / log_scale;
            }
        });
        let perc_img = Image::from_shape_vec((h, w, 1), perc).map_err(codec)?;
        let blurred = grainy_imgproc::gaussian_blur(&perc_img, (0, 0), sigma, 0.0, grainy_imgproc::Border::Reflect101)
            .map_err(codec)?;
        let blur_slice = blurred.as_slice().ok_or_else(|| crate::invalid("noncontiguous sharpen blur"))?;
        let perc_slice = perc_img.as_slice().ok_or_else(|| crate::invalid("noncontiguous sharpen plane"))?;
        let mut out = vec![0.0_f32; src.len()];
        out.par_chunks_mut(w * 3)
            .zip(src.par_chunks(w * 3))
            .zip(perc_slice.par_chunks(w))
            .zip(blur_slice.par_chunks(w))
            .for_each(|(((o_row, s_row), p_row), b_row)| {
                for (((o, s), &p), &b) in
                    o_row.as_chunks_mut::<3>().0.iter_mut().zip(s_row.as_chunks::<3>().0).zip(p_row).zip(b_row)
                {
                    let delta = cored_delta(p - b, gain32);
                    let y_old = (LUMA_R * s[0].max(0.0) + LUMA_G * s[1].max(0.0) + LUMA_B * s[2].max(0.0)).max(0.0);
                    if y_old > 1e-6 {
                        let p_new = (p + delta).max(0.0);
                        let y_new = ((17.0_f32.powf(p_new) - 1.0) / 16.0).max(0.0);
                        let ratio = (y_new / y_old).clamp(0.25, 4.0);
                        o[0] = (s[0].max(0.0) * ratio).max(0.0);
                        o[1] = (s[1].max(0.0) * ratio).max(0.0);
                        o[2] = (s[2].max(0.0) * ratio).max(0.0);
                    } else {
                        o[0] = s[0].max(0.0);
                        o[1] = s[1].max(0.0);
                        o[2] = s[2].max(0.0);
                    }
                }
            });
        return Image::from_shape_vec((h, w, 3), out).map_err(codec);
    }

    let mut luma = vec![0.0_f32; h * w];
    luma.par_chunks_mut(w).zip(src.par_chunks(w * 3)).for_each(|(l_row, rgb_row)| {
        for (dst, px) in l_row.iter_mut().zip(rgb_row.as_chunks::<3>().0) {
            let (r, g, b) = if clip_input {
                (px[0].clamp(0.0, 1.0), px[1].clamp(0.0, 1.0), px[2].clamp(0.0, 1.0))
            } else {
                (px[0], px[1], px[2])
            };
            *dst = LUMA_R * r + LUMA_G * g + LUMA_B * b;
        }
    });
    let luma_img = Image::from_shape_vec((h, w, 1), luma).map_err(codec)?;
    let blurred = grainy_imgproc::gaussian_blur(&luma_img, (0, 0), sigma, 0.0, grainy_imgproc::Border::Reflect101)
        .map_err(codec)?;
    let blur_slice = blurred.as_slice().ok_or_else(|| crate::invalid("noncontiguous sharpen blur"))?;
    let luma_slice = luma_img.as_slice().ok_or_else(|| crate::invalid("noncontiguous sharpen plane"))?;

    let mut out = vec![0.0_f32; src.len()];
    out.par_chunks_mut(w * 3)
        .zip(src.par_chunks(w * 3))
        .zip(luma_slice.par_chunks(w))
        .zip(blur_slice.par_chunks(w))
        .for_each(|(((o_row, s_row), l_row), b_row)| {
            for (((o, s), &l), &b) in
                o_row.as_chunks_mut::<3>().0.iter_mut().zip(s_row.as_chunks::<3>().0).zip(l_row).zip(b_row)
            {
                let delta = cored_delta(l - b, gain32);
                let (r, g, bl) = if clip_input {
                    (s[0].clamp(0.0, 1.0), s[1].clamp(0.0, 1.0), s[2].clamp(0.0, 1.0))
                } else {
                    (s[0], s[1], s[2])
                };
                // Scale the colour vector together. Limit the gain at the first channel
                // to reach white so a bright saturated edge keeps its channel ratios.
                let gain = if l > 0.0 { ((l + delta).max(0.0) / l).min(1.0 / r.max(g).max(bl)) } else { 1.0 };
                o[0] = (r * gain).clamp(0.0, 1.0);
                o[1] = (g * gain).clamp(0.0, 1.0);
                o[2] = (bl * gain).clamp(0.0, 1.0);
            }
        });
    Image::from_shape_vec((h, w, 3), out).map_err(codec)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step_edge_image(h: usize, w: usize) -> Image {
        Image::from_shape_fn((h, w, 3), |(_, x, c)| {
            let base = if x < w / 2 { 0.25 } else { 0.75 };
            (base + c as f32 * 0.05).clamp(0.0, 1.0)
        })
    }

    fn edge_contrast(img: &Image) -> f32 {
        let (h, w, _) = img.dim();
        let y = h / 2;
        let left = img[[y, w / 2 - 1, 1]];
        let right = img[[y, w / 2, 1]];
        (right - left).abs()
    }

    #[test]
    fn sharpening_strength_and_media_ordering() {
        let img = step_edge_image(128, 128);
        let base_contrast = edge_contrast(&img);

        for media in [SharpenMedia::Screen, SharpenMedia::GlossyPaper, SharpenMedia::MattePaper] {
            let low = apply_output_sharpen(
                &img,
                &OutputSharpen { media, amount: SharpenAmount::Low, resolution_ppi: 300 },
                false,
                false,
            )
            .unwrap();
            let std = apply_output_sharpen(
                &img,
                &OutputSharpen { media, amount: SharpenAmount::Standard, resolution_ppi: 300 },
                false,
                false,
            )
            .unwrap();
            let high = apply_output_sharpen(
                &img,
                &OutputSharpen { media, amount: SharpenAmount::High, resolution_ppi: 300 },
                false,
                false,
            )
            .unwrap();
            let (c_low, c_std, c_high) = (edge_contrast(&low), edge_contrast(&std), edge_contrast(&high));
            assert!(
                base_contrast < c_low && c_low < c_std && c_std < c_high,
                "{media:?}: base={base_contrast} low={c_low} std={c_std} high={c_high}"
            );
        }

        // Paper radius scales with PPI, and matte > glossy > screen.
        let (r_150, _) = sharpen_params(
            3000,
            2000,
            &OutputSharpen { media: SharpenMedia::GlossyPaper, amount: SharpenAmount::Standard, resolution_ppi: 150 },
        );
        let (r_300, _) = sharpen_params(
            3000,
            2000,
            &OutputSharpen { media: SharpenMedia::GlossyPaper, amount: SharpenAmount::Standard, resolution_ppi: 300 },
        );
        let (r_600, _) = sharpen_params(
            3000,
            2000,
            &OutputSharpen { media: SharpenMedia::GlossyPaper, amount: SharpenAmount::Standard, resolution_ppi: 600 },
        );
        assert!(r_150 < r_300 && r_300 < r_600, "paper radius must scale with PPI: {r_150}, {r_300}, {r_600}");

        let (r_screen, g_screen) = sharpen_params(
            3000,
            2000,
            &OutputSharpen { media: SharpenMedia::Screen, amount: SharpenAmount::Standard, resolution_ppi: 300 },
        );
        let (r_glossy, g_glossy) = sharpen_params(
            3000,
            2000,
            &OutputSharpen { media: SharpenMedia::GlossyPaper, amount: SharpenAmount::Standard, resolution_ppi: 300 },
        );
        let (r_matte, g_matte) = sharpen_params(
            3000,
            2000,
            &OutputSharpen { media: SharpenMedia::MattePaper, amount: SharpenAmount::Standard, resolution_ppi: 300 },
        );
        assert!(r_screen < r_glossy && r_glossy < r_matte);
        assert!(g_screen < g_glossy && g_glossy < g_matte);
    }

    #[test]
    fn sharpening_a_saturated_edge_does_not_add_other_primaries() {
        let settings =
            OutputSharpen { media: SharpenMedia::MattePaper, amount: SharpenAmount::High, resolution_ppi: 600 };
        for (h, w) in [(1, 1), (1, 15), (15, 1), (15, 17)] {
            for primary in 0..3 {
                let input = Image::from_shape_fn((h, w, 3), |(y, x, c)| {
                    if c != primary {
                        0.0
                    } else if x + y < (h + w) / 2 {
                        0.12
                    } else {
                        0.72
                    }
                });
                let out = apply_output_sharpen(&input, &settings, false, false).unwrap();
                for ((_, _, c), v) in out.indexed_iter() {
                    assert!((0.0..=1.0).contains(v));
                    if c != primary {
                        assert_eq!(*v, 0.0);
                    }
                }
            }
        }
    }

    #[test]
    fn hdr_sharpening_preserves_headroom_and_orders_strengths() {
        let img = Image::from_shape_fn((64, 64, 3), |(_, x, _)| if x < 32 { 0.5 } else { 3.0 });
        let base = (img[[32, 32, 0]] - img[[32, 31, 0]]).abs();
        let low = apply_output_sharpen(
            &img,
            &OutputSharpen { media: SharpenMedia::Screen, amount: SharpenAmount::Low, resolution_ppi: 300 },
            true,
            false,
        )
        .unwrap();
        let high = apply_output_sharpen(
            &img,
            &OutputSharpen { media: SharpenMedia::Screen, amount: SharpenAmount::High, resolution_ppi: 300 },
            true,
            false,
        )
        .unwrap();
        let c_low = (low[[32, 32, 0]] - low[[32, 31, 0]]).abs();
        let c_high = (high[[32, 32, 0]] - high[[32, 31, 0]]).abs();
        assert!(base < c_low && c_low < c_high, "base={base} low={c_low} high={c_high}");
        assert!(high[[32, 50, 0]] > 2.5, "HDR highlight headroom must be preserved");
    }
}
