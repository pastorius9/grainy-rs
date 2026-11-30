use std::io::Cursor;
use std::path::Path;

use grainy_codecs::{
    export_image, load_image, ExportFormat, ExportOptions, LoadOptions, OutputSharpen, SharpenAmount, SharpenMedia,
    SizeLimit, TiffCompression, Watermark, WatermarkAnchor, WatermarkFont, WatermarkKind,
};
use grainy_core::Image;
use grainy_engine::files::{export_photo, Cms, ExportRequest};
use serde_json::{Map, Value};
use tempfile::tempdir;

fn write_png_rgb(path: &Path, w: u32, h: u32, pixels: &[u8]) {
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, w, h);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().unwrap();
        writer.write_image_data(pixels).unwrap();
    }
    std::fs::write(path, out).unwrap();
}

fn write_png_rgba(path: &Path, w: u32, h: u32, pixels: &[u8], icc: Option<&[u8]>) {
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, w, h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().unwrap();
        if let Some(icc) = icc {
            use std::io::Write;
            let mut zip = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            zip.write_all(icc).unwrap();
            let mut payload = b"Test\0\0".to_vec();
            payload.extend(zip.finish().unwrap());
            writer.write_chunk(png::chunk::ChunkType(*b"iCCP"), &payload).unwrap();
        }
        writer.write_image_data(pixels).unwrap();
    }
    std::fs::write(path, out).unwrap();
}

fn gradient_source(path: &Path, w: u32, h: u32) {
    let mut rgb = vec![0u8; (w * h * 3) as usize];
    for y in 0..h {
        for x in 0..w {
            let i = ((y * w + x) * 3) as usize;
            rgb[i] = ((x * 255) / w.max(1)) as u8;
            rgb[i + 1] = ((y * 255) / h.max(1)) as u8;
            rgb[i + 2] = (((x + y) * 127) / (w + h).max(1)) as u8;
        }
    }
    write_png_rgb(path, w, h, &rgb);
}

fn textured_source(path: &Path, w: u32, h: u32) {
    let mut rgb = vec![0u8; (w * h * 3) as usize];
    let mut state = 0x9e37_79b9_u32;
    for y in 0..h {
        for x in 0..w {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            let i = ((y * w + x) * 3) as usize;
            rgb[i] = ((state & 0xff) ^ ((x * 3) & 0xff)) as u8;
            rgb[i + 1] = (((state >> 8) & 0xff) ^ ((y * 5) & 0xff)) as u8;
            rgb[i + 2] = (((state >> 16) & 0xff) ^ (((x ^ y) * 7) & 0xff)) as u8;
        }
    }
    write_png_rgb(path, w, h, &rgb);
}

