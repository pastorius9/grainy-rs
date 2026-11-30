//! Reproduction and regression tests for safe "Overwrite earlier export" behaviour in the app.

mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use eframe::egui;
use grainy_app::commands::export as commands;
use grainy_app::document::catalog::CatalogDocument;
use grainy_app::export::{self, ExportOptions, FORMATS};
use grainy_app::render::TestCard;
use grainy_app::AppContext;
use grainy_catalog::Catalog;
use grainy_core::export::CollisionPolicy;
use grainy_i18n::Language;
use serde_json::json;

struct Library {
    src: PathBuf,
    out: PathBuf,
    lib: PathBuf,
    cx: AppContext,
}

fn write_sample_png(path: &Path) {
    let image =
        image::RgbImage::from_fn(32, 24, |x, y| image::Rgb([((x * 7) % 256) as u8, ((y * 11) % 256) as u8, 128]));
    image.save(path).expect("write sample png");
}

fn setup_library(name: &str, filenames: &[&str]) -> Library {
    let dir = common::temp_dir(name);
    let (src, out, lib) = (dir.join("src"), dir.join("out"), dir.join("lib"));
    for folder in [&src, &out, &lib] {
        std::fs::create_dir_all(folder).unwrap();
    }
    let catalog = Catalog::new(&lib).unwrap();
    let info = json!({"format": "png", "width": 32, "height": 24});
    for &fname in filenames {
        let p = src.join(fname);
        write_sample_png(&p);
        catalog.add(&p.to_string_lossy(), None, Some(&info), false).unwrap();
    }
    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.refresh_now().unwrap();
    let mut cx = AppContext::new(&egui::Context::default(), Box::new(TestCard::default()), Box::new(doc));
    let first = cx.doc.index_of(1).expect("first photo listed");
    cx.select_photo(first);
    Library { src, out, lib, cx }
}

