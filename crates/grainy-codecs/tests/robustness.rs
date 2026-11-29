use grainy_codecs::{
    append_tiff_exif, decode_bitmap, export_exif, load_image_with_decoder, read_metadata, ColorManager, ColorModel,
    DecodedBitmap, LoadOptions, Metadata, Profile, Result,
};
use grainy_core::Image;
use serde_json::json;
use std::fs;
use std::io::Cursor;
use std::path::Path;
use std::time::{Duration, Instant};

struct DeterministicRng(u64);
impl DeterministicRng {
    fn new(seed: u64) -> Self {
        Self(seed)
    }
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0
    }
    fn usize(&mut self, upper: usize) -> usize {
        if upper == 0 {
            0
        } else {
            (self.next_u64() as usize) % upper
        }
    }
}

fn write_temp(dir: &Path, name: &str, bytes: &[u8]) -> std::path::PathBuf {
    let path = dir.join(name);
    fs::write(&path, bytes).unwrap();
    path
}

fn minimal_tiff(entries: &[(u16, u16, u32, [u8; 4])], next_ifd: u32, extra: &[u8]) -> Vec<u8> {
    let mut out = b"II\x2a\x00".to_vec();
    out.extend_from_slice(&8u32.to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    for &(tag, typ, count, val) in entries {
        out.extend_from_slice(&tag.to_le_bytes());
        out.extend_from_slice(&typ.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&val);
    }
    out.extend_from_slice(&next_ifd.to_le_bytes());
    out.extend_from_slice(extra);
    out
}

#[test]
fn cyclic_tiff_ifd_is_rejected_immediately() {
    let dir = tempfile::tempdir().unwrap();
    // Minimal 1x1 8-bit grayscale TIFF whose next_ifd_offset loops back to IFD0 (offset 8).
    let pixel_offset = 8 + 2 + 6 * 12 + 4;
    let tiff = minimal_tiff(
        &[
            (256, 3, 1, [1, 0, 0, 0]),
            (257, 3, 1, [1, 0, 0, 0]),
            (258, 3, 1, [8, 0, 0, 0]),
            (259, 3, 1, [1, 0, 0, 0]),
            (262, 3, 1, [1, 0, 0, 0]),
            (273, 4, 1, (pixel_offset as u32).to_le_bytes()),
        ],
        8, // cycle back to IFD0
        &[128u8],
    );
    let path = write_temp(dir.path(), "cyclic.tif", &tiff);
    let start = Instant::now();
    let err = decode_bitmap(&path, &LoadOptions::default()).err().expect("cyclic TIFF IFD must fail");
    assert!(start.elapsed() < Duration::from_secs(1), "took {:?}", start.elapsed());
    assert!(err.to_string().contains("cyclic"), "unexpected error: {err}");
}

#[test]
fn tiff_zero_and_huge_bits_per_sample_and_zero_channels_fail_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let pixel_offset = (8 + 2 + 8 * 12 + 4) as u32;
    for (bits, channels) in [(0u16, 1u16), (255u16, 1u16), (8u16, 0u16)] {
        let tiff = minimal_tiff(
            &[
                (256, 3, 1, [1, 0, 0, 0]),
                (257, 3, 1, [1, 0, 0, 0]),
                (258, 3, 1, [bits as u8, (bits >> 8) as u8, 0, 0]),
                (259, 3, 1, [1, 0, 0, 0]),
                (262, 3, 1, [1, 0, 0, 0]),
                (273, 4, 1, pixel_offset.to_le_bytes()),
                (277, 3, 1, [channels as u8, (channels >> 8) as u8, 0, 0]),
                (279, 4, 1, 1u32.to_le_bytes()),
            ],
            0,
            &[0u8; 8],
        );
        let path = write_temp(dir.path(), &format!("bad_{bits}_{channels}.tif"), &tiff);
        assert!(decode_bitmap(&path, &LoadOptions::default()).is_err());
    }
}

