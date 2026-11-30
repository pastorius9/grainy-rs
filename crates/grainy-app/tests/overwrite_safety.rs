//! File preservation across the desktop export commands.

mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use eframe::egui;
use grainy_app::commands::export as commands;
use grainy_app::document::catalog::CatalogDocument;
use grainy_app::export::{ExportOptions, FORMATS};
use grainy_app::render::TestCard;
use grainy_app::AppContext;
use grainy_catalog::Catalog;
use grainy_core::export::CollisionPolicy;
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
        if fname.ends_with(".dng") {
            std::fs::copy(grainy_testkit::root().join("golden/mcp/_files/bayer0.dng"), &p).unwrap();
        } else {
            write_sample_png(&p);
        }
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

fn options(folder: &Path, format: &str, collision: CollisionPolicy) -> ExportOptions {
    ExportOptions {
        folder: folder.to_string_lossy().into_owned(),
        format: FORMATS.iter().position(|f| *f == format).unwrap(),
        naming: "{stem}".into(),
        collision,
        ..ExportOptions::default()
    }
}

#[test]
fn camera_jpeg_next_to_imported_raw_survives_both_policies() {
    let _turn = common::language_lock();
    let mut lib = setup_library("paired-raw", &["DSC_1234.dng"]);
    let camera = lib.src.join(if cfg!(windows) { "DSC_1234.JPG" } else { "DSC_1234.jpg" });
    std::fs::write(&camera, b"camera JPEG").unwrap();
    for policy in [CollisionPolicy::Skip, CollisionPolicy::Rename] {
        commands::start_export(&mut lib.cx, options(&lib.src, "JPEG", policy));
        wait_export(&mut lib.cx);
        assert_eq!(std::fs::read(&camera).unwrap(), b"camera JPEG");
        assert_eq!(lib.src.join("DSC_1234_2.jpg").exists(), policy == CollisionPolicy::Rename);
    }
}

#[test]
fn edited_and_reimported_exports_survive_and_receipt_database_is_never_opened() {
    let _turn = common::language_lock();
    let mut lib = setup_library("reimported", &["garden.png"]);
    let opts = options(&lib.out, "JPEG", CollisionPolicy::Rename);
    commands::start_export(&mut lib.cx, opts.clone());
    wait_export(&mut lib.cx);
    let db = lib.lib.join("export_receipts.sqlite");
    assert!(!db.exists());
    std::fs::write(&db, b"unknown newer or foreign database").unwrap();
    #[cfg(windows)]
    let lock = {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().read(true).share_mode(0).open(&db).unwrap()
    };
    let output = lib.out.join("garden.jpg");
    let mut edited = std::fs::read(&output).unwrap();
    let stamp = std::fs::metadata(&output).unwrap().modified().unwrap();
    edited[0] ^= 1;
    std::fs::write(&output, &edited).unwrap();
    std::fs::File::options().write(true).open(&output).unwrap().set_modified(stamp).unwrap();
    lib.cx.doc.metadata_catalog().unwrap().add(&output.to_string_lossy(), None, None, false).unwrap();
    commands::start_export(&mut lib.cx, opts);
    wait_export(&mut lib.cx);
    assert_eq!(std::fs::read(&output).unwrap(), edited);
    assert!(lib.out.join("garden_2.jpg").is_file());
    assert!(!lib.cx.dialog_open("export_failures"));
    #[cfg(windows)]
    drop(lock);
    assert_eq!(std::fs::read(db).unwrap(), b"unknown newer or foreign database");
}

