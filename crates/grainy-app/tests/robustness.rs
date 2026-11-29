use std::fs;
use std::time::{Duration, Instant};

use grainy_app::ai::programs::{claude_command, EventParser, Request};
use grainy_app::ai::system::HostSystem;
use grainy_app::commands::files::rename_mapping;
use grainy_app::commands::lightroom::import::{self, SystemClock};
use grainy_app::commands::xmp::write_sidecars;
use grainy_app::dialogs::lens::Spin;
use grainy_app::export::naming_ok;
use grainy_app::python_import;
use grainy_app::state::py_eq;
use grainy_app::thumbjpeg;
use grainy_catalog::rusqlite::Connection;
use grainy_catalog::Catalog;
use serde_json::{json, Value};
use tempfile::TempDir;

#[test]
fn thumbjpeg_rejects_oversized_empty_and_huge_declared_jpeg() {
    assert!(thumbjpeg::encode_rgba(&[], 0, 0, None).is_err());
    assert!(thumbjpeg::encode_rgba(&[0u8; 4], usize::MAX, 2, None).is_err());

    let huge_payload = vec![0xffu8; 8 * 1024 * 1024 + 16];
    assert!(thumbjpeg::decode(&huge_payload).is_err());

    // Minimal JPEG with SOF0 declaring 60000x60000 pixels must be rejected by image::Limits.
    let bomb: &[u8] = &[
        0xff, 0xd8, // SOI
        0xff, 0xc0, 0x00, 0x11, 0x08, // SOF0, len=17, 8-bit
        0xea, 0x60, // height = 60000
        0xea, 0x60, // width = 60000
        0x03, // 3 components
        0x01, 0x11, 0x00, 0x02, 0x11, 0x00, 0x03, 0x11, 0x00,
        0xff, 0xd9, // EOI
    ];
    assert!(thumbjpeg::decode(bomb).is_err());
}

#[test]
fn lens_spin_handles_inverted_and_non_finite_ranges() {
    let mut spin = Spin::new(f64::NAN, 10.0, 2, Some(5.0));
    spin.set_range(100.0, 10.0);
    assert_eq!(spin.low, 10.0);
    assert_eq!(spin.high, 100.0);
    spin.set_value(f64::INFINITY);
    spin.set_value(f64::NEG_INFINITY);
    spin.set_value(f64::NAN);
    assert!(spin.value.is_finite());
}

#[test]
fn state_py_eq_handles_deeply_nested_json() {
    let mut a = Value::from(1);
    let mut b = Value::from(1);
    for _ in 0..200 {
        a = Value::Array(vec![a]);
        b = Value::Array(vec![b]);
    }
    assert!(!py_eq(&a, &b));
}

#[test]
fn rename_and_export_naming_reject_reserved_and_control_chars() {
    for bad in ["CON", "nul", "COM1", "LPT9", "..", ".", "a\x00b", "a\nb"] {
        assert!(rename_mapping(&["/photos/a.jpg".into()], bad).is_err(), "rename {bad:?} should fail");
        assert!(!naming_ok(bad), "naming_ok({bad:?}) should be false");
    }
    assert!(rename_mapping(&["/photos/plain".into()], "bad.").is_err());
    assert!(!naming_ok("{n:9999999999}"));
}

#[test]
fn write_sidecars_rejects_empty_photo_path() {
    let row = json!({
        "id": 1,
        "path": "",
        "rating": 0,
        "label": "",
        "settings": {},
        "user_metadata": {},
        "keywords": ""
    });
    assert!(write_sidecars(&[row]).is_err());
}

