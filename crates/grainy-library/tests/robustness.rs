use grainy_catalog::folders::Platform;
use grainy_catalog::Catalog;
use grainy_library::folder_recovery::{self, SmallRgb};
use grainy_library::folder_sync::{FolderSync, SyncHost};
use grainy_library::import_copy;
use grainy_library::library;
use grainy_library::npx;
use grainy_library::pyformat::{self, Arg};
use grainy_library::quick_export;
use grainy_library::workflow_data;
use grainy_library::xmp;
use ndarray::Array3;
use serde_json::{json, Map};
use std::collections::HashSet;
use std::fs;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tempfile::TempDir;

#[test]
fn xmp_rejects_deep_nesting_dtd_odd_utf16_and_handles_control_chars_and_many_keywords() {
    let deep = format!("{}{}", "<a>".repeat(200), "</a>".repeat(200));
    assert!(xmp::xmp_root(deep.as_bytes()).is_err());
    assert!(xmp::parse_xml(&deep).is_err());

    let dtd = "<!DOCTYPE x [<!ENTITY a \"b\">]><x>&a;</x>";
    assert!(xmp::parse_xml(dtd).is_err());
    assert!(xmp::xmp_root(dtd.as_bytes()).is_err());

    // Odd-length UTF-16LE and UTF-16BE sequences must fail cleanly instead of truncating.
    assert!(xmp::xmp_root(&[0xff, 0xfe, b'<', 0x00, b'a']).is_err());
    assert!(xmp::xmp_root(&[0xfe, 0xff, 0x00, b'<', 0x00]).is_err());

    // Control characters in metadata/keywords/label must be stripped on write so the sidecar stays parseable.
    let dir = TempDir::new().unwrap();
    let sidecar = dir.path().join("photo.xmp");
    let photo = json!({
        "rating": 3,
        "label": "Red\x00\x01\x0b",
        "settings": {"exposure": 0.5},
        "user_metadata": {"caption": "hello\x00world\x1f"},
        "keywords": "alpha\x00, beta\x07"
    });
    xmp::write_sidecar(&photo, &sidecar).unwrap();
    let parsed = xmp::read_sidecar(&sidecar).unwrap();
    assert_eq!(parsed.rating, Some(3));
    assert_eq!(parsed.label.as_deref(), Some("Red"));
    assert_eq!(parsed.keywords.as_deref(), Some("alpha, beta"));

    // Large keyword lists must deduplicate in O(N), not O(N^2).
    let kw_path = dir.path().join("many.xmp");
    let mut xml = String::from(
        "<x:xmpmeta xmlns:x='adobe:ns:meta/'><rdf:RDF xmlns:rdf='http://www.w3.org/1999/02/22-rdf-syntax-ns#'>\
         <rdf:Description xmlns:dc='http://purl.org/dc/elements/1.1/'><dc:subject><rdf:Bag>",
    );
    for i in 0..15_000 {
        xml.push_str(&format!("<rdf:li>kw{i}</rdf:li>"));
    }
    xml.push_str("</rdf:Bag></dc:subject></rdf:Description></rdf:RDF></x:xmpmeta>");
    fs::write(&kw_path, xml).unwrap();
    let start = Instant::now();
    let many = xmp::read_sidecar(&kw_path).unwrap();
    assert!(start.elapsed() < Duration::from_secs(5), "read_sidecar took {:?}", start.elapsed());
    assert!(many.keywords.unwrap().contains("kw14999"));

    // Deterministic mutation fuzzing of valid XMP bytes must never panic.
    let seed = fs::read(&sidecar).unwrap();
    let mut state = 0x517c_c1b7_2722_0a95u64;
    let mut next_u64 = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for _ in 0..128 {
        let mut buf = seed.clone();
        let mode = next_u64() % 4;
        if mode == 0 && !buf.is_empty() {
            let cut = (next_u64() as usize) % buf.len();
            buf.truncate(cut);
        } else if mode == 1 && !buf.is_empty() {
            for _ in 0..8 {
                let idx = (next_u64() as usize) % buf.len();
                buf[idx] ^= (next_u64() & 0xff) as u8;
            }
        } else if mode == 2 {
            buf.splice(0..0, [0xff, 0xfe]);
        } else {
            buf.push(0);
        }
        let _ = xmp::xmp_root(&buf);
    }
}

