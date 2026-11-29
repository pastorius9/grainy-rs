//! Port of native_gpu._detail_params/_gaussian/detail and processing's noise filters.
//! Wavelet luminance-noise statistics run on the GPU via double-float reductions (zero host readbacks).
use crate::device::{Batch, BufferSlice};
use crate::params::TileContext;
use crate::{Error, Frame, Gpu, Result};
use grainy_core::{Image, Settings};

pub(crate) const KEYS: &[&str] = &[
    "ai_denoise",
    "noise_luma",
    "noise_color",
    "dehaze",
    "texture",
    "defringe",
    "monochrome",
    "bw_mix",
    "clarity",
    "sharpen",
    "sharpen_radius",
    "sharpen_detail",
    "sharpen_mask",
    "vignette",
    "detail_version",
    "vignette_midpoint",
    "vignette_roundness",
    "vignette_feather",
    "vignette_highlights",
    "hdr",
    "wavelet_profiles",
];

pub(crate) fn gaussian(sigma: f64) -> Vec<[f32; 2]> {
    let sigma = sigma.max(0.05);
    let n = ((sigma * 8.0 + 1.0).round_ties_even() as usize) | 1;
    let r = n / 2;
    let values: Vec<f64> = (0..n)
        .map(|i| {
            let x = i as f64 - r as f64;
            (-0.5 * x * x / (sigma * sigma)).exp()
        })
        .collect();
    let sum: f64 = values.iter().sum();
    values.iter().map(|v| [(v / sum) as f32, 0.0]).collect()
}
fn constants(s: &Settings, w: usize, h: usize, scale: f64, tile: Option<TileContext>) -> Result<Option<Vec<f32>>> {
    if !scale.is_finite() || scale <= 0.0 {
        return Err(Error::Input("pixel_scale must be finite and positive".into()));
    }
    if s.bool("hdr") {
        return Ok(None);
    }
    let v4 = s.f64("detail_version") >= 4.0;
    // Bound shader loop lengths before any float-to-integer conversions or allocation.
    if scale > 32.0 || s.f64("sharpen_radius") * scale > 256.0 || (!v4 && (h.min(w) as f64 / 80.0) > 256.0) {
        return Ok(None);
    }
    let mut p = vec![0.0; 32];
    let bands: [f32; 8] = std::array::from_fn(|i| s.value("bw_mix")[i].as_f64().unwrap_or(0.) as f32);
    p.extend(bands);
    p[0] = w as f32;
    p[1] = h as f32;
    let flags = u32::from(s.bool("texture"))
        | (u32::from(s.bool("monochrome")) << 1)
        | (u32::from(s.f64("sharpen_detail") < 100.0) << 2)
        | (u32::from(s.bool("sharpen_mask")) << 3)
        | (u32::from(s.bool("defringe")) << 4)
        | (u32::from(s.f64("detail_version") >= 2.0) << 6)
        | (u32::from(v4) << 7)
        | (u32::from(bands.iter().any(|&v| v != 0.)) << 8);
    p[3] = flags as f32;
    p[4] = s.f32("texture");
    p[5] = s.f32("clarity");
    p[6] = s.f32("sharpen");
    p[7] = ((1.0 - s.f64("sharpen_detail") / 100.0) * 0.012).max(1e-6) as f32;
    p[8] = (0.002 + s.f64("sharpen_mask") / 200.0) as f32;
    p[9] = scale as f32;
    p[10] = (s.f64("vignette") / 220.0) as f32;
    p[15] = (s.f64("dehaze") / 100.0 * 0.8) as f32;
    p[16] = s.f32("defringe");
    p[17] = (scale * scale) as f32;
    p[18] = (3.0 * scale).round_ties_even() as f32;
    let (vw, vh) = tile.map_or((w, h), |t| t.full_size);
    let v = grainy_effects::vignette_shape(s, vw, vh);
    p[19] = v.round as f32;
    p[20] = v.p as f32;
    p[21] = v.scale as f32;
    p[22] = v.exponent as f32;
    p[23] = v.protect as f32;
    p[24] = v.aspect_x as f32;
    p[25] = v.aspect_y as f32;
    if let Some(tile) = tile {
        p[26] = tile.uv[0];
        p[27] = tile.uv[1];
        p[28] = tile.uv[2];
        p[29] = tile.uv[3];
    }
    if !p.iter().all(|v| v.is_finite()) {
        return Err(Error::Input("non-finite detail constants".into()));
    }
    Ok(Some(p))
}