#[test]
fn tiff_lzw_many_empty_strips_bomb_is_rejected_quickly() {
    let dir = tempfile::tempdir().unwrap();
    // 200,000 BYTE strip offsets and lengths pointing to an empty LZW stream (Clear + EOI).
    let strips = 200_000u32;
    let table_off = (8 + 2 + 8 * 12 + 4) as u32;
    let lengths_off = table_off + strips;
    let mut extra = vec![0u8; strips as usize]; // all offset 0
    extra.extend(std::iter::repeat_n(0u8, strips as usize)); // all length 0
    let tiff = minimal_tiff(
        &[
            (256, 3, 1, [1, 0, 0, 0]),
            (257, 3, 1, [1, 0, 0, 0]),
            (258, 3, 1, [8, 0, 0, 0]),
            (259, 3, 1, [5, 0, 0, 0]), // LZW
            (262, 3, 1, [1, 0, 0, 0]),
            (273, 1, strips, table_off.to_le_bytes()),
            (277, 3, 1, [1, 0, 0, 0]),
            (279, 1, strips, lengths_off.to_le_bytes()),
        ],
        0,
        &extra,
    );
    let path = write_temp(dir.path(), "lzw_bomb.tif", &tiff);
    let start = Instant::now();
    assert!(decode_bitmap(&path, &LoadOptions::default()).is_err());
    assert!(start.elapsed() < Duration::from_secs(2), "LZW strip bomb took {:?}", start.elapsed());
}

#[test]
fn png_zero_y_chrm_and_tiff_bad_chromaticities_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    // Build a valid 1x1 RGB PNG, then inject a cHRM chunk with white_y = 0 before IDAT.
    let mut png_bytes = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut png_bytes, 1, 1);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().unwrap();
        writer.write_image_data(&[128, 64, 32]).unwrap();
    }
    let chrm_data: [u8; 32] = [0u8; 32]; // white_y == 0, primary y == 0
    let mut chrm_chunk = Vec::new();
    chrm_chunk.extend_from_slice(&(chrm_data.len() as u32).to_be_bytes());
    chrm_chunk.extend_from_slice(b"cHRM");
    chrm_chunk.extend_from_slice(&chrm_data);
    // Compute PNG CRC32 (ISO 3309) for cHRM
    let mut crc = 0xffff_ffffu32;
    for &b in &chrm_chunk[4..] {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xedb8_8320 } else { crc >> 1 };
        }
    }
    chrm_chunk.extend_from_slice(&(!crc).to_be_bytes());
    // Insert right after signature (8) + IHDR (25) = offset 33.
    let mut bad_png = Vec::new();
    bad_png.extend_from_slice(&png_bytes[..33]);
    bad_png.extend_from_slice(&chrm_chunk);
    bad_png.extend_from_slice(&png_bytes[33..]);
    let path = write_temp(dir.path(), "bad_chrm.png", &bad_png);
    assert!(decode_bitmap(&path, &LoadOptions::default()).is_err());

    // TIFF with WhitePoint (tag 318) y = 0/1 and valid 1x1 RGB pixel.
    let extra_off = (8 + 2 + 9 * 12 + 4) as u32;
    let wp_off = extra_off + 4;
    let mut extra = vec![10, 20, 30, 0];
    // two rationals: (3127/10000, 0/10000)
    extra.extend_from_slice(&3127u32.to_le_bytes());
    extra.extend_from_slice(&10000u32.to_le_bytes());
    extra.extend_from_slice(&0u32.to_le_bytes());
    extra.extend_from_slice(&10000u32.to_le_bytes());
    let tiff = minimal_tiff(
        &[
            (256, 3, 1, [1, 0, 0, 0]),
            (257, 3, 1, [1, 0, 0, 0]),
            (258, 3, 1, [8, 0, 0, 0]),
            (259, 3, 1, [1, 0, 0, 0]),
            (262, 3, 1, [2, 0, 0, 0]),
            (273, 4, 1, extra_off.to_le_bytes()),
            (277, 3, 1, [3, 0, 0, 0]),
            (279, 4, 1, 3u32.to_le_bytes()),
            (318, 5, 2, wp_off.to_le_bytes()),
        ],
        0,
        &extra,
    );
    let tiff_path = write_temp(dir.path(), "bad_wp.tif", &tiff);
    assert!(decode_bitmap(&tiff_path, &LoadOptions::default()).is_err());
}