#[test]
fn pyformat_bounds_width_precision_output_and_exif_time() {
    assert!(pyformat::format("{n:9999999999}", &[("n", Arg::Int(1))]).is_err());
    assert!(pyformat::format("{n:99999999999999999999999999}", &[("n", Arg::Int(1))]).is_err());
    assert!(pyformat::format("{s:.9999999999}", &[("s", Arg::Str("abc".into()))]).is_err());

    let huge_template = "{s:4000}".repeat(20);
    assert!(pyformat::format(&huge_template, &[("s", Arg::Str("x".into()))]).is_err());

    assert_eq!(pyformat::parse_int_text("-9223372036854775808"), Some(i64::MIN));
    assert_eq!(pyformat::parse_int_text(&"9".repeat(500)), None);

    let start = Instant::now();
    assert!(pyformat::strptime_exif(&format!("2026:01:01{}12:00:00", " ".repeat(50_000))).is_none());
    assert!(start.elapsed() < Duration::from_secs(1));
}

#[test]
fn npx_and_workflow_data_handle_empty_and_non_finite() {
    assert!(npx::std_f32(&[]).is_nan());
    assert!(npx::quantile_f32(&[], 0.5).is_nan());
    assert!(npx::quantile_f32(&[f32::NAN, 1.0, f32::INFINITY, 2.0, f32::NEG_INFINITY], f64::NAN).is_nan());
    let _ = npx::quantile_f32(&[f32::NAN, 1.0, f32::INFINITY, 2.0, f32::NEG_INFINITY], 0.5);

    let bad_meta = json!({"shutter": "1/100000000000000000000000000000000000000000", "aperture": f64::NAN, "iso": -10});
    assert!(workflow_data::capture_exposure(&bad_meta).is_err());
    let zero_meta = json!({"shutter": "0", "aperture": "0", "iso": "0"});
    assert!(workflow_data::capture_exposure(&zero_meta).is_err());
    assert!(workflow_data::percentile(&[], 0.5).is_nan());
    assert!(workflow_data::percentile(&[f64::NAN, 1.0, 2.0], f64::NAN).is_nan());
    let _ = workflow_data::percentile(&[f64::NAN, 3.0, 1.0, 2.0], 0.5);
}

#[test]
fn import_copy_rejects_unsafe_names_and_self_backup() {
    for bad in ["CON", "nul", "COM1", "LPT9", "prn.{n}", "..", ".", "a\x00b", "a\nb", "name."] {
        assert!(import_copy::check_template(bad).is_err(), "template {bad:?} should be rejected");
    }

    let dir = TempDir::new().unwrap();
    let src = dir.path().join("photo.jpg");
    fs::write(&src, b"jpegdata").unwrap();
    let dest = dir.path().join("dest");
    fs::create_dir_all(&dest).unwrap();

    let (planned, _) = import_copy::plan(
        Platform::native(),
        &[src.to_string_lossy().into_owned()],
        "none",
        "{camera}_{stem}",
        &HashSet::new(),
        &mut |_| {
            let mut m = Map::new();
            m.insert("camera".into(), json!("Cam\x00\x07/Model"));
            Ok(m)
        },
    )
    .unwrap();
    assert_eq!(planned.len(), 1);
    assert!(!planned[0].1.contains('\0'));

    // Backup directory equal to destination must never overwrite the copied photo (creates -1 suffix).
    let executed = import_copy::execute(
        Platform::native(),
        &planned,
        &dest.to_string_lossy(),
        Some(&dest.to_string_lossy()),
        None,
        None,
    )
    .unwrap();
    assert_eq!(executed.copied.len(), 1);
    assert!(executed.errors.is_empty());
    let files: Vec<_> = fs::read_dir(&dest).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(files.len(), 2);
}

