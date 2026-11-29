//! Noise reduction, ported from luma/processing.py: colour noise (`chroma_guided`, a colour-guided filter of a*
//! and b*) and luminance noise (`luma_wavelet` for `detail_version` 3, `luma_noise_reduction` for 1 and 2), with
//! their parameters and the wavelet's measured noise profiles. All float32 like the oracle, with the OpenCV
//! filters ported in `crate::cv`.

use grainy_core::{Image, Plane};
use grainy_imgproc::{box_filter_into, Border, BoxFilterScratch};
use grainy_tone::interp::interp;
use ndarray::Zip;
use rayon::prelude::*;

use crate::cv::{self, Mat};
use crate::np;

const CHUNK_PX: usize = 65536;

/// Levels of the à trous wavelet (`WAVELET_LEVELS`).
pub const WAVELET_LEVELS: usize = 5;
/// Finest levels whose noise is measured; coarser ones halve per level (`WAVELET_ESTIMATED`).
pub const WAVELET_ESTIMATED: usize = 3;
/// Brightness bins of the noise profile, L* 0..100 (`WAVELET_BINS`).
pub const WAVELET_BINS: usize = 8;
/// B3-spline taps (`_B3`: `[1, 4, 6, 4, 1] / 16` in float32).
pub const B3: [f32; 5] = [1.0 / 16.0, 4.0 / 16.0, 6.0 / 16.0, 4.0 / 16.0, 1.0 / 16.0];

/// Port of luma/processing.py `wavelet_kernel`: the B3-spline taps of an à trous level with `2^level - 1` zeros
/// between them (`4·2^level + 1` taps).
pub fn wavelet_kernel(level: u32) -> Vec<f32> {
    let step = 1usize << level;
    let mut k = vec![0f32; 4 * step + 1];
    for (i, &b) in B3.iter().enumerate() {
        k[i * step] = b;
    }
    k
}

/// Port of luma/processing.py `_atrous_smooth`: `cv2.sepFilter2D` of the plane with the level's kernel on both
/// axes (reflect-101).
pub fn atrous_smooth(x: &Plane, level: u32) -> Plane {
    let k = wavelet_kernel(level);
    grainy_imgproc::sep_filter_2d(x, &k, &k, None, 0.0, Border::Reflect101).unwrap_or_else(|_| x.clone())
}

/// Port of luma/processing.py `_box`: `cv2.boxFilter` of size `2r+1` (normalized, reflect-101) on every channel.
pub fn box_filter(a: &Image, r: usize) -> Image {
    let k = 2 * r + 1;
    grainy_imgproc::box_filter(a, (k, k), None, true, grainy_imgproc::Border::Reflect101)
        .unwrap_or_else(|_| Mat::from_image(a).into_image())
}

/// Port of luma/processing.py `chroma_guided_params`: (box radius, eps of the L* guide, eps of the chroma guide,
/// blend) for a colour noise reduction `amount` at `pixel_scale`.
pub fn chroma_guided_params(amount: f64, pixel_scale: f64) -> (usize, f32, f32, f32) {
    let s = 2f64.min(0f64.max(amount / 50.0));
    let eps = (0.0005 + 0.02 * s) as f32;
    let r = ((2.0 + 14.0 * s) * pixel_scale).round_ties_even().max(1.0) as usize;
    (r, eps, 8.0 * eps, 1f64.min(2.0 * s) as f32)
}

fn extract_channel(lab_s: &[f32], ch: usize, dst: &mut [f32]) {
    dst.par_chunks_mut(CHUNK_PX).zip(lab_s.par_chunks(CHUNK_PX * 3)).for_each(|(d, l)| {
        for (slot, px) in d.iter_mut().zip(l.as_chunks::<3>().0) {
            *slot = px[ch];
        }
    });
}

fn box_into_3(src: &Image, dst: &mut Image, k: usize, scratch: &mut BoxFilterScratch) {
    if let Some(slice) = dst.as_slice_mut() {
        if box_filter_into(src, slice, (k, k), None, true, Border::Reflect101, scratch).is_ok() {
            return;
        }
    }
    *dst = box_filter(src, (k - 1) / 2);
}

