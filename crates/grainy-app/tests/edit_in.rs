//! Integration tests for Edit In external editor (settings persistence, TIFF 16-bit/8-bit export with
//! ProPhoto/Adobe RGB/sRGB, file watch, auto-import, stacking with original, subsequent-save reload) and
//! Open in Explorer/Finder (`Ctrl+R`).

mod common;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use eframe::egui;
use egui_kittest::Harness;
use grainy_app::commands::photo_actions::{FolderOpener, PhotoActions};
use grainy_app::commands::Invocation;
use grainy_app::context::memory_document;
use grainy_app::document::catalog::CatalogDocument;
use grainy_app::edit_in::{self, EditColorSpace, EditFormat, EditorLauncher, ExternalEditor};
use grainy_app::folder_watch::{self, WatchState};
use grainy_app::render::TestCard;
use grainy_app::{AppContext, GrainyApp};
use grainy_catalog::{workflow, Catalog};
use grainy_i18n::Language;
use image::{ColorType, ImageDecoder, ImageReader};

struct FakeLauncher {
    launches: Arc<Mutex<Vec<(ExternalEditor, PathBuf)>>>,
}

impl EditorLauncher for FakeLauncher {
    fn launch(&self, editor: &ExternalEditor, file: &Path) -> Result<(), String> {
        self.launches.lock().unwrap().push((editor.clone(), file.to_path_buf()));
        Ok(())
    }
}

struct FakeFolderOpener {
    opened: Arc<Mutex<Vec<PathBuf>>>,
}

impl FolderOpener for FakeFolderOpener {
    fn open(&mut self, folder: &Path) {
        self.opened.lock().unwrap().push(folder.to_path_buf());
    }
}

fn wait_until(cx: &mut AppContext, mut done: impl FnMut(&AppContext) -> bool) {
    let start = Instant::now();
    while !done(cx) {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "timed out waiting for background job; status={}",
            cx.status()
        );
        folder_watch::poll(cx);
        cx.jobs.poll().into_iter().for_each(|finish| finish(cx));
        if let Some(job) = cx.document_mut().listing_job() {
            if let Ok(listing) = job() {
                cx.document_mut().apply_listing(listing);
            }
        }
        std::thread::sleep(Duration::from_millis(15));
    }
}

fn overwrite_tiff_as_external_edit(path: &Path, rgb: [u8; 3], bump_secs: u64) {
    let img = image::RgbImage::from_pixel(32, 24, image::Rgb(rgb));
    img.save_with_format(path, image::ImageFormat::Tiff).expect("write modified TIFF");
    let future = SystemTime::now() + Duration::from_secs(bump_secs);
    let file = std::fs::OpenOptions::new().write(true).open(path).expect("reopen TIFF");
    let _ = file.set_modified(future);
}

#[test]
fn settings_round_trip_persists_multiple_editors_in_settings_json() {
    let _lock = common::language_lock();
    let dir = common::temp_dir("edit_in_settings");
    let data = common::data_dir(&dir);
    std::fs::create_dir_all(&data).unwrap();

    let configured = vec![
        ExternalEditor {
            name: "Photoshop".into(),
            path: r"C:\Apps\Photoshop.exe".into(),
            format: EditFormat::Tiff16,
            color_space: EditColorSpace::ProPhoto,
        },
        ExternalEditor {
            name: "Affinity Photo".into(),
            path: r"C:\Apps\Photo.exe".into(),
            format: EditFormat::Tiff16,
            color_space: EditColorSpace::AdobeRgb,
        },
        ExternalEditor {
            name: "GIMP".into(),
            path: r"C:\Apps\gimp.exe".into(),
            format: EditFormat::Tiff8,
            color_space: EditColorSpace::Srgb,
        },
    ];

    let egui = egui::Context::default();
    let mut cx = AppContext::new(&egui, Box::<TestCard>::default(), memory_document());
    cx.set_data_folder(Some(data.clone()));
    edit_in::save_editors(&mut cx, configured.clone()).expect("save external editors");
    assert_eq!(edit_in::editors(&mut cx), configured);

    // Reload from settings.json on a fresh AppContext.
    let mut fresh = AppContext::new(&egui, Box::<TestCard>::default(), memory_document());
    fresh.set_data_folder(Some(data));
    assert_eq!(edit_in::editors(&mut fresh), configured);
}

