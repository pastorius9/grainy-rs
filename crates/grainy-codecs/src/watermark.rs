//! Colour-managed text and PNG-with-alpha watermarks for export.
//!
//! Uses only fonts already bundled in the repository (`epaint_default_fonts` Ubuntu Light & Hack
//! Regular, plus the bundled Aileron Regular subset), with an optional read-only OS CJK font
//! fallback when a character is missing from the chosen bundled font.
//!
//! Every watermark colour (text sRGB or PNG embedded ICC) is transformed into the export's exact
//! output colour space — including `Display P3`, `Adobe RGB`, `ProPhoto RGB`, custom ICC profiles,
//! `Linear sRGB`, and `Linear ProPhoto` (for 32-bit HDR TIFF and 10-bit PQ AVIF).

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use ab_glyph::{Font, FontRef, FontVec, GlyphId, PxScale, ScaleFont};
use grainy_core::export::{Watermark, WatermarkAnchor, WatermarkFont, WatermarkKind};
use grainy_core::Image;

use crate::{codec, invalid, ColorManager, ColorModel, Profile, Result};

const AILERON_SUBSET: &[u8] = include_bytes!("../../grainy-mcp/assets/pillow-default-font.ttf");
const MAX_WATERMARK_PNG_BYTES: u64 = 32 * 1024 * 1024;
const MAX_WATERMARK_PIXELS: usize = 64_000_000;

fn bundled_font(font: WatermarkFont) -> Result<FontRef<'static>> {
    let bytes = match font {
        WatermarkFont::Sans => epaint_default_fonts::UBUNTU_LIGHT,
        WatermarkFont::Clean => AILERON_SUBSET,
        WatermarkFont::Mono => epaint_default_fonts::HACK_REGULAR,
    };
    FontRef::try_from_slice(bytes).map_err(codec)
}

fn ubuntu_fallback() -> Option<FontRef<'static>> {
    FontRef::try_from_slice(epaint_default_fonts::UBUNTU_LIGHT).ok()
}