fn box_into_1(src: &Plane, dst: &mut Plane, k: usize, scratch: &mut BoxFilterScratch) {
    if let Some(slice) = dst.as_slice_mut() {
        if box_filter_into(src, slice, (k, k), None, true, Border::Reflect101, scratch).is_ok() {
            return;
        }
    }
    *dst = grainy_imgproc::box_filter(src, (k, k), None, true, Border::Reflect101).unwrap_or_else(|_| src.clone());
}

/// Port of luma/processing.py `chroma_guided`: colour noise reduction of a Lab image in place, a colour-guided
/// filter (He et al.) of a* and b* whose guide is L* and a 5×5 median of a* and b* (all divided by 100).
pub fn chroma_guided(lab: &mut Image, amount: f64, pixel_scale: f64) {
    let _timing = grainy_core::timing::Span::new("detail.chroma_guided");
    let (h, w, _) = lab.dim();
    if h == 0 || w == 0 {
        return;
    }
    if lab.as_slice_mut().is_none() {
        let mut owned = lab.as_standard_layout().into_owned();
        chroma_guided_contiguous(&mut owned, amount, pixel_scale);
        lab.assign(&owned);
        return;
    }
    chroma_guided_contiguous(lab, amount, pixel_scale);
}

fn chroma_guided_contiguous(lab: &mut Image, amount: f64, pixel_scale: f64) {
    let (r, eps, chroma_eps, blend) = chroma_guided_params(amount, pixel_scale);
    let k = 2 * r + 1;
    let (h, w, _) = lab.dim();
    let hundred = 100f32;
    let lab_s = lab.as_slice().expect("contiguous Lab image");

    let mut p1_a = Plane::zeros((h, w));
    extract_channel(lab_s, 1, p1_a.as_slice_mut().expect("contiguous plane"));
    let ma = cv::median_blur5(&p1_a);
    extract_channel(lab_s, 2, p1_a.as_slice_mut().expect("contiguous plane"));
    let mb = cv::median_blur5(&p1_a);

    let mut guide = Image::zeros((h, w, 3));
    {
        let guide_s = guide.as_slice_mut().expect("contiguous guide");
        let ma_s = ma.as_slice().expect("contiguous ma");
        let mb_s = mb.as_slice().expect("contiguous mb");
        guide_s
            .par_chunks_mut(CHUNK_PX * 3)
            .zip(lab_s.par_chunks(CHUNK_PX * 3))
            .zip(ma_s.par_chunks(CHUNK_PX))
            .zip(mb_s.par_chunks(CHUNK_PX))
            .for_each(|(((gd, lb), a), b)| {
                for (((g, l), &av), &bv) in
                    gd.as_chunks_mut::<3>().0.iter_mut().zip(lb.as_chunks::<3>().0).zip(a).zip(b)
                {
                    g[0] = l[0] / hundred;
                    g[1] = av / hundred;
                    g[2] = bv / hundred;
                }
            });
    }
    let mut p1_b = ma;
    drop(mb);

    let mut scratch = BoxFilterScratch::default();
    let mut means = Image::zeros((h, w, 3));
    box_into_3(&guide, &mut means, k, &mut scratch);

    let mut buf3_a = Image::zeros((h, w, 3));
    let mut buf3_b = Image::zeros((h, w, 3));
    let mut buf3_c = Image::zeros((h, w, 3));
    let guide_s = guide.as_slice().expect("contiguous guide");

    buf3_a.as_slice_mut().expect("contiguous buf3_a").par_chunks_mut(CHUNK_PX * 3).zip(guide_s.par_chunks(CHUNK_PX * 3)).for_each(
        |(out, gd)| {
            for (o, g) in out.as_chunks_mut::<3>().0.iter_mut().zip(gd.as_chunks::<3>().0) {
                o[0] = g[0] * g[0];
                o[1] = g[1] * g[0];
                o[2] = g[2] * g[0];
            }
        },
    );
    box_into_3(&buf3_a, &mut buf3_b, k, &mut scratch);

    buf3_a.as_slice_mut().expect("contiguous buf3_a").par_chunks_mut(CHUNK_PX * 3).zip(guide_s.par_chunks(CHUNK_PX * 3)).for_each(
        |(out, gd)| {
            for (o, g) in out.as_chunks_mut::<3>().0.iter_mut().zip(gd.as_chunks::<3>().0) {
                o[0] = g[1] * g[1];
                o[1] = g[1] * g[2];
                o[2] = g[2] * g[2];
            }
        },
    );
    box_into_3(&buf3_a, &mut buf3_c, k, &mut scratch);

    // The inverse of the guide's 3×3 covariance (+ eps), split into inv_lo (buf3_a: i11, i12, i13)
    // and inv_hi (i22, i23, i33) to reuse buf3_a without allocating a 6-channel frame.
    let mut inv_hi = Image::zeros((h, w, 3));
    {
        let lo_s = buf3_a.as_slice_mut().expect("contiguous inv_lo");
        let hi_s = inv_hi.as_slice_mut().expect("contiguous inv_hi");
        let m_s = means.as_slice().expect("contiguous means");
        let p_s = buf3_b.as_slice().expect("contiguous products");
        let q_s = buf3_c.as_slice().expect("contiguous squares");
        lo_s.par_chunks_mut(CHUNK_PX * 3)
            .zip(hi_s.par_chunks_mut(CHUNK_PX * 3))
            .zip(m_s.par_chunks(CHUNK_PX * 3))
            .zip(p_s.par_chunks(CHUNK_PX * 3))
            .zip(q_s.par_chunks(CHUNK_PX * 3))
            .for_each(|((((lo_c, hi_c), m_c), p_c), q_c)| {
                for ((((lo, hi), m), p), q) in lo_c
                    .as_chunks_mut::<3>()
                    .0
                    .iter_mut()
                    .zip(hi_c.as_chunks_mut::<3>().0.iter_mut())
                    .zip(m_c.as_chunks::<3>().0)
                    .zip(p_c.as_chunks::<3>().0)
                    .zip(q_c.as_chunks::<3>().0)
                {
                    let (m0, m1, m2) = (m[0], m[1], m[2]);
                    let a11 = p[0] - m0 * m0 + eps;
                    let a12 = p[1] - m0 * m1;
                    let a13 = p[2] - m0 * m2;
                    let a22 = q[0] - m1 * m1 + chroma_eps;
                    let a23 = q[1] - m1 * m2;
                    let a33 = q[2] - m2 * m2 + chroma_eps;
                    let i11 = a22 * a33 - a23 * a23;
                    let i12 = a13 * a23 - a12 * a33;
                    let i13 = a12 * a23 - a13 * a22;
                    let i22 = a11 * a33 - a13 * a13;
                    let i23 = a13 * a12 - a11 * a23;
                    let i33 = a11 * a22 - a12 * a12;
                    let det = a11 * i11 + a12 * i12 + a13 * i13;
                    lo[0] = i11 / det;
                    lo[1] = i12 / det;
                    lo[2] = i13 / det;
                    hi[0] = i22 / det;
                    hi[1] = i23 / det;
                    hi[2] = i33 / det;
                }
            });
    }

    let inv_lo_s = buf3_a.as_slice().expect("contiguous inv_lo");
    let inv_hi_s = inv_hi.as_slice().expect("contiguous inv_hi");
    let means_s = means.as_slice().expect("contiguous means");

    for c in 1..3 {
        {
            let lab_s = lab.as_slice().expect("contiguous Lab");
            let stack_s = buf3_b.as_slice_mut().expect("contiguous stack");
            let gbp_s = p1_a.as_slice_mut().expect("contiguous gbp");
            stack_s
                .par_chunks_mut(CHUNK_PX * 3)
                .zip(gbp_s.par_chunks_mut(CHUNK_PX))
                .zip(lab_s.par_chunks(CHUNK_PX * 3))
                .zip(guide_s.par_chunks(CHUNK_PX * 3))
                .for_each(|(((st, gb_c), lb), gd)| {
                    for (((o, e), l), g) in st
                        .as_chunks_mut::<3>()
                        .0
                        .iter_mut()
                        .zip(gb_c.iter_mut())
                        .zip(lb.as_chunks::<3>().0)
                        .zip(gd.as_chunks::<3>().0)
                    {
                        let p = l[c];
                        o[0] = p;
                        o[1] = g[0] * p;
                        o[2] = g[1] * p;
                        *e = g[2] * p;
                    }
                });
        }
        box_into_3(&buf3_b, &mut buf3_c, k, &mut scratch);
        box_into_1(&p1_a, &mut p1_b, k, &mut scratch);

        // k (3 channels in buf3_b) and b (1 channel in p1_a) of the guided filter, then their box means.
        {
            let kb_s = buf3_b.as_slice_mut().expect("contiguous kb");
            let b_s = p1_a.as_slice_mut().expect("contiguous b");
            let d_s = buf3_c.as_slice().expect("contiguous d");
            let e_s = p1_b.as_slice().expect("contiguous e");
            kb_s.par_chunks_mut(CHUNK_PX * 3)
                .zip(b_s.par_chunks_mut(CHUNK_PX))
                .zip(d_s.par_chunks(CHUNK_PX * 3))
                .zip(e_s.par_chunks(CHUNK_PX))
                .zip(means_s.par_chunks(CHUNK_PX * 3))
                .zip(inv_lo_s.par_chunks(CHUNK_PX * 3))
                .zip(inv_hi_s.par_chunks(CHUNK_PX * 3))
                .for_each(|((((((kb_c, b_c), d_c), e_c), m_c), lo_c), hi_c)| {
                    for ((((((kv, bv), d), &ev), m), lo), hi) in kb_c
                        .as_chunks_mut::<3>()
                        .0
                        .iter_mut()
                        .zip(b_c.iter_mut())
                        .zip(d_c.as_chunks::<3>().0)
                        .zip(e_c)
                        .zip(m_c.as_chunks::<3>().0)
                        .zip(lo_c.as_chunks::<3>().0)
                        .zip(hi_c.as_chunks::<3>().0)
                    {
                        let (m0, m1, m2) = (m[0], m[1], m[2]);
                        let c0 = d[1] - m0 * d[0];
                        let c1 = d[2] - m1 * d[0];
                        let c2 = ev - m2 * d[0];
                        let (i11, i12, i13) = (lo[0], lo[1], lo[2]);
                        let (i22, i23, i33) = (hi[0], hi[1], hi[2]);
                        kv[0] = i11 * c0 + i12 * c1 + i13 * c2;
                        kv[1] = i12 * c0 + i22 * c1 + i23 * c2;
                        kv[2] = i13 * c0 + i23 * c1 + i33 * c2;
                        *bv = d[0] - (kv[0] * m0 + kv[1] * m1 + kv[2] * m2);
                    }
                });
        }
        box_into_3(&buf3_b, &mut buf3_c, k, &mut scratch);
        box_into_1(&p1_a, &mut p1_b, k, &mut scratch);

        {
            let lab_s = lab.as_slice_mut().expect("contiguous Lab");
            let k_s = buf3_c.as_slice().expect("contiguous k");
            let b_s = p1_b.as_slice().expect("contiguous b_mean");
            lab_s
                .par_chunks_mut(CHUNK_PX * 3)
                .zip(k_s.par_chunks(CHUNK_PX * 3))
                .zip(b_s.par_chunks(CHUNK_PX))
                .zip(guide_s.par_chunks(CHUNK_PX * 3))
                .for_each(|(((lb, kc), bc), gd)| {
                    for (((l, kv), &bv), g) in lb
                        .as_chunks_mut::<3>()
                        .0
                        .iter_mut()
                        .zip(kc.as_chunks::<3>().0)
                        .zip(bc)
                        .zip(gd.as_chunks::<3>().0)
                    {
                        let p = l[c];
                        let q = kv[0] * g[0] + kv[1] * g[1] + kv[2] * g[2] + bv;
                        l[c] = p + (q - p) * blend;
                    }
                });
        }
    }
}