#[test]
fn edit_in_exports_watches_imports_and_stacks_with_original() {
    let _lock = common::language_lock();
    grainy_i18n::set_language(Language::English);
    let dir = common::temp_dir("edit_in_roundtrip");
    let photos_dir = dir.join("photos");
    let library_dir = dir.join("library");
    let data_dir = common::data_dir(&dir);
    std::fs::create_dir_all(&photos_dir).unwrap();
    std::fs::create_dir_all(&data_dir).unwrap();

    let source = photos_dir.join("sample_photo.png");
    image::RgbImage::from_pixel(40, 30, image::Rgb([80, 120, 160])).save(&source).unwrap();
    let original_bytes = std::fs::read(&source).unwrap();

    let doc = CatalogDocument::open(&library_dir).expect("open catalog");
    let egui = egui::Context::default();
    let mut cx = AppContext::new(&egui, Box::<TestCard>::default(), Box::new(doc));
    cx.set_data_folder(Some(data_dir));
    cx.state::<WatchState>().automatic_off = true;
    edit_in::set_settle_duration(&mut cx, Duration::ZERO);

    let launches = Arc::new(Mutex::new(Vec::new()));
    edit_in::set_launcher(&mut cx, Arc::new(FakeLauncher { launches: launches.clone() }));

    // Import the original photo into the catalog.
    cx.open_paths(vec![source.clone()]);
    wait_until(&mut cx, |cx| !cx.jobs.running("import") && !cx.document().is_empty());
    let original_id = cx.document().current_id();
    assert_ne!(original_id, 0);

    // Configure two external editors (TIFF 16-bit ProPhoto RGB and TIFF 8-bit Adobe RGB).
    edit_in::save_editors(
        &mut cx,
        vec![
            ExternalEditor {
                name: "Photoshop".into(),
                path: "/fake/photoshop".into(),
                format: EditFormat::Tiff16,
                color_space: EditColorSpace::ProPhoto,
            },
            ExternalEditor {
                name: "GIMP".into(),
                path: "/fake/gimp".into(),
                format: EditFormat::Tiff8,
                color_space: EditColorSpace::AdobeRgb,
            },
        ],
    )
    .unwrap();

    // 1. Run primary Edit In (TIFF 16-bit, ProPhoto RGB).
    assert!(cx.run("photo.edit_in"));
    wait_until(&mut cx, |cx| !cx.jobs.running(edit_in::EXPORT_JOB) && !launches.lock().unwrap().is_empty());

    let (launched_editor, edit1_path) = launches.lock().unwrap()[0].clone();
    assert_eq!(launched_editor.name, "Photoshop");
    assert_eq!(edit1_path, photos_dir.join("sample_photo-Edit.tif"));
    assert!(edit1_path.is_file(), "exported TIFF should sit beside original");
    assert_eq!(std::fs::read(&source).unwrap(), original_bytes, "original photo must stay untouched");

    // Verify 16-bit RGB TIFF and exact embedded ProPhoto ICC profile (TIFF tag 34675).
    {
        let decoder = ImageReader::open(&edit1_path).unwrap().into_decoder().unwrap();
        assert_eq!(decoder.color_type(), ColorType::Rgb16);
        let reference = dir.join("canonical.tif");
        let request = grainy_engine::files::ExportRequest {
            format: grainy_codecs::ExportFormat::Tiff16,
            color_space: "ProPhoto RGB".into(),
            ..Default::default()
        };
        grainy_engine::files::export_photo(&source, &reference, &cx.settings().0, &request).unwrap();
        assert_eq!(image::open(&edit1_path).unwrap().into_rgb16(), image::open(reference).unwrap().into_rgb16());
        let raw = std::fs::read(&edit1_path).unwrap();
        let expected_icc = grainy_cms::profile("ProPhoto RGB").unwrap();
        assert!(
            raw.windows(expected_icc.bytes().len()).any(|w| w == expected_icc.bytes()),
            "expected embedded ProPhoto RGB ICC profile"
        );
    }

    // Simulate the external editor saving changes to the TIFF.
    overwrite_tiff_as_external_edit(&edit1_path, [220, 40, 40], 5);
    wait_until(&mut cx, |cx| !cx.jobs.running(edit_in::IMPORT_JOB) && cx.document().photos().len() == 2);

    let catalog = Catalog::open_reader(&library_dir).unwrap();
    let members = workflow::stack_members(&catalog, original_id as i64).unwrap();
    assert_eq!(members.len(), 2, "edited TIFF should be stacked with original");
    let edit1_id = members.iter().copied().find(|&id| id != original_id as i64).unwrap();
    let order = workflow::stack_order(&catalog, edit1_id, None).unwrap();
    assert_eq!(order[0], edit1_id, "newly imported external edit should become stack cover");

    // 2. Subsequent save on the same watched file updates preview without duplicating catalog rows.
    overwrite_tiff_as_external_edit(&edit1_path, [40, 220, 40], 10);
    wait_until(&mut cx, |cx| {
        !cx.jobs.running(edit_in::RELOAD_JOB) && cx.status().contains("Updated preview from external edit")
    });
    assert_eq!(cx.document().photos().len(), 2, "second save must not duplicate photo rows");

    // 3. Run second external editor (index 1: GIMP, TIFF 8-bit, Adobe RGB) on original photo.
    let orig_idx = cx.document().photos().iter().position(|p| p.id == original_id).unwrap();
    cx.select_photo(orig_idx);
    assert!(cx.run_with("photo.edit_in", &Invocation::value(1u64)));
    wait_until(&mut cx, |cx| !cx.jobs.running(edit_in::EXPORT_JOB) && launches.lock().unwrap().len() == 2);

    let (launched_editor2, edit2_path) = launches.lock().unwrap()[1].clone();
    assert_eq!(launched_editor2.name, "GIMP");
    assert_eq!(edit2_path, photos_dir.join("sample_photo-Edit_2.tif"));
    {
        let decoder = ImageReader::open(&edit2_path).unwrap().into_decoder().unwrap();
        assert_eq!(decoder.color_type(), ColorType::Rgb8);
        let raw = std::fs::read(&edit2_path).unwrap();
        let expected_icc = grainy_cms::profile("Adobe RGB").unwrap();
        assert!(
            raw.windows(expected_icc.bytes().len()).any(|w| w == expected_icc.bytes()),
            "expected embedded Adobe RGB ICC profile"
        );
    }

    // Simulate GIMP saving; verify it joins the existing 2-photo stack as member #3 and becomes cover.
    overwrite_tiff_as_external_edit(&edit2_path, [40, 40, 220], 15);
    wait_until(&mut cx, |cx| !cx.jobs.running(edit_in::IMPORT_JOB) && cx.document().photos().len() == 3);

    let catalog2 = Catalog::open_reader(&library_dir).unwrap();
    let members3 = workflow::stack_members(&catalog2, original_id as i64).unwrap();
    assert_eq!(members3.len(), 3, "second external edit must preserve existing stack members");
    let edit2_id = members3.iter().copied().find(|&id| id != original_id as i64 && id != edit1_id).unwrap();
    let order3 = workflow::stack_order(&catalog2, edit2_id, None).unwrap();
    assert_eq!(order3[0], edit2_id, "latest external edit should sit at top of stack");
}

