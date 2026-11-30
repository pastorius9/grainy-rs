//! Shared libjpeg-turbo 2.1.5.1. Ports the Pillow JPEG calls made by
//! `luma/rasterio.py read_bitmap` and `luma/engine.py export_image`.
//! Native headers and namespacing are exported as `DEP_GRAINY_JPEG_INCLUDE` for LibRaw.

#[allow(unsafe_code)]
mod ffi;

/// Failure from the Pillow operations underlying `rasterio.read_bitmap` / `engine.export_image`.
#[derive(Debug)]
pub struct Error(String);
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Error {}

/// Samples returned by the Pillow JPEG decoder in `luma/rasterio.py read_bitmap`.
pub struct Decoded {
    /// Packed row-major L, RGB or non-inverted CMYK bytes, as `np.asarray(image)`.
    pub pixels: Vec<u8>,
    /// Width after `Image.draft`.
    pub width: u32,
    /// Height after `Image.draft`.
    pub height: u32,
    /// Native width, before `Image.draft` and EXIF orientation.
    pub full_width: u32,
    /// Native height, before `Image.draft` and EXIF orientation.
    pub full_height: u32,
    /// 1 = L, 3 = RGB, 4 = CMYK.
    pub channels: u32,
}

/// Port of `luma/rasterio.py read_bitmap`'s Pillow JPEG load/draft operation.
/// `max_size` requests a preview; draft retains at least twice that size in both axes.
/// Returns un-oriented samples; the caller handles EXIF and ICC. Rejects 12-bit JPEG.
pub fn decode(data: &[u8], max_size: Option<usize>) -> Result<Decoded, Error> {
    if max_size == Some(0) {
        return Err(Error("zero JPEG preview size".into()));
    }
    ffi::decode(data, max_size.map(|v| v.saturating_mul(2)).unwrap_or(0))
}

/// Pillow `Image.save` arguments used by `luma/engine.py export_image`.
pub struct EncodeOptions<'a> {
    /// Packed image width.
    pub width: u32,
    /// Packed image height.
    pub height: u32,
    /// One gray channel or three RGB channels.
    pub channels: u32,
    /// `int(quality)`, clamped by libjpeg to 1..100; -1 selects Pillow's default 75.
    pub quality: i32,
    /// ICC bytes, split into numbered APP2 markers (65,519 profile bytes each).
    pub icc: &'a [u8],
    /// Raw EXIF APP1 payload, including the `Exif\0\0` prefix if present.
    pub exif: &'a [u8],
}

/// Port of `luma/engine.py export_image`'s JPEG save: baseline, 4:4:4, default Huffman tables.
/// Matches Pillow's marker order and ICC chunking for already quantized gray/RGB samples.
pub fn encode(pixels: &[u8], options: &EncodeOptions<'_>) -> Result<Vec<u8>, Error> {
    validate_encode(pixels, options)?;
    ffi::encode(pixels, options)
}

/// Count the encoded bytes without retaining them, stopping when the budget is exceeded.
pub fn fits(pixels: &[u8], options: &EncodeOptions<'_>, budget: usize) -> Result<bool, Error> {
    validate_encode(pixels, options)?;
    ffi::fits(pixels, options, budget)
}