#[test]
fn tiff_compression_round_trips_losslessly_for_8_and_16_bit_rgb_and_gray() {
    let dir = tempdir().unwrap();
    let cms = Cms::for_loading();

    // Test regular size, width=1 edge case, and multi-strip (> 1 MiB) RGB & Gray, 8- and 16-bit.
    let cases: [(&str, usize, usize, ExportFormat, bool); 6] = [
        ("rgb8", 160, 120, ExportFormat::Tiff8, false),
        ("gray8", 160, 120, ExportFormat::Tiff8, true),
        ("rgb16", 160, 120, ExportFormat::Tiff16, false),
        ("gray16", 160, 120, ExportFormat::Tiff16, true),
        ("narrow16", 1, 64, ExportFormat::Tiff16, false),
        ("multistrip16", 512, 420, ExportFormat::Tiff16, false),
    ];

    for (name, w, h, format, gray) in cases {
        let img = Image::from_shape_fn((h, w, 3), |(y, x, c)| {
            let base = ((x as f32 * 0.7 + y as f32 * 0.3) / (w + h) as f32).clamp(0.0, 1.0);
            if gray {
                base
            } else {
                (base * 0.7 + c as f32 * 0.12 + ((x * 13 + y * 7) % 19) as f32 * 0.002).clamp(0.0, 1.0)
            }
        });

        let mut uncompressed_samples = None;
        let mut uncompressed_len = 0usize;

        for compression in [TiffCompression::None, TiffCompression::Lzw, TiffCompression::Zip] {
            let out = dir.path().join(format!("{name}_{}.tif", compression.as_str()));
            let opts =
                ExportOptions { format, grayscale: gray, tiff_compression: compression, ..ExportOptions::default() };
            export_image(&img, "", &out, &opts, &cms).unwrap();

            let file_bytes = std::fs::read(&out).unwrap();
            let mut dec = tiff::decoder::Decoder::new(Cursor::new(&file_bytes)).unwrap();
            let comp_tag = dec.get_tag_u32(tiff::tags::Tag::Compression).unwrap();
            let pred_tag = dec.get_tag_u32(tiff::tags::Tag::Predictor).ok();
            match compression {
                TiffCompression::None => {
                    assert_eq!(comp_tag, 1, "{name} None compression tag");
                    assert!(pred_tag.is_none() || pred_tag == Some(1));
                }
                TiffCompression::Lzw => {
                    assert_eq!(comp_tag, 5, "{name} LZW compression tag");
                    assert_eq!(pred_tag, Some(2), "{name} LZW horizontal predictor tag");
                }
                TiffCompression::Zip => {
                    assert_eq!(comp_tag, 8, "{name} ZIP/Deflate compression tag");
                    assert_eq!(pred_tag, Some(2), "{name} ZIP horizontal predictor tag");
                }
            }

            // Decode through both `tiff::decoder` and Grainy's own `load_image` (exercises `tiff_lzw_uncompressed`!).
            let raw_decoded = dec.read_image().unwrap();
            let loaded = load_image(&out, &LoadOptions::default(), &cms).unwrap();
            assert_eq!(loaded.pixels.dim(), (h, w, 3));

            let sample_bytes: Vec<u16> = match raw_decoded {
                tiff::decoder::DecodingResult::U8(v) => v.into_iter().map(u16::from).collect(),
                tiff::decoder::DecodingResult::U16(v) => v,
                other => panic!("unexpected TIFF sample format for {name}: {other:?}"),
            };

            if let Some(ref baseline) = uncompressed_samples {
                assert_eq!(&sample_bytes, baseline, "{name} {compression:?} must be bit-for-bit lossless");
                if w >= 160 {
                    assert!(
                        file_bytes.len() < uncompressed_len,
                        "{name} {compression:?} ({}) should be smaller than uncompressed ({uncompressed_len})",
                        file_bytes.len()
                    );
                }
            } else {
                uncompressed_samples = Some(sample_bytes);
                uncompressed_len = file_bytes.len();
            }

            // Also verify Grainy's own loader reproduces exact pixel values across compressions.
            let out_none = dir.path().join(format!("{name}_none.tif"));
            let loaded_none = load_image(&out_none, &LoadOptions::default(), &cms).unwrap();
            let max_diff =
                loaded.pixels.iter().zip(loaded_none.pixels.iter()).map(|(a, b)| (a - b).abs()).fold(0.0_f32, f32::max);
            assert!(max_diff <= 1e-6, "{name} {compression:?} load_image round-trip drifted by {max_diff}");
        }
    }

    // Reject TIFF compression on non-integer TIFF formats.
    let img = Image::from_elem((8, 8, 3), 0.5_f32);
    let err = export_image(
        &img,
        "",
        dir.path().join("bad.tif"),
        &ExportOptions {
            format: ExportFormat::TiffHdr32,
            hdr_enabled: true,
            tiff_compression: TiffCompression::Zip,
            ..ExportOptions::default()
        },
        &cms,
    )
    .unwrap_err();
    assert!(err.to_string().contains("TIFF compression"));
}

