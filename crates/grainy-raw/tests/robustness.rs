use grainy_core::Image;
use grainy_raw::dcp;
use grainy_raw::proraw::{ProfileGainTableMap, TAG_PROFILE_GAIN_TABLE_MAP};
use grainy_raw::rawcolor;
use grainy_raw::{extract_thumbnail, metadata, RawFile};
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
    let img = Image::from_shape_vec((2, 2, 3), vec![0.0, 0.25, 0.5, 0.75, 1.0, 0.1, 0.2, 0.3, 0.4, 0.6, 0.8, 0.9])
        .unwrap();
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