impl Gpu {
    pub(crate) fn detail_supported(&self, s: &Settings, w: usize, h: usize, scale: f64) -> Result<bool> {
        Ok(constants(s, w, h, scale, None)?.is_some())
    }

    fn detail_pass_table(
        &self,
        batch: &mut Batch<'_>,
        source: &Frame,
        p: &[f32],
        stage: u32,
        table: &BufferSlice,
        extra: [Option<&Frame>; 4],
    ) -> Result<Frame> {
        let mut p = p.to_vec();
        p[2] = stage as f32;
        for f in extra.iter().flatten() {
            self.check_frame(f)?;
            if f.shape() != source.shape() {
                return Err(Error::Input("detail intermediate shape differs".into()));
            }
        }
        batch.dispatch_with_table(source, 3 + stage as usize, &p, table, extra.map(|f| f.map(|f| &f.buffer)))
    }

    fn detail_pass(
        &self,
        batch: &mut Batch<'_>,
        source: &Frame,
        p: &[f32],
        stage: u32,
        taps: &[[f32; 2]],
        extra: [Option<&Frame>; 4],
    ) -> Result<Frame> {
        let table = batch.stage_table(taps)?;
        self.detail_pass_table(batch, source, p, stage, &table, extra)
    }

    #[allow(clippy::too_many_arguments)]
    fn filter_with_table(
        &self,
        batch: &mut Batch<'_>,
        source: &Frame,
        p: &[f32],
        radius: usize,
        stride: usize,
        mode: u32,
        table: &BufferSlice,
    ) -> Result<Frame> {
        let mut p = p.to_vec();
        p[11] = radius as f32;
        p[14] = stride as f32;
        p[31] = mode as f32;
        if let Some(stage) = self
            .preview_box
            .filter(|_| stride == 1 && radius <= 3 && matches!(mode, 2 | 3) && source.width.max(source.height) <= 2048)
        {
            return batch.dispatch_with_table(source, stage, &p, table, [None; 4]);
        }
        let tmp = self.detail_pass_table(batch, source, &p, 0, table, [None; 4])?;
        self.detail_pass_table(batch, &tmp, &p, 1, table, [None; 4])
    }

    fn filter(&self, batch: &mut Batch<'_>, source: &Frame, p: &[f32], taps: &[[f32; 2]]) -> Result<Frame> {
        let table = batch.stage_table(taps)?;
        self.filter_with_table(batch, source, p, taps.len() / 2, 1, 0, &table)
    }

    /// Port of `native_gpu.detail_tools_on_gpu`: false when luminance-noise statistics require host reductions.
    pub fn detail_tools_on_gpu(&self, s: &Settings, pixel_scale: f64) -> bool {
        pixel_scale.is_finite()
            && pixel_scale > 0.0
            && pixel_scale <= 32.0
            && !s.bool("hdr")
            && !(s.bool("noise_luma") && (3.0 * pixel_scale).round_ties_even() > 0.0)
    }

    /// Port of `native_gpu.detail`, without grain.
    pub fn detail(&self, image: &Image, s: &Settings, pixel_scale: f64) -> Result<Option<Image>> {
        let f = self.upload(image)?;
        self.detail_frame(&f, s, pixel_scale)?.map(|f| self.readback(&f)).transpose()
    }

    /// Port of the detail slot in `native_gpu.develop_resident`; all pixel filtering and wavelet statistics stay on GPU.
    pub fn detail_frame(&self, frame: &Frame, s: &Settings, pixel_scale: f64) -> Result<Option<Frame>> {
        let mut batch = self.batch();
        let out = self.detail_in_batch(&mut batch, frame, s, pixel_scale, None)?;
        batch.submit()?;
        Ok(out)
    }

