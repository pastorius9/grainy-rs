use super::*;
use crate::state::settings_eq;

fn linear_fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../golden/rawload/_files/linear.dng")
}

#[test]
fn raw_reset_copied_camera_imports_restore_exact_pixels() {
    let scratch = tempfile::tempdir().unwrap();
    let folder = std::env::var_os("GRAINY_RESET_SAMPLES").map(PathBuf::from).unwrap_or_else(|| {
        let folder = scratch.path().join("samples");
        std::fs::create_dir(&folder).unwrap();
        std::fs::copy(linear_fixture(), folder.join("linear.dng")).unwrap();
        folder
    });
    let catalog = Catalog::new(scratch.path()).unwrap();
    let mut paths: Vec<_> = std::fs::read_dir(folder).unwrap().map(|p| p.unwrap().path()).collect();
    paths.sort();
    assert!(!paths.is_empty());
    for path in paths {
        let (pixels, _, settings) = import::preview(&path, &[]).unwrap();
        let initial = settings.unwrap();
        let report =
            import::import_files(&catalog, std::slice::from_ref(&path), &[], &AtomicBool::new(false), &|_, _, _| {})
                .unwrap();
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        let id = report.added[0] as u64;
        // Verify nothing new was added to the schema or preferences.
        assert!(!catalog.connection().column_exists(None, "photos", "rs_import_start").unwrap());
        assert_eq!(catalog.preference(&format!("raw_import_origin:{id}"), Value::Null).unwrap(), Value::Null);
        let mut doc = CatalogDocument::with_catalog(Catalog::new(scratch.path()).unwrap()).unwrap();
        let mut edit = doc.load(id).unwrap();
        assert!(edit.changed().is_empty(), "{path:?}: {:?}", edit.changed());
        edit.set("exposure", -2);
        edit.commit("Exposure");
        edit.reset();
        assert!(settings_eq(edit.settings(), &initial), "{path:?}");
        assert!(edit.changed().is_empty());
        assert!(edit.undo());
        assert_eq!(edit.settings().f64("exposure"), -2.0);
        assert!(edit.redo());
        let loaded = grainy_engine::files::library::import_source(&path, edit.settings()).unwrap();
        let size = |k: &str| loaded.metadata.get(k).and_then(Value::as_f64).unwrap_or_default();
        let space = if initial.str("working_space") == "ProPhoto" { "ProPhoto RGB" } else { "sRGB" };
        let options = grainy_engine::Options {
            output: grainy_engine::Output::Named(space),
            original_size: Some((size("width"), size("height"))),
            ..Default::default()
        };
        let image = grainy_engine::develop(loaded.photo.source(), &edit.settings().0, &options).unwrap();
        assert_eq!(pixels, image.mapv(|v| (v.clamp(0.0, 1.0) * 255.0) as u8), "{path:?}");
    }
}

#[test]
fn virtual_raw_copy_uses_same_calculated_defaults_without_source_or_history() {
    let scratch = tempfile::tempdir().unwrap();
    let file = scratch.path().join("photo.dng");
    std::fs::copy(linear_fixture(), &file).unwrap();
    let cat = Catalog::new(scratch.path().join("library")).unwrap();
    let rule =
        json!({"scope":"master","enabled":true,"name":"Custom","values":{"raw_kelvin":4090.0,"raw_mode":"custom"}});
    cat.save_preference("raw_defaults_v1", &json!([rule])).unwrap();
    let id = import::import_files(&cat, std::slice::from_ref(&file), &[], &AtomicBool::new(false), &|_, _, _| {})
        .unwrap()
        .added[0];
    let copy = cat.virtual_copy(id).unwrap();
    cat.remove_photos(&[id]).unwrap();
    let mut doc = CatalogDocument::with_catalog(cat).unwrap();
    let edit = doc.load(copy as u64).unwrap();
    assert_eq!(edit.origin().f64("raw_kelvin"), 4090.0);
    assert_eq!(edit.origin().f64("exposure"), 0.75);
    assert!(edit.changed().is_empty());
}