/// Read `OS/2` upright regular weight face index from a `.ttc` font collection (mirrors `grainy-app/src/fonts.rs`).
fn regular_face_index(bytes: &[u8]) -> u32 {
    if !bytes.starts_with(b"ttcf") {
        return 0;
    }
    let u16_at = |at: usize| bytes.get(at..at + 2).map(|b| u16::from_be_bytes([b[0], b[1]]));
    let u32_at = |at: usize| bytes.get(at..at + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
    let count = u32_at(8).unwrap_or(0).min(1024);
    for idx in 0..count {
        let Some(start) = u32_at(12 + 4 * idx as usize).map(|o| o as usize) else { continue };
        let tables = u16_at(start + 4).unwrap_or(0) as usize;
        let os2 = (0..tables)
            .map(|t| start + 12 + 16 * t)
            .find(|&rec| bytes.get(rec..rec + 4) == Some(b"OS/2".as_slice()))
            .and_then(|rec| u32_at(rec + 8));
        if let Some(os2) = os2.map(|o| o as usize) {
            if let (Some(weight), Some(sel)) = (u16_at(os2 + 4), u16_at(os2 + 62)) {
                if weight == 400 && (sel & 1 == 0) {
                    return idx;
                }
            }
        }
    }
    0
}

fn system_cjk_fallback() -> Option<&'static FontVec> {
    static FALLBACK: OnceLock<Option<FontVec>> = OnceLock::new();
    FALLBACK
        .get_or_init(|| {
            let mut candidates: Vec<PathBuf> = Vec::new();
            if cfg!(target_os = "windows") {
                let windir =
                    std::env::var_os("WINDIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
                candidates.push(windir.join("Fonts").join("malgun.ttf"));
            } else if cfg!(target_os = "macos") {
                candidates.push(PathBuf::from("/System/Library/Fonts/AppleSDGothicNeo.ttc"));
                candidates.push(PathBuf::from("/System/Library/Fonts/Supplemental/AppleGothic.ttf"));
            } else {
                for folder in
                    ["/usr/share/fonts/opentype/noto", "/usr/share/fonts/noto-cjk", "/usr/share/fonts/google-noto-cjk"]
                {
                    candidates.push(PathBuf::from(folder).join("NotoSansCJK-Regular.ttc"));
                }
                candidates.push(PathBuf::from("/usr/share/fonts/truetype/nanum/NanumGothic.ttf"));
            }
            for path in candidates {
                if let Ok(bytes) = std::fs::read(&path) {
                    let index = regular_face_index(&bytes);
                    if let Ok(font) = FontVec::try_from_vec_and_index(bytes, index) {
                        return Some(font);
                    }
                }
            }
            None
        })
        .as_ref()
}

/// Convert a single sRGB 8-bit colour into the target export colour space (SDR ICC or HDR linear).
fn convert_text_color(rgb: [u8; 3], target_profile: &str, cms: &impl ColorManager) -> Result<[f32; 3]> {
    let srgb = [f32::from(rgb[0]) / 255.0, f32::from(rgb[1]) / 255.0, f32::from(rgb[2]) / 255.0];
    let src_icc = cms.profile_bytes(&Profile::Named("sRGB".into()))?;
    let dst_icc = cms.profile_bytes(&Profile::Named(target_profile.into()))?;
    let pixel = Image::from_shape_vec((1, 1, 3), srgb.to_vec()).map_err(codec)?;
    let converted = cms.convert_unconditional(&pixel, ColorModel::Rgb, &src_icc, &dst_icc)?;
    let out = [converted[[0, 0, 0]], converted[[0, 0, 1]], converted[[0, 0, 2]]];
    Ok(out.map(|v| v.max(0.0)))
}

/// Compute top-left `(x, y)` placement of a `(wm_w, wm_h)` overlay on a `(photo_w, photo_h)` image.
pub fn anchor_origin(
    photo_w: usize,
    photo_h: usize,
    wm_w: usize,
    wm_h: usize,
    anchor: WatermarkAnchor,
    inset_px: usize,
) -> (usize, usize) {
    let max_x = photo_w.saturating_sub(wm_w);
    let max_y = photo_h.saturating_sub(wm_h);
    let x = match anchor {
        WatermarkAnchor::TopLeft | WatermarkAnchor::MiddleLeft | WatermarkAnchor::BottomLeft => inset_px.min(max_x),
        WatermarkAnchor::TopCenter | WatermarkAnchor::Center | WatermarkAnchor::BottomCenter => max_x / 2,
        WatermarkAnchor::TopRight | WatermarkAnchor::MiddleRight | WatermarkAnchor::BottomRight => {
            max_x.saturating_sub(inset_px)
        }
    };
    let y = match anchor {
        WatermarkAnchor::TopLeft | WatermarkAnchor::TopCenter | WatermarkAnchor::TopRight => inset_px.min(max_y),
        WatermarkAnchor::MiddleLeft | WatermarkAnchor::Center | WatermarkAnchor::MiddleRight => max_y / 2,
        WatermarkAnchor::BottomLeft | WatermarkAnchor::BottomCenter | WatermarkAnchor::BottomRight => {
            max_y.saturating_sub(inset_px)
        }
    };
    (x, y)
}

enum GlyphFont<'a> {
    Ref(&'a FontRef<'a>),
    Owned(&'static FontVec),
}

impl GlyphFont<'_> {
    fn px_scale(&self, pixel_height: f32) -> PxScale {
        match self {
            Self::Ref(f) => {
                let upem = f.units_per_em().filter(|u| u.is_finite() && *u > 0.0).unwrap_or(1000.0);
                PxScale::from(pixel_height * f.height_unscaled() / upem)
            }
            Self::Owned(f) => {
                let upem = f.units_per_em().filter(|u| u.is_finite() && *u > 0.0).unwrap_or(1000.0);
                PxScale::from(pixel_height * f.height_unscaled() / upem)
            }
        }
    }

    fn ascent(&self, scale: PxScale) -> f32 {
        match self {
            Self::Ref(f) => f.as_scaled(scale).ascent(),
            Self::Owned(f) => f.as_scaled(scale).ascent(),
        }
    }

    fn descent(&self, scale: PxScale) -> f32 {
        match self {
            Self::Ref(f) => f.as_scaled(scale).descent(),
            Self::Owned(f) => f.as_scaled(scale).descent(),
        }
    }

    fn h_advance(&self, scale: PxScale, id: GlyphId) -> f32 {
        match self {
            Self::Ref(f) => f.as_scaled(scale).h_advance(id),
            Self::Owned(f) => f.as_scaled(scale).h_advance(id),
        }
    }

    fn kern(&self, scale: PxScale, prev: GlyphId, cur: GlyphId) -> f32 {
        match self {
            Self::Ref(f) => f.as_scaled(scale).kern(prev, cur),
            Self::Owned(f) => f.as_scaled(scale).kern(prev, cur),
        }
    }

    fn outline_glyph(&self, glyph: ab_glyph::Glyph) -> Option<ab_glyph::OutlinedGlyph> {
        match self {
            Self::Ref(f) => f.outline_glyph(glyph),
            Self::Owned(f) => f.outline_glyph(glyph),
        }
    }
}

