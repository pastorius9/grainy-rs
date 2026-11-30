use crate::metadata::{get, u32_at};
use crate::pixels::box_bytes;
use crate::{
    codec, invalid, validate, ColorManager, ColorModel, Metadata, OutputSharpen, OverwriteGuard, OverwriteRefusal,
    Profile, Result, SizeLimit, TiffCompression, Watermark, WatermarkKind,
};
use grainy_core::Image;
use grainy_platform::export_safety::{
    insert_protected_path, preflight_file, same_target_path, write_export_bytes, ExportWriteError,
};
use rayon::prelude::*;
use std::{
    borrow::Cow,
    io::{Cursor, Write},
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

/// Formats accepted by the developed-pixel port of `luma/engine.py export_image`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportFormat {
    /// JPEG, quality converted to integer, 4:4:4 subsampling.
    Jpeg,
    /// 8-bit PNG.
    Png,
    /// 16-bit RGB PNG.
    Png16,
    /// Uncompressed 8-bit TIFF.
    Tiff8,
    /// Uncompressed 16-bit TIFF.
    Tiff16,
    /// Scene-linear float32 TIFF; requires hdr_enabled and a linear input buffer.
    TiffHdr32,
    /// AVIF, 8-bit 4:4:4, speed 6.
    Avif,
    /// 10-bit Rec.2100 PQ AVIF, from scene-linear working RGB.
    AvifHdr,
    /// JPEG XL with sRGB samples and an ICC profile.
    JpegXl,
}
/// Options for the file-writing portion of `luma/engine.py export_image`.
#[derive(Clone, Debug)]
pub struct ExportOptions {
    /// Encoder and output bit depth.
    pub format: ExportFormat,
    /// Oracle quality; JPEG and AVIF use its integer part.
    pub quality: f64,
    /// Optional downscaling box or longest edge.
    pub longest: Option<SizeLimit>,
    /// Working space of the supplied developed, sRGB-curve-encoded pixels.
    pub working_space: String,
    /// Destination oracle ICC name, or a filename supported by the injected CMS.
    pub color_space: String,
    /// Copy source EXIF and write user metadata blocks.
    pub keep_metadata: bool,
    /// User metadata overrides.
    pub user_metadata: Metadata,
    /// Comma-separated IPTC/XMP keywords.
    pub keywords: String,
    /// Detect a neutral sRGB output and use one channel for supported formats.
    pub grayscale: bool,
    /// Fixed TPDF noise for 8-bit outputs only.
    pub dither: bool,
    /// HDR opt-in; input pixels for TiffHdr32 must already be scene-linear.
    pub hdr_enabled: bool,
    /// Encode mathematically lossless JPEG XL.
    pub jxl_lossless: bool,
    /// Use eight-bit samples for JPEG XL (sixteen by default).
    pub jxl_8bit: bool,
    /// Use the standard sRGB declaration from the original 16-bit lossless exporter.
    /// Leave false when the caller supplies a specific ICC profile to embed.
    pub jxl_standard_srgb: bool,
    /// Lossless TIFF compression for 8-bit and 16-bit TIFF files (default: uncompressed).
    pub tiff_compression: TiffCompression,
    /// Optional maximum JPEG file size in KiB (1 KiB = 1024 bytes).
    pub max_file_size_kb: Option<u32>,
    /// Post-resize output sharpening (off by default).
    pub output_sharpen: OutputSharpen,
    /// Colour-managed text or PNG-with-alpha watermark (off by default).
    pub watermark: Watermark,
    /// Shared overwrite authorization and receipt context. `None` forbids overwriting any existing file.
    pub overwrite_guard: Option<Arc<OverwriteGuard>>,
}
impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            format: ExportFormat::Jpeg,
            quality: 95.,
            longest: None,
            working_space: "sRGB".into(),
            color_space: "sRGB".into(),
            keep_metadata: false,
            user_metadata: Metadata::new(),
            keywords: String::new(),
            grayscale: false,
            dither: false,
            hdr_enabled: false,
            jxl_lossless: false,
            jxl_8bit: false,
            jxl_standard_srgb: false,
            tiff_compression: TiffCompression::None,
            max_file_size_kb: None,
            output_sharpen: OutputSharpen::default(),
            watermark: Watermark::default(),
            overwrite_guard: None,
        }
    }
}