fn wait_export(cx: &mut AppContext) {
    let started = Instant::now();
    while cx.jobs.running("export") {
        for finished in cx.jobs.poll() {
            finished(cx);
        }
        assert!(started.elapsed() < Duration::from_secs(60), "export job timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn repro_camera_jpeg_beside_imported_photo_must_not_be_overwritten() {
    let _turn = common::language_lock();
    grainy_i18n::set_language(Language::English);
    let mut l = setup_library("overwrite-repro-camera-jpg", &["DSC_1234.png"]);

    // Camera JPEG sitting next to the imported photo, NOT in the catalog.
    let camera_jpg = l.src.join("DSC_1234.JPG");
    let camera_bytes = b"CAMERA_SOOC_JPEG_DO_NOT_LOSE".to_vec();
    std::fs::write(&camera_jpg, &camera_bytes).unwrap();

    let opts = ExportOptions {
        folder: l.src.to_string_lossy().into_owned(),
        format: FORMATS.iter().position(|f| *f == "JPEG").unwrap(),
        naming: "{stem}".into(),
        collision: CollisionPolicy::Overwrite,
        ..ExportOptions::default()
    };
    commands::start_export(&mut l.cx, opts);
    wait_export(&mut l.cx);

    assert_eq!(
        std::fs::read(&camera_jpg).unwrap(),
        camera_bytes,
        "camera JPEG beside imported photo must NEVER be overwritten"
    );
    assert!(l.cx.dialog_open("export_failures"), "refused overwrite must be reported as a failure");
}

#[test]
fn repro_unrelated_file_not_in_catalog_must_not_be_overwritten() {
    let _turn = common::language_lock();
    grainy_i18n::set_language(Language::English);
    let mut l = setup_library("overwrite-repro-unrelated", &["DSC_1234.png"]);

    let unrelated = l.out.join("DSC_1234_grainy.jpg");
    let user_bytes = b"UNRELATED_USER_DOCUMENT_BYTES".to_vec();
    std::fs::write(&unrelated, &user_bytes).unwrap();

    let opts = ExportOptions {
        folder: l.out.to_string_lossy().into_owned(),
        format: FORMATS.iter().position(|f| *f == "JPEG").unwrap(),
        naming: "{stem}_grainy".into(),
        collision: CollisionPolicy::Overwrite,
        ..ExportOptions::default()
    };
    commands::start_export(&mut l.cx, opts);
    wait_export(&mut l.cx);

    assert_eq!(
        std::fs::read(&unrelated).unwrap(),
        user_bytes,
        "unrelated file not exported by Grainy must NEVER be overwritten"
    );
    assert!(l.cx.dialog_open("export_failures"), "refused overwrite must be reported as a failure");
}

#[test]
fn repro_externally_edited_earlier_export_must_not_be_overwritten() {
    let _turn = common::language_lock();
    grainy_i18n::set_language(Language::English);
    let mut l = setup_library("overwrite-repro-edited-export", &["DSC_1234.png"]);

    // Step 1: Grainy creates an export legitimately.
    let first_opts = ExportOptions {
        folder: l.out.to_string_lossy().into_owned(),
        format: FORMATS.iter().position(|f| *f == "JPEG").unwrap(),
        naming: "{stem}_grainy".into(),
        collision: CollisionPolicy::Rename,
        ..ExportOptions::default()
    };
    commands::start_export(&mut l.cx, first_opts);
    wait_export(&mut l.cx);

    let exported = l.out.join("DSC_1234_grainy.jpg");
    assert!(exported.is_file());

    // Step 2: User edits that export in another program.
    let edited_bytes = b"USER_RETOUCHED_IN_ANOTHER_PROGRAM".to_vec();
    std::fs::write(&exported, &edited_bytes).unwrap();

    // Step 3: Re-export with Overwrite must refuse because the file changed since Grainy wrote it.
    let overwrite_opts = ExportOptions {
        folder: l.out.to_string_lossy().into_owned(),
        format: FORMATS.iter().position(|f| *f == "JPEG").unwrap(),
        naming: "{stem}_grainy".into(),
        collision: CollisionPolicy::Overwrite,
        ..ExportOptions::default()
    };
    commands::start_export(&mut l.cx, overwrite_opts);
    wait_export(&mut l.cx);

    assert_eq!(std::fs::read(&exported).unwrap(), edited_bytes, "externally edited export must NEVER be overwritten");
    assert!(l.cx.dialog_open("export_failures"), "refused overwrite must be reported as a failure");
}

#[test]
fn repro_original_plus_settings_third_party_xmp_must_not_be_overwritten() {
    let _turn = common::language_lock();
    grainy_i18n::set_language(Language::English);
    let mut l = setup_library("overwrite-repro-third-party-xmp", &["DSC_1234.png"]);

    // Another program's .xmp sidecar sits in the export folder.
    let foreign_xmp = l.out.join("DSC_1234.xmp");
    let foreign_bytes = b"<x:xmpmeta>third-party Lightroom edits</x:xmpmeta>".to_vec();
    std::fs::write(&foreign_xmp, &foreign_bytes).unwrap();

    let opts = ExportOptions {
        folder: l.out.to_string_lossy().into_owned(),
        format: FORMATS.iter().position(|f| *f == "Original").unwrap(),
        naming: "{stem}".into(),
        collision: CollisionPolicy::Overwrite,
        ..ExportOptions::default()
    };
    commands::start_export(&mut l.cx, opts);
    wait_export(&mut l.cx);

    assert_eq!(
        std::fs::read(&foreign_xmp).unwrap(),
        foreign_bytes,
        "another program's .xmp sidecar must NEVER be overwritten"
    );
    assert!(
        !l.out.join("DSC_1234.png").exists(),
        "must not write half of an Original+Settings pair when the .xmp cannot be replaced"
    );
    assert!(l.cx.dialog_open("export_failures"), "refused overwrite must be reported as a failure");
}

#[test]
fn repro_protected_originals_query_failure_must_not_fail_open() {
    let _turn = common::language_lock();
    grainy_i18n::set_language(Language::English);
    let dir = common::temp_dir("overwrite-repro-fail-open");
    let lib = dir.join("lib");
    std::fs::create_dir_all(&lib).unwrap();
    let catalog = Catalog::new(&lib).unwrap();
    // Simulate a catalog whose photos table cannot be queried.
    catalog.connection().execute_batch("DROP TABLE photos;").unwrap();
    let res = export::protected_originals_of(&catalog);
    assert!(res.is_err(), "protected_originals_of must fail closed (Err) when the photos table query fails");
    let err = res.unwrap_err();
    assert!(!grainy_app::text::contains_hangul(&err), "English mode error must not leak Hangul: {err}");
    assert!(err.contains("original photos could not be read"), "got: {err}");
}

#[test]
fn unchanged_export_replaces_while_refused_item_leaves_file_untouched_and_batch_continues() {
    let _turn = common::language_lock();
    grainy_i18n::set_language(Language::English);
    let mut l = setup_library("overwrite-mixed-batch", &["A_unproven.png", "B_verified.png"]);

    // Export B_verified legitimately first (creates receipt for B_verified.jpg).
    let idx_b = l.cx.doc.index_of(2).unwrap();
    l.cx.select_photo(idx_b);
    let first_opts = ExportOptions {
        folder: l.out.to_string_lossy().into_owned(),
        format: FORMATS.iter().position(|f| *f == "JPEG").unwrap(),
        quality: 60,
        naming: "{stem}".into(),
        collision: CollisionPolicy::Rename,
        ..ExportOptions::default()
    };
    commands::start_export(&mut l.cx, first_opts);
    wait_export(&mut l.cx);
    let b_out = l.out.join("B_verified.jpg");
    let b_first_bytes = std::fs::read(&b_out).unwrap();

    // Put an unproven foreign file at A_unproven.jpg.
    let a_out = l.out.join("A_unproven.jpg");
    let a_foreign_bytes = b"FOREIGN_A_MUST_STAY".to_vec();
    std::fs::write(&a_out, &a_foreign_bytes).unwrap();

    // Select both photos and export with Overwrite + quality 95.
    let idx_a = l.cx.doc.index_of(1).unwrap();
    l.cx.doc.select(idx_a);
    l.cx.doc.toggle_selected(idx_b);
    let overwrite_opts = ExportOptions {
        folder: l.out.to_string_lossy().into_owned(),
        format: FORMATS.iter().position(|f| *f == "JPEG").unwrap(),
        quality: 95,
        naming: "{stem}".into(),
        collision: CollisionPolicy::Overwrite,
        ..ExportOptions::default()
    };
    commands::start_export(&mut l.cx, overwrite_opts);
    wait_export(&mut l.cx);

    // A was refused and untouched (and NOT renamed to A_unproven_2.jpg!); B was replaced cleanly!
    assert_eq!(std::fs::read(&a_out).unwrap(), a_foreign_bytes);
    assert!(!l.out.join("A_unproven_2.jpg").exists(), "refused overwrite must not silently add a number");
    assert!(std::fs::read(&b_out).unwrap().len() > b_first_bytes.len(), "verified B export must be updated");
    assert!(l.cx.dialog_open("export_failures"), "failure for A must be shown");
}

#[test]
fn v060_catalog_preexisting_exports_are_unproven_and_catalog_schema_stays_unchanged() {
    let _turn = common::language_lock();
    grainy_i18n::set_language(Language::Korean);
    let mut l = setup_library("overwrite-v060-compat", &["DSC_1234.png"]);

    // Export once with Rename (writes both catalog export_history and sibling export_receipts.sqlite).
    let opts = ExportOptions {
        folder: l.out.to_string_lossy().into_owned(),
        format: FORMATS.iter().position(|f| *f == "JPEG").unwrap(),
        naming: "{stem}".into(),
        collision: CollisionPolicy::Rename,
        ..ExportOptions::default()
    };
    commands::start_export(&mut l.cx, opts);
    wait_export(&mut l.cx);
    let out_file = l.out.join("DSC_1234.jpg");
    let v060_bytes = std::fs::read(&out_file).unwrap();

    // Remove export_receipts.sqlite to simulate a catalog coming from v0.6.0 (export_history exists, no receipts).
    let receipt_db = l.lib.join(grainy_catalog::export_receipts::RECEIPTS_FILENAME);
    assert!(receipt_db.is_file(), "sibling receipt DB must exist after export");
    for suffix in ["", "-wal", "-shm"] {
        let p = l.lib.join(format!("{}{suffix}", grainy_catalog::export_receipts::RECEIPTS_FILENAME));
        let _ = std::fs::remove_file(p);
    }

    // Overwrite must treat pre-receipt file as unproven, leave it untouched, and report failure.
    let ow_opts = ExportOptions {
        folder: l.out.to_string_lossy().into_owned(),
        format: FORMATS.iter().position(|f| *f == "JPEG").unwrap(),
        quality: 60,
        naming: "{stem}".into(),
        collision: CollisionPolicy::Overwrite,
        ..ExportOptions::default()
    };
    commands::start_export(&mut l.cx, ow_opts);
    wait_export(&mut l.cx);
    assert_eq!(std::fs::read(&out_file).unwrap(), v060_bytes);
    assert!(l.cx.dialog_open("export_failures"));

    // Verify catalog.sqlite has NO non-v0.6.0 tables added.
    let reader = Catalog::open_reader(&l.lib).unwrap();
    let tables: Vec<String> = reader
        .rows("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name", [])
        .unwrap()
        .into_iter()
        .filter_map(|r| r["name"].as_str().map(str::to_owned))
        .collect();
    assert!(
        !tables.iter().any(|t| t.contains("receipt")),
        "catalog.sqlite schema must remain v0.6.0-compatible: {tables:?}"
    );
}

#[test]
fn original_imported_after_export_is_never_overwritten_even_with_valid_receipt() {
    let _turn = common::language_lock();
    grainy_i18n::set_language(Language::English);
    let mut l = setup_library("overwrite-reimported-original", &["DSC_1234.png"]);

    // Export DSC_1234.png -> out/DSC_1234.jpg (creates a valid receipt!).
    let opts = ExportOptions {
        folder: l.out.to_string_lossy().into_owned(),
        format: FORMATS.iter().position(|f| *f == "JPEG").unwrap(),
        quality: 90,
        naming: "{stem}".into(),
        collision: CollisionPolicy::Rename,
        ..ExportOptions::default()
    };
    commands::start_export(&mut l.cx, opts);
    wait_export(&mut l.cx);

    let exported = l.out.join("DSC_1234.jpg");
    let kept_bytes = std::fs::read(&exported).unwrap();

    // Now import out/DSC_1234.jpg into the catalog as an original photo!
    let info = json!({"format": "jpg", "width": 32, "height": 24});
    l.cx.doc.metadata_catalog().unwrap().add(&exported.to_string_lossy(), None, Some(&info), false).unwrap();

    // Attempting Overwrite onto out/DSC_1234.jpg MUST be refused despite the valid receipt!
    let ow_opts = ExportOptions {
        folder: l.out.to_string_lossy().into_owned(),
        format: FORMATS.iter().position(|f| *f == "JPEG").unwrap(),
        quality: 50,
        naming: "{stem}".into(),
        collision: CollisionPolicy::Overwrite,
        ..ExportOptions::default()
    };
    commands::start_export(&mut l.cx, ow_opts);
    wait_export(&mut l.cx);
    assert_eq!(
        std::fs::read(&exported).unwrap(),
        kept_bytes,
        "newly imported catalog original must NEVER be overwritten"
    );
    assert!(l.cx.dialog_open("export_failures"));
}

#[test]
fn original_plus_settings_replaces_only_when_both_photo_and_xmp_are_proven_and_unchanged() {
    let _turn = common::language_lock();
    grainy_i18n::set_language(Language::English);
    let mut l = setup_library("overwrite-original-pair", &["DSC_1234.png"]);

    // First export Original + Settings (creates receipts for BOTH .png and .xmp).
    let opts = ExportOptions {
        folder: l.out.to_string_lossy().into_owned(),
        format: FORMATS.iter().position(|f| *f == "Original").unwrap(),
        naming: "{stem}".into(),
        collision: CollisionPolicy::Rename,
        ..ExportOptions::default()
    };
    commands::start_export(&mut l.cx, opts);
    wait_export(&mut l.cx);
    let out_png = l.out.join("DSC_1234.png");
    let out_xmp = l.out.join("DSC_1234.xmp");
    assert!(out_png.is_file() && out_xmp.is_file());

    // Change exposure and re-export with Overwrite -> BOTH proven -> replaces cleanly!
    l.cx.edit_state_mut().set("exposure", 1.25);
    let ow_opts = ExportOptions {
        folder: l.out.to_string_lossy().into_owned(),
        format: FORMATS.iter().position(|f| *f == "Original").unwrap(),
        naming: "{stem}".into(),
        collision: CollisionPolicy::Overwrite,
        ..ExportOptions::default()
    };
    commands::start_export(&mut l.cx, ow_opts.clone());
    wait_export(&mut l.cx);
    assert!(!l.cx.dialog_open("export_failures"), "verified Original+Settings pair must overwrite cleanly");
    let updated_xmp = std::fs::read_to_string(&out_xmp).unwrap();
    assert!(updated_xmp.contains("1.25"), "updated XMP must contain new exposure");

    // Modify the .xmp externally -> subsequent Overwrite MUST refuse and keep BOTH files untouched!
    let custom_xmp = b"<x:xmpmeta>user hand-edited sidecar</x:xmpmeta>".to_vec();
    std::fs::write(&out_xmp, &custom_xmp).unwrap();
    l.cx.edit_state_mut().set("exposure", -2.0);
    commands::start_export(&mut l.cx, ow_opts);
    wait_export(&mut l.cx);
    assert_eq!(std::fs::read(&out_xmp).unwrap(), custom_xmp, "edited .xmp must stay untouched");
    assert!(l.cx.dialog_open("export_failures"));
}

#[test]
fn multi_preset_overwrite_collision_and_session_mode_and_bilingual_refusals() {
    use grainy_core::export::{ExportPreset, ExportSpec};
    use grainy_platform::export_safety::OverwriteRefusal;
    use grainy_service::export::PlanRefusal;

    let _turn = common::language_lock();
    grainy_i18n::set_language(Language::English);
    let mut l = setup_library("overwrite-multi-preset", &["DSC_1234.png"]);

    // Two presets producing the exact same filename under Overwrite:
    // Preset 1 writes DSC_1234.jpg; Preset 2 MUST be refused instead of overwriting Preset 1!
    let p1 = ExportPreset {
        id: "user.p1".into(),
        name: "Preset 1".into(),
        builtin: false,
        spec: ExportSpec {
            format: "JPEG".into(),
            quality: 95,
            naming: "{stem}".into(),
            collision: CollisionPolicy::Overwrite,
            ..ExportSpec::default()
        },
    };
    let p2 = ExportPreset {
        id: "user.p2".into(),
        name: "Preset 2".into(),
        builtin: false,
        spec: ExportSpec {
            format: "JPEG".into(),
            quality: 50,
            naming: "{stem}".into(),
            collision: CollisionPolicy::Overwrite,
            ..ExportSpec::default()
        },
    };
    commands::start_multi_export(&mut l.cx, l.out.to_string_lossy().into_owned(), vec![p1, p2]);
    wait_export(&mut l.cx);
    assert!(l.out.join("DSC_1234.jpg").is_file());
    assert!(l.cx.dialog_open("export_failures"), "second colliding preset must be refused");

    // Verify EVERY OverwriteRefusal and PlanRefusal Korean key translates cleanly to Hangul-free English!
    let all_overwrite = [
        OverwriteRefusal::OriginalProtected,
        OverwriteRefusal::SidecarProtected,
        OverwriteRefusal::AuxiliaryInputProtected,
        OverwriteRefusal::OverwriteNotAllowed,
        OverwriteRefusal::NoReceipt,
        OverwriteRefusal::ReceiptStoreUnreadable,
        OverwriteRefusal::NotRegularFile,
        OverwriteRefusal::Symlink,
        OverwriteRefusal::HardLink,
        OverwriteRefusal::PathMismatch,
        OverwriteRefusal::FileModified,
        OverwriteRefusal::SidecarUnproven,
        OverwriteRefusal::SidecarModified,
        OverwriteRefusal::SidecarUnsafeTarget,
        OverwriteRefusal::CheckFailed,
    ];
    for r in all_overwrite {
        let ko = r.korean_message();
        assert!(grainy_app::text::contains_hangul(ko), "expected Korean text for {r:?}");
        let en = grainy_app::text::tr(ko);
        assert!(!grainy_app::text::contains_hangul(&en), "English translation leaked Hangul for {r:?}: {en:?}");
    }
    for p in [PlanRefusal::BatchCollision, PlanRefusal::MultiPresetCollision, PlanRefusal::PathEscape] {
        let ko = p.korean_message();
        assert!(grainy_app::text::contains_hangul(ko), "expected Korean text for {p:?}");
        let en = grainy_app::text::tr(ko);
        assert!(!grainy_app::text::contains_hangul(&en), "English translation leaked Hangul for {p:?}: {en:?}");
    }
}

#[test]
fn session_mode_protects_all_open_photos_and_uses_in_memory_receipts() {
    let _turn = common::language_lock();
    grainy_i18n::set_language(Language::English);
    let dir = common::temp_dir("overwrite-session-mode");
    let src = dir.join("src");
    let out = dir.join("out");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::create_dir_all(&out).unwrap();
    let photo_a = src.join("A.png");
    let photo_b = src.join("B.png");
    write_sample_png(&photo_a);
    write_sample_png(&photo_b);
    let orig_b_bytes = std::fs::read(&photo_b).unwrap();

    let mut session = grainy_app::session::Session::default();
    session.add([photo_a.clone(), photo_b.clone()]);
    let mut cx = AppContext::new(&egui::Context::default(), Box::new(TestCard::default()), Box::new(session));
    // Select only photo A (index 0).
    cx.select_photo(0);

    // 1. Export photo A to out/A.jpg (records in-memory receipt).
    let opts = ExportOptions {
        folder: out.to_string_lossy().into_owned(),
        format: FORMATS.iter().position(|f| *f == "JPEG").unwrap(),
        quality: 60,
        naming: "{stem}".into(),
        collision: CollisionPolicy::Rename,
        ..ExportOptions::default()
    };
    commands::start_export(&mut cx, opts);
    wait_export(&mut cx);
    let out_a = out.join("A.jpg");
    let v1_bytes = std::fs::read(&out_a).unwrap();

    // 2. Overwrite unchanged out/A.jpg in same session -> succeeds via in-memory receipt!
    let ow_opts = ExportOptions {
        folder: out.to_string_lossy().into_owned(),
        format: FORMATS.iter().position(|f| *f == "JPEG").unwrap(),
        quality: 95,
        naming: "{stem}".into(),
        collision: CollisionPolicy::Overwrite,
        ..ExportOptions::default()
    };
    commands::start_export(&mut cx, ow_opts);
    wait_export(&mut cx);
    assert!(!cx.dialog_open("export_failures"), "unchanged session export must replace cleanly");
    assert!(std::fs::read(&out_a).unwrap().len() > v1_bytes.len());

    // 3. Trying to export photo A onto unselected open session photo B (src/B.png) MUST be refused!
    let hit_b = ExportOptions {
        folder: src.to_string_lossy().into_owned(),
        format: FORMATS.iter().position(|f| *f == "PNG").unwrap(),
        naming: "B".into(),
        collision: CollisionPolicy::Overwrite,
        ..ExportOptions::default()
    };
    commands::start_export(&mut cx, hit_b);
    wait_export(&mut cx);
    assert_eq!(std::fs::read(&photo_b).unwrap(), orig_b_bytes, "other open session photo must NEVER be overwritten");
    assert!(cx.dialog_open("export_failures"));
}