#[test]
fn edit_in_dialog_and_show_folder_shortcut_work() {
    let _lock = common::language_lock();
    grainy_i18n::set_language(Language::English);
    let dir = common::temp_dir("edit_in_dialog");
    let source = dir.join("shot.png");
    image::RgbImage::from_pixel(16, 12, image::Rgb([100, 100, 100])).save(&source).unwrap();

    let opened_folders = Arc::new(Mutex::new(Vec::new()));
    let opener = FakeFolderOpener { opened: opened_folders.clone() };

    let mut harness = Harness::builder().with_size(egui::vec2(1024.0, 720.0)).build_eframe(|cc| {
        let mut doc = memory_document();
        doc.add_files(vec![source.clone()], &[]).unwrap();
        let mut app = GrainyApp::with_document(&cc.egui_ctx, Box::<TestCard>::default(), doc);
        app.cx.state::<PhotoActions>().opener = Some(Box::new(opener));
        app
    });
    harness.run_steps(2);

    // Triggering photo.edit_in with no editors configured opens the External Editors dialog cleanly.
    harness.state_mut().cx.run("photo.edit_in");
    harness.run_steps(2);
    assert!(harness.state().cx.status().contains("No external editor"));

    // Verify Ctrl+R runs photo.show_folder and opens the photo's parent directory.
    harness.state_mut().cx.run_with("photo.show_folder", &Invocation::key("Ctrl+R"));
    harness.run_steps(1);
    let folders = opened_folders.lock().unwrap();
    assert_eq!(folders.as_slice(), &[dir]);
}