#[test]
fn ai_programs_validate_options_and_bound_event_parser() {
    let dir = TempDir::new().unwrap();
    let sys = HostSystem::default();
    for bad in ["-flag", "model\nwith\nnewline", "model\0nul", &"m".repeat(600)] {
        let req = Request {
            executable: vec!["claude".into()],
            workspace: dir.path().to_path_buf(),
            server: json!({}),
            prompt: "hi".into(),
            language: "en".into(),
            model: bad.into(),
            session_id: String::new(),
            context: String::new(),
        };
        assert!(claude_command(&req, &sys).is_err(), "model {bad:?} should fail validation");
    }

    let mut parser = EventParser::new();
    let big_id = "x".repeat(4096);
    let start = Instant::now();
    for i in 0..12_000 {
        let data = json!({
            "type": "assistant",
            "message": {
                "content": [
                    {"type": "tool_use", "id": format!("{big_id}-{i}"), "name": "mcp__grainy__list_photos", "input": {}}
                ]
            }
        });
        let _ = parser.claude(&data);
    }
    assert!(start.elapsed() < Duration::from_secs(5));
}

#[test]
fn python_import_rejects_importing_into_same_library() {
    let dir = TempDir::new().unwrap();
    let lib = dir.path().join("lib");
    let data = dir.path().join("data");
    fs::create_dir_all(&lib).unwrap();
    fs::create_dir_all(&data).unwrap();
    let _catalog = Catalog::new(&lib).unwrap();
    assert!(python_import::prepare(&lib, &data, &lib, &|| false).is_err());
}

#[test]
fn lightroom_import_handles_deep_collection_chain_without_quadratic_hang() {
    let dir = TempDir::new().unwrap();
    let lrcat = dir.path().join("chain.lrcat");
    let lib_dir = dir.path().join("lib");
    let _catalog = Catalog::new(&lib_dir).unwrap();

    let db = Connection::open(&lrcat).unwrap();
    db.execute_batch(
        "CREATE TABLE Adobe_images (id_local INTEGER PRIMARY KEY, rootFile INTEGER, rating REAL, pick REAL, colorLabels TEXT, touchTime REAL, captureTime TEXT, copyName TEXT, masterImage INTEGER);
         CREATE TABLE AgLibraryFile (id_local INTEGER PRIMARY KEY, folder INTEGER, baseName TEXT, extension TEXT);
         CREATE TABLE AgLibraryFolder (id_local INTEGER PRIMARY KEY, rootFolder INTEGER, pathFromRoot TEXT);
         CREATE TABLE AgLibraryRootFolder (id_local INTEGER PRIMARY KEY, absolutePath TEXT);
         CREATE TABLE AgLibraryCollection (id_local INTEGER PRIMARY KEY, name TEXT, parent INTEGER, creationId TEXT);
         CREATE TABLE AgLibraryCollectionImage (id_local INTEGER PRIMARY KEY, collection INTEGER, image INTEGER);
         CREATE TABLE AgLibraryCollectionContent (id_local INTEGER PRIMARY KEY, collection INTEGER, owningModule TEXT, content TEXT);",
    )
    .unwrap();
    db.execute_batch("BEGIN").unwrap();
    for i in 1..=2500 {
        let parent: Option<i64> = if i == 1 { None } else { Some(i - 1) };
        db.execute(
            "INSERT INTO AgLibraryCollection(id_local, name, parent, creationId) VALUES(?, ?, ?, ?)",
            grainy_catalog::rusqlite::params![i, format!("c{i}"), parent, "com.adobe.ag.library.collection"],
        )
        .unwrap();
    }
    // Add a small cycle too.
    db.execute(
        "INSERT INTO AgLibraryCollection(id_local, name, parent, creationId) VALUES(3001, 'cyc1', 3002, 'com.adobe.ag.library.collection')",
        [],
    )
    .unwrap();
    db.execute(
        "INSERT INTO AgLibraryCollection(id_local, name, parent, creationId) VALUES(3002, 'cyc2', 3001, 'com.adobe.ag.library.collection')",
        [],
    )
    .unwrap();
    db.execute_batch("COMMIT").unwrap();
    drop(db);

    let start = Instant::now();
    let mut clock = SystemClock::default();
    let result = import::import_catalog(&lrcat, &lib_dir, None, &mut |_| Ok(()), false, &mut clock).unwrap();
    assert!(start.elapsed() < Duration::from_secs(10), "lightroom chain import took {:?}", start.elapsed());
    assert_eq!(result["collections"], json!(2503));
}