    pub(crate) fn detail_in_batch(
        &self,
        batch: &mut Batch<'_>,
        frame: &Frame,
        s: &Settings,
        pixel_scale: f64,
        tile: Option<TileContext>,
    ) -> Result<Option<Frame>> {
        self.check_frame(frame)?;
        let Some(p) = constants(s, frame.width, frame.height, pixel_scale, tile)? else {
            return Ok(None);
        };
        let v4 = s.f64("detail_version") >= 4.0;
        let none = [None; 4];
        let mut current = frame.clone();
        let ai_amount = s.f64("ai_denoise");
        if ai_amount.is_finite() && ai_amount > 0.0 {
            let (h_luma_sq, h_chroma_sq, blend) = grainy_detail::ai_denoise::params(ai_amount, pixel_scale);
            let ai_p = [frame.width as f32, frame.height as f32, -1.0 / h_luma_sq, -1.0 / h_chroma_sq, blend];
            current = batch.dispatch(&current, 44, &ai_p, &[], &[])?;
        }
        if p[18] > 0.0 && (s.bool("noise_luma") || s.bool("noise_color")) {
            current = self.detail_pass(batch, &current, &p, 6, &[], none)?;
            if s.bool("noise_color") {
                current = self.chroma(batch, &current, &p, s.f64("noise_color"), pixel_scale)?;
            }
            if s.bool("noise_luma") {
                current = if s.f64("detail_version") >= 3.0 {
                    self.wavelet(batch, &current, &p, s, pixel_scale)?
                } else {
                    self.bilateral(batch, &current, &p, s.f64("noise_luma"), pixel_scale)?
                };
            }
            current = self.detail_pass(batch, &current, &p, 8, &[], none)?;
        }
        if s.bool("dehaze") {
            let minimum = self.detail_pass(batch, &current, &p, 10, &[], none)?;
            let x = self.detail_pass(batch, &minimum, &p, 11, &[], none)?;
            let y = self.detail_pass(batch, &x, &p, 12, &[], none)?;
            if v4 {
                current = self.guided_dehaze_in_batch(batch, &current, &p, &y, pixel_scale)?;
            } else {
                current = self.detail_pass(batch, &current, &p, 13, &[], [Some(&y), None, None, None])?;
            }
        }
        let blurred = if s.bool("texture") {
            let taps = gaussian(1.3 * pixel_scale);
            if v4 {
                let luma = self.detail_pass(batch, &current, &p, 9, &[], none)?;
                let table = batch.stage_table(&taps)?;
                Some(self.filter_with_table(batch, &luma, &p, taps.len() / 2, 1, 1, &table)?)
            } else {
                Some(self.filter(batch, &current, &p, &taps)?)
            }
        } else {
            None
        };
        current = self.detail_pass(batch, &current, &p, 2, &[], [blurred.as_ref(), None, None, None])?;
        if s.bool("defringe") {
            current = self.detail_pass(batch, &current, &p, 14, &[], none)?;
        }
        if s.bool("clarity") {
            if v4 {
                current = self.local_laplacian_in_batch(batch, &current, s.f64("clarity"), pixel_scale)?;
            } else {
                let (fw, fh) = tile.map_or((frame.width, frame.height), |t| t.full_size);
                let sigma = pixel_scale.max(fh.min(fw) as f64 / 80.0);
                let taps = gaussian(sigma);
                if tile.is_some() && taps.len() / 2 > 96 {
                    return Ok(None);
                }
                let blurred = self.filter(batch, &current, &p, &taps)?;
                current = self.detail_pass(batch, &current, &p, 3, &[], [Some(&blurred), None, None, None])?;
            }
        }
        if s.bool("sharpen") {
            let sigma = s.f64("sharpen_radius") * pixel_scale;
            let taps = gaussian(sigma);
            if tile.is_some() && taps.len() / 2 > 96 {
                return Ok(None);
            }
            let blurred = self.filter(batch, &current, &p, &taps)?;
            current = self.detail_pass(batch, &current, &p, 4, &[], [Some(&blurred), None, None, None])?;
        }
        if s.bool("vignette") {
            current = self.detail_pass(batch, &current, &p, 5, &[], none)?;
        }
        Ok(Some(current))
    }

    fn guided_dehaze_in_batch(
        &self,
        batch: &mut Batch<'_>,
        current: &Frame,
        p: &[f32],
        dark: &Frame,
        pixel_scale: f64,
    ) -> Result<Frame> {
        let d = 2 * (3.0 * pixel_scale).round_ties_even().max(0.0) as usize + 1;
        let r = (d * 2).max(5);
        let wt = 1.0 / (2 * r + 1) as f32;
        let taps = batch.stage_table(&[[wt, 0.0]])?;
        let none = [None; 4];
        let packed = self.detail_pass(batch, current, p, 27, &[], [Some(dark), None, None, None])?;
        let means = self.filter_with_table(batch, &packed, p, r, 1, 2, &taps)?;
        let g2 = self.detail_pass(batch, current, p, 28, &[], none)?;
        let corr_ii = self.filter_with_table(batch, &g2, p, r, 1, 3, &taps)?;
        let coeff = self.detail_pass(batch, &means, p, 15, &[], [Some(&corr_ii), None, None, None])?;
        let mean_ab = self.filter_with_table(batch, &coeff, p, r, 1, 2, &taps)?;
        self.detail_pass(batch, current, p, 16, &[], [Some(&mean_ab), None, None, None])
    }