#[test]
fn original_pairs_reserve_both_names_and_preserve_crash_backups() {
    let _turn = common::language_lock();
    let mut lib = setup_library("xmp-collision", &["garden.png"]);
    let backup = lib.out.join(".grainy-rollback-orig-1234.tmp");
    std::fs::write(&backup, b"earlier export").unwrap();
    let xmp = lib.out.join("garden.xmp");
    std::fs::create_dir(&xmp).unwrap();
    for policy in [CollisionPolicy::Skip, CollisionPolicy::Rename] {
        commands::start_export(&mut lib.cx, options(&lib.out, "Original", policy));
        wait_export(&mut lib.cx);
        assert!(!lib.out.join("garden.png").exists());
        assert!(xmp.is_dir());
        assert_eq!(lib.out.join("garden_2.png").is_file(), policy == CollisionPolicy::Rename);
        assert_eq!(lib.out.join("garden_2.xmp").is_file(), policy == CollisionPolicy::Rename);
        assert_eq!(std::fs::read(&backup).unwrap(), b"earlier export");
    }
}

#[test]
fn same_name_presets_write_two_files_and_report_them_accurately() {
    let _turn = common::language_lock();
    let mut lib = setup_library("same-name-batch", &["garden.png"]);
    let mut presets = commands::all_presets(&lib.cx);
    presets.truncate(2);
    for preset in &mut presets {
        preset.spec.format = "JPEG".into();
        preset.spec.naming = "same".into();
        preset.spec.subfolder.clear();
    }
    commands::start_multi_export(&mut lib.cx, lib.out.to_string_lossy().into_owned(), presets);
    wait_export(&mut lib.cx);
    assert!(lib.out.join("same.jpg").is_file());
    assert!(lib.out.join("same_2.jpg").is_file());
    assert!(!lib.cx.dialog_open("export_failures"));
}