#[test]
fn jpeg_file_size_limit_hits_target_and_refuses_impossible_limit_without_writing() {
    let dir = tempdir().unwrap();
    let src = dir.path().join("textured.png");
    textured_source(&src, 512, 384);
    let settings = Map::new();

    // First export at Q100 to establish unconstrained size.
    let q100 = dir.path().join("q100.jpg");
    export_photo(&src, &q100, &settings, &ExportRequest { quality: 100.0, ..ExportRequest::default() }).unwrap();
    let q100_size = std::fs::metadata(&q100).unwrap().len() as usize;

    // Choose a realistic mid target well below Q100 but above Q10.
    let q10 = dir.path().join("q10.jpg");
    export_photo(&src, &q10, &settings, &ExportRequest { quality: 10.0, ..ExportRequest::default() }).unwrap();
    let q10_size = std::fs::metadata(&q10).unwrap().len() as usize;
    assert!(q10_size + 10_000 < q100_size, "expected spread between Q10 ({q10_size}) and Q100 ({q100_size})");

    let target_kb = ((q10_size + q100_size) / 2 / 1024) as u32;
    let limited = dir.path().join("limited.jpg");
    let mut user_meta = Map::new();
    user_meta.insert("copyright".into(), Value::String("Grainy Test".into()));
    export_photo(
        &src,
        &limited,
        &settings,
        &ExportRequest {
            quality: 95.0,
            max_file_size_kb: Some(target_kb),
            keep_metadata: true,
            user_metadata: user_meta,
            keywords: "test, export".into(),
            ..ExportRequest::default()
        },
    )
    .unwrap();
    let limited_size = std::fs::metadata(&limited).unwrap().len() as usize;
    assert!(
        limited_size <= (target_kb as usize) * 1024,
        "limited JPEG ({limited_size} B) exceeded {} B",
        (target_kb as usize) * 1024
    );
    assert!(
        limited_size > q10_size,
        "binary search should pick a higher quality than Q10 ({limited_size} <= {q10_size})"
    );
    let decoded = load_image(&limited, &LoadOptions::default(), &Cms::for_loading()).unwrap();
    assert_eq!(decoded.pixels.dim(), (384, 512, 3));

    // Impossible 1 KB target: must return a clear error and NOT write any file.
    let impossible = dir.path().join("impossible.jpg");
    let err = export_photo(
        &src,
        &impossible,
        &settings,
        &ExportRequest { max_file_size_kb: Some(1), ..ExportRequest::default() },
    )
    .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("1 KB") && msg.contains("cannot be met"), "unexpected error: {msg}");
    assert!(!impossible.exists(), "must not write an oversized file when size limit cannot be met");
}

#[test]
fn output_sharpening_runs_after_resize_and_orders_strengths_in_export() {
    let dir = tempdir().unwrap();
    let src = dir.path().join("edge.png");
    let (w, h) = (320u32, 240u32);
    let mut rgb = vec![0u8; (w * h * 3) as usize];
    for y in 0..h {
        for x in 0..w {
            let v = if x < w / 2 { 64u8 } else { 192u8 };
            let i = ((y * w + x) * 3) as usize;
            rgb[i] = v;
            rgb[i + 1] = v;
            rgb[i + 2] = v;
        }
    }
    write_png_rgb(&src, w, h, &rgb);
    let settings = Map::new();

    let edge_step = |path: &Path| -> f32 {
        let loaded = load_image(path, &LoadOptions::default(), &Cms::for_loading()).unwrap();
        let (lh, lw, _) = loaded.pixels.dim();
        assert_eq!((lw, lh), (160, 120));
        (loaded.pixels[[lh / 2, lw / 2, 1]] - loaded.pixels[[lh / 2, lw / 2 - 1, 1]]).abs()
    };

    let off_path = dir.path().join("off.png");
    export_photo(
        &src,
        &off_path,
        &settings,
        &ExportRequest {
            format: ExportFormat::Png16,
            longest: Some(SizeLimit::Longest(160)),
            ..ExportRequest::default()
        },
    )
    .unwrap();
    let c_off = edge_step(&off_path);

    for media in [SharpenMedia::Screen, SharpenMedia::GlossyPaper, SharpenMedia::MattePaper] {
        let mut contrasts = Vec::new();
        for amount in [SharpenAmount::Low, SharpenAmount::Standard, SharpenAmount::High] {
            let p = dir.path().join(format!("{}_{}.png", media.as_str(), amount.as_str()));
            export_photo(
                &src,
                &p,
                &settings,
                &ExportRequest {
                    format: ExportFormat::Png16,
                    longest: Some(SizeLimit::Longest(160)),
                    output_sharpen: OutputSharpen { media, amount, resolution_ppi: 300 },
                    ..ExportRequest::default()
                },
            )
            .unwrap();
            contrasts.push(edge_step(&p));
        }
        assert!(
            c_off < contrasts[0] && contrasts[0] < contrasts[1] && contrasts[1] < contrasts[2],
            "{media:?}: off={c_off} low={} std={} high={}",
            contrasts[0],
            contrasts[1],
            contrasts[2]
        );
    }
}