#[allow(clippy::too_many_arguments)] // The codec's dimensions, mode and three independent metadata blocks.
fn encode_png(
    pixels: &[u8],
    w: u32,
    h: u32,
    gray: bool,
    sixteen: bool,
    icc: &[u8],
    exif: Option<&[u8]>,
    xmp: Option<&[u8]>,
) -> Result<Vec<u8>> {
    let _timing = grainy_core::timing::Span::new("export.png_encode");
    let mut data = Vec::with_capacity(pixels.len() / 2 + 4096);
    {
        let mut encoder = png::Encoder::new(&mut data, w, h);
        encoder.set_color(if gray { png::ColorType::Grayscale } else { png::ColorType::Rgb });
        encoder.set_depth(if sixteen { png::BitDepth::Sixteen } else { png::BitDepth::Eight });
        if sixteen {
            // PNG16 export is a lossless pixel contract, not a compressed-byte contract.
            // Fast (fdeflate) avoids the dominant balanced-DEFLATE cost on camera exports.
            encoder.set_compression(png::Compression::Fast);
        } else {
            // Adaptive filtering with DEFLATE level 4 keeps 8-bit PNG sizes within ~1.4% of
            // Balanced (level 6) while avoiding most of level 6's encoding cost.
            encoder.set_filter(png::Filter::Adaptive);
            encoder.set_deflate_compression(png::DeflateCompression::Level(4));
        }
        let mut writer = encoder.write_header().map_err(codec)?;
        let mut zip = flate2::write::ZlibEncoder::new(vec![], flate2::Compression::new(6));
        zip.write_all(icc)?;
        let mut payload = b"Luma color\0\0".to_vec();
        payload.extend(zip.finish()?);
        writer.write_chunk(png::chunk::ChunkType(*b"iCCP"), &payload).map_err(codec)?;
        if let Some(exif) = exif {
            writer
                .write_chunk(png::chunk::ChunkType(*b"eXIf"), exif.strip_prefix(b"Exif\0\0").unwrap_or(exif))
                .map_err(codec)?;
        }
        if let Some(xmp) = xmp {
            let mut payload = b"XML:com.adobe.xmp\0\0\0\0\0".to_vec();
            payload.extend(xmp);
            writer.write_chunk(png::chunk::ChunkType(*b"iTXt"), &payload).map_err(codec)?;
        }
        writer.write_image_data(pixels).map_err(codec)?;
        writer.finish().map_err(codec)?;
    }
    Ok(data)
}
fn encode_jpeg(
    pixels: &[u8],
    w: u32,
    h: u32,
    gray: bool,
    quality: f64,
    icc: &[u8],
    exif: Option<&[u8]>,
) -> Result<Vec<u8>> {
    crate::jpeg::encode(pixels, w, h, gray, quality, icc, exif)
}
struct Blocks<'a> {
    icc: &'a [u8],
    exif: Option<&'a [u8]>,
    xmp: Option<&'a [u8]>,
    iptc: Option<&'a [u8]>,
}
fn encode_tiff<T: tiff::encoder::colortype::ColorType>(
    pixels: &[T::Inner],
    w: u32,
    h: u32,
    b: &Blocks<'_>,
    compression: TiffCompression,
    allow_predictor: bool,
) -> Result<Vec<u8>>
where
    [T::Inner]: tiff::encoder::TiffValue,
{
    let cap = std::mem::size_of_val(pixels).saturating_add(b.icc.len()).saturating_add(65536);
    let mut cursor = Cursor::new(Vec::with_capacity(cap));
    {
        let mut tiff = tiff::encoder::TiffEncoder::new(&mut cursor).map_err(codec)?;
        let mut tiff = match compression {
            TiffCompression::None => tiff,
            TiffCompression::Lzw => {
                tiff = tiff.with_compression(tiff::encoder::Compression::Lzw);
                if allow_predictor {
                    tiff.with_predictor(tiff::encoder::Predictor::Horizontal)
                } else {
                    tiff
                }
            }
            TiffCompression::Zip => {
                tiff =
                    tiff.with_compression(tiff::encoder::Compression::Deflate(tiff::encoder::DeflateLevel::Balanced));
                if allow_predictor {
                    tiff.with_predictor(tiff::encoder::Predictor::Horizontal)
                } else {
                    tiff
                }
            }
        };
        let mut image = tiff.new_image::<T>(w, h).map_err(codec)?;
        image.encoder().write_tag(tiff::tags::Tag::Unknown(34675), b.icc).map_err(codec)?;
        if let Some(xmp) = b.xmp {
            image.encoder().write_tag(tiff::tags::Tag::Unknown(700), xmp).map_err(codec)?;
        }
        if let Some(iptc) = b.iptc {
            image.encoder().write_tag(tiff::tags::Tag::Unknown(33723), iptc).map_err(codec)?;
        }
        image.write_data(pixels).map_err(codec)?;
    }
    if let Some(exif) = b.exif {
        crate::append_tiff_exif(&mut cursor, exif)?;
    }
    Ok(cursor.into_inner())
}