#[test]
fn rule_add_edit_disable_delete_duplicate_import_and_reused_id() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("scan.dng");
    std::fs::copy(linear_fixture(), &file).unwrap();
    let catalog = Catalog::new(temp.path().join("library")).unwrap();
    let rule = json!({"scope":"master","enabled":true,"name":"Test","values":{"exposure":0.185,"noise_luma":4.375,"raw_mode":"custom","raw_kelvin":4111}});
    let run_import = || {
        import::import_files(&catalog, std::slice::from_ref(&file), &[], &AtomicBool::new(false), &|_, _, _| {})
            .unwrap()
            .added
    };
    catalog.save_preference("raw_defaults_v1", &json!([rule])).unwrap();
    let id = run_import()[0];
    let row = catalog.photo(id).unwrap().unwrap();
    let initial = settings_value(&row["settings"]);
    assert_eq!(initial.f64("exposure"), 0.185);

    // Duplicate import is a no-op and does not change the photo or its starting point.
    assert!(run_import().is_empty());

    // Adding an unrelated rule leaves this photo on its named rule.
    let unrelated = json!({"name":"Later","scope":"master","enabled":true,"values":{"exposure":3.0}});
    catalog.save_preference("raw_defaults_v1", &json!([rule, unrelated])).unwrap();
    let base = origin::read(&catalog, &catalog.photo(id).unwrap().unwrap()).unwrap().unwrap();
    assert!(settings_eq(&base.settings, &initial));

    // Turning off the named rule keeps its current values because the rule still exists.
    let mut disabled = rule.clone();
    disabled["enabled"] = false.into();
    catalog.save_preference("raw_defaults_v1", &json!([disabled])).unwrap();
    let base = origin::read(&catalog, &catalog.photo(id).unwrap().unwrap()).unwrap().unwrap();
    assert!(settings_eq(&base.settings, &initial));

    // Editing the named rule updates the starting point and lights up the difference.
    let mut changed = rule.clone();
    changed["values"]["exposure"] = json!(2.25);
    catalog.save_preference("raw_defaults_v1", &json!([changed])).unwrap();
    let base = origin::read(&catalog, &catalog.photo(id).unwrap().unwrap()).unwrap().unwrap();
    assert_eq!(base.settings.f64("exposure"), 2.25);

    // Deleting the named rule falls back to built-in RAW defaults only.
    catalog.save_preference("raw_defaults_v1", &json!([unrelated])).unwrap();
    let base = origin::read(&catalog, &catalog.photo(id).unwrap().unwrap()).unwrap().unwrap();
    assert_eq!(base.settings.f64("exposure"), 0.75);
    assert_eq!(base.settings.f64("noise_luma"), 0.0);

    // Reused ID ignores any stale `raw_import_origin:{id}` preference without deleting it.
    catalog.remove_photos(&[id]).unwrap();
    let stale = format!("raw_import_origin:{id}");
    catalog.save_preference(&stale, &json!({"exposure":-4})).unwrap();
    catalog.save_preference("raw_defaults_v1", &json!([])).unwrap();
    assert_eq!(run_import(), vec![id]);
    let row = catalog.photo(id).unwrap().unwrap();
    assert_eq!(origin::read(&catalog, &row).unwrap().unwrap().settings.f64("exposure"), 0.75);
    assert_eq!(catalog.preference(&stale, Value::Null).unwrap(), json!({"exposure":-4}));
}