#[test]
fn watermark_placement_and_colour_are_accurate_across_sdr_wide_gamut_and_hdr() {
    let dir = tempdir().unwrap();
    let src = dir.path().join("dark.png");
    let (w, h) = (320u32, 240u32);
    // Uniform dark-gray photo so watermark ink pixels stand out unambiguously.
    write_png_rgb(&src, w, h, &vec![20u8; (w * h * 3) as usize]);
    let settings = Map::new();

    // 1. Placement check: TopLeft vs BottomRight with pure sRGB red `#FF0000`.
    let wm_base = Watermark {
        kind: WatermarkKind::Text,
        text: "████".into(),
        anchor: WatermarkAnchor::TopLeft,
        inset: 4.0,
        size: 15.0,
        opacity: 100.0,
        color: [255, 0, 0],
        font: WatermarkFont::Mono,
        ..Watermark::default()
    };

    for (anchor, expect_top, expect_left) in
        [(WatermarkAnchor::TopLeft, true, true), (WatermarkAnchor::BottomRight, false, false)]
    {
        let out = dir.path().join(format!("place_{}.png", anchor.as_str()));
        let mut wm = wm_base.clone();
        wm.anchor = anchor;
        export_photo(
            &src,
            &out,
            &settings,
            &ExportRequest { format: ExportFormat::Png16, watermark: wm, ..ExportRequest::default() },
        )
        .unwrap();
        let decoded = grainy_codecs::decode_bitmap(&out, &LoadOptions::default()).unwrap();
        let inv = 1.0 / decoded.divisor;
        let mut top_left_hits = 0usize;
        let mut bot_right_hits = 0usize;
        for y in 0..h as usize {
            for x in 0..w as usize {
                let r = decoded.samples[[y, x, 0]] * inv;
                let g = decoded.samples[[y, x, 1]] * inv;
                if r > 0.85 && g < 0.15 {
                    if y < (h as usize) / 2 && x < (w as usize) / 2 {
                        top_left_hits += 1;
                    }
                    if y >= (h as usize) / 2 && x >= (w as usize) / 2 {
                        bot_right_hits += 1;
                    }
                }
            }
        }
        if expect_top && expect_left {
            assert!(top_left_hits > 100 && bot_right_hits == 0, "TL={top_left_hits} BR={bot_right_hits}");
        } else {
            assert!(bot_right_hits > 100 && top_left_hits == 0, "TL={top_left_hits} BR={bot_right_hits}");
        }
    }

    // 2. Colour management across sRGB, Display P3, Adobe RGB, ProPhoto RGB:
    // Use solid red PNG watermark so we have guaranteed 100% opaque interior pixels.
    let wm_png = dir.path().join("red_logo.png");
    let mut rgba = vec![0u8; 40 * 40 * 4];
    for y in 0..40 {
        for x in 0..40 {
            let i = (y * 40 + x) * 4;
            if (4..36).contains(&x) && (4..36).contains(&y) {
                rgba[i] = 255;
                rgba[i + 1] = 0;
                rgba[i + 2] = 0;
                rgba[i + 3] = 255;
            } else {
                // Fully transparent border around the red block.
                rgba[i] = 0;
                rgba[i + 1] = 255;
                rgba[i + 2] = 0;
                rgba[i + 3] = 0;
            }
        }
    }
    write_png_rgba(&wm_png, 40, 40, &rgba, None);

    let img_wm = Watermark {
        kind: WatermarkKind::Image,
        image_path: wm_png.to_string_lossy().into_owned(),
        anchor: WatermarkAnchor::Center,
        inset: 2.0,
        size: 30.0,
        opacity: 100.0,
        ..Watermark::default()
    };

    for space in ["sRGB", "Display P3", "Adobe RGB", "ProPhoto RGB"] {
        let out = dir.path().join(format!("wm_{}.tif", space.replace(' ', "_")));
        export_photo(
            &src,
            &out,
            &settings,
            &ExportRequest {
                format: ExportFormat::Tiff16,
                color_space: space.into(),
                watermark: img_wm.clone(),
                ..ExportRequest::default()
            },
        )
        .unwrap();

        // Check raw encoded values differ from raw sRGB [1, 0, 0] in wider spaces (proves CMS actually ran!),
        // AND when loaded back into Linear sRGB through Grainy's CMS, all 4 spaces produce the SAME linear red [1, 0, 0]!
        let raw = grainy_codecs::decode_bitmap(&out, &LoadOptions::default()).unwrap();
        let inv = 1.0 / raw.divisor;
        let cx = (w / 2) as usize;
        let cy = (h / 2) as usize;
        let raw_rgb = [raw.samples[[cy, cx, 0]] * inv, raw.samples[[cy, cx, 1]] * inv, raw.samples[[cy, cx, 2]] * inv];
        if space == "Display P3" {
            // sRGB red inside Display P3 has significant green channel (~0.20) and R < 0.95.
            assert!(
                raw_rgb[0] < 0.95 && raw_rgb[1] > 0.12,
                "Display P3 watermark was not colour-managed: raw={raw_rgb:?}"
            );
        }
        let loaded = load_image(&out, &LoadOptions::default(), &Cms::for_loading()).unwrap();
        let lin = [loaded.pixels[[cy, cx, 0]], loaded.pixels[[cy, cx, 1]], loaded.pixels[[cy, cx, 2]]];
        assert!(
            (lin[0] - 1.0).abs() < 0.02 && lin[1].abs() < 0.02 && lin[2].abs() < 0.02,
            "{space} round-trip linear red drifted: {lin:?}"
        );
        // Transparent outer region must leave background dark gray untouched.
        let bg = [loaded.pixels[[4, 4, 0]], loaded.pixels[[4, 4, 1]], loaded.pixels[[4, 4, 2]]];
        assert!(bg[0] < 0.02 && bg[1] < 0.02 && bg[2] < 0.02, "{space} transparent border leaked: {bg:?}");
    }

    // 2b. PNG watermark with an embedded Display P3 ICC profile exported into sRGB:
    // A pure Display P3 green [0, 1, 0] is slightly outside sRGB, and a mid Display P3 red [0.8, 0.2, 0.15]
    // maps to a different sRGB triplet than raw [0.8, 0.2, 0.15].
    let p3_icc = grainy_cms::profile("Display P3").unwrap().bytes().to_vec();
    let p3_png = dir.path().join("p3_logo.png");
    let mut p3_rgba = vec![0u8; 32 * 32 * 4];
    for px in p3_rgba.as_chunks_mut::<4>().0 {
        *px = [204, 51, 38, 255]; // [0.8, 0.2, 0.15] in Display P3
    }
    write_png_rgba(&p3_png, 32, 32, &p3_rgba, Some(&p3_icc));
    let p3_out = dir.path().join("wm_p3_into_srgb.tif");
    export_photo(
        &src,
        &p3_out,
        &settings,
        &ExportRequest {
            format: ExportFormat::Tiff16,
            color_space: "sRGB".into(),
            watermark: Watermark {
                kind: WatermarkKind::Image,
                image_path: p3_png.to_string_lossy().into_owned(),
                anchor: WatermarkAnchor::Center,
                inset: 2.0,
                size: 30.0,
                opacity: 100.0,
                ..Watermark::default()
            },
            ..ExportRequest::default()
        },
    )
    .unwrap();
    let p3_raw = grainy_codecs::decode_bitmap(&p3_out, &LoadOptions::default()).unwrap();
    let p3_inv = 1.0 / p3_raw.divisor;
    let p3_srgb_r = p3_raw.samples[[(h / 2) as usize, (w / 2) as usize, 0]] * p3_inv;
    let p3_srgb_g = p3_raw.samples[[(h / 2) as usize, (w / 2) as usize, 1]] * p3_inv;
    // Display P3 [0.8, 0.2, 0.15] converts to sRGB with noticeably higher R (~0.87) and lower G (~0.09).
    assert!(
        p3_srgb_r > 0.84 && p3_srgb_g < 0.14,
        "embedded P3 PNG watermark was not converted into sRGB: R={p3_srgb_r} G={p3_srgb_g}"
    );

    // 3. HDR exports: TIFF HDR 32-bit (Linear sRGB & Linear ProPhoto) and AVIF HDR 10-bit.
    let prev_hdr = grainy_core::settings::hdr_feature();
    grainy_core::settings::set_hdr_feature(true);
    for working_space in ["sRGB", "ProPhoto"] {
        let mut hdr_settings = Map::new();
        hdr_settings.insert("hdr".into(), Value::Bool(true));
        hdr_settings.insert("working_space".into(), Value::String(working_space.into()));

        let hdr_tif = dir.path().join(format!("wm_hdr_{working_space}.tif"));
        export_photo(
            &src,
            &hdr_tif,
            &hdr_settings,
            &ExportRequest { format: ExportFormat::TiffHdr32, watermark: img_wm.clone(), ..ExportRequest::default() },
        )
        .unwrap();
        // Load back into Linear sRGB — regardless of Linear sRGB vs Linear ProPhoto working space,
        // the sRGB red watermark must decode to linear [1.0, 0.0, 0.0]!
        let loaded = load_image(&hdr_tif, &LoadOptions::default(), &Cms::for_loading()).unwrap();
        let cx = (w / 2) as usize;
        let cy = (h / 2) as usize;
        let lin = [loaded.pixels[[cy, cx, 0]], loaded.pixels[[cy, cx, 1]], loaded.pixels[[cy, cx, 2]]];
        assert!(
            (lin[0] - 1.0).abs() < 0.03 && lin[1].abs() < 0.03 && lin[2].abs() < 0.03,
            "HDR {working_space} watermark linear red drifted: {lin:?}"
        );

        let hdr_avif = dir.path().join(format!("wm_hdr_{working_space}.avif"));
        export_photo(
            &src,
            &hdr_avif,
            &hdr_settings,
            &ExportRequest { format: ExportFormat::AvifHdr, watermark: img_wm.clone(), ..ExportRequest::default() },
        )
        .unwrap();
        assert!(std::fs::metadata(&hdr_avif).unwrap().len() > 100);
    }
    grainy_core::settings::set_hdr_feature(prev_hdr);

    // 4. All 3 bundled text fonts render cleanly without error.
    for font in WatermarkFont::ALL {
        let out = dir.path().join(format!("font_{}.png", font.as_str()));
        let wm = Watermark {
            kind: WatermarkKind::Text,
            text: "Grainy © 2026".into(),
            font,
            opacity: 85.0,
            size: 10.0,
            ..Watermark::default()
        };
        export_photo(
            &src,
            &out,
            &settings,
            &ExportRequest { format: ExportFormat::Png, watermark: wm, ..ExportRequest::default() },
        )
        .unwrap();
        let loaded = load_image(&out, &LoadOptions::default(), &Cms::for_loading()).unwrap();
        let max_px = loaded.pixels.iter().copied().fold(0.0_f32, f32::max);
        assert!(max_px > 0.5, "bundled font {font:?} rendered no visible pixels");
    }
}

