use chrono::NaiveDate;
use grainy_catalog::folders::Platform;
use grainy_catalog::preview::{read_offline, write_offline, OfflinePacket, Pixels};
use grainy_catalog::{profiles, query, Catalog};
use serde_json::json;
use std::io::Write;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[test]
fn offline_npz_rejects_zero_dims_non_finite_and_spoofed_zip_bomb() {
    let dir = tempfile::tempdir().unwrap();
    let nan_path = dir.path().join("nan.npz");
    let packet = OfflinePacket {
        pixels: Pixels { shape: [2, 2, 3], values: vec![f32::NAN; 12], half: false },
        info: json!({}),
        legacy_pixels: None,
    };
    write_offline(&nan_path, &packet).unwrap();
    assert!(read_offline(&nan_path).is_err());

    let zero_path = dir.path().join("zero.npz");
    let f = std::fs::File::create(&zero_path).unwrap();
    let mut zw = zip::ZipWriter::new(f);
    let opts = zip::write::SimpleFileOptions::default();
    let header = "{'descr': '<f4', 'fortran_order': False, 'shape': (0, 0, 3), }     \n";
    let mut npy = b"\x93NUMPY\x01\x00".to_vec();
    npy.extend((header.len() as u16).to_le_bytes());
    npy.extend(header.as_bytes());
    zw.start_file("pixels.npy", opts).unwrap();
    zw.write_all(&npy).unwrap();
    zw.finish().unwrap();
    assert!(read_offline(&zero_path).is_err());

    // Build a deflate-compressed entry > 16 MiB for info.npy (compact on disk, expands past cap)
    let bomb_path = dir.path().join("bomb.npz");
    let f = std::fs::File::create(&bomb_path).unwrap();
    let mut zw = zip::ZipWriter::new(f);
    let deflate = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    let valid_hdr = "{'descr': '<f4', 'fortran_order': False, 'shape': (1, 1, 3), }     \n";
    let mut valid_px = b"\x93NUMPY\x01\x00".to_vec();
    valid_px.extend((valid_hdr.len() as u16).to_le_bytes());
    valid_px.extend(valid_hdr.as_bytes());
    valid_px.extend([0u8; 12]);
    zw.start_file("pixels.npy", deflate).unwrap();
    zw.write_all(&valid_px).unwrap();
    zw.start_file("info.npy", deflate).unwrap();
    let chunk = vec![b'A'; 1024 * 1024];
    for _ in 0..17 {
        zw.write_all(&chunk).unwrap();
    }
    zw.finish().unwrap();
    let start = Instant::now();
    assert!(read_offline(&bomb_path).is_err());
    assert!(start.elapsed() < Duration::from_secs(5));
}

#[test]
fn corrupt_trash_marker_does_not_brick_catalog_open() {
    let dir = tempfile::tempdir().unwrap();
    let cat = Catalog::new(dir.path()).unwrap();
    let missing = dir.path().join("deleted.jpg");
    cat.connection()
        .execute(
            "INSERT OR REPLACE INTO preferences(key,value) VALUES(?,?)",
            [format!("grainy:trash-pending:{}", missing.display()), "{not-valid-json".into()],
        )
        .unwrap();
    cat.close().unwrap();

    let reopened = Catalog::new(dir.path()).expect("catalog must open cleanly despite corrupt trash marker");
    let remaining: i64 = reopened
        .connection()
        .query_row("SELECT COUNT(*) FROM preferences WHERE key GLOB 'grainy:trash-pending:*'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(remaining, 0);
}

#[test]
fn escaped_data_ref_is_not_bypassed_and_deep_profile_json_fails_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let cat = Catalog::new(dir.path()).unwrap();
    let escaped = r#"{"dcp_profile":{"sha256":"0000000000000000000000000000000000000000000000000000000000000000","data\u005fref":"0000000000000000000000000000000000000000000000000000000000000000"}}"#;
    assert!(profiles::loads(cat.connection(), escaped).is_err());
    assert!(profiles::maintenance::loads(cat.connection(), escaped).is_err());

    let mut deep = json!(1);
    for _ in 0..200 {
        deep = json!([deep]);
    }
    assert!(profiles::expand(cat.connection(), &deep).is_err());
    assert!(profiles::maintenance::expand(cat.connection(), &deep).is_err());
}

#[test]
fn corrupt_metadata_row_does_not_jam_browser_index_and_deep_rules_fail_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let cat = Catalog::new(dir.path()).unwrap();
    let img = dir.path().join("a.jpg");
    std::fs::write(&img, b"fake").unwrap();
    let id = cat.add(&img.to_string_lossy(), None, None, false).unwrap();
    cat.connection()
        .execute("UPDATE photos SET metadata='{corrupt' WHERE id=?", [id])
        .unwrap();
    cat.connection().execute("INSERT OR REPLACE INTO browser_dirty VALUES(?)", [id]).unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    query::sync_index(cat.connection(), &cancel).expect("sync_index must survive one corrupt metadata row");

    let mut rule = json!({"rating": 5});
    for _ in 0..100 {
        rule = json!({"all": [rule]});
    }
    let photo = json!({"path": "/a.jpg", "metadata": "{}", "extras": "{}", "rating": 5});
    let now = NaiveDate::from_ymd_opt(2026, 6, 15).unwrap().and_hms_opt(12, 0, 0).unwrap();
    assert!(query::matches(&photo, &rule, now, Platform::Posix).is_err());
}