#[test]
fn copy_import_preset_counts_as_a_change_and_reset_removes_it() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("copy.dng");
    std::fs::copy(linear_fixture(), &path).unwrap();
    let catalog = Catalog::new(temp.path().join("library")).unwrap();
    let id = import::import_files(&catalog, std::slice::from_ref(&path), &[], &AtomicBool::new(false), &|_, _, _| {})
        .unwrap()
        .added[0];
    let raw_default = settings_value(&catalog.photo(id).unwrap().unwrap()["settings"]);
    let extras = crate::dialogs::import_copy::Extras { preset: "Imported".into(), keywords: String::new() };
    let mut errors = Vec::new();
    let mut preset = grainy_core::defaults();
    preset.set("contrast", 27);
    preset.set("masks", json!([{"adjustments":{"exposure":0.5}}]));
    preset.set("retouch", json!([{"opacity":0.5}]));
    let applied = crate::commands::import::apply_import_extras(
        &catalog,
        id,
        &extras,
        &[("Imported".into(), Value::Object(preset.0))],
        &mut errors,
    )
    .unwrap()
    .unwrap();
    assert!(errors.is_empty());
    assert_eq!(applied.i64("contrast"), 27);

    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    let mut edit = doc.load(id as u64).unwrap();
    assert!(edit.changed().contains_key("contrast"));
    assert!(edit.changed().contains_key("masks"));
    assert!(edit.changed().contains_key("retouch"));
    edit.reset();
    assert!(settings_eq(edit.settings(), &raw_default));
    assert!(edit.changed().is_empty());
}

#[test]
fn mixed_selection_commands_restore_each_start_and_keep_individual_history() {
    use crate::{context::AppContext, render::TestCard};
    let temp = tempfile::tempdir().unwrap();
    let catalog = Catalog::new(temp.path().join("library")).unwrap();
    let mut expected = Vec::new();
    // High-ISO NEF, linear DNG, and three rendered formats (JPG, TIF, PNG).
    let nef_path = temp.path().join("photo-0.nef");
    let nef_info = json!({"format":"NEF","iso":6400,"raw_default_applied":["RAW 기본 현상"]});
    let (nef_start, _) = grainy_raw::raw_defaults::resolve(&nef_info, &[], Some(&nef_path), None).unwrap();
    let nef_id = catalog.add(nef_path.to_str().unwrap(), Some(&nef_start), Some(&nef_info), false).unwrap();
    expected.push((nef_id, nef_start));

    let dng_path = temp.path().join("photo-1.dng");
    std::fs::copy(linear_fixture(), &dng_path).unwrap();
    let dng_id =
        import::import_files(&catalog, std::slice::from_ref(&dng_path), &[], &AtomicBool::new(false), &|_, _, _| {})
            .unwrap()
            .added[0];
    let dng_start = settings_value(&catalog.photo(dng_id).unwrap().unwrap()["settings"]);
    expected.push((dng_id, dng_start));

    for (i, ext) in ["jpg", "tif", "png"].iter().enumerate() {
        let path = temp.path().join(format!("photo-{}.{ext}", i + 2));
        image::RgbImage::from_pixel(48, 32, image::Rgb([80, 120, 140])).save(&path).unwrap();
        let result =
            import::import_files(&catalog, std::slice::from_ref(&path), &[], &AtomicBool::new(false), &|_, _, _| {})
                .unwrap();
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        expected.push((result.added[0], grainy_core::defaults()));
    }

    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.refresh_now().unwrap();
    let mut cx = AppContext::new(&eframe::egui::Context::default(), Box::new(TestCard::default()), Box::new(doc));
    for command in ["sync.reset_selected", "photo.reset"] {
        for (id, initial) in &expected {
            let mut edit = initial.clone();
            edit.set("exposure", -3);
            edit.set("ai_denoise", 20);
            cx.doc.edit_photos(&[*id as u64], &[edit], "Test").unwrap();
        }
        cx.doc.select(0);
        cx.doc.select_range(expected.len() - 1, false);
        cx.run(command);
        for (id, initial) in &expected {
            assert!(settings_eq(&cx.doc.stored_settings_of(*id as u64).unwrap(), initial), "{command} {id}");
            let index = cx.doc.index_of(*id as u64).unwrap();
            cx.doc.select(index);
            assert!(cx.edit_state().changed().is_empty());
            assert!(cx.doc.history().first().unwrap().label.contains("보정 초기화"));
            assert!(cx.doc.edit_mut().undo());
            assert_eq!(cx.settings().f64("exposure"), -3.0);
            assert!(cx.doc.edit_mut().redo());
            assert!(cx.edit_state().changed().is_empty());
            cx.doc.flush().unwrap();
            cx.doc.edit_mut().set("exposure", 3.0);
            cx.run("develop.reset");
            assert!(settings_eq(cx.settings(), initial));
            cx.doc.flush().unwrap();
        }
    }
    // Auto Sync broadcasts a Develop reset. RAW peers restore their own values. The historical
    // copy-key selection determines the changes sent to rendered files.
    for (id, start) in &expected {
        let mut changed = start.clone();
        changed.set("exposure", -2);
        changed.set("crop", json!([0.1, 0.1, 0.9, 0.9]));
        cx.doc.edit_photos(&[*id as u64], &[changed], "Test").unwrap();
    }
    cx.doc.select(0);
    cx.doc.select_range(expected.len() - 1, false);
    cx.flush();
    cx.state::<crate::commands::sync::SyncState>().auto = true;
    cx.run("develop.reset");
    cx.flush();
    for (index, (id, start)) in expected.iter().enumerate() {
        let settings = cx.doc.stored_settings_of(*id as u64).unwrap();
        assert_eq!(settings.f64("exposure"), start.f64("exposure"));
        if index < 2 {
            assert!(settings_eq(&settings, start));
        } else {
            assert_eq!(settings.value("crop"), &json!([0.1, 0.1, 0.9, 0.9]));
        }
    }
}