    fn local_laplacian_in_batch(
        &self,
        batch: &mut Batch<'_>,
        frame: &Frame,
        clarity: f64,
        pixel_scale: f64,
    ) -> Result<Frame> {
        let (w, h) = (frame.width, frame.height);
        let target = if pixel_scale > 0.6 {
            5
        } else if pixel_scale > 0.3 {
            4
        } else {
            3
        };
        let mut min_dim = w.min(h);
        let mut levels = 0usize;
        while min_dim >= 8 && levels < target {
            min_dim = min_dim.div_ceil(2);
            levels += 1;
        }
        if levels == 0 || clarity == 0.0 {
            return Ok(frame.clone());
        }

        // Pyramid level dimensions: dims[0] = (w, h), ..., dims[levels].
        let mut dims = Vec::with_capacity(levels + 1);
        let (mut cw, mut ch) = (w, h);
        dims.push((cw, ch));
        for _ in 0..levels {
            cw = cw.div_ceil(2);
            ch = ch.div_ceil(2);
            dims.push((cw, ch));
        }

        // Allocate 1-channel pyramid buffers for G[0..=levels], R[0..=levels], tmp_h[0..levels], L_out[0..levels].
        let mut g_pyr = Vec::with_capacity(levels + 1);
        let mut r_pyr = Vec::with_capacity(levels + 1);
        let mut tmp_h = Vec::with_capacity(levels);
        let mut l_out = Vec::with_capacity(levels);
        for (l, &(lw, lh)) in dims.iter().enumerate() {
            g_pyr.push(batch.alloc_plane(lw * lh)?);
            r_pyr.push(batch.alloc_plane(lw * lh)?);
            if l < levels {
                let (nw, _) = dims[l + 1];
                tmp_h.push(batch.alloc_plane(nw * lh)?);
                l_out.push(batch.alloc_plane(lw * lh)?);
            }
        }

        // 0: extract_luma(frame) -> g_pyr[0]
        batch.laplacian_dispatch(0, &frame.buffer, None, None, &g_pyr[0], &[w as f32, h as f32], w, h)?;
        // Build Gaussian pyramid G[1..=levels]
        for l in 0..levels {
            let (lw, lh) = dims[l];
            let (nw, nh) = dims[l + 1];
            batch.laplacian_dispatch(
                2,
                &g_pyr[l],
                None,
                None,
                &tmp_h[l],
                &[lw as f32, lh as f32, nw as f32, nh as f32],
                nw,
                lh,
            )?;
            batch.laplacian_dispatch(
                3,
                &tmp_h[l],
                None,
                None,
                &g_pyr[l + 1],
                &[nw as f32, lh as f32, nw as f32, nh as f32],
                nw,
                nh,
            )?;
        }

        // Fast Local Laplacian accumulation across K = 8 reference luminance levels.
        const K: usize = 8;
        let k_max = (K - 1) as f32;
        let boost = (clarity.clamp(-100.0, 100.0) / 100.0 * 0.85) as f32;
        let sigma_r = 0.14_f32;
        let inv_2s2 = 1.0 / (2.0 * sigma_r * sigma_r);
        for k in 0..K {
            let gk = k as f32 / k_max;
            batch.laplacian_dispatch(
                1,
                &g_pyr[0],
                None,
                None,
                &r_pyr[0],
                &[w as f32, h as f32, gk, boost, inv_2s2],
                w,
                h,
            )?;
            for l in 0..levels {
                let (lw, lh) = dims[l];
                let (nw, nh) = dims[l + 1];
                batch.laplacian_dispatch(
                    2,
                    &r_pyr[l],
                    None,
                    None,
                    &tmp_h[l],
                    &[lw as f32, lh as f32, nw as f32, nh as f32],
                    nw,
                    lh,
                )?;
                batch.laplacian_dispatch(
                    3,
                    &tmp_h[l],
                    None,
                    None,
                    &r_pyr[l + 1],
                    &[nw as f32, lh as f32, nw as f32, nh as f32],
                    nw,
                    nh,
                )?;
            }
            for l in 0..levels {
                let (lw, lh) = dims[l];
                let (nw, nh) = dims[l + 1];
                batch.laplacian_dispatch(
                    4,
                    &g_pyr[l],
                    Some(&r_pyr[l]),
                    Some(&r_pyr[l + 1]),
                    &l_out[l],
                    &[lw as f32, lh as f32, nw as f32, nh as f32, k as f32, k_max],
                    lw,
                    lh,
                )?;
            }
        }

        // Collapse output Laplacian pyramid bottom-up into r_pyr[0] (reusing r_pyr as scratch).
        let mut cur = g_pyr[levels].clone();
        for l in (0..levels).rev() {
            let (sw, sh) = dims[l + 1];
            let (dw, dh) = dims[l];
            batch.laplacian_dispatch(
                5,
                &cur,
                Some(&l_out[l]),
                None,
                &r_pyr[l],
                &[sw as f32, sh as f32, dw as f32, dh as f32],
                dw,
                dh,
            )?;
            cur = r_pyr[l].clone();
        }

        let out = batch.alloc_frame(w, h)?;
        batch.laplacian_dispatch(
            6,
            &frame.buffer,
            Some(&g_pyr[0]),
            Some(&cur),
            &out.buffer,
            &[w as f32, h as f32],
            w,
            h,
        )?;
        Ok(out)
    }