fn validate_encode(pixels: &[u8], options: &EncodeOptions<'_>) -> Result<(), Error> {
    let expected = (options.width as usize)
        .checked_mul(options.height as usize)
        .and_then(|v| v.checked_mul(options.channels as usize));
    if !matches!(options.channels, 1 | 3)
        || options.width == 0
        || options.height == 0
        || options.width > 65500
        || options.height > 65500
        || expected != Some(pixels.len())
        || pixels.len() > 512 * 1024 * 1024
    {
        return Err(Error("invalid JPEG pixel dimensions or allocation limit".into()));
    }
    if options.exif.len() > 65533 || options.icc.len() > 65519 * 255 {
        return Err(Error("JPEG metadata exceeds APP marker limits".into()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// Builds a minimal progressive JPEG header with arbitrary dimensions and `scan_count` SOS scans.
    fn progressive_jpeg(width: u16, height: u16, channels: u8, scan_count: usize) -> Vec<u8> {
        let mut out = vec![0xff, 0xd8];
        // DQT (table 0, all 1s)
        out.extend_from_slice(&[0xff, 0xdb, 0x00, 67, 0x00]);
        out.extend_from_slice(&[1u8; 64]);
        // SOF2 (progressive DCT)
        let sof_len = 8 + 3 * channels as u16;
        out.extend_from_slice(&[0xff, 0xc2]);
        out.extend_from_slice(&sof_len.to_be_bytes());
        out.push(8);
        out.extend_from_slice(&height.to_be_bytes());
        out.extend_from_slice(&width.to_be_bytes());
        out.push(channels);
        for c in 1..=channels {
            out.extend_from_slice(&[c, 0x11, 0x00]);
        }
        // DHT DC table 0: single 1-bit code for symbol 0
        out.extend_from_slice(&[0xff, 0xc4, 0x00, 20, 0x00, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        // DHT AC table 0: single 1-bit code for symbol 0 (EOB)
        out.extend_from_slice(&[0xff, 0xc4, 0x00, 20, 0x10, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        // Initial DC scan across all components (1-bit zero per block)
        let dc_sos_len = 6 + 2 * channels as u16;
        out.extend_from_slice(&[0xff, 0xda]);
        out.extend_from_slice(&dc_sos_len.to_be_bytes());
        out.push(channels);
        for c in 1..=channels {
            out.extend_from_slice(&[c, 0x00]);
        }
        out.extend_from_slice(&[0, 0, 0]); // Ss=0, Se=0, Ah/Al=0
                                           // Single zero byte suffices for a tiny 8x8 image; huge images fail before reading scan data.
        out.push(0x00);
        // Repeated single-component AC refinement / spectral scans
        for _ in 1..scan_count {
            out.extend_from_slice(&[0xff, 0xda, 0x00, 0x08, 0x01, 0x01, 0x00, 0x01, 0x3f, 0x00, 0x00]);
        }
        out.extend_from_slice(&[0xff, 0xd9]);
        out
    }

    #[test]
    fn huge_progressive_jpeg_with_draft_scale_is_rejected_without_oom() {
        let bomb = progressive_jpeg(65500, 65500, 3, 1);
        let start = Instant::now();
        let err = decode(&bomb, Some(256)).err().expect("65500x65500 progressive JPEG must fail");
        assert!(start.elapsed() < Duration::from_secs(2), "took {:?}", start.elapsed());
        assert!(err.to_string().contains("limit"), "unexpected error: {err}");
    }

    #[test]
    fn progressive_jpeg_coefficient_buffer_limit_rejects_large_multiscan() {
        // 16000x16000 RGB = 256M pixels (within pixel cap), but 4:4:4 progressive DCT coefs = 1.5 GiB > 512 MiB.
        let bomb = progressive_jpeg(16000, 16000, 3, 1);
        let start = Instant::now();
        let err = decode(&bomb, Some(256)).err().expect("oversized progressive coef buffer must fail");
        assert!(start.elapsed() < Duration::from_secs(2), "took {:?}", start.elapsed());
        assert!(err.to_string().contains("limit"), "unexpected error: {err}");
    }

    #[test]
    fn progressive_scan_bomb_is_aborted_quickly() {
        let bomb = progressive_jpeg(8, 8, 1, 500);
        let start = Instant::now();
        let err = decode(&bomb, None).err().expect("500-scan progressive JPEG must fail");
        assert!(start.elapsed() < Duration::from_secs(2), "took {:?}", start.elapsed());
        assert!(err.to_string().contains("scan"), "unexpected error: {err}");
    }

    #[test]
    fn fuzz_corrupted_jpegs_fail_cleanly() {
        let pixels: Vec<u8> = (0..16 * 16 * 3).map(|i| (i * 37 % 251) as u8).collect();
        let valid =
            encode(&pixels, &EncodeOptions { width: 16, height: 16, channels: 3, quality: 85, icc: &[], exif: &[] })
                .unwrap();
        assert_eq!(decode(&valid, None).unwrap().pixels.len(), pixels.len());

        let start = Instant::now();
        let mut seed: u64 = 0x5eed_cafe_1234_5678;
        let mut next = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            seed
        };
        // Truncations at every interesting prefix
        for cut in (0..valid.len()).step_by(7) {
            let _ = decode(&valid[..cut], None);
            let _ = decode(&valid[..cut], Some(8));
        }
        // Deterministic bit flips and header mutations
        for _ in 0..200 {
            let mut mutated = valid.clone();
            let flips = (next() % 5 + 1) as usize;
            for _ in 0..flips {
                let idx = (next() as usize) % mutated.len();
                mutated[idx] ^= 1u8 << ((next() % 8) as u8);
            }
            let _ = decode(&mutated, None);
            let _ = decode(&mutated, Some(8));
        }
        assert!(start.elapsed() < Duration::from_secs(5), "JPEG fuzz took {:?}", start.elapsed());
    }
}