#[allow(clippy::too_many_arguments)]
fn encode_jpeg_with_options(
    pixels: Vec<u8>,
    width: u32,
    height: u32,
    gray: bool,
    icc: &[u8],
    exif: Option<&[u8]>,
    xmp: Option<&[u8]>,
    options: &ExportOptions,
    mut cancelled: impl FnMut() -> bool,
) -> Result<Vec<u8>> {
    const NS: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
    let need_meta_wrap = xmp.is_some() || options.keep_metadata;
    let iptc_seg = if need_meta_wrap && options.keep_metadata {
        Some(crate::metadata::iptc_app13_segment(&options.user_metadata, &options.keywords)?)
    } else {
        None
    };
    let xmp_len = if need_meta_wrap {
        match xmp {
            Some(packet) => Some(
                u16::try_from(2 + NS.len() + packet.len())
                    .map_err(|_| invalid("XMP metadata exceeds the JPEG APP1 segment limit"))?,
            ),
            None => None,
        }
    } else {
        None
    };
    let extra = iptc_seg.as_ref().map_or(0, Vec::len) + xmp_len.map_or(0, |l| 2 + usize::from(l));

    let encoded = if let Some(limit_kb) = options.max_file_size_kb {
        let limit_bytes = (limit_kb as usize).saturating_mul(1024);
        let min_quality = grainy_core::export::MIN_SIZE_LIMIT_QUALITY;
        let mut best = None;
        if let Some(budget) = limit_bytes.checked_sub(extra) {
            let mut trial = grainy_jpeg_sys::EncodeOptions {
                width,
                height,
                channels: if gray { 1 } else { 3 },
                quality: 100,
                icc,
                exif: exif.unwrap_or_default(),
            };
            // Quantization and Huffman coding can make a higher quality *smaller*.
            // A failed trial counts into a scratch buffer and stops once it exceeds the budget.
            for quality in (min_quality..=100).rev() {
                if cancelled() {
                    return Err(crate::Error::Cancelled);
                }
                trial.quality = quality as i32;
                if grainy_jpeg_sys::fits(&pixels, &trial, budget).map_err(codec)? {
                    if cancelled() {
                        return Err(crate::Error::Cancelled);
                    }
                    best = Some(grainy_jpeg_sys::encode(&pixels, &trial).map_err(codec)?);
                    break;
                }
            }
        }
        best.ok_or_else(|| {
            invalid(format!("JPEG file-size limit ({limit_kb} KB) cannot be met at quality {min_quality} or higher"))
        })?
    } else {
        encode_jpeg(&pixels, width, height, gray, options.quality, icc, exif)?
    };

    drop(pixels);

    if need_meta_wrap {
        if !encoded.starts_with(b"\xff\xd8") {
            return Err(invalid("not JPEG"));
        }
        let mut out = Vec::with_capacity(encoded.len() + extra);
        out.extend_from_slice(b"\xff\xd8");
        if let Some(seg) = iptc_seg {
            out.extend_from_slice(&seg);
        }
        if let (Some(packet), Some(len)) = (xmp, xmp_len) {
            out.extend_from_slice(b"\xff\xe1");
            out.extend_from_slice(&len.to_be_bytes());
            out.extend_from_slice(NS);
            out.extend_from_slice(packet);
        }
        out.extend_from_slice(&encoded[2..]);
        Ok(out)
    } else {
        Ok(encoded)
    }
}