fn pick_font<'a>(
    ch: char,
    primary: &'a FontRef<'a>,
    secondary: Option<&'a FontRef<'a>>,
    cjk: Option<&'static FontVec>,
) -> (GlyphFont<'a>, GlyphId) {
    let id = primary.glyph_id(ch);
    if id != GlyphId(0) || ch.is_whitespace() {
        return (GlyphFont::Ref(primary), id);
    }
    if let Some(sec) = secondary {
        let sid = sec.glyph_id(ch);
        if sid != GlyphId(0) {
            return (GlyphFont::Ref(sec), sid);
        }
    }
    if let Some(sys) = cjk {
        let cid = sys.glyph_id(ch);
        if cid != GlyphId(0) {
            return (GlyphFont::Owned(sys), cid);
        }
    }
    (GlyphFont::Ref(primary), id)
}

fn measure_lines(
    lines: &[&str],
    pixel_height: f32,
    primary: &FontRef<'static>,
    secondary: Option<&FontRef<'static>>,
    cjk: Option<&'static FontVec>,
) -> (f32, f32, Vec<f32>, f32, f32) {
    let primary_font = GlyphFont::Ref(primary);
    let primary_scale = primary_font.px_scale(pixel_height);
    let ascent = primary_font.ascent(primary_scale).max(pixel_height * 0.75);
    let descent = (-primary_font.descent(primary_scale)).max(pixel_height * 0.20);
    let line_height = (ascent + descent) * 1.2;
    let mut widths = Vec::with_capacity(lines.len());
    let mut max_width = 0.0_f32;
    for line in lines {
        let mut pen = 0.0_f32;
        let mut prev: Option<(&FontRef<'static>, GlyphId)> = None;
        for ch in line.chars() {
            let (font, id) = pick_font(ch, primary, secondary, cjk);
            let scale = font.px_scale(pixel_height);
            if let (GlyphFont::Ref(cur_f), Some((prev_f, prev_id))) = (&font, prev) {
                if std::ptr::eq(cur_f.font_data().as_ptr(), prev_f.font_data().as_ptr()) {
                    pen += font.kern(scale, prev_id, id);
                }
            }
            pen += font.h_advance(scale, id);
            prev = match font {
                GlyphFont::Ref(f) => Some((
                    if std::ptr::eq(f.font_data().as_ptr(), primary.font_data().as_ptr()) {
                        primary
                    } else {
                        secondary.unwrap_or(primary)
                    },
                    id,
                )),
                GlyphFont::Owned(_) => None,
            };
        }
        widths.push(pen);
        max_width = max_width.max(pen);
    }
    let total_height = if lines.is_empty() { 0.0 } else { (lines.len() - 1) as f32 * line_height + ascent + descent };
    (max_width.max(1.0), total_height.max(1.0), widths, ascent, line_height)
}

fn apply_text_watermark(
    image: &mut Image,
    wm: &Watermark,
    target_profile: &str,
    hdr: bool,
    cms: &impl ColorManager,
) -> Result<()> {
    let text = wm.text.trim();
    if text.is_empty() {
        return Err(invalid("watermark text must not be empty"));
    }
    let (h, w, _) = image.dim();
    let short_edge = w.min(h) as f64;
    let inset_px = ((f64::from(wm.inset) / 100.0) * short_edge).round() as usize;
    let max_w = w.saturating_sub(inset_px.saturating_mul(2)).max(1) as f32;
    let max_h = h.saturating_sub(inset_px.saturating_mul(2)).max(1) as f32;

    let primary = bundled_font(wm.font)?;
    let secondary = (wm.font == WatermarkFont::Clean).then(ubuntu_fallback).flatten();
    let needs_cjk = text.chars().any(|ch| {
        !ch.is_whitespace()
            && primary.glyph_id(ch) == GlyphId(0)
            && secondary.as_ref().is_none_or(|s| s.glyph_id(ch) == GlyphId(0))
    });
    let cjk = if needs_cjk { system_cjk_fallback() } else { None };
    let lines: Vec<&str> = text.lines().collect();

    let mut px_h = ((f64::from(wm.size) / 100.0) * short_edge).max(8.0) as f32;
    let (mut box_w, mut box_h, mut widths, mut ascent, mut line_h) =
        measure_lines(&lines, px_h, &primary, secondary.as_ref(), cjk);
    let pad_x = if max_w >= 3.0 { 1 } else { 0 };
    let pad_y = if max_h >= 3.0 { 1 } else { 0 };
    let fit = ((max_w - (2 * pad_x) as f32) / box_w).min((max_h - (2 * pad_y) as f32) / box_h).min(1.0);
    if fit < 1.0 {
        px_h *= fit;
        let measured = measure_lines(&lines, px_h, &primary, secondary.as_ref(), cjk);
        box_w = measured.0;
        box_h = measured.1;
        widths = measured.2;
        ascent = measured.3;
        line_h = measured.4;
    }

    let mask_w = ((box_w.ceil() as usize) + 2 * pad_x).clamp(1, max_w as usize);
    let mask_h = ((box_h.ceil() as usize) + 2 * pad_y).clamp(1, max_h as usize);
    let mut coverage = vec![0.0_f32; mask_w * mask_h];

    let align = match wm.anchor {
        WatermarkAnchor::TopLeft | WatermarkAnchor::MiddleLeft | WatermarkAnchor::BottomLeft => 0.0_f32,
        WatermarkAnchor::TopCenter | WatermarkAnchor::Center | WatermarkAnchor::BottomCenter => 0.5_f32,
        WatermarkAnchor::TopRight | WatermarkAnchor::MiddleRight | WatermarkAnchor::BottomRight => 1.0_f32,
    };

    for (line_idx, (line, &lw)) in lines.iter().zip(&widths).enumerate() {
        let mut pen = pad_x as f32 + (box_w - lw) * align;
        let baseline = pad_y as f32 + ascent + line_idx as f32 * line_h;
        let mut prev: Option<(&FontRef<'static>, GlyphId)> = None;
        for ch in line.chars() {
            let (font, id) = pick_font(ch, &primary, secondary.as_ref(), cjk);
            let scale = font.px_scale(px_h);
            if let (GlyphFont::Ref(cur_f), Some((prev_f, prev_id))) = (&font, prev) {
                if std::ptr::eq(cur_f.font_data().as_ptr(), prev_f.font_data().as_ptr()) {
                    pen += font.kern(scale, prev_id, id);
                }
            }
            let glyph = id.with_scale_and_position(scale, ab_glyph::point(pen, baseline));
            if let Some(outline) = font.outline_glyph(glyph) {
                let bounds = outline.px_bounds();
                outline.draw(|gx, gy, cov| {
                    let x = bounds.min.x.floor() as i64 + i64::from(gx);
                    let y = bounds.min.y.floor() as i64 + i64::from(gy);
                    if x >= 0 && y >= 0 && (x as usize) < mask_w && (y as usize) < mask_h {
                        let slot = &mut coverage[y as usize * mask_w + x as usize];
                        *slot = (*slot + cov).min(1.0);
                    }
                });
            }
            pen += font.h_advance(scale, id);
            prev = match font {
                GlyphFont::Ref(f) => Some((
                    if std::ptr::eq(f.font_data().as_ptr(), primary.font_data().as_ptr()) {
                        &primary
                    } else {
                        secondary.as_ref().unwrap_or(&primary)
                    },
                    id,
                )),
                GlyphFont::Owned(_) => None,
            };
        }
    }

    let linear_name = if hdr { target_profile } else { "Linear ProPhoto" };
    let ink = convert_text_color(wm.color, linear_name, cms)?;
    let opacity = wm.opacity / 100.0;
    let origin = anchor_origin(w, h, mask_w, mask_h, wm.anchor, inset_px);
    composite(image, origin, (mask_w, mask_h), target_profile, hdr, cms, |x, y| {
        let a = coverage[y * mask_w + x] * opacity;
        [ink[0] * a, ink[1] * a, ink[2] * a, a]
    })
}

/// Composite premultiplied linear-light samples. Convert only the affected rectangle,
/// and keep the exact original samples everywhere that the watermark is transparent.
fn composite(
    image: &mut Image,
    (ox, oy): (usize, usize),
    (w, h): (usize, usize),
    target: &str,
    hdr: bool,
    cms: &impl ColorManager,
    overlay: impl Fn(usize, usize) -> [f32; 4],
) -> Result<()> {
    let blend = |dst: &mut Image, dx, dy| {
        for y in 0..h {
            for x in 0..w {
                let p = overlay(x, y);
                if p[3] > 0.0 {
                    for c in 0..3 {
                        let v = &mut dst[[dy + y, dx + x, c]];
                        *v = (*v * (1.0 - p[3]) + p[c]).max(0.0);
                    }
                }
            }
        }
    };
    if hdr {
        blend(image, ox, oy);
        return Ok(());
    }
    let output = cms.profile_bytes(&Profile::Named(target.into()))?;
    let linear = cms.profile_bytes(&Profile::Named("Linear ProPhoto".into()))?;
    let region = Image::from_shape_fn((h, w, 3), |(y, x, c)| image[[oy + y, ox + x, c]]);
    let mut colors = cms.convert_unconditional(&region, ColorModel::Rgb, &output, &linear)?;
    blend(&mut colors, 0, 0);
    let encoded = cms.convert_unconditional(&colors, ColorModel::Rgb, &linear, &output)?;
    for y in 0..h {
        for x in 0..w {
            if overlay(x, y)[3] > 0.0 {
                for c in 0..3 {
                    image[[oy + y, ox + x, c]] = encoded[[y, x, c]].clamp(0.0, 1.0);
                }
            }
        }
    }
    Ok(())
}

/// Resize a premultiplied RGBA `[r*a, g*a, b*a, a]` image with bilinear/area box filtering.
fn resize_premul_rgba(src: &[f32], sw: usize, sh: usize, dw: usize, dh: usize) -> Vec<f32> {
    if sw == dw && sh == dh {
        return src.to_vec();
    }
    let scale_x = sw as f64 / dw as f64;
    let scale_y = sh as f64 / dh as f64;
    // Separable tent/box filter: when downscaling, widen support by scale to avoid aliasing.
    let filter_1d = |in_len: usize, out_len: usize, scale: f64| -> Vec<(usize, Vec<f32>)> {
        let filter_scale = scale.max(1.0);
        let support = filter_scale;
        (0..out_len)
            .map(|i| {
                let center = (i as f64 + 0.5) * scale;
                let start = ((center - support + 0.5).floor() as isize).max(0) as usize;
                let end = ((center + support + 0.5).ceil() as usize).min(in_len);
                let mut weights = Vec::with_capacity(end.saturating_sub(start));
                let mut sum = 0.0_f64;
                for x in start..end {
                    let t = ((x as f64 + 0.5 - center) / filter_scale).abs();
                    let w = (1.0 - t).max(0.0);
                    weights.push(w as f32);
                    sum += w;
                }
                if sum > 0.0 {
                    let inv = (1.0 / sum) as f32;
                    for w in &mut weights {
                        *w *= inv;
                    }
                } else if !weights.is_empty() {
                    weights[0] = 1.0;
                }
                (start, weights)
            })
            .collect()
    };
    let horiz = filter_1d(sw, dw, scale_x);
    let vert = filter_1d(sh, dh, scale_y);
    let mut temp = vec![0.0_f32; sh * dw * 4];
    for y in 0..sh {
        let s_row = &src[y * sw * 4..(y + 1) * sw * 4];
        let t_row = &mut temp[y * dw * 4..(y + 1) * dw * 4];
        for (x, (start, ws)) in horiz.iter().enumerate() {
            let mut acc = [0.0_f32; 4];
            for (i, &wt) in ws.iter().enumerate() {
                let p = (*start + i) * 4;
                acc[0] += s_row[p] * wt;
                acc[1] += s_row[p + 1] * wt;
                acc[2] += s_row[p + 2] * wt;
                acc[3] += s_row[p + 3] * wt;
            }
            t_row[x * 4..x * 4 + 4].copy_from_slice(&acc);
        }
    }
    let mut out = vec![0.0_f32; dh * dw * 4];
    for (y, (start, ws)) in vert.iter().enumerate() {
        let o_row = &mut out[y * dw * 4..(y + 1) * dw * 4];
        for (i, &wt) in ws.iter().enumerate() {
            let t_row = &temp[(*start + i) * dw * 4..(*start + i + 1) * dw * 4];
            for (dst, &val) in o_row.iter_mut().zip(t_row) {
                *dst += val * wt;
            }
        }
    }
    out
}

fn decode_watermark_png(bytes: &[u8]) -> Result<crate::DecodedBitmap> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    let info = decoder.read_header_info().map_err(codec)?;
    if u64::from(info.width) * u64::from(info.height) > MAX_WATERMARK_PIXELS as u64 {
        return Err(invalid("watermark PNG has invalid dimensions"));
    }
    crate::raster::decode_png(bytes)
}

fn apply_image_watermark(
    image: &mut Image,
    wm: &Watermark,
    target_profile: &str,
    hdr: bool,
    cms: &impl ColorManager,
) -> Result<()> {
    let path = Path::new(wm.image_path.trim());
    let file =
        std::fs::File::open(path).map_err(|e| invalid(format!("cannot open watermark PNG {}: {e}", path.display())))?;
    let meta = file.metadata().map_err(|e| invalid(format!("cannot open watermark PNG {}: {e}", path.display())))?;
    if !meta.is_file() {
        return Err(invalid(format!("watermark path is not a file: {}", path.display())));
    }
    if meta.len() > MAX_WATERMARK_PNG_BYTES {
        return Err(invalid("watermark PNG exceeds 32 MiB size limit"));
    }
    use std::io::Read as _;
    let mut bytes = Vec::with_capacity((meta.len() as usize).min(MAX_WATERMARK_PNG_BYTES as usize));
    file.take(MAX_WATERMARK_PNG_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| invalid(format!("cannot read watermark PNG {}: {e}", path.display())))?;
    if (bytes.len() as u64) > MAX_WATERMARK_PNG_BYTES {
        return Err(invalid("watermark PNG exceeds 32 MiB size limit"));
    }
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err(invalid("watermark image must be a valid PNG file"));
    }
    let decoded = decode_watermark_png(&bytes)?;
    let (sh, sw, sc) = decoded.samples.dim();
    let inv_div = 1.0 / decoded.divisor.max(1.0);
    let has_alpha = matches!(sc, 2 | 4);
    let mut alpha = vec![1.0_f32; sh * sw];
    if has_alpha {
        let a_ch = sc - 1;
        for y in 0..sh {
            for x in 0..sw {
                alpha[y * sw + x] = (decoded.samples[[y, x, a_ch]] * inv_div).clamp(0.0, 1.0);
            }
        }
    }

    // Extract colour channels normalized to [0, 1] and convert from the PNG's profile to target space.
    let color_channels = if decoded.model == ColorModel::Gray { 1 } else { 3 };
    let color_img = Image::from_shape_fn((sh, sw, color_channels), |(y, x, c)| {
        (decoded.samples[[y, x, c]] * inv_div).clamp(0.0, 1.0)
    });
    let src_profile = match decoded.profile {
        Some(ref prof) => cms.profile_bytes(prof)?,
        None => cms.profile_bytes(&Profile::Named(
            if decoded.model == ColorModel::Gray { "Gray sRGB" } else { "sRGB" }.into(),
        ))?,
    };
    let linear_name = if hdr { target_profile } else { "Linear ProPhoto" };
    let dst_profile = cms.profile_bytes(&Profile::Named(linear_name.into()))?;
    let rgb = cms.convert_unconditional(&color_img, decoded.model, &src_profile, &dst_profile)?;

    // Premultiply alpha before resampling so transparent borders never produce dark/light fringes.
    let mut premul = vec![0.0_f32; sh * sw * 4];
    for y in 0..sh {
        for x in 0..sw {
            let a = alpha[y * sw + x];
            let p = (y * sw + x) * 4;
            for c in 0..3 {
                let v = rgb[[y, x, c]];
                let v = v.max(0.0);
                premul[p + c] = v * a;
            }
            premul[p + 3] = a;
        }
    }

    let (h, w, _) = image.dim();
    let short_edge = w.min(h) as f64;
    let inset_px = ((f64::from(wm.inset) / 100.0) * short_edge).round() as usize;
    let max_w = w.saturating_sub(inset_px.saturating_mul(2)).max(1) as f64;
    let max_h = h.saturating_sub(inset_px.saturating_mul(2)).max(1) as f64;

    let desired_long = ((f64::from(wm.size) / 100.0) * short_edge).max(1.0);
    let src_long = sw.max(sh) as f64;
    let mut scale = desired_long / src_long;
    scale = scale.min(max_w / sw as f64).min(max_h / sh as f64);
    let dw = ((sw as f64 * scale).round() as usize).clamp(1, w);
    let dh = ((sh as f64 * scale).round() as usize).clamp(1, h);

    let resized = resize_premul_rgba(&premul, sw, sh, dw, dh);
    let opacity = (wm.opacity / 100.0).clamp(0.0, 1.0);
    let origin = anchor_origin(w, h, dw, dh, wm.anchor, inset_px);
    composite(image, origin, (dw, dh), target_profile, hdr, cms, |x, y| {
        let p = (y * dw + x) * 4;
        std::array::from_fn(|i| resized[p + i] * opacity)
    })
}

/// Apply a configured text or PNG-with-alpha watermark to `image` in its exact output colour space.
pub fn apply_watermark(
    image: &mut Image,
    wm: &Watermark,
    target_profile: &str,
    hdr: bool,
    cms: &impl ColorManager,
) -> Result<()> {
    if !wm.is_enabled() {
        return Ok(());
    }
    let _timing = grainy_core::timing::Span::new("export.watermark");
    wm.validate().map_err(invalid)?;
    match wm.kind {
        WatermarkKind::None => Ok(()),
        WatermarkKind::Text => apply_text_watermark(image, wm, target_profile, hdr, cms),
        WatermarkKind::Image => apply_image_watermark(image, wm, target_profile, hdr, cms),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_oversized_watermark_before_reading_pixel_data() {
        let mut header = Vec::new();
        {
            let encoder = png::Encoder::new(&mut header, 8001, 8000);
            let _writer = encoder.write_header().unwrap();
        }
        let error = decode_watermark_png(&header).err().expect("oversized header accepted");
        assert!(error.to_string().contains("watermark PNG has invalid dimensions"), "{error}");
    }
}