#[test]
fn tiff_ycbcr_nan_tags_and_palette_nan_fail_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    // 1x1 YCbCr TIFF with tag 529 (YCbCrCoefficients) having 0/0 = NaN rationals.
    let extra_off = (8 + 2 + 9 * 12 + 4) as u32;
    let coef_off = extra_off + 4;
    let mut extra = vec![128, 128, 128, 0];
    extra.extend_from_slice(&[0u8; 24]); // 3 rationals of 0/0 -> NaN
    let tiff = minimal_tiff(
        &[
            (256, 3, 1, [1, 0, 0, 0]),
            (257, 3, 1, [1, 0, 0, 0]),
            (258, 3, 1, [8, 0, 0, 0]),
            (259, 3, 1, [1, 0, 0, 0]),
            (262, 3, 1, [6, 0, 0, 0]), // YCbCr
            (273, 4, 1, extra_off.to_le_bytes()),
            (277, 3, 1, [3, 0, 0, 0]),
            (279, 4, 1, 3u32.to_le_bytes()),
            (529, 5, 3, coef_off.to_le_bytes()),
        ],
        0,
        &extra,
    );
    let path = write_temp(dir.path(), "nan_ycbcr.tif", &tiff);
    assert!(decode_bitmap(&path, &LoadOptions::default()).is_err());
}