/// Port of luma/processing.py `_noise_profile`: the noise scale of one wavelet level per brightness bin of the
/// guide (L*): mean |detail| clipped at 2.5× its global mean, per bin; bins with too few pixels use the overall
/// value. float64 sums like numpy's, float32 result.
pub fn noise_profile(detail: &Plane, guide: &Plane) -> [f32; WAVELET_BINS] {
    let a: Vec<f32> = detail.iter().map(|v| v.abs()).collect();
    let limit = (2.5 * np::mean_f64(&a)) as f32;
    let clipped: Vec<f32> = a.iter().map(|&v| np::minimum(v, limit)).collect();
    let scale = (WAVELET_BINS as f64 / 100.0) as f32;
    let mut sums = [0f64; WAVELET_BINS];
    let mut counts = [0usize; WAVELET_BINS];
    for (&g, &c) in guide.iter().zip(&clipped) {
        let index = np::f32_to_i32(g * scale).clamp(0, WAVELET_BINS as i32 - 1) as usize;
        sums[index] += f64::from(c);
        counts[index] += 1;
    }
    let overall = np::mean_f64(&clipped);
    let minimum = 256usize.max(clipped.len() / 2000);
    let mut out = [0f32; WAVELET_BINS];
    for (slot, (&s, &n)) in out.iter_mut().zip(sums.iter().zip(&counts)) {
        *slot = if n > minimum { (s / n.max(1) as f64) as f32 } else { overall as f32 };
    }
    out
}