#[test]
fn quick_export_copy_original_and_concurrency_are_safe() {
    let dir = TempDir::new().unwrap();
    let src = dir.path().join("orig.jpg");
    let existing = dir.path().join("existing.jpg");
    fs::write(&src, b"original-bytes").unwrap();
    fs::write(&existing, b"keep-me").unwrap();

    let record = json!({
        "path": src.to_string_lossy(),
        "rating": 0,
        "label": "",
        "settings": {},
        "user_metadata": {},
        "keywords": "",
        "info": {"width": 100, "height": 100}
    });

    // Exporting onto the original itself must fail and keep the original intact.
    assert!(quick_export::copy_original(&record, &src).is_err());
    assert_eq!(fs::read(&src).unwrap(), b"original-bytes");

    // Exporting onto an existing file must fail and NEVER delete the pre-existing file.
    assert!(quick_export::copy_original(&record, &existing).is_err());
    assert_eq!(fs::read(&existing).unwrap(), b"keep-me");

    // Huge or negative dimensions must not overflow in export_concurrency / rs_export_concurrency.
    let huge = vec![
        json!({"info": {"width": i64::MAX, "height": i64::MAX}}),
        json!({"info": {"width": -5000, "height": -5000}}),
    ];
    assert_eq!(quick_export::export_concurrency(&huge, 16, Some(16 << 30)).unwrap(), 1);
    assert_eq!(quick_export::rs_export_concurrency(&huge, 16, Some(16 << 30)).unwrap(), 1);
}

#[test]
fn folder_recovery_and_folder_sync_handle_degenerate_inputs() {
    let empty = SmallRgb { pixels: Array3::zeros((0, 0, 3)), width: 0, height: 0 };
    let one = SmallRgb { pixels: Array3::zeros((1, 1, 3)), width: 1, height: 1 };
    let d0 = folder_recovery::descriptor(&empty);
    let d1 = folder_recovery::descriptor(&one);
    assert_eq!(d0.ratio, 0.0);
    assert!(!folder_recovery::compare(&d0, &d0));
    assert!(!folder_recovery::compare(&d1, &d1));
    let _ = folder_recovery::compare_stats(&d0, &d0);
    let _ = folder_recovery::compare_stats(&d1, &d1);

    let dir = TempDir::new().unwrap();
    let catalog = Catalog::new(dir.path()).unwrap();
    let clock_val = Arc::new(Mutex::new(0.0f64));
    let clock_ref = Arc::clone(&clock_val);
    let mut sync = FolderSync::new(&catalog, move || *clock_ref.lock().unwrap()).unwrap();
    *clock_val.lock().unwrap() = 1e18;
    let host = SyncHost::default();
    let start = Instant::now();
    let _ = sync.poll(&catalog, &host).unwrap();
    assert!(start.elapsed() < Duration::from_secs(1));
}

#[test]
fn restore_backup_rejects_corrupt_and_keeps_duplicate_stamp_safety_backups() {
    let dir = TempDir::new().unwrap();
    let catalog = Catalog::new(dir.path()).unwrap();

    // Corrupt backup file must fail cleanly without damaging the live catalog.
    let bad_backup = dir.path().join("corrupt.sqlite");
    fs::write(&bad_backup, b"not a valid sqlite database").unwrap();
    assert!(library::restore_backup_at(&catalog, &bad_backup, "20260101-000000").is_err());

    // Valid backup restored twice with the same stamp must not overwrite the first safety backup.
    let good_backup = dir.path().join("good.sqlite");
    catalog.backup(&good_backup).unwrap();
    library::restore_backup_at(&catalog, &good_backup, "20260101-120000").unwrap();
    library::restore_backup_at(&catalog, &good_backup, "20260101-120000").unwrap();
    let backups = dir.path().join("backups");
    assert!(backups.join("before-restore-20260101-120000.sqlite").is_file());
    assert!(backups.join("before-restore-20260101-120000-1.sqlite").is_file());
}