fn boxes(data: &[u8]) -> Result<Vec<([u8; 4], &[u8])>> {
    let mut pos = 0;
    let mut out = vec![];
    while pos < data.len() {
        let n = u32_at(data, pos, false)? as usize;
        if n < 8 {
            return Err(invalid("unsupported BMFF box length"));
        }
        let k = get(data, pos + 4, 4)?.try_into().map_err(codec)?;
        out.push((k, get(data, pos + 8, n - 8)?));
        pos += n;
    }
    Ok(out)
}
fn fullbox(kind: &[u8; 4], version: u8, payload: &[u8]) -> Result<Vec<u8>> {
    let mut p = vec![version, 0, 0, 0];
    p.extend(payload);
    box_bytes(kind, &p)
}
fn infe(id: u16, kind: &[u8; 4], content: Option<&[u8]>) -> Result<Vec<u8>> {
    let mut p = id.to_be_bytes().to_vec();
    p.extend([0, 0]);
    p.extend(kind);
    p.push(0);
    if let Some(v) = content {
        p.extend(v);
        p.extend([0, 0]);
    }
    fullbox(b"infe", 2, &p)
}

fn encode_avif(pixels: &[u8], w: usize, h: usize, quality: f64, b: &Blocks<'_>) -> Result<Vec<u8>> {
    let rgb: Vec<ravif::RGB8> = pixels
        .as_chunks::<3>()
        .0
        .par_iter()
        .with_min_len(grainy_core::parallel::TILE_PIXELS)
        .map(|&[r, g, b]| ravif::RGB8::new(r, g, b))
        .collect();
    let run_ravif = || {
        ravif::Encoder::new()
            .with_quality(quality as f32)
            .with_speed(6)
            .with_bit_depth(ravif::BitDepth::Eight)
            .with_num_threads(None)
            .encode_rgb(ravif::Img::new(&rgb, w, h))
            .map_err(codec)
    };
    // ravif derives AV1 tile count from `rayon::current_num_threads()`; when invoked inside a
    // scoped batch worker pool, hop onto a plain scoped OS thread so ravif uses the global Rayon
    // pool and produces bit-identical AVIF pixels in both single-photo and batch exports.
    let encoded = if rayon::current_thread_index().is_some() {
        std::thread::scope(|s| s.spawn(run_ravif).join().unwrap_or_else(|_| Err(invalid("AVIF encoder panicked"))))?
    } else {
        run_ravif()?
    };
    avif_metadata(&encoded.avif_file, Some(b.icc), b)
}