#[test]
fn two_library_jobs_never_mix_an_original_and_settings() {
    let _turn = common::language_lock();
    let mut first = setup_library("simultaneous-first", &["same.png"]);
    let mut second = setup_library("simultaneous-second", &["same.png"]);
    let second_source = second.src.join("same.png");
    image::RgbImage::from_pixel(8, 8, image::Rgb([9, 8, 7])).save(&second_source).unwrap();
    let first_bytes = std::fs::read(first.src.join("same.png")).unwrap();
    let second_bytes = std::fs::read(second_source).unwrap();
    for (lib, rating) in [(&first, 2), (&second, 4)] {
        lib.cx.doc.metadata_catalog().unwrap().connection().execute("UPDATE photos SET rating = ?1", [rating]).unwrap();
    }
    let opts = options(&first.out, "Original", CollisionPolicy::Rename);
    commands::start_export(&mut first.cx, opts.clone());
    commands::start_export(&mut second.cx, opts);
    wait_export(&mut first.cx);
    wait_export(&mut second.cx);
    let photos = std::fs::read_dir(&first.out)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "png"))
        .collect::<Vec<_>>();
    assert_eq!(photos.len(), [&first, &second].iter().filter(|l| !l.cx.dialog_open("export_failures")).count());
    assert!(!photos.is_empty());
    for path in photos {
        let bytes = std::fs::read(&path).unwrap();
        let expected = if bytes == first_bytes {
            2
        } else {
            assert_eq!(bytes, second_bytes);
            4
        };
        let xmp = std::fs::read_to_string(path.with_extension("xmp")).unwrap();
        assert!(xmp.contains(&format!(r#"xmp:Rating="{expected}""#)), "{xmp}");
    }
}

#[test]
fn queued_presets_preserve_changes_when_original_list_becomes_unreadable() {
    use grainy_app::export::{protected_originals_of, run_batches_with_protected};
    let _turn = common::language_lock();
    let lib = setup_library("vanished-list", &["garden.png"]);
    let catalog = lib.cx.doc.metadata_catalog().unwrap();
    let originals = protected_originals_of(catalog).unwrap();
    let records = [catalog.photo(1).unwrap().unwrap()];
    let opts = options(&lib.out, "JPEG", CollisionPolicy::Rename);
    let mut second = opts.clone();
    second.naming = "incoming".into();
    let occupied = lib.out.join("incoming.jpg");
    let catalog_dir = lib.lib.clone();
    let progress = |done, _| {
        if done == 1 {
            let connection = Catalog::new(&catalog_dir).unwrap();
            connection.connection().execute_batch("DROP TABLE photos").unwrap();
            assert!(protected_originals_of(&connection).is_err());
            std::fs::write(&occupied, b"photo copied during export").unwrap();
        }
    };
    let outcome = run_batches_with_protected(
        &records,
        &[opts, second],
        originals,
        &progress,
        &std::sync::atomic::AtomicBool::new(false),
        false,
    )
    .unwrap();
    assert!(outcome.failures.is_empty(), "{:?}", outcome.failures);
    assert_eq!(outcome.outputs.len(), 2);
    assert_eq!(std::fs::read(occupied).unwrap(), b"photo copied during export");
    assert!(lib.out.join("incoming_2.jpg").is_file());
}

#[test]
fn read_only_restored_library_exports_without_writing_receipts() {
    let _turn = common::language_lock();
    let mut lib = setup_library("restored-library", &["garden.png"]);
    let opts = options(&lib.out, "JPEG", CollisionPolicy::Rename);
    commands::start_export(&mut lib.cx, opts.clone());
    wait_export(&mut lib.cx);
    let occupied = lib.out.join("garden.jpg");
    std::fs::copy(lib.src.join("garden.png"), &occupied).unwrap();
    let existing = std::fs::read(&occupied).unwrap();
    let restored = lib.out.parent().unwrap().join("restored");
    let scratch = restored.with_file_name("scratch");
    std::fs::create_dir(&restored).unwrap();
    std::fs::create_dir(&scratch).unwrap();
    let database = restored.join("catalog.sqlite");
    lib.cx
        .doc
        .metadata_catalog()
        .unwrap()
        .connection()
        .execute("VACUUM INTO ?1", [database.to_str().unwrap()])
        .unwrap();
    let receipt = restored.join("export_receipts.sqlite");
    let future = rusqlite::Connection::open(&receipt).unwrap();
    future.execute_batch("PRAGMA user_version=999; CREATE TABLE future(data BLOB)").unwrap();
    drop(future);
    let bytes = std::fs::read(&receipt).unwrap();
    let mut doc = CatalogDocument::open_read_only(&restored, &scratch).unwrap();
    doc.refresh_now().unwrap();
    let mut cx = AppContext::new(&egui::Context::default(), Box::new(TestCard::default()), Box::new(doc));
    cx.select_photo(cx.doc.index_of(1).unwrap());
    assert!(cx.doc.read_only());
    commands::start_export(&mut cx, opts);
    wait_export(&mut cx);
    assert!(!cx.dialog_open("export_failures"));
    assert!(lib.out.join("garden_2.jpg").is_file());
    assert_eq!(std::fs::read(occupied).unwrap(), existing);
    assert_eq!(std::fs::read(receipt).unwrap(), bytes);
}

#[test]
fn unreadable_original_list_at_start_preserves_the_occupied_output() {
    let _turn = common::language_lock();
    let mut lib = setup_library("invalid-original-list", &["garden.png", "second.png"]);
    let catalog = lib.cx.doc.metadata_catalog().unwrap();
    catalog.connection().execute("UPDATE photos SET path = '' WHERE id = 2", []).unwrap();
    assert!(grainy_app::export::protected_originals_of(catalog).is_err());
    let occupied = lib.out.join("garden.jpg");
    std::fs::write(&occupied, b"an existing photo").unwrap();
    for policy in [CollisionPolicy::Skip, CollisionPolicy::Rename] {
        commands::start_export(&mut lib.cx, options(&lib.out, "JPEG", policy));
        wait_export(&mut lib.cx);
        assert!(!lib.cx.dialog_open("export_failures"));
        assert_eq!(std::fs::read(&occupied).unwrap(), b"an existing photo");
        assert_eq!(lib.out.join("garden_2.jpg").is_file(), policy == CollisionPolicy::Rename);
    }
}