    fn chroma(&self, batch: &mut Batch<'_>, lab: &Frame, p: &[f32], amount: f64, scale: f64) -> Result<Frame> {
        let strength = (amount / 50.0).clamp(0.0, 2.0);
        let r = ((2.0 + 14.0 * strength) * scale).round_ties_even().max(1.0) as usize;
        let taps = batch.stage_table(&[[1.0 / (2 * r + 1) as f32, 0.0]])?;
        let none = [None; 4];
        let mut p = p.to_vec();
        p[7] = (0.0005 + 0.02 * strength) as f32;
        p[8] = 8.0 * p[7];
        p[13] = (2.0 * strength).min(1.0) as f32;
        let guide = self.detail_pass(batch, lab, &p, 17, &[], none)?;
        let means = self.filter_with_table(batch, &guide, &p, r, 1, 2, &taps)?;
        let products = self.detail_pass(batch, &guide, &p, 18, &[], none)?;
        let products = self.filter_with_table(batch, &products, &p, r, 1, 2, &taps)?;
        let squares = self.detail_pass(batch, &guide, &p, 19, &[], none)?;
        let squares = self.filter_with_table(batch, &squares, &p, r, 1, 2, &taps)?;
        p[12] = 0.0;
        let i1 = self.detail_pass(batch, &means, &p, 20, &[], [Some(&products), Some(&squares), None, None])?;
        p[12] = 1.0;
        let i2 = self.detail_pass(batch, &means, &p, 20, &[], [Some(&products), Some(&squares), None, None])?;
        let mut current = lab.clone();
        for channel in [1.0, 2.0] {
            p[12] = channel;
            let d = self.detail_pass(batch, &current, &p, 21, &[], [Some(&guide), None, None, None])?;
            let d = self.filter_with_table(batch, &d, &p, r, 1, 2, &taps)?;
            let e = self.detail_pass(batch, &current, &p, 22, &[], [Some(&guide), None, None, None])?;
            let e = self.filter_with_table(batch, &e, &p, r, 1, 3, &taps)?;
            let k = self.detail_pass(batch, &means, &p, 23, &[], [Some(&d), Some(&e), Some(&i1), Some(&i2)])?;
            let b = self.detail_pass(batch, &means, &p, 24, &[], [Some(&k), Some(&d), None, None])?;
            let k = self.filter_with_table(batch, &k, &p, r, 1, 2, &taps)?;
            let b = self.filter_with_table(batch, &b, &p, r, 1, 3, &taps)?;
            current = self.detail_pass(batch, &current, &p, 25, &[], [Some(&guide), Some(&k), Some(&b), None])?;
        }
        Ok(current)
    }

