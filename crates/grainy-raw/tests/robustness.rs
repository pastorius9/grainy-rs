use grainy_core::Image;
use grainy_raw::dcp;
use grainy_raw::proraw::{ProfileGainTableMap, TAG_PROFILE_GAIN_TABLE_MAP};
use grainy_raw::rawcolor;
use grainy_raw::{extract_thumbnail, metadata, DecodeMode, RawFile};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

struct TempDir(PathBuf);
impl TempDir {
    fn new(prefix: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("{prefix}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn dcp_overlapping_byte_tag_amplification_bomb_is_rejected() {
    // 512 distinct BYTE tags all pointing at offset 0 of a 4 MiB DCP previously allocated ~16 GiB.
    let len = 4 * 1024 * 1024;
    let mut data = vec![0u8; len];
    data[0..4].copy_from_slice(b"II\x52\x43"); // classic DCP magic 0x4352
    data[4..8].copy_from_slice(&8u32.to_le_bytes());
    let tags = 512u16;
    data[8..10].copy_from_slice(&tags.to_le_bytes());
    for i in 0..tags as usize {
        let at = 10 + i * 12;
        data[at..at + 2].copy_from_slice(&(1000u16 + i as u16).to_le_bytes());
        data[at + 2..at + 4].copy_from_slice(&1u16.to_le_bytes()); // BYTE
        data[at + 4..at + 8].copy_from_slice(&(len as u32).to_le_bytes());
        data[at + 8..at + 12].copy_from_slice(&0u32.to_le_bytes()); // offset 0
    }
    let start = Instant::now();
    let err = dcp::parse(&data).unwrap_err();
    assert!(start.elapsed() < Duration::from_secs(2), "took {:?}", start.elapsed());
    assert!(err.to_string().contains("memory limit"), "unexpected error: {err}");
}

#[test]
fn dng_multidirectory_gain_table_amplification_bomb_is_rejected() {
    let dir = TempDir::new("grainy-raw-dng-bomb");
    // IFD0 points via SubIFDs (tag 330) to 32 SubIFDs, each pointing TAG_PROFILE_GAIN_TABLE_MAP (52525)
    // as UNDEFINED at the same 2 MiB slice -> 32 * 4 MiB > 32 MiB budget.
    let file_len = 2 * 1024 * 1024;
    let mut data = vec![0u8; file_len];
    data[0..4].copy_from_slice(b"II\x2a\x00");
    data[4..8].copy_from_slice(&8u32.to_le_bytes());
    let sub_count = 32usize;
    let sub_table_off = 8 + 2 + 12 + 4; // right after IFD0 (1 entry: tag 330)
    let sub_ifds_off = sub_table_off + sub_count * 4;
    let stride = 2 + 12 + 4;
    // IFD0: 1 entry (tag 330 SubIFDs, LONG, count=32)
    data[8..10].copy_from_slice(&1u16.to_le_bytes());
    data[10..12].copy_from_slice(&330u16.to_le_bytes());
    data[12..14].copy_from_slice(&4u16.to_le_bytes()); // LONG
    data[14..18].copy_from_slice(&(sub_count as u32).to_le_bytes());
    data[18..22].copy_from_slice(&(sub_table_off as u32).to_le_bytes());
    data[22..26].copy_from_slice(&0u32.to_le_bytes());
    for i in 0..sub_count {
        let sub_at = sub_ifds_off + i * stride;
        let ptr_at = sub_table_off + i * 4;
        data[ptr_at..ptr_at + 4].copy_from_slice(&(sub_at as u32).to_le_bytes());
        data[sub_at..sub_at + 2].copy_from_slice(&1u16.to_le_bytes());
        data[sub_at + 2..sub_at + 4].copy_from_slice(&TAG_PROFILE_GAIN_TABLE_MAP.to_le_bytes());
        data[sub_at + 4..sub_at + 6].copy_from_slice(&7u16.to_le_bytes()); // UNDEFINED
        data[sub_at + 6..sub_at + 10].copy_from_slice(&(file_len as u32).to_le_bytes());
        data[sub_at + 10..sub_at + 14].copy_from_slice(&0u32.to_le_bytes());
        data[sub_at + 14..sub_at + 18].copy_from_slice(&0u32.to_le_bytes());
    }
    let path = dir.0.join("bomb.dng");
    fs::write(&path, &data).unwrap();
    let start = Instant::now();
    let err = rawcolor::read_dng_calibration(&path, &mut rawcolor::CameraInfo::default()).unwrap_err();
    assert!(start.elapsed() < Duration::from_secs(2), "took {:?}", start.elapsed());
    assert!(err.to_string().contains("memory limit"), "unexpected error: {err}");
}

#[test]
fn bigtiff_max_offset_fails_cleanly_without_overflow() {
    let dir = TempDir::new("grainy-raw-bigtiff");
    let mut data = Vec::new();
    data.extend_from_slice(b"II");
    data.extend_from_slice(&43u16.to_le_bytes()); // BigTIFF
    data.extend_from_slice(&8u16.to_le_bytes());
    data.extend_from_slice(&0u16.to_le_bytes());
    data.extend_from_slice(&(u64::MAX - 2).to_le_bytes());
    let path = dir.0.join("bigtiff_overflow.dng");
    fs::write(&path, &data).unwrap();
    assert!(rawcolor::read_dng_calibration(&path, &mut rawcolor::CameraInfo::default()).is_err());
}

#[test]
fn huge_singular_calibration_matrix_is_rejected() {
    let huge = [[1e200; 3]; 3];
    assert!(dcp::calibration_matrix(&[huge], dcp::Weight::Dual(1.0)).is_err());
}

#[test]
fn subnormal_dcp_tone_curve_produces_finite_pixels() {
    let img =
        Image::from_shape_vec((2, 2, 3), vec![0.0, 0.25, 0.5, 0.75, 1.0, 0.1, 0.2, 0.3, 0.4, 0.6, 0.8, 0.9]).unwrap();
    let curve = [[0.0, 0.0], [1e-320, 1.0], [1.0, 1.0]];
    let out = dcp::tone_map(&img, &curve).unwrap();
    assert!(out.iter().all(|v| v.is_finite()), "subnormal tone curve must not produce NaN/Inf");
}

#[test]
fn proraw_gain_map_handles_unvalidated_deserialized_and_extreme_weights() {
    // Deserialized zero-dimension and truncated maps must not panic.
    let zero_map: ProfileGainTableMap = serde_json::from_str(
        r#"{"map_points_v":0,"map_points_h":0,"map_spacing_v":0.0,"map_spacing_h":0.0,"map_origin_v":0.0,"map_origin_h":0.0,"map_points_n":0,"map_input_weights":[0,0,0,0,0],"table":[]}"#,
    )
    .unwrap();
    assert_eq!(zero_map.gain_at(0.5, 0.5, [0.5, 0.5, 0.5]), 1.0);

    let truncated: ProfileGainTableMap = serde_json::from_str(
        r#"{"map_points_v":4,"map_points_h":4,"map_spacing_v":0.5,"map_spacing_h":0.5,"map_origin_v":0.0,"map_origin_h":0.0,"map_points_n":4,"map_input_weights":[1,0,0,0,0],"table":[1.5]}"#,
    )
    .unwrap();
    assert!(truncated.gain_at(0.5, 0.5, [0.5, 0.5, 0.5]).is_finite());

    // Extreme finite weights causing (+Inf) + (-Inf) = NaN must yield finite gain.
    let extreme = ProfileGainTableMap {
        map_points_v: 2,
        map_points_h: 2,
        map_spacing_v: 1.0,
        map_spacing_h: 1.0,
        map_origin_v: 0.0,
        map_origin_h: 0.0,
        map_points_n: 2,
        map_input_weights: [f32::MAX, -f32::MAX, 0.0, 0.0, 0.0],
        table: vec![1.0, 2.0, 1.0, 2.0, 1.0, 2.0, 1.0, 2.0],
    };
    let mut img = Image::from_shape_vec((2, 2, 3), vec![2.0; 12]).unwrap();
    extreme.apply(&mut img);
    assert!(img.iter().all(|v| v.is_finite()), "extreme weights must not poison pixels with NaN");
}

#[test]
fn fuzz_corrupted_dcp_and_raw_containers_fail_cleanly() {
    let dir = TempDir::new("grainy-raw-fuzz");
    // Minimal classic TIFF/DNG-like header and DCP-like header to mutate.
    let mut dcp_seed = b"II\x52\x43\x08\x00\x00\x00\x01\x00".to_vec();
    dcp_seed.extend_from_slice(&50721u16.to_le_bytes()); // ColorMatrix1
    dcp_seed.extend_from_slice(&10u16.to_le_bytes()); // SRATIONAL
    dcp_seed.extend_from_slice(&9u32.to_le_bytes());
    dcp_seed.extend_from_slice(&26u32.to_le_bytes());
    dcp_seed.extend_from_slice(&0u32.to_le_bytes());
    for i in 0..9 {
        let num = if i % 4 == 0 { 10000i32 } else { 0i32 };
        dcp_seed.extend_from_slice(&num.to_le_bytes());
        dcp_seed.extend_from_slice(&10000i32.to_le_bytes());
    }

    let mut raw_seed = dcp_seed.clone();
    raw_seed[2..4].copy_from_slice(&42u16.to_le_bytes());

    let mut seed: u64 = 0x5241_575f_4655_5a5a;
    let mut next = || {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        seed
    };

    let start = Instant::now();
    for cut in 0..=dcp_seed.len() {
        let _ = dcp::parse(&dcp_seed[..cut]);
    }
    for iter in 0..150 {
        let mut buf = dcp_seed.clone();
        for _ in 0..(1 + next() % 6) {
            let idx = (next() as usize) % buf.len();
            buf[idx] ^= 1u8 << ((next() % 8) as u8);
        }
        let _ = dcp::parse(&buf);

        let mut rbuf = raw_seed.clone();
        for _ in 0..(1 + next() % 6) {
            let idx = (next() as usize) % rbuf.len();
            rbuf[idx] ^= 1u8 << ((next() % 8) as u8);
        }
        if iter < 40 {
            let path = dir.0.join(format!("fuzzed_{iter}.dng"));
            fs::write(&path, &rbuf).unwrap();
            let _ = rawcolor::read_dng_calibration(&path, &mut rawcolor::CameraInfo::default());
            let _ = metadata::read_metadata(&path);
            let _ = extract_thumbnail(&path);
            let _ = RawFile::open(&path);
        }
    }
    assert!(start.elapsed() < Duration::from_secs(10), "RAW/DCP fuzz took {:?}", start.elapsed());
}

#[test]
fn truncated_olympus_orf_fails_immediately_instead_of_hanging() {
    // Minimal synthetic Olympus ORF header (IIRO) with MakerNote -> ImageProcessing (0x2040)
    // setting ValidBits=12, tag0x640..0x653 so LibRaw enters olympus_load_raw() and hits EOF.
    let dir = TempDir::new("grainy-raw-orf-eof");
    let mut buf = Vec::new();
    let put_u16 = |b: &mut Vec<u8>, v: u16| b.extend_from_slice(&v.to_le_bytes());
    let put_u32 = |b: &mut Vec<u8>, v: u32| b.extend_from_slice(&v.to_le_bytes());
    let put_entry = |b: &mut Vec<u8>, tag: u16, kind: u16, count: u32, val: u32| {
        put_u16(b, tag);
        put_u16(b, kind);
        put_u32(b, count);
        put_u32(b, val);
    };

    // ORF header: "IIRO" + IFD0 offset (8)
    buf.extend_from_slice(b"IIRO");
    put_u32(&mut buf, 8);

    // Reserve IFD0 (9 entries = 2 + 9*12 + 4 = 114 bytes -> ends at 122)
    let ifd0_pos = buf.len();
    buf.resize(ifd0_pos + 114, 0);

    // Strings
    let make_off = buf.len() as u32;
    buf.extend_from_slice(b"OLYMPUS CORPORATION\0");
    let model_off = buf.len() as u32;
    buf.extend_from_slice(b"E-M1MarkII\0");

    // Exif IFD (1 entry: MakerNote 0x927c)
    let exif_off = buf.len() as u32;
    let exif_pos = buf.len();
    buf.resize(exif_pos + 2 + 12 + 4, 0);

    // Olympus MakerNote ("OLYMPUS\0II\x03\x00" + 1 entry: tag 0x2040 pointing to ImageProcessing IFD)
    let mn_off = buf.len() as u32;
    buf.extend_from_slice(b"OLYMPUS\0II\x03\x00");
    let mn_ifd_off = buf.len() as u32;
    put_u16(&mut buf, 1);
    let ip_ifd_rel = (buf.len() + 12 + 4) as u32 - mn_off;
    put_entry(&mut buf, 0x2040, 13, 1, ip_ifd_rel);
    put_u32(&mut buf, 0);

    // ImageProcessing sub-IFD with ValidBits(0x0611)=12, tag0x640..0x653
    let ip_tags: &[(u16, u32)] = &[
        (0x0611, 12),
        (0x0640, 0),
        (0x0641, 2),
        (0x0642, 0),
        (0x0643, 2),
        (0x0644, 2),
        (0x0645, 2),
        (0x0646, 3),
        (0x0647, 1),
        (0x0648, 2),
        (0x0649, 2),
        (0x0650, 2),
        (0x0651, 12),
        (0x0652, 3),
        (0x0653, 5),
    ];
    put_u16(&mut buf, ip_tags.len() as u16);
    for &(t, v) in ip_tags {
        put_entry(&mut buf, t, 3, 1, v);
    }
    put_u32(&mut buf, 0);
    let mn_len = buf.len() as u32 - mn_off;

    // Raw strip starts with valid checkhdr (tag0x653=5 -> 00 00 00 00 01, then 00 00) followed by EOF
    let strip_off = buf.len() as u32;
    buf.extend_from_slice(&[0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00]);
    let _ = mn_ifd_off;

    // Backfill Exif IFD
    let mut exif_bytes = Vec::new();
    put_u16(&mut exif_bytes, 1);
    put_entry(&mut exif_bytes, 0x927c, 7, mn_len, mn_off);
    put_u32(&mut exif_bytes, 0);
    buf[exif_pos..exif_pos + exif_bytes.len()].copy_from_slice(&exif_bytes);

    // Backfill IFD0
    let mut ifd0 = Vec::new();
    put_u16(&mut ifd0, 9);
    put_entry(&mut ifd0, 256, 4, 1, 5184); // ImageWidth
    put_entry(&mut ifd0, 257, 4, 1, 3888); // ImageLength
    put_entry(&mut ifd0, 258, 3, 1, 16); // BitsPerSample
    put_entry(&mut ifd0, 259, 3, 1, 1); // Compression
    put_entry(&mut ifd0, 271, 2, 20, make_off); // Make
    put_entry(&mut ifd0, 272, 2, 11, model_off); // Model
    put_entry(&mut ifd0, 273, 4, 1, strip_off); // StripOffsets
    put_entry(&mut ifd0, 279, 4, 1, 4_000_000); // StripByteCounts (> w*h/7 -> olympus_load_raw)
    put_entry(&mut ifd0, 34665, 4, 1, exif_off); // ExifIFD
    put_u32(&mut ifd0, 0);
    buf[ifd0_pos..ifd0_pos + ifd0.len()].copy_from_slice(&ifd0);

    let path = dir.0.join("truncated.orf");
    fs::write(&path, &buf).unwrap();
    let start = Instant::now();
    let result = RawFile::open(&path);
    assert!(result.is_err(), "truncated Olympus ORF must fail instead of succeeding with stale bytes");
    assert!(start.elapsed() < Duration::from_secs(2), "truncated Olympus ORF took {:?}", start.elapsed());
}

#[test]
#[ignore = "Set GRAINY_FUZZ_SAMPLE_DIR to a read-only folder of real RAW files to run mutated sample fuzzing"]
fn fuzz_external_raw_sample_dir_from_env() {
    let Ok(sample_dir) = std::env::var("GRAINY_FUZZ_SAMPLE_DIR") else {
        return;
    };
    let mut samples: Vec<PathBuf> = fs::read_dir(&sample_dir)
        .expect("read sample dir")
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .collect();
    samples.sort();
    assert!(!samples.is_empty(), "no files in sample dir");

    let work = TempDir::new("grainy-raw-sample-fuzz");
    let mut rng: u64 = 0xD1B5_4A32_D192_ED03;
    let mut next = || {
        rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        rng
    };

    let mut total_cases = 0usize;
    let mut worst = Duration::ZERO;
    let mut worst_case = String::new();

    for sample in &samples {
        let orig = fs::read(sample).expect("read sample");
        let name = sample.file_name().unwrap().to_string_lossy().into_owned();
        let ext = sample.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_else(|| "raw".into());
        let len = orig.len();
        // Verify each untouched real sample still opens and decodes cleanly.
        let mut raw = RawFile::open(sample).unwrap_or_else(|e| panic!("valid sample {name} failed open: {e}"));
        let decoded = raw
            .postprocess(DecodeMode::Camera, true)
            .unwrap_or_else(|e| panic!("valid sample {name} failed decode: {e}"));
        assert!(decoded.dim().0 > 0 && decoded.dim().1 > 0, "valid sample {name} empty");

        let mut cases: Vec<(String, Vec<u8>)> = Vec::new();
        for &cut in &[16usize, 256, 4096, 65536, 524_288, len / 2, len.saturating_sub(1)] {
            if cut < len {
                cases.push((format!("trunc_{cut}"), orig[..cut].to_vec()));
            }
        }
        let header_span = len.min(8192);
        for i in 0..8 {
            let mut buf = orig.clone();
            for _ in 0..(1 + (next() % 6)) {
                let idx = (next() as usize) % header_span;
                buf[idx] ^= 1u8 << ((next() % 8) as u8);
            }
            cases.push((format!("hdr_flip_{i}"), buf));
        }
        for (i, &val) in [0xFFFF_FFFFu32, 0x7FFF_FFFFu32, 0x0000_0000u32, 0x8000_0000u32].iter().enumerate() {
            let mut buf = orig.clone();
            let mut patched_at = 0usize;
            if header_span >= 8 {
                let idx = ((next() as usize) % (header_span - 4)) & !1;
                patched_at = idx;
                buf[idx..idx + 4].copy_from_slice(&val.to_le_bytes());
            }
            cases.push((format!("hdr_u32_{i}_at_{patched_at}"), buf));
        }
        for i in 0..4 {
            let mut buf = orig.clone();
            for _ in 0..4 {
                let idx = (next() as usize) % len;
                buf[idx] ^= 1u8 << ((next() % 8) as u8);
            }
            cases.push((format!("body_flip_{i}"), buf));
        }

        let target = work.0.join(format!("mutated.{ext}"));
        for (label, bytes) in cases {
            fs::write(&target, &bytes).expect("write mutated temp copy");
            let t0 = Instant::now();
            let _ = metadata::read_metadata(&target);
            let t_meta = t0.elapsed();
            let _ = rawcolor::read_dng_calibration(&target, &mut rawcolor::CameraInfo::default());
            let t_dng = t0.elapsed() - t_meta;
            let _ = extract_thumbnail(&target);
            let t_thumb = t0.elapsed() - t_meta - t_dng;
            let t_open;
            let mut t_proc = Duration::ZERO;
            let t_open_start = Instant::now();
            if let Ok(mut raw) = RawFile::open(&target) {
                t_open = t_open_start.elapsed();
                let t_proc_start = Instant::now();
                let _ = raw.postprocess(DecodeMode::Camera, true);
                t_proc = t_proc_start.elapsed();
            } else {
                t_open = t_open_start.elapsed();
            }
            let elapsed = t0.elapsed();
            total_cases += 1;
            if elapsed > Duration::from_secs(2) {
                eprintln!(
                    "SLOW {name}:{label} total={elapsed:?} meta={t_meta:?} dng={t_dng:?} thumb={t_thumb:?} open={t_open:?} proc={t_proc:?}"
                );
            }
            if elapsed > worst {
                worst = elapsed;
                worst_case = format!("{name}:{label}");
            }
            assert!(
                elapsed < Duration::from_secs(15),
                "hang on {name}:{label} ({elapsed:?}) meta={t_meta:?} dng={t_dng:?} thumb={t_thumb:?} open={t_open:?} proc={t_proc:?}"
            );
        }
    }
    eprintln!("fuzzed {total_cases} mutated real RAWs cleanly; worst={worst:?} ({worst_case})");
}