/// Port of luma/processing.py `wavelet_lambda`: the shrinkage strength `(amount/100·3)²·pixel_scale`.
pub fn wavelet_lambda(amount: f64, pixel_scale: f64) -> f32 {
    ((amount / 100.0 * 3.0).powi(2) * pixel_scale) as f32
}

/// Port of luma/processing.py `wavelet_profiles`: the measured noise profiles of the estimated levels of L*.
pub fn wavelet_profiles(lightness: &Plane) -> Vec<[f32; WAVELET_BINS]> {
    let mut x = lightness.to_owned();
    let mut guide: Option<Plane> = None;
    let mut profiles = Vec::with_capacity(WAVELET_ESTIMATED);
    for level in 0..WAVELET_ESTIMATED {
        let smooth = atrous_smooth(&x, level as u32);
        let g = guide.get_or_insert_with(|| smooth.clone());
        profiles.push(noise_profile(&(&x - &smooth), g));
        x = smooth;
    }
    profiles
}

/// Port of luma/processing.py `luma_wavelet` (detail_version 3): à trous B3-spline wavelet of L* whose levels
/// are scaled by E/(E + λσ²), E the 5×5 mean energy of the level and σ its noise per brightness (measured on this
/// frame unless `profiles` are given).
pub fn luma_wavelet(
    lightness: &Plane,
    amount: f64,
    pixel_scale: f64,
    profiles: Option<&[[f32; WAVELET_BINS]]>,
) -> Plane {
    let _timing = grainy_core::timing::Span::new("detail.luma_wavelet");
    let lam = wavelet_lambda(amount, pixel_scale);
    let mut x = lightness.to_owned();
    let mut out = Plane::zeros(x.raw_dim());
    let mut guide: Option<Plane> = None;
    let mut profile = [0f32; WAVELET_BINS];
    let centres: Vec<f64> =
        (0..WAVELET_BINS).map(|i| f64::from((i as f32 + 0.5) * (100.0 / WAVELET_BINS as f64) as f32)).collect();
    let mut scratch = BoxFilterScratch::default();
    let mut energy = Plane::zeros(x.raw_dim());
    for level in 0..WAVELET_LEVELS {
        let smooth = atrous_smooth(&x, level as u32);
        let d = &x - &smooth;
        let g = guide.get_or_insert_with(|| smooth.clone());
        if level >= WAVELET_ESTIMATED {
            profile.iter_mut().for_each(|v| *v *= 0.5);
        } else {
            profile = match profiles.and_then(|p| p.get(level)) {
                Some(p) => *p,
                None => noise_profile(&d, g),
            };
        }
        let fp: Vec<f64> = profile.iter().map(|&v| f64::from(v)).collect();
        let squares = d.mapv(|v| v * v);
        box_into_1(&squares, &mut energy, 5, &mut scratch);
        Zip::from(&mut out).and(&d).and(&energy).and(&*g).par_for_each(|o, &d, &e, &g| {
            let sigma = interp(f64::from(g), &centres, &fp) as f32 * 1.25;
            *o += d * (e / (e + lam * sigma * sigma + 1e-12));
        });
        x = smooth;
    }
    out + &x
}