    fn bilateral(&self, batch: &mut Batch<'_>, lab: &Frame, p: &[f32], amount: f64, scale: f64) -> Result<Frame> {
        // Legacy bilateral mode reads back extrema to build the exact OpenCV float LUT.
        batch.flush()?;
        let host = self.readback(lab)?;
        let mut min = f32::INFINITY;
        let mut max = f32::NEG_INFINITY;
        for pixel in host.lanes(ndarray::Axis(2)) {
            min = min.min(pixel[0]);
            max = max.max(pixel[0]);
        }
        if (max - min).abs() < f32::EPSILON {
            return Ok(lab.clone());
        }
        let strength = amount / 100.0;
        let sigma_color = (2.0 + strength * 16.0).max(1e-10);
        let sigma_space = ((1.0 + strength * 3.0) * scale).max(1e-10);
        let index_scale = 4096.0 / (max - min);
        let mut table = Vec::new();
        for i in 0..4098 {
            let value = i as f64 / f64::from(index_scale);
            table.push([(-0.5 * value * value / (sigma_color * sigma_color)).exp() as f32, 0.0]);
        }
        let offset = table.len();
        let r = (3.0 * scale).round_ties_even().max(1.0) as i32;
        for y in -r..=r {
            for x in -r..=r {
                let d = (x * x + y * y) as f64;
                if d > (r * r) as f64 {
                    continue;
                }
                table.push([y as f32, x as f32]);
                table.push([(-0.5 * d / (sigma_space * sigma_space)).exp() as f32, 0.0]);
            }
        }
        let mut p = p.to_vec();
        p[13] = strength as f32;
        p[28] = index_scale;
        p[29] = offset as f32;
        p[30] = ((table.len() - offset) / 2) as f32;
        self.detail_pass(batch, lab, &p, 7, &table, [None; 4])
    }

    fn wavelet(&self, batch: &mut Batch<'_>, lab: &Frame, p: &[f32], s: &Settings, scale: f64) -> Result<Frame> {
        let none = [None; 4];
        let mut p = p.to_vec();
        p[26] = ((s.f64("noise_luma") / 100.0 * 3.0).powi(2) * scale) as f32;
        let mut current = self.detail_pass(batch, lab, &p, 26, &[], none)?;
        let mut profile = [0f32; 8];
        let profiles = s.value("wavelet_profiles").as_array();
        if let Some(profiles) = profiles {
            if profiles.len() != 3
                || profiles.iter().any(|r| {
                    r.as_array().is_none_or(|a| {
                        a.len() != 8 || a.iter().any(|v| v.as_f64().is_none_or(|v| !(v as f32).is_finite()))
                    })
                })
            {
                return Err(Error::Input("wavelet_profiles must be 3 x 8 numbers".into()));
            }
        }
        let gpu_profile = if profiles.is_none() { Some(batch.alloc_profile()) } else { None };
        let wavelet_taps = BufferSlice::entire(&self.wavelet_taps);
        let box2_taps = BufferSlice::entire(&self.box2_taps);
        for level in 0..5 {
            p[27] = level as f32;
            let step = 1usize << level;
            let smooth = self.filter_with_table(batch, &current, &p, 2, step, 1, &wavelet_taps)?;
            let energy = self.detail_pass(batch, &current, &p, 29, &[], [Some(&smooth), None, None, None])?;
            let table_slice = if let Some(profile_buf) = &gpu_profile {
                if level < 3 {
                    batch.reduce_noise_profile(&energy, profile_buf)?;
                } else {
                    batch.halve_noise_profile(profile_buf)?;
                }
                BufferSlice::entire(profile_buf)
            } else {
                let profiles = profiles.unwrap();
                if level < 3 {
                    for (i, v) in profile.iter_mut().enumerate() {
                        *v = profiles[level][i].as_f64().unwrap_or(0.0) as f32;
                    }
                } else {
                    for v in &mut profile {
                        *v *= 0.5;
                    }
                }
                let table: Vec<_> = profile.iter().map(|&v| [v, 0.0]).collect();
                batch.stage_table(&table)?
            };
            let energy = self.filter_with_table(batch, &energy, &p, 2, 1, 3, &box2_taps)?;
            current = self.detail_pass_table(
                batch,
                &current,
                &p,
                30,
                &table_slice,
                [Some(&smooth), Some(&energy), None, None],
            )?;
        }
        self.detail_pass(batch, lab, &p, 31, &[], [Some(&current), None, None, None])
    }
}