#[test]
fn store_metadata_preserves_raw_default_applied_and_linear_raw() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("linear.dng");
    std::fs::copy(linear_fixture(), &path).unwrap();
    let catalog = Catalog::new(temp.path().join("library")).unwrap();
    let id = import::import_files(&catalog, std::slice::from_ref(&path), &[], &AtomicBool::new(false), &|_, _, _| {})
        .unwrap()
        .added[0] as u64;
    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.refresh_now().unwrap();
    assert!(doc.edit().changed().is_empty());
    assert_eq!(doc.edit().origin().f64("exposure"), 0.75);

    // Simulate `after_load`: `load_photo` returns metadata without `raw_default_applied` or `linear_raw`.
    let loaded = grainy_engine::files::load_photo(&path, Some(64), doc.edit().settings()).unwrap();
    assert!(!loaded.metadata.contains_key("raw_default_applied"));
    assert!(!loaded.metadata.contains_key("linear_raw"));
    doc.store_metadata(id, &Value::Object(loaded.metadata)).unwrap();

    let stored = doc.photo_info(id);
    assert_eq!(stored["raw_default_applied"], json!(["RAW 기본 현상"]));
    assert_eq!(stored["linear_raw"], json!(true));
    // Reopening from the stored metadata produces the exact same starting point with no lights.
    let reloaded = doc.load(id).unwrap();
    assert_eq!(reloaded.origin().f64("exposure"), 0.75);
    assert!(reloaded.changed().is_empty());
}

fn wait_until_settled(doc: &mut CatalogDocument) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while doc.pending_origin() {
        doc.flush().unwrap();
        if !doc.pending_origin() {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "background DNG probe did not settle");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    doc.flush().unwrap();
}