#[test]
fn overwrite_policy_replaces_earlier_export_but_always_protects_source() {
    use grainy_platform::export_safety::{InMemoryReceiptStore, OverwriteGuard};
    use std::collections::HashSet;
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

    let dir = tempdir().unwrap();
    let src = dir.path().join("original.png");
    gradient_source(&src, 64, 48);
    let original_bytes = std::fs::read(&src).unwrap();
    let settings = Map::new();
    let receipts = Arc::new(InMemoryReceiptStore::new());
    let replace_guard =
        Arc::new(OverwriteGuard::new(HashSet::new(), HashSet::new(), HashSet::new(), true, Some(receipts.clone())));
    let write_guard = Arc::new(OverwriteGuard::disallow(Some(receipts)));

    // Even with allow_replace=true, overwriting the source file MUST fail and leave it untouched.
    let err = export_photo(
        &src,
        &src,
        &settings,
        &ExportRequest {
            format: ExportFormat::Png,
            overwrite_guard: Some(replace_guard.clone()),
            ..ExportRequest::default()
        },
    )
    .unwrap_err();
    assert!(err.to_string().contains("원본"), "expected original-protection error, got: {err}");
    assert_eq!(std::fs::read(&src).unwrap(), original_bytes);

    // Unproven third-party file MUST NOT be overwritten even when allow_replace=true.
    let foreign = dir.path().join("foreign.jpg");
    std::fs::write(&foreign, b"NOT_GRAINY_EXPORT").unwrap();
    let err = export_photo(
        &src,
        &foreign,
        &settings,
        &ExportRequest { quality: 95.0, overwrite_guard: Some(replace_guard.clone()), ..ExportRequest::default() },
    )
    .unwrap_err();
    assert!(err.to_string().contains("no Grainy export record"), "got: {err}");
    assert_eq!(std::fs::read(&foreign).unwrap(), b"NOT_GRAINY_EXPORT");

    // Non-source destination written by Grainy: fails when overwrite is disallowed, succeeds when verified.
    let out = dir.path().join("exported.jpg");
    export_photo(
        &src,
        &out,
        &settings,
        &ExportRequest { quality: 60.0, overwrite_guard: Some(write_guard), ..ExportRequest::default() },
    )
    .unwrap();
    let first_bytes = std::fs::read(&out).unwrap();

    assert!(export_photo(&src, &out, &settings, &ExportRequest { quality: 95.0, ..ExportRequest::default() }).is_err());
    assert_eq!(std::fs::read(&out).unwrap(), first_bytes);

    export_photo(
        &src,
        &out,
        &settings,
        &ExportRequest { quality: 95.0, overwrite_guard: Some(replace_guard.clone()), ..ExportRequest::default() },
    )
    .unwrap();
    let replaced_bytes = std::fs::read(&out).unwrap();
    assert!(replaced_bytes.len() > first_bytes.len(), "verified overwrite should replace earlier export");

    // Impossible JPEG size-limit failure MUST leave the existing verified export completely intact.
    let err = export_photo(
        &src,
        &out,
        &settings,
        &ExportRequest {
            quality: 95.0,
            max_file_size_kb: Some(1),
            overwrite_guard: Some(replace_guard.clone()),
            ..ExportRequest::default()
        },
    );
    if err.is_err() {
        assert_eq!(std::fs::read(&out).unwrap(), replaced_bytes);
    }

    // Cancelled export MUST leave the existing verified export completely intact.
    let cancel = AtomicBool::new(true);
    let err = grainy_engine::files::export_photo_with_cancel(
        &src,
        &out,
        &settings,
        &ExportRequest { quality: 50.0, overwrite_guard: Some(replace_guard.clone()), ..ExportRequest::default() },
        Some(&cancel),
    )
    .unwrap_err();
    assert!(matches!(err, grainy_engine::files::Error::Cancelled), "got: {err}");
    assert_eq!(std::fs::read(&out).unwrap(), replaced_bytes);

    // Watermark PNG input MUST never be overwritten even if it somehow had a receipt.
    let wm_png = dir.path().join("logo.png");
    export_photo(
        &src,
        &wm_png,
        &settings,
        &ExportRequest {
            format: ExportFormat::Png,
            overwrite_guard: Some(replace_guard.clone()),
            ..ExportRequest::default()
        },
    )
    .unwrap();
    let wm_bytes = std::fs::read(&wm_png).unwrap();
    let wm = Watermark {
        kind: grainy_codecs::WatermarkKind::Image,
        image_path: wm_png.to_string_lossy().into_owned(),
        ..Watermark::default()
    };
    let err = export_photo(
        &src,
        &wm_png,
        &settings,
        &ExportRequest {
            format: ExportFormat::Png,
            watermark: wm,
            overwrite_guard: Some(replace_guard.clone()),
            ..ExportRequest::default()
        },
    )
    .unwrap_err();
    assert!(err.to_string().contains("input file used by this export"), "got: {err}");
    assert_eq!(std::fs::read(&wm_png).unwrap(), wm_bytes);

    // External modification of `out` MUST refuse subsequent overwrite and keep user's bytes.
    std::fs::write(&out, b"EXTERNALLY_EDITED").unwrap();
    let err = export_photo(
        &src,
        &out,
        &settings,
        &ExportRequest { quality: 80.0, overwrite_guard: Some(replace_guard), ..ExportRequest::default() },
    )
    .unwrap_err();
    assert!(err.to_string().contains("changed after Grainy exported it"), "got: {err}");
    assert_eq!(std::fs::read(&out).unwrap(), b"EXTERNALLY_EDITED");
}