/// Scale-adaptive shrinkage weights across the 5 à trous wavelet levels in Process Version 4.
/// Fine sensor grain (levels 0-1) is attenuated strongly while coarser macro-structure (levels 3-4)
/// is preserved to avoid plastic smearing.
pub const PV4_WAVELET_SCALE_WEIGHTS: [f32; WAVELET_LEVELS] = [1.15, 1.00, 0.78, 0.45, 0.22];

/// Process Version 4 (`detail_version >= 4`) structure-adaptive edge-preserving wavelet luminance
/// denoiser. Augments the 5×5 local wavelet energy with cross-scale smoothed-base gradient energy
/// so real edges stay crisp while flat noisy areas receive steeper empirical Wiener attenuation.
pub fn luma_wavelet_v4(
    lightness: &Plane,
    amount: f64,
    pixel_scale: f64,
    profiles: Option<&[[f32; WAVELET_BINS]]>,
) -> Plane {
    let _timing = grainy_core::timing::Span::new("detail.luma_wavelet_v4");
    let lam = wavelet_lambda(amount, pixel_scale);
    let mut x = lightness.to_owned();
    let (h, w) = x.dim();
    let mut out = Plane::zeros((h, w));
    let mut guide: Option<Plane> = None;
    let mut profile = [0f32; WAVELET_BINS];
    let centres: Vec<f64> =
        (0..WAVELET_BINS).map(|i| f64::from((i as f32 + 0.5) * (100.0 / WAVELET_BINS as f64) as f32)).collect();
    let mut scratch = BoxFilterScratch::default();
    let mut energy = Plane::zeros((h, w));
    for (level, &scale_w) in PV4_WAVELET_SCALE_WEIGHTS.iter().enumerate() {
        let smooth = atrous_smooth(&x, level as u32);
        let d = &x - &smooth;
        let g = guide.get_or_insert_with(|| smooth.clone());
        if level >= WAVELET_ESTIMATED {
            profile.iter_mut().for_each(|v| *v *= 0.5);
        } else {
            profile = match profiles.and_then(|p| p.get(level)) {
                Some(p) => *p,
                None => noise_profile(&d, g),
            };
        }
        let fp: Vec<f64> = profile.iter().map(|&v| f64::from(v)).collect();
        let squares = d.mapv(|v| v * v);
        box_into_1(&squares, &mut energy, 5, &mut scratch);
        let lam_l = lam * scale_w;
        Zip::indexed(&mut out).and(&d).and(&energy).and(&*g).par_for_each(|(y, xi), o, &dv, &e, &gv| {
            let xm = xi.saturating_sub(1);
            let xp = (xi + 1).min(w - 1);
            let ym = y.saturating_sub(1);
            let yp = (y + 1).min(h - 1);
            let gx = smooth[[y, xp]] - smooth[[y, xm]];
            let gy = smooth[[yp, xi]] - smooth[[ym, xi]];
            let signal = e + 0.65 * 0.25 * (gx * gx + gy * gy);
            let sigma = interp(f64::from(gv), &centres, &fp) as f32 * 1.25;
            let threshold = lam_l * sigma * sigma;
            let w_snr = signal / (signal + threshold + 1e-12);
            let inv = 1.0 - w_snr;
            let gain = (w_snr * w_snr) / (w_snr + 0.55 * inv * inv);
            *o += dv * gain;
        });
        x = smooth;
    }
    out + &x
}

/// Port of luma/processing.py `luma_noise_reduction` (detail_version 1 and 2): a bilateral filter of L*
/// (diameter `2·round(3·pixel_scale)+1`), blended by the slider strength.
pub fn luma_noise_reduction(lightness: &Plane, amount: f64, pixel_scale: f64) -> Plane {
    let strength = amount / 100.0;
    let diameter = 2 * (3.0 * pixel_scale).round_ties_even() as i32 + 1;
    let filtered =
        cv::bilateral_filter(lightness, diameter, 2.0 + strength * 16.0, (1.0 + strength * 3.0) * pixel_scale);
    let keep = (1.0 - strength) as f32;
    let take = strength as f32;
    let mut out = lightness.to_owned();
    Zip::from(&mut out).and(&filtered).par_for_each(|o, &f| *o = *o * keep + f * take);
    out
}