#[test]
fn associated_alpha_overflow_is_rejected_before_cms() {
    struct PanicCms;
    impl ColorManager for PanicCms {
        fn profile_bytes(&self, _profile: &Profile) -> Result<Vec<u8>> {
            Ok(vec![])
        }
        fn convert(&self, pixels: &Image, _model: ColorModel, _s: &[u8], _d: &[u8]) -> Result<Image> {
            assert!(pixels.iter().all(|v| v.is_finite()), "CMS must never receive non-finite pixels");
            Ok(pixels.clone())
        }
        fn inspect(&self, _profile: &[u8]) -> Result<(ColorModel, String)> {
            Ok((ColorModel::Rgb, "mock".into()))
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let dummy = write_temp(dir.path(), "dummy.tif", b"II\x2a\x00\x08\x00\x00\x00");
    let res = load_image_with_decoder(&dummy, &LoadOptions::default(), &PanicCms, |_, _| {
        let samples = Image::from_shape_vec((1, 1, 4), vec![1e30, 1e30, 1e30, 1e-30]).unwrap();
        Ok(DecodedBitmap {
            samples,
            native_samples: None,
            model: ColorModel::Rgb,
            divisor: 1.0,
            bit_depth: 32,
            profile: Some(Profile::Embedded(vec![0; 128])),
            orientation: 1,
            associated: true,
            linear: true,
            full_size: (1, 1),
            info: Metadata::new(),
            white_is_zero: false,
        })
    });
    assert!(res.is_err());
}

#[test]
fn jxl_brob_brotli_bomb_is_bounded() {
    let dir = tempfile::tempdir().unwrap();
    // Build a valid Brotli payload that expands to > 32 MiB of zeros using RFC 7932 distance-1 copies.
    // Encode using brotli? We construct a minimal raw JXL container with a 'brob' box containing an
    // oversized raw/brotli-compressed 'Exif' payload and also test raw auxiliary box size limit directly.
    let mut container = Vec::new();
    // JXL signature box (12 bytes)
    container.extend_from_slice(b"\x00\x00\x00\x0cJXL \x0d\x0a\x87\x0a");
    // ftyp box (20 bytes)
    container.extend_from_slice(&20u32.to_be_bytes());
    container.extend_from_slice(b"ftypjxl \x00\x00\x00\x00jxl ");
    // Minimal RFC 7932 Brotli stream: WBITS=16, 3 compressed meta-blocks of 16 MiB each (48 MiB total):
    // Actually encode a minimal single-literal + distance-1 copy bitstream (valid Brotli producing 33 MiB of 0x00).
    struct BitWriter {
        bytes: Vec<u8>,
        cur: u8,
        bits: u8,
    }
    impl BitWriter {
        fn new() -> Self {
            Self { bytes: Vec::new(), cur: 0, bits: 0 }
        }
        fn put(&mut self, val: u32, n: u8) {
            for i in 0..n {
                self.cur |= (((val >> i) & 1) as u8) << self.bits;
                self.bits += 1;
                if self.bits == 8 {
                    self.bytes.push(self.cur);
                    self.cur = 0;
                    self.bits = 0;
                }
            }
        }
        fn finish(mut self) -> Vec<u8> {
            if self.bits > 0 {
                self.bytes.push(self.cur);
            }
            self.bytes
        }
    }
    let mut bw = BitWriter::new();
    bw.put(0, 1); // WBITS = 16
                  // Emit 3 meta-blocks, each expanding to 16,777,216 bytes (16 MiB) -> 48 MiB total (> 32 MiB cap).
    for block in 0..3 {
        let is_last = u32::from(block == 2);
        bw.put(is_last, 1); // ISLAST
        if is_last == 1 {
            bw.put(0, 1); // ISLASTEMPTY = 0
        }
        bw.put(3, 2); // MNIBBLES = 6 nibbles (24 bits)
        bw.put(0x00ff_ffff, 24); // MLEN - 1 = 16,777,215 -> 16 MiB
        if is_last == 0 {
            bw.put(0, 1); // ISUNCOMPRESSED = 0
        }
        bw.put(0, 1); // NBLTYPESL = 1
        bw.put(0, 1); // NBLTYPESI = 1
        bw.put(0, 1); // NBLTYPESD = 1
        bw.put(0, 2); // NPOSTFIX = 0
        bw.put(0, 4); // NDIRECT = 0
        bw.put(0, 2); // ContextMode = 0
        bw.put(0, 1); // NTREESL = 1
        bw.put(0, 1); // NTREESD = 1
                      // Literal prefix code: simple 1 symbol = 0x00
        bw.put(1, 2); // HSkip = 1 (simple)
        bw.put(0, 2); // NSYM - 1 = 0 (1 symbol)
        bw.put(0, 8); // symbol 0
                      // Insert-and-copy prefix code: simple 2 symbols:
                      //   sym 64 = insert 1, copy 2 (uses implicit distance 0 = last distance 4)
                      //   sym 255 = insert 0, copy 2118 + 24 extra bits (implicit distance 0)
                      //Wait: simpler! sym 128 = insert 0, copy 2 (implicit distance 0 -> distance 4, wait: initial ring is [4,11,15,16]!)
                      // For distance 4 to be valid we need 4 literals first -> use sym 96 (insert 4, copy 2, implicit dist 0):
                      // Actually in RFC 7932 Table 4:
                      //   0..63: insert 0..5, copy 2..9, implicit distance 0 (last distance = 4)
                      //   sym 32 (row 4, col 0): insert=4, copy=2, implicit dist 0!
                      //   sym 703 (row 10, col 7 -> wait, 64..127: insert 0..5, copy 10..2118+24bits, implicit dist 0!):
                      //     Actually 0..127 use implicit dist 0:
                      //     0..63: insert 0..5 (div 8 = 0..7 -> insert 0,1,2,3,4,5,6..7,8..9), copy 2..9 (mod 8)
                      //     sym 32 = (4*8 + 0): insert=4, copy=2! (Writes 4 zero literals, then copies 2 -> 6 bytes)
                      //     sym 127 = (7*8 + 7 + 64 = 127): insert 8..9? Better: sym 71 (64 + 0*8 + 7): insert=0, copy_code=15 (70..133, 6 extra bits)!
                      //     Even better: sym 191? Let's use sym 32 (insert 4, copy 2) + sym 71 (insert 0, copy 70 + 6 extra bits = up to 133).
                      //     Or sym 511? No, simple prefix code takes 10-bit symbol IDs for insert-and-copy (0..703):
                      //     Wait: insert_code=0 (0 literals), copy_code=23 (2118 + 24 extra bits) with implicit dist 0 is symbol 64 + 2*8 + 7? No,
                      //     let's use 2 symbols: sym 32 (1-bit code 0: insert 4, copy 2) and sym 71 (1-bit code 1: insert 0, copy 70 + 6 extra bits = 133).
                      //     Even bigger copy: sym 199 (insert 0, copy_code=23 -> 2118 + 24 extra bits, explicit dist code)!
                      //     Distance code: simple 1 symbol = 0 (last distance = 4, 0 bits!).
                      //     In RFC 7932 section 4:
                      //       Range 128..191: insert 0..7, copy 2..9 (explicit dist)
                      //       Range 192..255: insert 0..7, copy 10..17 (explicit dist)
                      //       Range 384..447: insert 0..7, copy 18..23 (explicit dist) -> insert=0, copy=23 is 384 + 0*8 + 7 = 391 (wait: 384..447 has insert_base 0, copy_base 16 -> copy_code = 16+7 = 23 = 2118 + 24 extra bits!!).
        bw.put(1, 2); // HSkip = 1 (simple)
        bw.put(1, 2); // NSYM - 1 = 1 (2 symbols)
        bw.put(32, 10); // sym A (code '0'): insert 4, copy 2, implicit dist 0
        bw.put(391, 10); // sym B (code '1'): insert 0, copy 2118 + 24 extra bits, explicit dist
                         // Distance prefix code: simple 1 symbol = 0 (last distance = 4)
        bw.put(1, 2);
        bw.put(0, 2);
        bw.put(0, 6); // alphabet size 16 -> 4 bits? Wait: NDIRECT=0, NPOSTFIX=0 -> dist alphabet = 16 + 0 + (48<<0) = 64 -> 6 bits!
                      // Emit command A (code 0): 4 zero literals (0 bits each) + copy 2 -> 6 bytes emitted
        bw.put(0, 1);
        // Emit command B (code 1): copy 16,777,210 bytes -> 2118 + 16,775,092 (24 extra bits) + dist 0 (0 bits)
        bw.put(1, 1);
        bw.put(16_777_216 - 6 - 2118, 24);
    }
    let brotli_bomb = bw.finish();
    assert!(brotli_bomb.len() < 128, "bomb must be tiny: {} bytes", brotli_bomb.len());
    // brob box: size (4) + "brob" (4) + original box type "Exif" (4) + brotli payload
    let brob_len = (12 + brotli_bomb.len()) as u32;
    container.extend_from_slice(&brob_len.to_be_bytes());
    container.extend_from_slice(b"brobExif");
    container.extend_from_slice(&brotli_bomb);

    let path = write_temp(dir.path(), "bomb.jxl", &container);
    let start = Instant::now();
    // Both decode_bitmap and read_metadata must reject/finish cleanly without OOM.
    assert!(decode_bitmap(&path, &LoadOptions::default()).is_err());
    let _ = read_metadata(&path);
    assert!(start.elapsed() < Duration::from_secs(3), "JXL brob bomb took {:?}", start.elapsed());
}

#[test]
fn export_exif_and_append_tiff_exif_handle_extreme_inputs() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing.jpg");
    // Huge GPS / caption metadata must not panic or overflow fraction() or APP1.
    let mut meta = Metadata::new();
    meta.insert("latitude".into(), json!(89.999999999));
    meta.insert("longitude".into(), json!(-179.999999999));
    meta.insert("caption".into(), json!("a".repeat(70_000)));
    let exif = export_exif(&missing, &meta, Some((100, 100)), "sRGB").unwrap();
    assert!(exif.len() <= 65533, "exported EXIF exceeded APP1 limit: {}", exif.len());

    // Invalid magic prefix must be rejected by append_tiff_exif.
    let mut bad = Cursor::new(b"XX\x00\x2a\x00\x00\x00\x08\x00\x00\x00\x00\x00\x00".to_vec());
    assert!(append_tiff_exif(&mut bad, &exif).is_err());
}

#[test]
fn fuzz_all_bitmap_formats_from_valid_fixtures() {
    let dir = tempfile::tempdir().unwrap();
    let golden = grainy_testkit::root().join("golden/codecs");

    // Collect valid real fixtures across every supported raster format.
    let mut seeds: Vec<(String, Vec<u8>)> = Vec::new();
    for (case, file, ext) in [
        ("jpeg_baseline_420_q95", "input.jpg", "jpg"),
        ("jpeg_progressive_420_q95", "input.jpg", "jpg"),
        ("png_c2_b8_i0", "input.png", "png"),
        ("png_c6_b16_i1", "input.png", "png"),
        ("tiff_8_le_none_strip", "input.tif", "tif"),
        ("tiff_8_le_lzw_strip", "input.tif", "tif"),
        ("tiff_16_be_deflate_tile", "input.tif", "tif"),
        ("tiff_ycbcr", "input.tif", "tif"),
        ("tiff_palette", "input.tif", "tif"),
        ("tiff_lab", "input.tif", "tif"),
        ("webp_False_RGBA", "input.webp", "webp"),
        ("bmp_RGB", "input.bmp", "bmp"),
        ("bmp_P", "input.bmp", "bmp"),
        ("jxl_exif", "input.jxl", "jxl"),
    ] {
        let p = golden.join(case).join(file);
        if let Ok(bytes) = fs::read(&p) {
            seeds.push((ext.to_owned(), bytes));
        }
    }
    // Also synthesize a valid tiny AVIF so AVIF is fuzzed too.
    let avif = ravif::Encoder::new()
        .with_bit_depth(ravif::BitDepth::Eight)
        .with_quality(80.0)
        .with_speed(10)
        .encode_raw_planes_8_bit(
            8,
            8,
            [[100, 120, 140]; 64],
            None::<[u8; 0]>,
            ravif::PixelRange::Full,
            ravif::MatrixCoefficients::Identity,
        )
        .unwrap()
        .avif_file;
    seeds.push(("avif".into(), avif));
    assert!(seeds.len() >= 10, "expected valid fixtures across formats");

    let mut rng = DeterministicRng::new(0x0bad_f00d_cafe_babe);
    let opts = LoadOptions { max_size: Some(256), ..Default::default() };

    for (idx, (ext, valid)) in seeds.iter().enumerate() {
        let format_start = Instant::now();
        // 1. Truncations at several offsets
        for frac in [0usize, 1, 4, 12, 32, valid.len() / 4, valid.len() / 2, valid.len().saturating_sub(1)] {
            let cut = frac.min(valid.len());
            let p = write_temp(dir.path(), &format!("trunc_{idx}.{ext}"), &valid[..cut]);
            let _ = decode_bitmap(&p, &opts);
            let _ = read_metadata(&p);
        }
        // 2. Deterministic bit flips, byte overwrites (0x00, 0xff), and splice mutations
        for iter in 0..24 {
            let mut mutated = valid.clone();
            let edits = 1 + rng.usize(6);
            for _ in 0..edits {
                if mutated.is_empty() {
                    break;
                }
                let pos = rng.usize(mutated.len());
                match rng.usize(4) {
                    0 => mutated[pos] ^= 1u8 << (rng.usize(8) as u8),
                    1 => mutated[pos] = 0xff,
                    2 => mutated[pos] = 0x00,
                    _ => mutated[pos] = (rng.next_u64() & 0xff) as u8,
                }
            }
            let p = write_temp(dir.path(), &format!("mut_{idx}_{iter}.{ext}"), &mutated);
            let _ = decode_bitmap(&p, &opts);
            let _ = read_metadata(&p);
        }
        assert!(
            format_start.elapsed() < Duration::from_secs(10),
            "fuzzing {ext} seed #{idx} took {:?}",
            format_start.elapsed()
        );
    }
}