fn avif_metadata(file: &[u8], icc_profile: Option<&[u8]>, b: &Blocks<'_>) -> Result<Vec<u8>> {
    let top = boxes(file)?;
    let av1 = top.iter().find(|(k, _)| k == b"mdat").map(|(_, p)| *p).ok_or_else(|| invalid("ravif missing mdat"))?;
    let meta = top.iter().find(|(k, _)| k == b"meta").map(|(_, p)| *p).ok_or_else(|| invalid("ravif missing meta"))?;
    let meta = boxes(get(meta, 4, meta.len().saturating_sub(4))?)?;
    let iprp = meta.iter().find(|(k, _)| k == b"iprp").map(|(_, p)| *p).ok_or_else(|| invalid("ravif missing iprp"))?;
    let iprp = boxes(iprp)?;
    let ipco = iprp.iter().find(|(k, _)| k == b"ipco").map(|(_, p)| *p).ok_or_else(|| invalid("ravif missing ipco"))?;
    let props = boxes(ipco)?;
    let mut properties = vec![];
    for (k, p) in props {
        if matches!(&k, b"ispe" | b"pixi" | b"av1C" | b"colr") {
            properties.push(box_bytes(&k, p)?);
        }
    }
    if let Some(profile) = icc_profile {
        let mut icc = b"prof".to_vec();
        icc.extend(profile);
        properties.push(box_bytes(b"colr", &icc)?);
    }
    // Rebuild a simple one-image HEIF container so ICC, EXIF and XMP are all first-class items.
    let mut items: Vec<(u16, [u8; 4], Cow<'_, [u8]>)> = vec![(1u16, *b"av01", Cow::Borrowed(av1))];
    if let Some(exif) = b.exif {
        let stripped = exif.strip_prefix(b"Exif\0\0").unwrap_or(exif);
        let mut p = Vec::with_capacity(4 + stripped.len());
        p.extend_from_slice(&[0; 4]);
        p.extend_from_slice(stripped);
        items.push((2, *b"Exif", Cow::Owned(p)));
    }
    if let Some(xmp) = b.xmp {
        items.push((3, *b"mime", Cow::Borrowed(xmp)));
    }
    let ftyp = box_bytes(
        b"ftyp",
        if icc_profile.is_some() { b"avif\0\0\0\0avifmif1miafMA1A" } else { b"avif\0\0\0\0avifmif1miafMA1B" },
    )?;
    let build_meta = |start: u32| -> Result<Vec<u8>> {
        let mut body = vec![];
        let mut hdlr = vec![0; 4];
        hdlr.extend(b"pict");
        hdlr.extend([0; 12]);
        hdlr.push(0);
        body.extend(fullbox(b"hdlr", 0, &hdlr)?);
        body.extend(fullbox(b"pitm", 0, &1u16.to_be_bytes())?);
        let mut loc = vec![0x44, 0];
        loc.extend((items.len() as u16).to_be_bytes());
        let mut offset = start;
        for (id, _, p) in &items {
            loc.extend(id.to_be_bytes());
            loc.extend([0, 0]);
            loc.extend(1u16.to_be_bytes());
            loc.extend(offset.to_be_bytes());
            loc.extend(u32::try_from(p.len()).map_err(codec)?.to_be_bytes());
            offset = offset.checked_add(p.len() as u32).ok_or_else(|| invalid("AVIF exceeds 4 GiB"))?;
        }
        body.extend(fullbox(b"iloc", 0, &loc)?);
        let mut iinf = (items.len() as u16).to_be_bytes().to_vec();
        for (id, k, _) in &items {
            iinf.extend(infe(*id, k, if k == b"mime" { Some(b"application/rdf+xml") } else { None })?);
        }
        body.extend(fullbox(b"iinf", 0, &iinf)?);
        let mut rp = box_bytes(b"ipco", &properties.concat())?;
        let mut assoc = 1u32.to_be_bytes().to_vec();
        assoc.extend(1u16.to_be_bytes());
        assoc.push(properties.len() as u8);
        for (i, p) in properties.iter().enumerate() {
            assoc.push((i + 1) as u8 | if &p[4..8] == b"av1C" { 128 } else { 0 });
        }
        rp.extend(fullbox(b"ipma", 0, &assoc)?);
        body.extend(box_bytes(b"iprp", &rp)?);
        if items.len() > 1 {
            let mut refs = vec![];
            for (id, _, _) in &items[1..] {
                let mut p = id.to_be_bytes().to_vec();
                p.extend(1u16.to_be_bytes());
                p.extend(1u16.to_be_bytes());
                refs.extend(box_bytes(b"cdsc", &p)?);
            }
            body.extend(fullbox(b"iref", 0, &refs)?);
        }
        fullbox(b"meta", 0, &body)
    };
    let meta = build_meta(0)?;
    let start = u32::try_from(ftyp.len() + meta.len() + 8).map_err(codec)?;
    let mdat_payload: usize = items.iter().map(|(_, _, v)| v.len()).sum();
    let mdat_len =
        u32::try_from(mdat_payload).ok().and_then(|n| n.checked_add(8)).ok_or_else(|| invalid("box exceeds 4 GiB"))?;
    let mut out = Vec::with_capacity(ftyp.len() + meta.len() + 8 + mdat_payload);
    out.extend_from_slice(&ftyp);
    out.extend_from_slice(&build_meta(start)?);
    out.extend_from_slice(&mdat_len.to_be_bytes());
    out.extend_from_slice(b"mdat");
    for (_, _, v) in &items {
        out.extend_from_slice(v);
    }
    Ok(out)
}

/// Port of `luma/engine.py export_image` after development: convert, size, quantize, exclusive-create and write.
/// Ordinary input is encoded working RGB, as returned by develop(output_space=None). HDR input is linear.
pub fn export_image(
    developed: &Image,
    source: impl AsRef<Path>,
    output: impl AsRef<Path>,
    options: &ExportOptions,
    cms: &impl ColorManager,
) -> Result<(usize, usize)> {
    export_image_with_cancel(developed, source, output, options, cms, None)
}

/// Like [`export_image`], checking `cancel` before expensive stages and immediately before committing
/// the output file so cancellation never leaves a partial file or replaces an existing file.
pub fn export_image_with_cancel(
    developed: &Image,
    source: impl AsRef<Path>,
    output: impl AsRef<Path>,
    options: &ExportOptions,
    cms: &impl ColorManager,
    cancel: Option<&AtomicBool>,
) -> Result<(usize, usize)> {
    let _timing = grainy_core::timing::Span::new("export.encode_write");
    if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
        return Err(crate::Error::Cancelled);
    }
    validate(developed)?;
    if developed.shape()[2] != 3 {
        return Err(invalid("export needs RGB pixels"));
    }
    if !options.quality.is_finite() || !(0. ..=100.).contains(&options.quality) {
        return Err(invalid("quality outside 0..100"));
    }
    if options.format == ExportFormat::JpegXl && options.color_space != "sRGB" {
        return Err(invalid("JPEG XL only supports sRGB"));
    }
    if options.tiff_compression != TiffCompression::None
        && !matches!(options.format, ExportFormat::Tiff8 | ExportFormat::Tiff16)
    {
        return Err(invalid("TIFF compression is only supported for 8-bit and 16-bit TIFF"));
    }
    if let Some(kb) = options.max_file_size_kb {
        if options.format != ExportFormat::Jpeg {
            return Err(invalid("JPEG file-size limit is only supported for JPEG"));
        }
        if !(grainy_core::export::MIN_SIZE_LIMIT_KB..=grainy_core::export::MAX_SIZE_LIMIT_KB).contains(&kb) {
            return Err(invalid(format!(
                "JPEG file-size limit must be between {} and {} KB",
                grainy_core::export::MIN_SIZE_LIMIT_KB,
                grainy_core::export::MAX_SIZE_LIMIT_KB
            )));
        }
    }
    options.output_sharpen.validate().map_err(invalid)?;
    options.watermark.validate().map_err(invalid)?;
    let timing = grainy_core::timing::Span::new("export.prepare");
    let hdr = matches!(options.format, ExportFormat::TiffHdr32 | ExportFormat::AvifHdr);
    if hdr && !options.hdr_enabled {
        return Err(invalid(if options.format == ExportFormat::TiffHdr32 {
            "HDR TIFF requires HDR enabled"
        } else {
            "HDR AVIF requires HDR enabled"
        }));
    }
    let source = source.as_ref();
    let output = output.as_ref();
    let src_opt = (!source.as_os_str().is_empty() && std::fs::symlink_metadata(source).is_ok()).then_some(source);
    if let Some(src) = src_opt {
        if same_target_path(src, output) {
            return Err(invalid("cannot overwrite source"));
        }
    }
    let base_guard = options.overwrite_guard.as_deref().cloned().unwrap_or_default();
    let guard = if options.watermark.kind == WatermarkKind::Image && !options.watermark.image_path.trim().is_empty() {
        let mut aux = (*base_guard.protected_auxiliary).clone();
        insert_protected_path(&mut aux, Path::new(options.watermark.image_path.trim()));
        OverwriteGuard { protected_auxiliary: Arc::new(aux), ..base_guard }
    } else {
        base_guard
    };
    if let Err(refusal) = preflight_file(output, src_opt, &guard) {
        if refusal == OverwriteRefusal::OverwriteNotAllowed {
            return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "export destination exists").into());
        }
        return Err(crate::Error::OverwriteRefused(refusal));
    }
    let direct_sdr = !hdr && options.working_space != "ProPhoto" && options.color_space == "sRGB";
    let mut needs_clip = direct_sdr;
    let mut result = if direct_sdr || hdr {
        Cow::Borrowed(developed)
    } else {
        let source = cms.profile_bytes(&Profile::Named(
            if options.working_space == "ProPhoto" { "Luma Wide" } else { "sRGB" }.into(),
        ))?;
        let mut converted = cms.convert(
            developed,
            ColorModel::Rgb,
            &source,
            &cms.profile_bytes(&Profile::Named(options.color_space.clone()))?,
        )?;
        if converted.dim() != developed.dim() {
            return Err(invalid("CMS export shape mismatch"));
        }
        validate(&converted)?;
        grainy_color::clip01_in_place(&mut converted);
        Cow::Owned(converted)
    };
    drop(timing);
    if let Some(limit) = options.longest {
        let (rh, rw) = (result.shape()[0], result.shape()[1]);
        let side = crate::export_longest((rh, rw), limit)?;
        if rh.max(rw) > side {
            result = Cow::Owned(if needs_clip {
                needs_clip = false;
                crate::pixels::resize_export_clipped(&result, side, hdr)?
            } else {
                crate::resize_export(&result, side, hdr)?
            });
        }
    }
    if options.output_sharpen.is_enabled() {
        result =
            Cow::Owned(crate::output_sharpen::apply_output_sharpen(&result, &options.output_sharpen, hdr, needs_clip)?);
        needs_clip = false;
    }
    if options.watermark.is_enabled() {
        if needs_clip {
            let mut clipped = result.into_owned();
            grainy_color::clip01_in_place(&mut clipped);
            result = Cow::Owned(clipped);
            needs_clip = false;
        }
        let wm_target = if hdr {
            if options.working_space == "ProPhoto" {
                "Linear ProPhoto"
            } else {
                "Linear sRGB"
            }
        } else {
            &options.color_space
        };
        crate::watermark::apply_watermark(result.to_mut(), &options.watermark, wm_target, hdr, cms)?;
    }
    let (h, w, _) = result.dim();
    let width = u32::try_from(w).map_err(codec)?;
    let height = u32::try_from(h).map_err(codec)?;
    let gray = if options.grayscale
        && options.color_space == "sRGB"
        && matches!(options.format, ExportFormat::Jpeg | ExportFormat::Png | ExportFormat::Tiff8 | ExportFormat::Tiff16)
    {
        if needs_clip {
            crate::pixels::jpeg_neutral_gray(&result, 1e-4)
        } else {
            crate::neutral_gray(&result, 1e-4)
        }
    } else {
        None
    };
    let frame = gray.as_ref().unwrap_or(&result);
    let name = if hdr {
        if options.working_space == "ProPhoto" {
            "Linear ProPhoto"
        } else {
            "Linear sRGB"
        }
    } else if gray.is_some() {
        "Gray sRGB"
    } else {
        &options.color_space
    };
    let icc = if options.format == ExportFormat::AvifHdr
        || (options.format == ExportFormat::JpegXl && options.jxl_standard_srgb)
    {
        Vec::new()
    } else {
        cms.profile_bytes(&Profile::Named(name.into()))?
    };
    let exif = if options.keep_metadata {
        Some(crate::export_exif(
            source,
            &options.user_metadata,
            Some((width, height)),
            if options.format == ExportFormat::AvifHdr {
                "Rec.2100 PQ"
            } else if hdr {
                "HDR linear"
            } else {
                &options.color_space
            },
        )?)
    } else {
        None
    };
    let xmp = if options.keep_metadata {
        Some(crate::xmp_metadata(&options.user_metadata, &options.keywords, exif.as_deref())?)
    } else {
        None
    };
    let iptc =
        if options.keep_metadata { Some(crate::iptc_bytes(&options.user_metadata, &options.keywords)) } else { None };
    let blocks = Blocks { icc: &icc, exif: exif.as_deref(), xmp: xmp.as_deref(), iptc: iptc.as_deref() };
    let eight = |a: &Image| {
        if options.dither {
            crate::pixels::jpeg_dithered8(a)
        } else {
            crate::pixels::jpeg_rgb8(a)
        }
    };
    if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
        return Err(crate::Error::Cancelled);
    }
    use tiff::encoder::colortype as ct;
    let bytes = match options.format {
        ExportFormat::Png => {
            let pixels = eight(frame);
            encode_png(&pixels, width, height, gray.is_some(), false, &icc, exif.as_deref(), xmp.as_deref())?
        }
        ExportFormat::Png16 => {
            let p = crate::pixels::direct_quantize16_be_bytes(&result);
            encode_png(&p, width, height, false, true, &icc, exif.as_deref(), xmp.as_deref())?
        }
        ExportFormat::Jpeg => {
            let pixels = eight(frame);
            encode_jpeg_with_options(
                pixels,
                width,
                height,
                gray.is_some(),
                &icc,
                exif.as_deref(),
                xmp.as_deref(),
                options,
                || cancel.is_some_and(|c| c.load(Ordering::SeqCst)),
            )?
        }
        ExportFormat::Tiff8 => {
            let p = eight(frame);
            if gray.is_some() {
                encode_tiff::<ct::Gray8>(&p, width, height, &blocks, options.tiff_compression, true)?
            } else {
                encode_tiff::<ct::RGB8>(&p, width, height, &blocks, options.tiff_compression, true)?
            }
        }
        ExportFormat::Tiff16 => {
            let p = crate::pixels::direct_quantize16(frame);
            if gray.is_some() {
                encode_tiff::<ct::Gray16>(&p, width, height, &blocks, options.tiff_compression, true)?
            } else {
                encode_tiff::<ct::RGB16>(&p, width, height, &blocks, options.tiff_compression, true)?
            }
        }
        ExportFormat::TiffHdr32 => {
            let std_res = result.as_standard_layout();
            let slice = std_res.as_slice().ok_or_else(|| invalid("noncontiguous HDR TIFF pixels"))?;
            encode_tiff::<ct::RGB32Float>(slice, width, height, &blocks, TiffCompression::None, false)?
        }
        ExportFormat::AvifHdr => {
            let encoded = crate::hdr_avif::encode(&result, options.working_space == "ProPhoto", options.quality)?;
            if exif.is_none() && xmp.is_none() {
                encoded
            } else {
                avif_metadata(&encoded, None, &blocks)?
            }
        }
        ExportFormat::Avif => encode_avif(&eight(&result), w, h, options.quality.max(1.), &blocks)?,
        ExportFormat::JpegXl => crate::jxl::encode(&result, options, &icc, exif.as_deref(), xmp.as_deref())?,
    };
    let _timing = grainy_core::timing::Span::new("export.write");
    write_export_bytes(output, src_opt, &bytes, &guard, cancel).map_err(|err| match err {
        ExportWriteError::Cancelled => crate::Error::Cancelled,
        ExportWriteError::Refused(OverwriteRefusal::OverwriteNotAllowed) => {
            std::io::Error::new(std::io::ErrorKind::AlreadyExists, "export destination exists").into()
        }
        ExportWriteError::Refused(refusal) => crate::Error::OverwriteRefused(refusal),
        ExportWriteError::Io(io_err) => crate::Error::Io(io_err),
    })?;
    Ok((w, h))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancellation_after_a_size_trial_aborts_the_current_jpeg() {
        let options = ExportOptions { max_file_size_kb: Some(8192), keep_metadata: false, ..ExportOptions::default() };
        let mut checks = 0;
        // Exercise the 100 MP handoff case with real encoder trials without relying on thread scheduling.
        let pixels = (0..100_000_000u32).map(|i| (i.wrapping_mul(2654435761) >> 24) as u8).collect();
        let result = encode_jpeg_with_options(pixels, 10000, 10000, true, &[], None, None, &options, || {
            checks += 1;
            checks == 2
        });
        assert!(matches!(result, Err(crate::Error::Cancelled)));
        assert_eq!(checks, 2);
    }

    #[test]
    fn jpeg_limit_keeps_the_highest_fitting_quality_across_size_reversals() {
        let pixels: Vec<u8> = (0..8 * 8 * 3).map(|i| ((i / 3 % 2) * 7) as u8).collect();
        let xmp = vec![b' '; 1024 - 634 - 33];
        let options = ExportOptions { max_file_size_kb: Some(1), keep_metadata: false, ..ExportOptions::default() };
        let limited =
            encode_jpeg_with_options(pixels.clone(), 8, 8, false, &[], None, Some(&xmp), &options, || false).unwrap();
        let plain = ExportOptions { quality: 91.0, max_file_size_kb: None, ..options };
        let best = encode_jpeg_with_options(pixels, 8, 8, false, &[], None, Some(&xmp), &plain, || false).unwrap();
        assert_eq!(best.len(), 1024);
        assert_eq!(limited, best);
    }

    #[test]
    fn encode_avif_in_scoped_pool_matches_global_pool_bytes() {
        let (w, h) = (128usize, 96usize);
        let mut pixels = vec![0u8; w * h * 3];
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 3;
                pixels[i] = ((x * 2 + y) & 0xff) as u8;
                pixels[i + 1] = ((x + y * 3) & 0xff) as u8;
                pixels[i + 2] = (((x * 5) ^ (y * 7)) & 0xff) as u8;
            }
        }
        let blocks = Blocks { icc: &[], exif: None, iptc: None, xmp: None };
        let global = encode_avif(&pixels, w, h, 90.0, &blocks).expect("global AVIF encode");
        let pool = rayon::ThreadPoolBuilder::new().num_threads(2).build().expect("scoped pool");
        let scoped = pool.install(|| encode_avif(&pixels, w, h, 90.0, &blocks)).expect("scoped AVIF encode");
        assert_eq!(global, scoped, "scoped-pool AVIF output must match global-pool output bit-for-bit");
    }
}