#[cfg(test)]
fn noise_profile(residual: &Image) -> [f32; 8] {
    let count = residual.dim().0 * residual.dim().1;
    let mean = residual.lanes(ndarray::Axis(2)).into_iter().map(|p| f64::from(p[1].abs())).sum::<f64>() / count as f64;
    let limit = (2.5 * mean) as f32;
    let mut sums = [0f64; 8];
    let mut counts = [0usize; 8];
    for p in residual.lanes(ndarray::Axis(2)) {
        let bin = ((p[2] * 0.08) as i32).clamp(0, 7) as usize;
        sums[bin] += f64::from(p[1].abs().min(limit));
        counts[bin] += 1;
    }
    let overall = sums.iter().sum::<f64>() / count as f64;
    let minimum = 256.max(count / 2000);
    std::array::from_fn(|i| if counts[i] > minimum { (sums[i] / counts[i] as f64) as f32 } else { overall as f32 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_preview_boxes_match_separate_float_passes_at_edges() {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let Ok(adapter) = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            ..Default::default()
        })) else {
            return;
        };
        let (device, queue) = pollster::block_on(
            adapter.request_device(&wgpu::DeviceDescriptor { required_limits: adapter.limits(), ..Default::default() }),
        )
        .unwrap();
        let gpu = Gpu::from_shared(&adapter, device, queue).unwrap();
        assert!(gpu.preview_box.is_some());
        for (w, h) in [(1, 2), (35, 19)] {
            let image =
                Image::from_shape_fn((h, w, 3), |(y, x, c)| ((x * 379 + y * 271 + c * 43) % 997) as f32 / 27.3 - 18.);
            let input = gpu.upload(&image).unwrap();
            for radius in 1..=3 {
                for mode in [2, 3] {
                    let mut batch = gpu.batch();
                    let mut p = [0.; 32];
                    p[0] = w as f32;
                    p[1] = h as f32;
                    p[11] = radius as f32;
                    p[14] = 1.;
                    p[31] = mode as f32;
                    let table = batch.stage_table(&[[1. / (2 * radius + 1) as f32, 0.]]).unwrap();
                    let rows = gpu.detail_pass_table(&mut batch, &input, &p, 0, &table, [None; 4]).unwrap();
                    let reference = gpu.detail_pass_table(&mut batch, &rows, &p, 1, &table, [None; 4]).unwrap();
                    let fused = gpu.filter_with_table(&mut batch, &input, &p, radius, 1, mode, &table).unwrap();
                    batch.submit().unwrap();
                    let expected = gpu.readback(&reference).unwrap();
                    let actual = gpu.readback(&fused).unwrap();
                    for ((y, x, c), value) in expected.indexed_iter() {
                        if mode == 2 || c == 0 {
                            assert_eq!(actual[[y, x, c]].to_bits(), value.to_bits(), "{w}x{h} r={radius} mode={mode}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn gaussian_matches_oracle() {
        let case = grainy_testkit::Case::open("gpu", "gaussian");
        for (i, sigma) in case.json()["sigmas"].as_array().unwrap().iter().enumerate() {
            let kernel = super::gaussian(sigma.as_f64().unwrap());
            let actual = ndarray::Array1::from_iter(kernel.iter().map(|p| p[0]));
            grainy_testkit::assert_close(&actual, &case.array(&format!("kernel_{i}")), 1e-7, "gaussian taps");
        }
    }

    #[test]
    fn gpu_noise_profile_matches_cpu_f64_reduction() {
        let Some(gpu) = Gpu::with_adapter(crate::AdapterKind::Hardware).expect("GPU init") else {
            return;
        };
        for (h, w) in [(1, 1), (1, 9), (9, 1), (160, 240), (683, 1024)] {
            let energy = Image::from_shape_fn((h, w, 3), |(y, x, c)| match c {
                0 => 0.0,
                1 => (((x * 37 + y * 91) % 1009) as f32 / 1009.0 - 0.5) * 14.0,
                _ => ((x * 13 + y * 29) % 101) as f32,
            });
            let expected = noise_profile(&energy);
            let frame = gpu.upload(&energy).unwrap();
            let mut batch = gpu.batch();
            let profile = batch.alloc_profile();
            batch.reduce_noise_profile(&frame, &profile).unwrap();
            batch.submit().unwrap();
            let got = gpu.readback_profile(&profile).unwrap();
            for i in 0..8 {
                let diff = (got[i] - expected[i]).abs();
                assert!(diff < 1e-5, "{h}x{w} bin {i}: gpu={} cpu={} diff={diff}", got[i], expected[i]);
            }
        }
    }

    #[test]
    fn pv4_structure_adaptive_denoise_gpu_matches_cpu_and_beats_v3() {
        let Some(gpu) = Gpu::with_adapter(crate::AdapterKind::Hardware).expect("GPU init") else {
            return;
        };
        let (h, w) = (160, 240);
        // Synthetic high-ISO scene: flat noisy left/right halves separated by a crisp vertical edge.
        let image = Image::from_shape_fn((h, w, 3), |(y, x, c)| {
            let base = if x < w / 2 { 0.22 } else { 0.72 };
            let hash = ((x.wrapping_mul(73856093) ^ y.wrapping_mul(19349663) ^ c.wrapping_mul(83492791)) % 1009) as f32
                / 1009.0
                - 0.5;
            (base + hash * 0.14).clamp(0.0, 1.0)
        });
        let mut s4 = grainy_core::defaults();
        s4.set("detail_version", serde_json::json!(4));
        s4.set("noise_luma", serde_json::json!(65.0));
        s4.set("noise_color", serde_json::json!(25.0));
        let cpu_v4 = grainy_detail::develop_detail(&image, &s4, 1.0).unwrap();
        let gpu_v4 = gpu.detail(&image, &s4, 1.0).unwrap().expect("GPU PV4 denoise");
        let max_diff = cpu_v4.iter().zip(gpu_v4.iter()).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
        assert!(max_diff < 5e-4, "PV4 denoise GPU vs CPU max diff {max_diff}");

        // Compare flat-region noise variance & edge gradient preservation vs v3.
        let mut s3 = s4.clone();
        s3.set("detail_version", serde_json::json!(3));
        let cpu_v3 = grainy_detail::develop_detail(&image, &s3, 1.0).unwrap();
        let flat_std = |img: &Image| -> f64 {
            let vals: Vec<f64> =
                (20..h - 20).flat_map(|y| (20..w / 2 - 20).map(move |x| f64::from(img[[y, x, 0]]))).collect();
            let mean = vals.iter().sum::<f64>() / vals.len() as f64;
            (vals.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / vals.len() as f64).sqrt()
        };
        let edge_contrast = |img: &Image| -> f64 {
            (20..h - 20).map(|y| f64::from((img[[y, w / 2 + 1, 0]] - img[[y, w / 2 - 2, 0]]).abs())).sum::<f64>()
                / (h - 40) as f64
        };
        let std_raw = flat_std(&image);
        let std_v3 = flat_std(&cpu_v3);
        let std_v4 = flat_std(&cpu_v4);
        let edge_v3 = edge_contrast(&cpu_v3);
        let edge_v4 = edge_contrast(&cpu_v4);
        assert!(std_v4 < std_v3 && std_v4 < std_raw * 0.45, "std raw={std_raw:.4} v3={std_v3:.4} v4={std_v4:.4}");
        assert!(edge_v4 >= edge_v3 * 0.99, "edge contrast v3={edge_v3:.4} v4={edge_v4:.4}");
    }

    #[test]
    fn phase6_ai_denoise_gpu_matches_cpu() {
        let Some(gpu) = Gpu::with_adapter(crate::AdapterKind::Hardware).expect("GPU init") else {
            return;
        };
        let (h, w) = (64, 96);
        let image = Image::from_shape_fn((h, w, 3), |(y, x, c)| {
            let base = if x < w / 2 { 0.25 } else { 0.78 };
            let hash = ((x.wrapping_mul(73856093) ^ y.wrapping_mul(19349663) ^ c.wrapping_mul(83492791)) % 1009) as f32
                / 1009.0
                - 0.5;
            (base + hash * 0.14).clamp(0.0, 1.0)
        });
        let mut s = grainy_core::defaults();
        s.set("ai_denoise", serde_json::json!(70.0));
        let mut resident = crate::Resident::new(&gpu, &image).unwrap();
        let frame = gpu.develop_resident(&mut resident, &grainy_core::defaults(), 1.).unwrap().unwrap();
        let before = gpu.readback(&frame).unwrap();
        let frame = gpu.develop_resident(&mut resident, &s, 1.).unwrap().unwrap();
        assert_ne!(before, gpu.readback(&frame).unwrap());
        let cpu = grainy_detail::develop_detail(&image, &s, 1.0).unwrap();
        let gpu_out = gpu.detail(&image, &s, 1.0).unwrap().expect("GPU AI denoise");
        let max_diff = cpu.iter().zip(gpu_out.iter()).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
        assert!(max_diff < 2e-5, "AI denoise GPU vs CPU max diff {max_diff}");
    }
}