#[test]
fn pending_legacy_dng_hides_exposure_light_defers_reset_and_resolves_from_decoder() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("legacy.dng");
    std::fs::copy(linear_fixture(), &path).unwrap();
    let catalog = Catalog::new(temp.path().join("library")).unwrap();
    let mut edited = grainy_core::defaults();
    edited.set("exposure", -2.0);
    edited.set("contrast", 15);
    edited.set("blacks", -30);
    edited.set("sharpen", 60);
    edited.set("noise_color", 25);
    let info = json!({"format":"DNG","raw_default_applied":["RAW 기본 현상"]});
    let id = catalog.add(path.to_str().unwrap(), Some(&edited), Some(&info), false).unwrap() as u64;

    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.refresh_now().unwrap();
    let slot = Arc::new(std::sync::OnceLock::new());
    doc.edit_mut().pending_exposure = Some(origin::DngExposure::with_slot(path, slot, 0.75, 1.5));

    // While linear_raw is unknown, only exposure's light is hidden; other diffs still light up.
    let changed = doc.edit().changed();
    assert!(!changed.contains_key("exposure"), "exposure light must stay off while pending");
    assert!(changed.contains_key("contrast"), "non-exposure diffs still light up");

    // Resetting while pending waits in the background instead of applying a wrong mosaic exposure.
    doc.reset_open().unwrap();
    assert!(doc.pending_origin());
    assert_eq!(doc.edit().settings().f64("exposure"), -2.0);
    assert_eq!(doc.edit().settings().i64("contrast"), 15);

    // Background preview decode reports linear_raw = true; flush applies the deferred reset.
    doc.set_linear_raw(id, true);
    doc.flush().unwrap();
    assert!(!doc.pending_origin());
    assert_eq!(doc.edit().settings().f64("exposure"), 0.75);
    assert_eq!(doc.edit().settings().i64("contrast"), 0);
    assert!(doc.edit().changed().is_empty());
}

#[test]
fn pending_legacy_dng_deferred_reset_is_cancelled_by_later_edit() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("legacy-cancel.dng");
    std::fs::copy(linear_fixture(), &path).unwrap();
    let catalog = Catalog::new(temp.path().join("library")).unwrap();
    let mut edited = grainy_core::defaults();
    edited.set("exposure", -2.0);
    edited.set("blacks", -30);
    edited.set("sharpen", 60);
    edited.set("noise_color", 25);
    let info = json!({"format":"DNG","raw_default_applied":["RAW 기본 현상"]});
    let id = catalog.add(path.to_str().unwrap(), Some(&edited), Some(&info), false).unwrap() as u64;

    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.refresh_now().unwrap();
    let slot = Arc::new(std::sync::OnceLock::new());
    doc.edit_mut().pending_exposure = Some(origin::DngExposure::with_slot(path, slot, 0.75, 1.5));

    doc.reset_open().unwrap();
    assert!(doc.pending_origin());
    // User edits the photo before the DNG header returns: the queued reset is cancelled,
    // while the resolved origin still illuminates the exposure light accurately.
    doc.edit_mut().set("contrast", 25);
    doc.edit_mut().commit("Contrast");
    doc.flush().unwrap();

    doc.set_linear_raw(id, true);
    doc.flush().unwrap();
    assert!(!doc.pending_origin());
    assert_eq!(doc.edit().settings().f64("exposure"), -2.0);
    assert_eq!(doc.edit().settings().i64("contrast"), 25);
    assert_eq!(doc.edit().origin().f64("exposure"), 0.75);
    assert!(doc.edit().changed().contains_key("exposure"));
    assert!(doc.edit().changed().contains_key("contrast"));
}