#[test]
fn text_watermark_fits_the_last_glyph_on_a_small_photo() {
    let dir = tempdir().unwrap();
    let black = Image::zeros((32, 64, 3));
    let render = |last: char| {
        let out = dir.path().join(format!("{last}.png"));
        let opts = ExportOptions {
            format: ExportFormat::Png16,
            watermark: Watermark {
                kind: WatermarkKind::Text,
                font: WatermarkFont::Mono,
                text: format!("{}{last}", "I".repeat(100)),
                opacity: 100.0,
                inset: 0.0,
                ..Watermark::default()
            },
            ..ExportOptions::default()
        };
        export_image(&black, "", &out, &opts, &Cms::for_loading()).unwrap();
        grainy_codecs::decode_bitmap(&out, &LoadOptions::default()).unwrap().samples
    };
    assert_ne!(render('I'), render('W'));
}

#[test]
fn translucent_watermark_blends_in_linear_light_in_each_output_space() {
    let dir = tempdir().unwrap();
    let mark = dir.path().join("half.png");
    write_png_rgba(&mark, 1, 1, &[255, 255, 255, 128], None);
    let black = Image::zeros((16, 16, 3));
    let cms = Cms::for_loading();
    for space in ["sRGB", "Adobe RGB", "ProPhoto RGB", "Display P3"] {
        let out = dir.path().join(format!("{space}.tif"));
        let opts = ExportOptions {
            format: ExportFormat::Tiff16,
            color_space: space.into(),
            watermark: Watermark {
                kind: WatermarkKind::Image,
                image_path: mark.to_string_lossy().into_owned(),
                anchor: WatermarkAnchor::Center,
                opacity: 100.0,
                size: 50.0,
                ..Watermark::default()
            },
            ..ExportOptions::default()
        };
        export_image(&black, "", &out, &opts, &cms).unwrap();
        let loaded = load_image(&out, &LoadOptions::default(), &cms).unwrap();
        for c in 0..3 {
            let actual = loaded.pixels[[8, 8, c]];
            assert!((actual - 128.0 / 255.0).abs() < 0.002, "{space}: {actual}");
        }
    }
}

#[test]
fn options_off_export_matches_default_byte_for_byte() {
    let dir = tempdir().unwrap();
    let src = dir.path().join("sample.png");
    gradient_source(&src, 96, 72);
    let settings = Map::new();
    let mut meta = Map::new();
    meta.insert("artist".into(), Value::String("pastorius9".into()));

    let out_a = dir.path().join("a.jpg");
    let out_b = dir.path().join("b.jpg");
    let req_a = ExportRequest {
        keep_metadata: true,
        user_metadata: meta.clone(),
        keywords: "film, test".into(),
        ..ExportRequest::default()
    };
    let req_b = ExportRequest {
        keep_metadata: true,
        user_metadata: meta,
        keywords: "film, test".into(),
        tiff_compression: TiffCompression::None,
        max_file_size_kb: None,
        output_sharpen: OutputSharpen::default(),
        watermark: Watermark::default(),
        overwrite_guard: None,
        ..ExportRequest::default()
    };
    export_photo(&src, &out_a, &settings, &req_a).unwrap();
    export_photo(&src, &out_b, &settings, &req_b).unwrap();
    assert_eq!(std::fs::read(&out_a).unwrap(), std::fs::read(&out_b).unwrap());
}
