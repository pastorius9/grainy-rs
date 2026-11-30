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
    let camera = lib.src.join("DSC_1234.JPG");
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