#[test]
fn pending_legacy_dng_exposure_slider_reset_waits_and_auto_syncs_peers() {
    use crate::{adjustments, context::AppContext, render::TestCard, state::SliderReset};
    let temp = tempfile::tempdir().unwrap();
    let dng = temp.path().join("legacy-slider.dng");
    std::fs::copy(linear_fixture(), &dng).unwrap();
    let nef = temp.path().join("peer.nef");
    let catalog = Catalog::new(temp.path().join("library")).unwrap();

    let mut dng_edited = grainy_core::defaults();
    dng_edited.set("exposure", -1.5);
    dng_edited.set("contrast", 20);
    dng_edited.set("blacks", -30);
    dng_edited.set("sharpen", 60);
    dng_edited.set("noise_color", 25);
    let dng_info = json!({"format":"DNG","raw_default_applied":["RAW 기본 현상"]});
    let dng_id = catalog.add(dng.to_str().unwrap(), Some(&dng_edited), Some(&dng_info), false).unwrap() as u64;

    let nef_info = json!({"format":"NEF","iso":400,"raw_default_applied":["RAW 기본 현상"]});
    let (mut nef_edited, _) = grainy_raw::raw_defaults::resolve(&nef_info, &[], Some(&nef), None).unwrap();
    nef_edited.set("exposure", 3.0);
    nef_edited.set("contrast", 20);
    let nef_id = catalog.add(nef.to_str().unwrap(), Some(&nef_edited), Some(&nef_info), false).unwrap() as u64;

    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.refresh_now().unwrap();
    let slot = Arc::new(std::sync::OnceLock::new());
    doc.edit_mut().pending_exposure = Some(origin::DngExposure::with_slot(dng, slot, 0.75, 1.5));

    let mut cx = AppContext::new(&eframe::egui::Context::default(), Box::new(TestCard::default()), Box::new(doc));
    cx.doc.select(0);
    cx.doc.select_range(1, false);
    cx.flush();
    cx.state::<crate::commands::sync::SyncState>().auto = true;

    let spec = adjustments::spec("exposure").unwrap();
    cx.doc.reset_open_slider(SliderReset::scalar(spec), "보정 변경").unwrap();
    assert!(cx.doc.pending_origin());
    assert_eq!(cx.settings().f64("exposure"), -1.5);
    assert_eq!(cx.doc.stored_settings_of(nef_id).unwrap().f64("exposure"), 3.0);

    cx.doc.set_linear_raw(dng_id, true);
    cx.flush();
    assert!(!cx.doc.pending_origin());
    assert_eq!(cx.settings().f64("exposure"), 0.75);
    assert_eq!(cx.settings().i64("contrast"), 20);
    assert_eq!(cx.doc.stored_settings_of(nef_id).unwrap().f64("exposure"), 1.5);
    assert_eq!(cx.doc.stored_settings_of(nef_id).unwrap().i64("contrast"), 20);
}

#[test]
fn missing_and_unreadable_legacy_dngs_report_plain_messages_and_leave_edits_unchanged() {
    use crate::{adjustments, context::AppContext, render::TestCard, state::SliderReset};
    let temp = tempfile::tempdir().unwrap();
    let missing_dng = temp.path().join("missing-legacy.dng");
    let corrupt_dng = temp.path().join("corrupt-legacy.dng");
    std::fs::write(&corrupt_dng, b"not a valid dng").unwrap();
    let known_dng = temp.path().join("known-missing.dng");
    let missing_nef = temp.path().join("missing.nef");
    let ruled_dng = temp.path().join("ruled-missing.dng");

    let catalog = Catalog::new(temp.path().join("library")).unwrap();
    let rule = json!({"scope":"master","enabled":true,"name":"Fixed EV","values":{"exposure":0.25}});
    catalog.save_preference("raw_defaults_v1", &json!([rule])).unwrap();

    let mut edited = grainy_core::defaults();
    edited.set("exposure", -2.5);
    edited.set("contrast", 30);
    edited.set("blacks", -30);
    edited.set("sharpen", 60);
    edited.set("noise_color", 25);

    let legacy_info = json!({"format":"DNG","raw_default_applied":["RAW 기본 현상"]});
    let known_info = json!({"format":"DNG","linear_raw":true,"raw_default_applied":["RAW 기본 현상"]});
    let nef_info = json!({"format":"NEF","iso":400,"raw_default_applied":["RAW 기본 현상"]});
    let ruled_info = json!({"format":"DNG","raw_default_applied":["RAW 기본 현상","RAW 기본값: Fixed EV"]});

    let missing_id =
        catalog.add(missing_dng.to_str().unwrap(), Some(&edited), Some(&legacy_info), false).unwrap() as u64;
    let corrupt_id =
        catalog.add(corrupt_dng.to_str().unwrap(), Some(&edited), Some(&legacy_info), false).unwrap() as u64;
    let known_id = catalog.add(known_dng.to_str().unwrap(), Some(&edited), Some(&known_info), false).unwrap() as u64;
    let nef_id = catalog.add(missing_nef.to_str().unwrap(), Some(&edited), Some(&nef_info), false).unwrap() as u64;
    let ruled_id = catalog.add(ruled_dng.to_str().unwrap(), Some(&edited), Some(&ruled_info), false).unwrap() as u64;

    // Verify both Korean and English plain messages exist in text.rs.
    let missing_ko = origin::unavailable_message(origin::DngKind::Missing);
    let unreadable_ko = origin::unavailable_message(origin::DngKind::Unreadable);
    let missing_en = crate::text::ENGLISH.iter().find(|(k, _)| *k == missing_ko).map(|(_, e)| *e);
    let unreadable_en = crate::text::ENGLISH.iter().find(|(k, _)| *k == unreadable_ko).map(|(_, e)| *e);
    assert_eq!(missing_en, Some("Cannot reset to RAW defaults because the original file is missing."));
    assert_eq!(unreadable_en, Some("Cannot reset to RAW defaults because the original file cannot be read."));

    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.refresh_now().unwrap();
    wait_until_settled(&mut doc);

    let mut cx = AppContext::new(&eframe::egui::Context::default(), Box::new(TestCard::default()), Box::new(doc));

    // Missing legacy DNG: both whole reset and exposure double-click leave the photo unchanged and set status.
    cx.doc.select(cx.doc.index_of(missing_id).unwrap());
    assert!(!cx.edit_state().changed().contains_key("exposure"));
    assert!(cx.edit_state().changed().contains_key("contrast"));
    cx.run("develop.reset");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while cx.doc.pending_origin() {
        cx.flush();
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    cx.flush();
    assert_eq!(cx.settings().f64("exposure"), -2.5);
    assert_eq!(cx.settings().i64("contrast"), 30);
    assert_eq!(cx.status, crate::text::tr(missing_ko));

    let spec = adjustments::spec("exposure").unwrap();
    cx.status.clear();
    cx.doc.reset_open_slider(SliderReset::scalar(spec), "보정 변경").unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while cx.doc.pending_origin() {
        cx.flush();
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    cx.flush();
    assert_eq!(cx.settings().f64("exposure"), -2.5);
    assert_eq!(cx.settings().i64("contrast"), 30);
    assert_eq!(cx.status, crate::text::tr(missing_ko));

    // Once the missing DNG file returns on disk, retrying reset succeeds immediately via background reprobe.
    std::fs::copy(linear_fixture(), &missing_dng).unwrap();
    cx.run("develop.reset");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while cx.doc.pending_origin() {
        cx.flush();
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    cx.flush();
    assert_eq!(cx.settings().f64("exposure"), 0.75);
    assert_eq!(cx.settings().i64("contrast"), 0);
    assert!(cx.edit_state().changed().is_empty());

    // Unreadable legacy DNG: leaves photo unchanged and reports unreadable message.
    cx.doc.select(cx.doc.index_of(corrupt_id).unwrap());
    cx.status.clear();
    cx.run("develop.reset");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while cx.doc.pending_origin() {
        cx.flush();
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    cx.flush();
    assert_eq!(cx.settings().f64("exposure"), -2.5);
    assert_eq!(cx.settings().i64("contrast"), 30);
    assert_eq!(cx.status, crate::text::tr(unreadable_ko));

    // Missing DNG with stored linear_raw, missing non-DNG RAW, and missing legacy DNG whose rule sets exposure
    // all reset cleanly without touching the disk.
    for (id, expected_ev) in [(known_id, 0.75), (nef_id, 1.5), (ruled_id, 0.25)] {
        cx.doc.select(cx.doc.index_of(id).unwrap());
        assert!(!cx.doc.pending_origin(), "photo {id} should not need disk probe");
        cx.run("develop.reset");
        cx.flush();
        assert_eq!(cx.settings().f64("exposure"), expected_ev, "photo {id}");
        assert_eq!(cx.settings().i64("contrast"), 0, "photo {id}");
        assert!(cx.edit_state().changed().is_empty(), "photo {id}");
    }
}
