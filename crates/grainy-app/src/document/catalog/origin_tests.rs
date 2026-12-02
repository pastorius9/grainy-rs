use super::*;
use crate::state::settings_eq;

fn linear_fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../golden/rawload/_files/linear.dng")
}

/// A temp folder under the canonical spelling of the system temp folder. The catalog stores canonical paths
/// (long names on Windows, `/private/var` on macOS), so a test that builds cache keys or fingerprints by hand
/// from `temp.path()` must use the same spelling: CI runners hand out `C:\Users\RUNNER~1\...` and `/var/...`.
pub(super) fn canonical_tempdir() -> tempfile::TempDir {
    let real = std::fs::canonicalize(std::env::temp_dir()).unwrap();
    let text = real.to_string_lossy().into_owned();
    tempfile::tempdir_in(PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(&text))).unwrap()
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

        // Replacing stored metadata as `after_load` does on photo open must keep the exact same
        // starting point and zero lights for every camera.
        let reloaded = grainy_engine::files::load_photo(&path, Some(64), &initial).unwrap();
        doc.store_metadata(id, &Value::Object(reloaded.metadata)).unwrap();
        let after_open = doc.load(id).unwrap();
        assert!(settings_eq(after_open.origin(), &initial), "after_load changed origin for {path:?}");
        assert!(after_open.changed().is_empty(), "after_load lit controls for {path:?}: {:?}", after_open.changed());
    }
    // Metadata refresh (`grainy_codecs::read_metadata`) must also leave every camera's starting
    // point identical with zero lights.
    let (refreshed, failures) = crate::commands::metadata::refresh_rows(&catalog, &|| false).unwrap();
    assert_eq!(failures, 0, "metadata refresh failed on sample cameras");
    crate::commands::metadata::store_rows(&catalog, &refreshed).unwrap();
    let mut doc = CatalogDocument::with_catalog(Catalog::new(scratch.path()).unwrap()).unwrap();
    for (id, _) in &refreshed {
        let row = catalog.photo(*id).unwrap().unwrap();
        let expected = settings_value(&row["settings"]);
        let edit = doc.load(*id as u64).unwrap();
        assert!(settings_eq(edit.origin(), &expected), "refresh_rows changed origin for photo {id}");
        assert!(edit.changed().is_empty(), "refresh_rows lit controls for photo {id}: {:?}", edit.changed());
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
        if index == 0 {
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
    crate::commands::edit::reset_open_slider(&mut cx, SliderReset::scalar(spec), "보정 변경");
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

#[test]
fn missing_raw_default_applied_record_falls_back_to_current_enabled_rules() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("legacy-070.dng");
    std::fs::copy(linear_fixture(), &path).unwrap();
    let catalog = Catalog::new(temp.path().join("library")).unwrap();
    let active = json!({"scope":"master","enabled":true,"name":"Active","values":{"contrast":18,"blacks":-12}});
    let disabled = json!({"scope":"master","enabled":false,"name":"Off","values":{"contrast":-40}});
    catalog.save_preference("raw_defaults_v1", &json!([active, disabled])).unwrap();

    // Simulate a photo whose `raw_default_applied` was lost (e.g. opened in 0.7.0 or Lightroom import).
    let info = json!({"format":"DNG","linear_raw":true});
    let mut edited = grainy_core::defaults();
    edited.set("exposure", -1.0);
    let id = catalog.add(path.to_str().unwrap(), Some(&edited), Some(&info), false).unwrap() as u64;

    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    let mut edit = doc.load(id).unwrap();
    assert_eq!(edit.origin().f64("exposure"), 0.75);
    assert_eq!(edit.origin().i64("contrast"), 18);
    assert_eq!(edit.origin().i64("blacks"), -12);
    edit.reset();
    assert_eq!(edit.settings().f64("exposure"), 0.75);
    assert_eq!(edit.settings().i64("contrast"), 18);
    assert!(edit.changed().is_empty());
}

#[test]
fn test_library_with_legacy_origin_column_trigger_and_preference_works_without_migrating_them() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("linear.dng");
    std::fs::copy(linear_fixture(), &path).unwrap();
    let catalog = Catalog::new(temp.path().join("library")).unwrap();
    let id = import::import_files(&catalog, std::slice::from_ref(&path), &[], &AtomicBool::new(false), &|_, _, _| {})
        .unwrap()
        .added[0];

    // Inject the old development-build schema artifacts (`rs_import_start`, `rs_copy_import_start`)
    // and stale `raw_import_origin:{id}` preference pointing to bogus values.
    catalog
        .connection()
        .execute_batch(
            "ALTER TABLE photos ADD COLUMN rs_import_start TEXT;
             CREATE TRIGGER rs_copy_import_start AFTER INSERT ON photos
             WHEN NEW.rs_import_start IS NULL AND NEW.virtual_source IS NOT NULL
             BEGIN
                 UPDATE photos SET rs_import_start = (
                     SELECT rs_import_start FROM photos WHERE id = NEW.virtual_source
                 ) WHERE id = NEW.id;
             END;",
        )
        .unwrap();
    let bogus = json!({"exposure": -4.5, "contrast": 99});
    catalog
        .connection()
        .execute(
            "UPDATE photos SET rs_import_start=? WHERE id=?",
            grainy_catalog::rusqlite::params![bogus.to_string(), id],
        )
        .unwrap();
    let pref_key = format!("raw_import_origin:{id}");
    catalog.save_preference(&pref_key, &bogus).unwrap();

    // Open, edit, create virtual copy, reset, and remove: everything uses calculated defaults
    // and ignores the bogus stored column/trigger/preference without deleting or altering them.
    let mut doc = CatalogDocument::with_catalog(Catalog::new(temp.path().join("library")).unwrap()).unwrap();
    doc.refresh_now().unwrap();
    assert!(doc.edit().changed().is_empty());
    assert_eq!(doc.edit().origin().f64("exposure"), 0.75);

    doc.edit_mut().set("exposure", -2.0);
    doc.edit_mut().set("contrast", 24);
    doc.edit_mut().commit("Edit");
    doc.flush().unwrap();
    assert_eq!(doc.virtual_copies().unwrap(), 1);
    doc.refresh_now().unwrap();
    assert_eq!(doc.photos().len(), 2);

    for index in 0..2 {
        doc.select(index);
        doc.reset_open().unwrap();
        doc.flush().unwrap();
        assert_eq!(doc.edit().settings().f64("exposure"), 0.75);
        assert_eq!(doc.edit().settings().i64("contrast"), 0);
        assert!(doc.edit().changed().is_empty());
    }

    // Verify none of the legacy artifacts were dropped, modified, or migrated.
    let conn = catalog.connection();
    assert!(conn.column_exists(None, "photos", "rs_import_start").unwrap());
    let trigger_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM sqlite_master WHERE type='trigger' AND name='rs_copy_import_start'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(trigger_count, 1);
    assert_eq!(catalog.preference(&pref_key, Value::Null).unwrap(), bogus);
}

#[test]
fn panel_lights_and_summaries_clear_on_untouched_and_reset_raw() {
    use crate::{context::AppContext, panels, render::TestCard};
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("linear.dng");
    std::fs::copy(linear_fixture(), &path).unwrap();
    let catalog = Catalog::new(temp.path().join("library")).unwrap();
    import::import_files(&catalog, std::slice::from_ref(&path), &[], &AtomicBool::new(false), &|_, _, _| {}).unwrap();

    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.refresh_now().unwrap();
    let mut cx = AppContext::new(&eframe::egui::Context::default(), Box::new(TestCard::default()), Box::new(doc));

    // Untouched RAW: no panel is marked edited, debug overlay sees 0 changes.
    for (panel, _) in panels::PANELS {
        assert!(!panels::edited(cx.edit_state(), panel), "untouched panel {panel} lit");
    }
    assert!(cx.edit_state().changed_values().is_empty());

    // Edit controls across Basic and Detail panels -> both light up.
    cx.doc.edit_mut().set("exposure", -1.25);
    cx.doc.edit_mut().set("ai_denoise", 40);
    cx.doc.edit_mut().commit("Edit");
    cx.flush();
    assert!(panels::edited(cx.edit_state(), "basic"));
    assert!(panels::edited(cx.edit_state(), "detail"));
    assert_eq!(cx.edit_state().changed_values().len(), 2);

    // Reset clears every panel light and returns to exact RAW import defaults.
    cx.run("develop.reset");
    cx.flush();
    for (panel, _) in panels::PANELS {
        assert!(!panels::edited(cx.edit_state(), panel), "reset panel {panel} still lit");
    }
    assert!(cx.edit_state().changed_values().is_empty());
    assert_eq!(cx.settings().f64("exposure"), 0.75);
    assert_eq!(cx.settings().i64("blacks"), -30);
    assert_eq!(cx.settings().i64("sharpen"), 60);
    assert_eq!(cx.settings().i64("noise_color"), 25);
}

#[test]
fn auto_sync_whole_reset_respects_copy_groups_and_real_open_changes() {
    use crate::{
        commands::sync::SyncState, context::AppContext, dialogs::copy_items, render::TestCard, session::Session,
    };

    let temp = tempfile::tempdir().unwrap();
    let catalog = Catalog::new(temp.path().join("library")).unwrap();

    // Open photo 1: mosaic NEF (exposure 1.5, blacks -30, sharpen 60, noise_color 25).
    let nef_path = temp.path().join("open.nef");
    let nef_info = json!({"format":"NEF","iso":400,"raw_default_applied":["RAW 기본 현상"]});
    let (nef_start, _) = grainy_raw::raw_defaults::resolve(&nef_info, &[], Some(&nef_path), None).unwrap();
    let nef_id = catalog.add(nef_path.to_str().unwrap(), Some(&nef_start), Some(&nef_info), false).unwrap() as u64;

    // Peer photo 2: linear DNG (exposure 0.75, blacks -30, sharpen 60, noise_color 25).
    let dng_path = temp.path().join("peer.dng");
    std::fs::copy(linear_fixture(), &dng_path).unwrap();
    let dng_id =
        import::import_files(&catalog, std::slice::from_ref(&dng_path), &[], &AtomicBool::new(false), &|_, _, _| {})
            .unwrap()
            .added[0] as u64;
    let dng_start = settings_value(&catalog.photo(dng_id as i64).unwrap().unwrap()["settings"]);

    // Peer photo 3: JPEG (general defaults, exposure 0.0).
    let jpg_path = temp.path().join("peer.jpg");
    image::RgbImage::from_pixel(32, 24, image::Rgb([90, 110, 130])).save(&jpg_path).unwrap();
    let jpg_id =
        import::import_files(&catalog, std::slice::from_ref(&jpg_path), &[], &AtomicBool::new(false), &|_, _, _| {})
            .unwrap()
            .added[0] as u64;
    let jpg_start = grainy_core::defaults();

    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.refresh_now().unwrap();
    let mut cx = AppContext::new(&eframe::egui::Context::default(), Box::new(TestCard::default()), Box::new(doc));

    let target_masks = json!([{"name": "sky"}]);
    let target_retouch = json!([{"type": "heal", "radius": 0.1}]);
    let target_crop = json!([0.2, 0.2, 0.8, 0.8]);

    // 1) Default copy groups (masks, healing, crop excluded):
    // Open NEF keeps exposure AT its own starting value (1.5), edits contrast, grain, masks, retouch, crop, and turns effects off.
    let mut open_edited = nef_start.clone();
    open_edited.set("contrast", 25);
    open_edited.set("grain", 20);
    open_edited.set("masks", json!([{"name": "open-mask"}]));
    open_edited.set("retouch", json!([{"type": "heal", "radius": 0.2}]));
    open_edited.set("crop", json!([0.1, 0.1, 0.9, 0.9]));
    open_edited.set("panels_off", json!(["effects"]));

    // Peer DNG has edits in included groups (exposure, contrast, grain, clarity), excluded groups (masks, retouch, crop),
    // and turned-off panels (effects, curve, masks, healing).
    let mut dng_edited = dng_start.clone();
    dng_edited.set("exposure", -1.5);
    dng_edited.set("contrast", -18);
    dng_edited.set("grain", 45);
    dng_edited.set("clarity", 33);
    dng_edited.set("masks", target_masks.clone());
    dng_edited.set("retouch", target_retouch.clone());
    dng_edited.set("crop", target_crop.clone());
    dng_edited.set("panels_off", json!(["curve", "effects", "masks", "healing"]));

    // Peer JPEG has exposure edited (-0.8) plus contrast, clarity, masks, crop, and turned-off panels.
    let mut jpg_edited = jpg_start.clone();
    jpg_edited.set("exposure", -0.8);
    jpg_edited.set("contrast", 40);
    jpg_edited.set("clarity", 22);
    jpg_edited.set("masks", target_masks.clone());
    jpg_edited.set("crop", target_crop.clone());
    jpg_edited.set("panels_off", json!(["curve", "masks"]));

    cx.doc
        .edit_photos(&[nef_id, dng_id, jpg_id], &[open_edited.clone(), dng_edited.clone(), jpg_edited.clone()], "Seed")
        .unwrap();
    cx.doc.select(0);
    cx.doc.select_range(2, false);
    cx.flush();
    cx.state::<SyncState>().auto = true;

    cx.run("develop.reset");
    cx.flush();

    // Open NEF resets completely to its own starting point.
    assert!(settings_eq(cx.settings(), &nef_start));

    // Peer DNG: ONLY contrast and grain (which changed on open NEF and are in copy groups) reset to DNG's own start;
    // effects switch follows DNG's starting switch (ON); exposure, clarity, masks, retouch, crop and other panels_off are untouched!
    let mut expected_dng = dng_edited.clone();
    expected_dng.set("contrast", dng_start.value("contrast").clone());
    expected_dng.set("grain", dng_start.value("grain").clone());
    expected_dng.set("panels_off", json!(["curve", "masks", "healing"]));
    let actual_dng = cx.doc.stored_settings_of(dng_id).unwrap();
    assert!(
        settings_eq(&actual_dng, &expected_dng),
        "peer DNG changed unexpected keys:\nactual={:?}\nexpected={:?}",
        crate::state::changed_keys(&expected_dng, &actual_dng),
        expected_dng.0.get("panels_off"),
    );

    // Peer JPEG: exposure was NOT changed on open NEF, so JPEG's exposure MUST NOT change!
    let mut expected_jpg = jpg_edited.clone();
    expected_jpg.set("contrast", jpg_start.value("contrast").clone());
    let actual_jpg = cx.doc.stored_settings_of(jpg_id).unwrap();
    assert!(
        settings_eq(&actual_jpg, &expected_jpg),
        "peer JPEG changed unexpected keys: {:?}",
        crate::state::changed_keys(&expected_jpg, &actual_jpg),
    );

    // Undo on every photo restores exact pre-reset settings.
    for (id, before) in [(nef_id, &open_edited), (dng_id, &dng_edited), (jpg_id, &jpg_edited)] {
        let idx = cx.doc.index_of(id).unwrap();
        cx.doc.select(idx);
        assert!(cx.doc.edit_mut().undo());
        cx.flush();
        assert!(settings_eq(cx.settings(), before), "undo failed for photo {id}");
    }

    // 2) Now edit exposure on open NEF as well, and test:
    //    (a) default copy groups: each peer resets exposure to its OWN start (0.75 / 0.0), keeping masks/healing/crop.
    let mut open_with_ev = open_edited.clone();
    open_with_ev.set("exposure", -2.25);
    cx.doc
        .edit_photos(
            &[nef_id, dng_id, jpg_id],
            &[open_with_ev.clone(), dng_edited.clone(), jpg_edited.clone()],
            "Seed2",
        )
        .unwrap();
    cx.doc.select(0);
    cx.doc.select_range(2, false);
    cx.flush();
    cx.run("develop.reset");
    cx.flush();

    let mut expected_dng_ev = expected_dng.clone();
    expected_dng_ev.set("exposure", 0.75);
    assert!(settings_eq(&cx.doc.stored_settings_of(dng_id).unwrap(), &expected_dng_ev));
    let mut expected_jpg_ev = expected_jpg.clone();
    expected_jpg_ev.set("exposure", 0.0);
    assert!(settings_eq(&cx.doc.stored_settings_of(jpg_id).unwrap(), &expected_jpg_ev));

    // 3) Include masks, healing, and crop in copy groups: now all three clear on peer DNG too.
    cx.doc
        .edit_photos(
            &[nef_id, dng_id, jpg_id],
            &[open_with_ev.clone(), dng_edited.clone(), jpg_edited.clone()],
            "Seed3",
        )
        .unwrap();
    let all_groups: Vec<(&str, bool)> = copy_items::EDIT_GROUPS.iter().map(|(t, _)| (*t, true)).collect();
    cx.state::<SyncState>().copy_keys = copy_items::keys_of(&all_groups);
    cx.doc.select(0);
    cx.doc.select_range(2, false);
    cx.flush();
    cx.run("develop.reset");
    cx.flush();

    let mut expected_dng_all = dng_edited.clone();
    expected_dng_all.set("exposure", 0.75);
    expected_dng_all.set("contrast", 0);
    expected_dng_all.set("grain", 0);
    expected_dng_all.set("masks", json!([]));
    expected_dng_all.set("retouch", json!([]));
    expected_dng_all.set("crop", Value::Null);
    expected_dng_all.set("panels_off", json!(["curve"]));
    let actual_dng_all = cx.doc.stored_settings_of(dng_id).unwrap();
    assert!(
        settings_eq(&actual_dng_all, &expected_dng_all),
        "all-groups diff: {:?}",
        crate::state::changed_keys(&expected_dng_all, &actual_dng_all),
    );

    // 4) Only "빛" group selected: grain and effects switch stay untouched on peer DNG.
    cx.doc.edit_photos(&[nef_id, dng_id], &[open_with_ev.clone(), dng_edited.clone()], "Seed4").unwrap();
    cx.state::<SyncState>().copy_keys = copy_items::keys_of(&[("빛", true)]);
    cx.doc.select(0);
    cx.doc.toggle_selected(1);
    cx.flush();
    cx.run("develop.reset");
    cx.flush();
    let mut expected_dng_light = dng_edited.clone();
    expected_dng_light.set("exposure", 0.75);
    expected_dng_light.set("contrast", 0);
    let actual_dng_light = cx.doc.stored_settings_of(dng_id).unwrap();
    assert!(
        settings_eq(&actual_dng_light, &expected_dng_light),
        "light-only diff: {:?}",
        crate::state::changed_keys(&expected_dng_light, &actual_dng_light),
    );

    // 5) No copy groups selected: peer DNG is completely untouched (no history row added).
    cx.doc.edit_photos(&[nef_id, dng_id], &[open_with_ev.clone(), dng_edited.clone()], "Seed5").unwrap();
    let hist_before = cx.doc.metadata_catalog().unwrap().histories(dng_id as i64).unwrap().len();
    cx.state::<SyncState>().copy_keys.clear();
    cx.doc.select(0);
    cx.doc.toggle_selected(1);
    cx.flush();
    cx.run("develop.reset");
    cx.flush();
    assert!(settings_eq(&cx.doc.stored_settings_of(dng_id).unwrap(), &dng_edited));
    assert_eq!(cx.doc.metadata_catalog().unwrap().histories(dng_id as i64).unwrap().len(), hist_before);

    // 6) JPEG open -> RAW target (mixed reverse direction):
    cx.state::<SyncState>().copy_keys = crate::commands::sync::default_copy_keys();
    let mut jpg_open = jpg_start.clone();
    jpg_open.set("exposure", 1.1);
    jpg_open.set("masks", json!([{"name": "jmask"}]));
    cx.doc.edit_photos(&[jpg_id, dng_id], &[jpg_open, dng_edited.clone()], "Seed6").unwrap();
    cx.doc.select(cx.doc.index_of(jpg_id).unwrap());
    cx.doc.toggle_selected(cx.doc.index_of(dng_id).unwrap());
    cx.flush();
    cx.run("develop.reset");
    cx.flush();
    let mut expected_dng_from_jpg = dng_edited.clone();
    expected_dng_from_jpg.set("exposure", 0.75);
    let actual_dng_from_jpg = cx.doc.stored_settings_of(dng_id).unwrap();
    assert!(
        settings_eq(&actual_dng_from_jpg, &expected_dng_from_jpg),
        "jpg->raw diff: {:?}",
        crate::state::changed_keys(&expected_dng_from_jpg, &actual_dng_from_jpg),
    );

    // 7) Loose files in Session (no library):
    let mut session = Session::default();
    session.add([temp.path().join("loose-a.dng"), temp.path().join("loose-b.dng"), temp.path().join("loose-c.jpg")]);
    let mut scx = AppContext::new(&eframe::egui::Context::default(), Box::new(TestCard::default()), Box::new(session));
    let mut raw_a_start = grainy_core::defaults();
    raw_a_start.set("exposure", 1.5);
    let mut raw_b_start = grainy_core::defaults();
    raw_b_start.set("exposure", 0.75);
    scx.doc.select(0);
    scx.doc.edit_mut().set_origin(raw_a_start.clone());
    scx.doc.select(1);
    scx.doc.edit_mut().set_origin(raw_b_start.clone());
    let mut b_edit = raw_b_start.clone();
    b_edit.set("exposure", -1.2);
    b_edit.set("masks", target_masks.clone());
    b_edit.set("clarity", 29);
    scx.doc.edit_photos(&[2], &[b_edit.clone()], "EditB").unwrap();
    let mut c_edit = grainy_core::defaults();
    c_edit.set("exposure", -0.5);
    c_edit.set("masks", target_masks.clone());
    scx.doc.edit_photos(&[3], &[c_edit.clone()], "EditC").unwrap();
    scx.doc.select(0);
    scx.doc.edit_mut().set("exposure", -2.0);
    scx.doc.edit_mut().set("masks", json!([{"name": "m"}]));
    scx.doc.edit_mut().commit("EditA");
    scx.flush();
    scx.doc.select_range(2, false);
    scx.state::<SyncState>().auto = true;
    scx.run("develop.reset");
    scx.flush();
    let mut expected_b = b_edit.clone();
    expected_b.set("exposure", 0.75);
    let mut expected_c = c_edit.clone();
    expected_c.set("exposure", 0.0);
    assert!(settings_eq(&scx.doc.stored_settings_of(2).unwrap(), &expected_b));
    assert!(settings_eq(&scx.doc.stored_settings_of(3).unwrap(), &expected_c));
}

#[test]
fn auto_sync_whole_reset_applies_non_exposure_immediately_on_pending_dng_and_respects_poll_resets() {
    use crate::{commands::sync::SyncState, context::AppContext, render::TestCard};

    let temp = tempfile::tempdir().unwrap();
    let catalog = Catalog::new(temp.path().join("library")).unwrap();

    // Open photo 1: NEF (known starting point).
    let nef_path = temp.path().join("open.nef");
    let nef_info = json!({"format":"NEF","iso":400,"raw_default_applied":["RAW 기본 현상"]});
    let (nef_start, _) = grainy_raw::raw_defaults::resolve(&nef_info, &[], Some(&nef_path), None).unwrap();
    let mut nef_edited = nef_start.clone();
    nef_edited.set("exposure", -2.0);
    nef_edited.set("contrast", 35);
    nef_edited.set("masks", json!([{"name": "open-mask"}]));
    let nef_id = catalog.add(nef_path.to_str().unwrap(), Some(&nef_edited), Some(&nef_info), false).unwrap() as u64;

    // Peer photo 2: legacy DNG (no linear_raw in metadata) with pending exposure, contrast, clarity, masks, crop, and turned-off curve panel.
    let dng_path = temp.path().join("pending-peer.dng");
    std::fs::copy(linear_fixture(), &dng_path).unwrap();
    let dng_info = json!({"format":"DNG","raw_default_applied":["RAW 기본 현상"]});
    let mut dng_edited = grainy_core::defaults();
    dng_edited.set("exposure", -1.5);
    dng_edited.set("contrast", 22);
    dng_edited.set("blacks", -30);
    dng_edited.set("sharpen", 60);
    dng_edited.set("noise_color", 25);
    dng_edited.set("clarity", 19);
    dng_edited.set("masks", json!([{"name": "peer-mask"}]));
    dng_edited.set("retouch", json!([{"type": "heal", "radius": 0.1}]));
    dng_edited.set("crop", json!([0.1, 0.1, 0.9, 0.9]));
    dng_edited.set("panels_off", json!(["curve", "masks"]));
    let dng_id = catalog.add(dng_path.to_str().unwrap(), Some(&dng_edited), Some(&dng_info), false).unwrap() as u64;

    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.refresh_now().unwrap();
    // Put a controlled pending probe in memory for peer DNG by opening it first (simulating unknown header)
    // OR open it in read-only? In writable catalog, test open pending DNG via `poll_resets` AND peer pending DNG!
    // First test: open photo is NEF, peer DNG is opened then we test via a missing-on-disk-then-restored DNG
    // (or hold slot on open photo then switch). Let's put a second DNG whose file is temporarily moved, OR test open pending -> poll_resets -> auto_sync!
    // Even cleaner: remove peer DNG file briefly? No, keep it deterministic: hold a manual slot on the open pending DNG first!
    doc.select(doc.index_of(dng_id).unwrap());
    let slot = Arc::new(std::sync::OnceLock::new());
    doc.edit_mut().pending_exposure = Some(origin::DngExposure::with_slot(dng_path.clone(), slot, 0.75, 1.5));

    let mut cx = AppContext::new(&eframe::egui::Context::default(), Box::new(TestCard::default()), Box::new(doc));
    cx.doc.select_range(0, false); // selects both dng_id (open) and nef_id (peer)
    cx.flush();
    cx.state::<SyncState>().auto = true;

    // 1) Open pending DNG resets through `poll_resets` with Auto Sync ON:
    //    Peer NEF must NOT lose its masks or unchanged keys!
    let mut nef_peer = nef_start.clone();
    nef_peer.set("exposure", -1.2);
    nef_peer.set("contrast", -15);
    nef_peer.set("clarity", 40);
    nef_peer.set("masks", json!([{"name": "nef-mask"}]));
    nef_peer.set("crop", json!([0.2, 0.2, 0.8, 0.8]));
    cx.doc.edit_photos(&[nef_id], &[nef_peer.clone()], "SeedNef").unwrap();

    cx.run("develop.reset");
    assert!(cx.doc.pending_origin());
    // Still waiting: neither photo changed yet.
    assert_eq!(cx.settings().f64("exposure"), -1.5);
    assert!(settings_eq(&cx.doc.stored_settings_of(nef_id).unwrap(), &nef_peer));

    // DNG header arrives -> poll_resets resets open DNG -> Auto Sync updates ONLY changed keys in copy groups on NEF!
    cx.doc.set_linear_raw(dng_id, true);
    cx.flush();
    assert!(!cx.doc.pending_origin());
    assert_eq!(cx.settings().f64("exposure"), 0.75);
    assert_eq!(cx.settings().i64("contrast"), 0);
    assert_eq!(cx.settings().value("masks"), &json!([]));

    let mut expected_nef = nef_peer.clone();
    expected_nef.set("exposure", 1.5);
    expected_nef.set("contrast", 0);
    // clarity did change on open DNG (19 -> 0) and is in copy groups!
    expected_nef.set("clarity", 0);
    // masks, retouch, crop are NOT in default copy groups -> preserved on peer NEF!
    let actual_nef = cx.doc.stored_settings_of(nef_id).unwrap();
    assert!(
        settings_eq(&actual_nef, &expected_nef),
        "poll_resets auto_sync diff: {:?}",
        crate::state::changed_keys(&expected_nef, &actual_nef),
    );
}

fn run_egui_frame(ctx: &eframe::egui::Context, mut f: impl FnMut()) -> std::time::Duration {
    let mut output = ctx.run_ui(eframe::egui::RawInput::default(), |_ui| f());
    output.textures_delta.clear();
    output.viewport_output[&eframe::egui::ViewportId::ROOT].repaint_delay
}

fn settle_egui(ctx: &eframe::egui::Context) {
    for _ in 0..3 {
        let _ = run_egui_frame(ctx, || {});
    }
}

#[test]
fn p4_repro_waiting_reset_must_show_waiting_and_final_status_and_not_poll_at_200ms() {
    use crate::{context::AppContext, render::TestCard};

    let temp = tempfile::tempdir().unwrap();
    let dng = temp.path().join("slow-waiting.dng");
    std::fs::copy(linear_fixture(), &dng).unwrap();
    let catalog = Catalog::new(temp.path().join("library")).unwrap();
    let mut edited = grainy_core::defaults();
    edited.set("exposure", -1.5);
    edited.set("contrast", 18);
    let info = json!({"format":"DNG","raw_default_applied":["RAW 기본 현상"]});
    let id = catalog.add(dng.to_str().unwrap(), Some(&edited), Some(&info), false).unwrap() as u64;

    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.refresh_now().unwrap();
    let slot = Arc::new(std::sync::OnceLock::new());
    doc.edit_mut().pending_exposure = Some(origin::DngExposure::with_slot(dng, slot, 0.75, 1.5));

    let egui_ctx = eframe::egui::Context::default();
    settle_egui(&egui_ctx);
    let mut cx = AppContext::new(&egui_ctx, Box::new(TestCard::default()), Box::new(doc));
    cx.set_status("");
    cx.run("develop.reset");
    cx.flush();
    assert!(!cx.status().is_empty(), "waiting reset was silent! expected waiting status message, got empty string");

    // Check repaint behavior while waiting: must NOT continuously request repaint every 200ms!
    let delay = run_egui_frame(&egui_ctx, || cx.flush_when_ready());
    assert!(
        delay >= std::time::Duration::from_secs(5),
        "flush_when_ready is polling continuously while waiting (repaint_delay={delay:?})"
    );
    let _ = id;
}

#[test]
fn p4_repro_deleted_photo_in_deferred_reset_must_not_fail_flush_or_block_other_photos() {
    use crate::{context::AppContext, render::TestCard};

    let temp = tempfile::tempdir().unwrap();
    let dng_a = temp.path().join("deleted-a.dng");
    let dng_b = temp.path().join("surviving-b.dng");
    std::fs::copy(linear_fixture(), &dng_a).unwrap();
    std::fs::copy(linear_fixture(), &dng_b).unwrap();
    let nef_c = temp.path().join("open-c.nef");
    let catalog = Catalog::new(temp.path().join("library")).unwrap();

    let mut edited = grainy_core::defaults();
    edited.set("exposure", -1.5);
    edited.set("contrast", 20);
    let dng_info = json!({"format":"DNG","raw_default_applied":["RAW 기본 현상"]});
    let nef_info = json!({"format":"NEF","iso":400,"raw_default_applied":["RAW 기본 현상"]});
    let (nef_start, _) = grainy_raw::raw_defaults::resolve(&nef_info, &[], Some(&nef_c), None).unwrap();

    let a_id = catalog.add(dng_a.to_str().unwrap(), Some(&edited), Some(&dng_info), false).unwrap() as u64;
    let b_id = catalog.add(dng_b.to_str().unwrap(), Some(&edited), Some(&dng_info), false).unwrap() as u64;
    let c_id = catalog.add(nef_c.to_str().unwrap(), Some(&nef_start), Some(&nef_info), false).unwrap() as u64;
    // Older/unrendered rows may lack a `preview_state` row, so `reset_token` is `None`.
    catalog
        .connection()
        .execute("DELETE FROM preview_state WHERE photo_id IN (?, ?)", [a_id as i64, b_id as i64])
        .unwrap();

    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.refresh_now().unwrap();
    // Hold controlled pending slots by inserting deferred resets via open -> switch or direct pending exposure.
    doc.select(doc.index_of(a_id).unwrap());
    let slot_a = Arc::new(std::sync::OnceLock::new());
    doc.edit_mut().pending_exposure = Some(origin::DngExposure::with_slot(dng_a.clone(), slot_a, 0.75, 1.5));
    doc.reset_photo(a_id, "보정 초기화").unwrap();

    doc.select(doc.index_of(b_id).unwrap());
    let slot_b = Arc::new(std::sync::OnceLock::new());
    doc.edit_mut().pending_exposure = Some(origin::DngExposure::with_slot(dng_b.clone(), slot_b, 0.75, 1.5));
    doc.reset_photo(b_id, "보정 초기화").unwrap();

    doc.select(doc.index_of(c_id).unwrap());
    // Delete photo A from the catalog while both A and B are waiting.
    doc.catalog().remove_photos(&[a_id as i64]).unwrap();

    let mut cx = AppContext::new(&eframe::egui::Context::default(), Box::new(TestCard::default()), Box::new(doc));
    cx.doc.set_linear_raw(a_id, true);
    cx.doc.set_linear_raw(b_id, true);

    // flush() and commit_document() MUST succeed, photo A skipped silently, photo B still reset!
    cx.doc.flush().expect("deleted photo in deferred_resets must not make flush fail");
    cx.commit_document().expect("deleted photo must not block commit_document / closing app");
    assert_eq!(
        cx.doc.stored_settings_of(b_id).unwrap().f64("exposure"),
        0.75,
        "surviving photo B was not reset after photo A was deleted"
    );
}

fn fake_clock() -> (Arc<std::sync::Mutex<std::time::Instant>>, origin::MonoClock) {
    let now = Arc::new(std::sync::Mutex::new(std::time::Instant::now()));
    let clock_now = Arc::clone(&now);
    let clock: origin::MonoClock = Arc::new(move || *clock_now.lock().unwrap());
    (now, clock)
}

#[test]
fn p4_waiting_timeout_late_reply_and_repaint_schedule_ko_and_en() {
    use crate::{context::AppContext, render::TestCard};
    use std::sync::{Condvar, Mutex};
    use std::time::Duration;

    let (now, clock) = fake_clock();
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let entered = Arc::new((Mutex::new(false), Condvar::new()));
    let gate_w = Arc::clone(&gate);
    let entered_w = Arc::clone(&entered);
    let pool = origin::DngProbePool::with_prober(
        1,
        8,
        Arc::clone(&clock),
        Arc::new(move |_path| {
            {
                let (m, cv) = &*entered_w;
                *m.lock().unwrap() = true;
                cv.notify_all();
            }
            let (m, cv) = &*gate_w;
            let mut g = m.lock().unwrap();
            while !*g {
                g = cv.wait(g).unwrap();
            }
            origin::DngKind::Known(true)
        }),
    );

    let temp = tempfile::tempdir().unwrap();
    let dng = temp.path().join("hung-drive.dng");
    std::fs::copy(linear_fixture(), &dng).unwrap();
    let catalog = Catalog::new(temp.path().join("library")).unwrap();
    let mut edited = grainy_core::defaults();
    edited.set("exposure", -1.5);
    edited.set("contrast", 18);
    let info = json!({"format":"DNG","raw_default_applied":["RAW 기본 현상"]});
    let _id = catalog.add(dng.to_str().unwrap(), Some(&edited), Some(&info), false).unwrap() as u64;

    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.set_probe_pool(Arc::clone(&pool));
    doc.set_mono_clock(Arc::clone(&clock));
    doc.refresh_now().unwrap();

    // Wait until the test-controlled reader enters the probe (deterministic sync, no sleeps).
    {
        let (m, cv) = &*entered;
        let mut g = m.lock().unwrap();
        while !*g {
            g = cv.wait(g).unwrap();
        }
    }

    let egui_ctx = eframe::egui::Context::default();
    settle_egui(&egui_ctx);
    let mut cx = AppContext::new(&egui_ctx, Box::new(TestCard::default()), Box::new(doc));

    // Idle open photo with stuck probe: MUST NOT schedule continuous repaints!
    assert_eq!(run_egui_frame(&egui_ctx, || cx.flush_when_ready()), Duration::MAX);

    // Start waiting reset -> shows waiting message immediately and schedules ONE ~10s timer (NOT 200ms).
    cx.run("develop.reset");
    assert_eq!(cx.status(), crate::text::tr("원본 파일을 확인한 뒤 초기화합니다."));
    assert_eq!(cx.settings().f64("exposure"), -1.5);
    let delay_t0 = run_egui_frame(&egui_ctx, || cx.flush_when_ready());
    assert!(delay_t0 >= Duration::from_secs(9) && delay_t0 <= Duration::from_secs(10), "delay_t0={delay_t0:?}");

    // Advance fake clock to 4s: still waiting, photo unchanged, repaint delay is ~6s.
    *now.lock().unwrap() += Duration::from_secs(4);
    let delay_t4 = run_egui_frame(&egui_ctx, || cx.flush_when_ready());
    assert!(delay_t4 >= Duration::from_secs(5) && delay_t4 <= Duration::from_secs(6), "delay_t4={delay_t4:?}");
    assert_eq!(cx.settings().f64("exposure"), -1.5);

    // Advance fake clock to 10s: timeout cancels reset, leaves photo unchanged, shows timeout message!
    *now.lock().unwrap() += Duration::from_secs(6);
    let delay_t10 = run_egui_frame(&egui_ctx, || cx.flush_when_ready());
    assert_eq!(delay_t10, Duration::ZERO, "timeout frame repaints to show the timeout status");
    assert_eq!(cx.status(), crate::text::tr("원본 파일이 응답하지 않아 초기화하지 못했습니다."));
    assert_eq!(cx.settings().f64("exposure"), -1.5);
    assert_eq!(cx.settings().i64("contrast"), 18);

    // After egui completes its repaint pass for the timeout status, MUST NOT keep repainting!
    let _ = run_egui_frame(&egui_ctx, || cx.flush_when_ready());
    for _ in 0..3 {
        assert_eq!(run_egui_frame(&egui_ctx, || cx.flush_when_ready()), Duration::MAX);
    }

    // Late answer arrives at t = 11s: MUST NEVER reset the photo, MAY update cached file type and lights!
    *now.lock().unwrap() += Duration::from_secs(1);
    {
        let (m, cv) = &*gate;
        *m.lock().unwrap() = true;
        cv.notify_all();
    }
    while cx.doc.edit().pending_exposure.as_ref().is_some_and(origin::DngExposure::is_pending) {
        std::thread::yield_now();
    }
    cx.flush();
    assert_eq!(cx.settings().f64("exposure"), -1.5, "late answer must NEVER reset the photo after timeout");
    assert_eq!(cx.settings().i64("contrast"), 18);
    assert_eq!(cx.doc.edit().origin().f64("exposure"), 0.75, "late answer updates open photo's origin/lights");
    assert!(cx.doc.edit().changed().contains_key("exposure"));

    // Verify English entries exist in text::ENGLISH without mutating global language during parallel tests.
    let lookup_en = |ko: &str| crate::text::ENGLISH.iter().find(|(k, _)| *k == ko).map(|(_, en)| *en);
    assert_eq!(
        lookup_en("원본 파일을 확인한 뒤 초기화합니다."),
        Some("This photo will be reset after its original file is checked.")
    );
    assert_eq!(
        lookup_en("원본 파일이 응답하지 않아 초기화하지 못했습니다."),
        Some("Could not reset because the original file did not respond.")
    );
}

#[test]
fn p4_hung_drive_does_not_delay_other_photos_and_pool_queue_stays_bounded() {
    use crate::{context::AppContext, render::TestCard};
    use std::sync::{Condvar, Mutex};
    use std::time::Duration;

    let (now, clock) = fake_clock();
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let stuck_count = Arc::new((Mutex::new(0usize), Condvar::new()));
    let release_w = Arc::clone(&release);
    let stuck_w = Arc::clone(&stuck_count);

    // Small fixed pool: 2 worker threads, bounded queue capacity 3.
    let pool = origin::DngProbePool::with_prober(
        2,
        3,
        Arc::clone(&clock),
        Arc::new(move |path| {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name.starts_with("hung") {
                {
                    let (m, cv) = &*stuck_w;
                    *m.lock().unwrap() += 1;
                    cv.notify_all();
                }
                let (m, cv) = &*release_w;
                let mut g = m.lock().unwrap();
                while !*g {
                    g = cv.wait(g).unwrap();
                }
            }
            origin::DngKind::Known(true)
        }),
    );

    let temp = tempfile::tempdir().unwrap();
    let catalog = Catalog::new(temp.path().join("library")).unwrap();
    let mut edited = grainy_core::defaults();
    edited.set("exposure", -2.0);
    let info = json!({"format":"DNG","raw_default_applied":["RAW 기본 현상"]});

    let hung1 = temp.path().join("hung-1.dng");
    let fast = temp.path().join("fast.dng");
    let hung2 = temp.path().join("hung-2.dng");
    for p in [&hung1, &fast, &hung2] {
        std::fs::copy(linear_fixture(), p).unwrap();
    }
    let hung1_id = catalog.add(hung1.to_str().unwrap(), Some(&edited), Some(&info), false).unwrap() as u64;
    let fast_id = catalog.add(fast.to_str().unwrap(), Some(&edited), Some(&info), false).unwrap() as u64;
    let hung2_id = catalog.add(hung2.to_str().unwrap(), Some(&edited), Some(&info), false).unwrap() as u64;

    let mut overflow_ids = Vec::new();
    for i in 0..8 {
        let p = temp.path().join(format!("extra-{i}.dng"));
        std::fs::copy(linear_fixture(), &p).unwrap();
        overflow_ids.push(catalog.add(p.to_str().unwrap(), Some(&edited), Some(&info), false).unwrap() as u64);
    }

    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.set_probe_pool(Arc::clone(&pool));
    doc.set_mono_clock(Arc::clone(&clock));
    doc.refresh_now().unwrap();
    let mut cx = AppContext::new(&eframe::egui::Context::default(), Box::new(TestCard::default()), Box::new(doc));

    // 1) Hung drive 1 occupies worker 0; fast drive MUST finish immediately on worker 1!
    assert_eq!(cx.doc.reset_photo(hung1_id, "보정 초기화").unwrap(), crate::document::ResetOutcome::Waiting);
    {
        let (m, cv) = &*stuck_count;
        let mut g = m.lock().unwrap();
        while *g < 1 {
            g = cv.wait(g).unwrap();
        }
    }
    let _ = cx.doc.reset_photo(fast_id, "보정 초기화").unwrap();
    while cx.doc.stored_settings_of(fast_id).unwrap().f64("exposure") != 0.75 {
        cx.flush();
        std::thread::yield_now();
    }
    assert_eq!(cx.doc.stored_settings_of(fast_id).unwrap().f64("exposure"), 0.75);
    assert_eq!(cx.doc.stored_settings_of(hung1_id).unwrap().f64("exposure"), -2.0);

    // 2) Hung drive 2 occupies worker 1 -> ALL workers are now stuck.
    // Enqueue 8 more resets: every wanted request stays queued without dropping, and none time out early.
    assert_eq!(cx.doc.reset_photo(hung2_id, "보정 초기화").unwrap(), crate::document::ResetOutcome::Waiting);
    {
        let (m, cv) = &*stuck_count;
        let mut g = m.lock().unwrap();
        while *g < 2 {
            g = cv.wait(g).unwrap();
        }
    }
    for &id in &overflow_ids {
        assert_eq!(cx.doc.reset_photo(id, "보정 초기화").unwrap(), crate::document::ResetOutcome::Waiting);
    }
    assert_eq!(pool.queue_len(), overflow_ids.len(), "every wanted request stays queued");
    cx.doc.track_reset_batch("보정 초기화", &[], &overflow_ids, &[]);

    // Advance fake clock past 10s with no reader finishing -> all 8 never-started resets fail with truthful message!
    *now.lock().unwrap() += Duration::from_secs(10);
    cx.flush();
    assert_eq!(cx.status(), "다른 원본 파일이 응답하지 않아 8장을 초기화하지 못했습니다.");
    assert_eq!(pool.queue_len(), 0, "timed-out requests are removed from the pool queue");
    for &id in &overflow_ids {
        assert_eq!(cx.doc.stored_settings_of(id).unwrap().f64("exposure"), -2.0);
    }

    // Release blocked test workers so threads exit cleanly when pool drops.
    {
        let (m, cv) = &*release;
        *m.lock().unwrap() = true;
        cv.notify_all();
    }
}

#[test]
fn p4_cancellation_matrix_selected_auto_sync_and_slider_double_click() {
    use crate::commands::sync::SyncState;
    use crate::document::catalog::files::FileOp;
    use crate::{adjustments, context::AppContext, render::TestCard, state::SliderReset};
    use std::sync::{Condvar, Mutex};

    let make_gate = || Arc::new((Mutex::new(false), Condvar::new()));
    let release_gate = |gate: &Arc<(Mutex<bool>, Condvar)>| {
        let (m, cv) = &**gate;
        *m.lock().unwrap() = true;
        cv.notify_all();
    };

    // Helper: create a catalog with 1 open pending DNG + 1 peer pending DNG + 1 open NEF using a gated prober.
    let setup = |gate: Arc<(Mutex<bool>, Condvar)>| {
        let (_now, clock) = fake_clock();
        let pool = origin::DngProbePool::with_prober(
            4,
            16,
            Arc::clone(&clock),
            Arc::new(move |_path| {
                let (m, cv) = &*gate;
                let mut g = m.lock().unwrap();
                while !*g {
                    g = cv.wait(g).unwrap();
                }
                origin::DngKind::Known(true)
            }),
        );
        let temp = tempfile::tempdir().unwrap();
        let dng1 = temp.path().join("open.dng");
        let dng2 = temp.path().join("peer.dng");
        let relink_target = temp.path().join("relink.jpg");
        std::fs::copy(linear_fixture(), &dng1).unwrap();
        std::fs::copy(linear_fixture(), &dng2).unwrap();
        image::RgbImage::from_pixel(8, 8, image::Rgb([50, 60, 70])).save(&relink_target).unwrap();

        let catalog = Catalog::new(temp.path().join("library")).unwrap();
        let mut edited = grainy_core::defaults();
        edited.set("exposure", -1.5);
        edited.set("contrast", 25);
        let info = json!({"format":"DNG","raw_default_applied":["RAW 기본 현상"]});
        let id1 = catalog.add(dng1.to_str().unwrap(), Some(&edited), Some(&info), false).unwrap() as u64;
        let id2 = catalog.add(dng2.to_str().unwrap(), Some(&edited), Some(&info), false).unwrap() as u64;
        // Give id1 a real undo step so undo/redo tests work without needing an extra edit.
        let mut second = edited.clone();
        second.set("contrast", 35);
        let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
        doc.set_probe_pool(Arc::clone(&pool));
        doc.set_mono_clock(Arc::clone(&clock));
        doc.refresh_now().unwrap();
        let mut cx = AppContext::new(&eframe::egui::Context::default(), Box::new(TestCard::default()), Box::new(doc));
        cx.doc.select(cx.doc.index_of(id1).unwrap());
        cx.doc.edit_mut().set("contrast", 35);
        cx.doc.edit_mut().commit("Prep");
        cx.flush();
        (temp, cx, id1, id2, dng1, dng2, relink_target)
    };

    // 1) Undo cancels waiting open reset (and slider double-click reset) even before flush.
    {
        let gate = make_gate();
        let (_temp, mut cx, _id1, _id2, ..) = setup(Arc::clone(&gate));
        cx.run("develop.reset");
        assert_eq!(cx.status(), "원본 파일을 확인한 뒤 초기화합니다.");
        assert!(cx.doc.edit_mut().undo());
        release_gate(&gate);
        while cx.doc.edit().pending_exposure.as_ref().is_some_and(origin::DngExposure::is_pending) {
            std::thread::yield_now();
        }
        cx.flush();
        assert_eq!(cx.settings().f64("exposure"), -1.5, "undo must cancel waiting reset");
        assert_eq!(cx.settings().i64("contrast"), 25);
    }

    // 2) Redo cancels waiting slider double-click reset.
    {
        let gate = make_gate();
        let (_temp, mut cx, _id1, _id2, ..) = setup(Arc::clone(&gate));
        assert!(cx.doc.edit_mut().undo());
        cx.flush();
        let spec = adjustments::spec("exposure").unwrap();
        assert_eq!(
            cx.doc.reset_open_slider(SliderReset::scalar(spec), "보정 변경").unwrap(),
            crate::document::ResetOutcome::Waiting
        );
        assert!(cx.doc.edit_mut().redo());
        release_gate(&gate);
        while cx.doc.edit().pending_exposure.as_ref().is_some_and(origin::DngExposure::is_pending) {
            std::thread::yield_now();
        }
        cx.flush();
        assert_eq!(cx.settings().f64("exposure"), -1.5, "redo must cancel waiting slider reset");
        assert_eq!(cx.settings().i64("contrast"), 35);
    }

    // 3) Re-resetting (e.g. second reset replacing first) & settings replacement cancel prior waiting reset.
    {
        let gate = make_gate();
        let (_temp, mut cx, _id1, id2, ..) = setup(Arc::clone(&gate));
        // Auto Sync whole reset puts peer id2 into waiting (contrast applied immediately, exposure waiting).
        cx.doc.toggle_selected(cx.doc.index_of(id2).unwrap());
        cx.state::<SyncState>().auto = true;
        cx.doc.edit_mut().set("exposure", -2.5);
        cx.doc.edit_mut().commit("Ed");
        cx.flush();
        let mut peer_before_replace = cx.doc.stored_settings_of(id2).unwrap();
        // Trigger slider double-click on peer via Auto Sync (open is already pending, resolve open first?
        // Easier: directly enqueue peer waiting reset via sync.reset_selected, then replace peer's settings!).
        cx.run("sync.reset_selected");
        assert!(cx.status().contains("원본 파일을 확인한 뒤 초기화합니다."));
        peer_before_replace.set("exposure", -3.0);
        peer_before_replace.set("saturation", 44);
        cx.doc.edit_photos(&[id2], &[peer_before_replace.clone()], "ReplacePeer").unwrap();
        release_gate(&gate);
        while cx.doc.pending_origin() {
            cx.flush();
            std::thread::yield_now();
        }
        let actual = cx.doc.stored_settings_of(id2).unwrap();
        assert_eq!(actual.f64("exposure"), -3.0, "settings replacement must cancel peer waiting reset");
        assert_eq!(actual.i64("saturation"), 44);
    }

    // 4) Relinking a file cancels waiting reset on that photo.
    {
        let gate = make_gate();
        let (_temp, mut cx, id1, _id2, _dng1, _dng2, relink_target) = setup(Arc::clone(&gate));
        cx.run("develop.reset");
        cx.doc.file_op(FileOp::Relink { id: id1, path: relink_target.to_string_lossy().into_owned() }).unwrap();
        cx.doc.refresh().unwrap();
        release_gate(&gate);
        cx.flush();
        assert_eq!(cx.doc.stored_settings_of(id1).unwrap().f64("exposure"), -1.5, "relink must cancel waiting reset");
    }

    // 5) Replacing/switching the library cancels waiting resets and never writes to old or new library.
    {
        let gate = make_gate();
        let (temp1, mut cx, id1, _id2, ..) = setup(Arc::clone(&gate));
        cx.run("develop.reset");
        let temp2 = tempfile::tempdir().unwrap();
        let cat2 = Catalog::new(temp2.path().join("library2")).unwrap();
        let mut doc2 = CatalogDocument::with_catalog(cat2).unwrap();
        doc2.refresh_now().unwrap();
        assert!(cx.set_document(Box::new(doc2)));
        release_gate(&gate);
        cx.flush();
        // Reopen library 1 from disk and confirm id1 was NOT reset after library switch!
        let check = Catalog::new(temp1.path().join("library")).unwrap();
        let row = check.photo(id1 as i64).unwrap().unwrap();
        assert_eq!(row["settings"]["exposure"].as_f64().unwrap(), -1.5);
    }
}

#[test]
fn p4_auto_sync_waiting_counts_exact_and_deduplicates_changed_and_waiting() {
    use crate::commands::sync::SyncState;
    use crate::{context::AppContext, render::TestCard};
    use std::sync::{Condvar, Mutex};

    let (_now, clock) = fake_clock();
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let gate_w = Arc::clone(&gate);
    let pool = origin::DngProbePool::with_prober(
        2,
        8,
        Arc::clone(&clock),
        Arc::new(move |_path| {
            let (m, cv) = &*gate_w;
            let mut g = m.lock().unwrap();
            while !*g {
                g = cv.wait(g).unwrap();
            }
            origin::DngKind::Known(true)
        }),
    );

    let temp = tempfile::tempdir().unwrap();
    let catalog = Catalog::new(temp.path().join("library")).unwrap();

    // Open photo 0: NEF (known origin, no waiting) with exposure AND contrast edited.
    let nef = temp.path().join("open.nef");
    let nef_info = json!({"format":"NEF","iso":400,"raw_default_applied":["RAW 기본 현상"]});
    let (mut nef_edited, _) = grainy_raw::raw_defaults::resolve(&nef_info, &[], Some(&nef), None).unwrap();
    nef_edited.set("exposure", -1.0);
    nef_edited.set("contrast", 30);
    let _nef_id = catalog.add(nef.to_str().unwrap(), Some(&nef_edited), Some(&nef_info), false).unwrap() as u64;

    // Peer photo 1: pending legacy DNG with exposure=-1.2 AND contrast=25 -> contrast applies IMMEDIATELY (ChangedAndWaiting).
    let dng1 = temp.path().join("peer1.dng");
    std::fs::copy(linear_fixture(), &dng1).unwrap();
    let mut dng1_edited = grainy_core::defaults();
    dng1_edited.set("exposure", -1.2);
    dng1_edited.set("contrast", 25);
    dng1_edited.set("masks", json!([{"name": "keep-me"}]));
    let dng_info = json!({"format":"DNG","raw_default_applied":["RAW 기본 현상"]});
    let dng1_id = catalog.add(dng1.to_str().unwrap(), Some(&dng1_edited), Some(&dng_info), false).unwrap() as u64;

    // Peer photo 2: pending legacy DNG with exposure=+0.75 (already at linear start!) and contrast=0 -> Waiting only, finishes Unchanged!
    let dng2 = temp.path().join("peer2.dng");
    std::fs::copy(linear_fixture(), &dng2).unwrap();
    let mut dng2_edited = grainy_core::defaults();
    dng2_edited.set("exposure", 0.75);
    dng2_edited.set("contrast", 0);
    let dng2_id = catalog.add(dng2.to_str().unwrap(), Some(&dng2_edited), Some(&dng_info), false).unwrap() as u64;

    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.set_probe_pool(Arc::clone(&pool));
    doc.set_mono_clock(Arc::clone(&clock));
    doc.refresh_now().unwrap();
    let mut cx = AppContext::new(&eframe::egui::Context::default(), Box::new(TestCard::default()), Box::new(doc));
    cx.doc.select(0);
    cx.doc.select_range(2, false);
    cx.flush();
    cx.state::<SyncState>().auto = true;

    // Reset open NEF -> open NEF (changed) + peer1 (contrast changed immediately, exposure waiting) + peer2 (waiting only).
    cx.run("develop.reset");
    cx.flush();
    assert_eq!(cx.doc.stored_settings_of(dng1_id).unwrap().i64("contrast"), 0, "non-exposure applied immediately");
    assert_eq!(cx.doc.stored_settings_of(dng1_id).unwrap().f64("exposure"), -1.2, "exposure still waiting");
    assert_eq!(cx.doc.stored_settings_of(dng1_id).unwrap().value("masks"), &json!([{"name": "keep-me"}]));
    // Exact waiting message: 2 photos changed so far (NEF + peer1), 2 photos waiting (peer1 + peer2)!
    assert_eq!(cx.status(), "Auto Sync · 2장 변경 · 2장 원본 확인 대기 중");

    // Release gate: peer1 exposure changes to 0.75 (deduplicated -> STILL 2 changed total!), peer2 stays Unchanged!
    {
        let (m, cv) = &*gate;
        *m.lock().unwrap() = true;
        cv.notify_all();
    }
    while cx.doc.pending_origin() {
        cx.flush();
        std::thread::yield_now();
    }
    assert_eq!(cx.doc.stored_settings_of(dng1_id).unwrap().f64("exposure"), 0.75);
    assert_eq!(cx.doc.stored_settings_of(dng2_id).unwrap().f64("exposure"), 0.75);
    assert_eq!(
        cx.status(),
        "Auto Sync · 2장 변경 · 실행 취소는 열린 사진에만 적용됩니다. 다른 사진은 각 사진의 보정 기록에서 복원하세요."
    );
}

#[test]
fn p5_repro_replaced_or_relinked_file_drops_stale_linear_raw_and_preview_color_space() {
    use crate::document::catalog::files::FileOp;

    let temp = canonical_tempdir();
    let dng = temp.path().join("photo.dng");
    std::fs::copy(linear_fixture(), &dng).unwrap();
    let jpg = temp.path().join("replacement.jpg");
    image::RgbImage::from_pixel(16, 16, image::Rgb([120, 140, 160])).save(&jpg).unwrap();
    let nef = temp.path().join("replacement.nef");
    std::fs::write(&nef, b"fake nef header").unwrap();

    let catalog = Catalog::new(temp.path().join("library")).unwrap();
    let id = import::import_files(&catalog, std::slice::from_ref(&dng), &[], &AtomicBool::new(false), &|_, _, _| {})
        .unwrap()
        .added[0] as u64;

    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.refresh_now().unwrap();
    assert_eq!(doc.photo_info(id)["linear_raw"], json!(true));
    assert!(doc.photo_info(id).get("preview_color_space").is_some());
    let old_fp = origin::fingerprint_of(&doc.photo_info(id));
    origin::remember_dng_linear(&dng, old_fp, true);
    assert_eq!(origin::cached_dng_linear(&dng, old_fp), Some(true));

    // Case A: File replaced on disk (different bytes + file_fingerprint, no linear_raw in new metadata).
    std::fs::write(&dng, b"replaced-file-different-size-and-content").unwrap();
    let mut replaced_meta = doc.photo_info(id).as_object().unwrap().clone();
    replaced_meta.remove("linear_raw");
    replaced_meta.remove("preview_color_space");
    replaced_meta.remove("raw_default_applied");
    replaced_meta.insert("file_fingerprint".into(), json!({"size": 999999u64, "mtime_ns": 123456789u64}));
    doc.store_metadata(id, &Value::Object(replaced_meta)).unwrap();

    let stored_a = doc.photo_info(id);
    assert_eq!(stored_a["raw_default_applied"], json!(["RAW 기본 현상"]), "raw_default_applied describes import");
    assert!(
        stored_a.get("linear_raw").is_none(),
        "stale linear_raw survived after file_fingerprint changed: {stored_a}"
    );
    assert!(
        stored_a.get("preview_color_space").is_none(),
        "stale preview_color_space survived after file_fingerprint changed: {stored_a}"
    );
    assert_eq!(origin::cached_dng_linear(&dng, old_fp), None, "stale dng_cache entry survived file replacement");

    // Case A2: Same path now reports fresh mosaic DNG (`linear_raw: false`) -> open EditState updates from 0.75 to 1.5!
    let mut mosaic_meta = stored_a.as_object().unwrap().clone();
    mosaic_meta.insert("linear_raw".into(), json!(false));
    mosaic_meta.insert("file_fingerprint".into(), json!({"size": 888888u64, "mtime_ns": 222222222u64}));
    doc.store_metadata(id, &Value::Object(mosaic_meta)).unwrap();
    assert_eq!(doc.photo_info(id)["linear_raw"], json!(false));
    assert_eq!(
        doc.edit().origin().f64("exposure"),
        1.5,
        "open EditState must update from linear (0.75) to mosaic (1.5)"
    );

    // Case B: Relink a linear DNG to a JPEG -> linear_raw dropped, file_fingerprint & preview_color_space kept (0.7.0 parity), open RAW origin cleared!
    let dng2 = temp.path().join("photo2.dng");
    std::fs::copy(linear_fixture(), &dng2).unwrap();
    let id2 =
        import::import_files(doc.catalog(), std::slice::from_ref(&dng2), &[], &AtomicBool::new(false), &|_, _, _| {})
            .unwrap()
            .added[0] as u64;
    doc.refresh_now().unwrap();
    doc.select(doc.index_of(id2).unwrap());
    assert!(doc.edit().raw_origin().is_some());

    doc.file_op(FileOp::Relink { id: id2, path: jpg.to_string_lossy().into_owned() }).unwrap();
    doc.refresh_now().unwrap();
    let stored_b = doc.photo_info(id2);
    assert_eq!(stored_b["raw_default_applied"], json!(["RAW 기본 현상"]));
    assert!(stored_b.get("linear_raw").is_none(), "stale linear_raw survived FileOp::Relink to JPEG: {stored_b}");
    assert!(
        stored_b.get("file_fingerprint").is_some(),
        "file_fingerprint must be preserved on FileOp::Relink (0.7.0 parity): {stored_b}"
    );
    assert!(
        stored_b.get("preview_color_space").is_some(),
        "preview_color_space must be preserved on FileOp::Relink (0.7.0 parity): {stored_b}"
    );
    assert!(doc.edit().raw_origin().is_none(), "stale RAW origin survived relink to JPEG");

    // Case B2: Relink a linear DNG to a NEF -> linear_raw dropped, NEF uses mosaic 1.5 EV (NOT linear 0.75 EV)!
    let dng2b = temp.path().join("photo2b.dng");
    std::fs::copy(linear_fixture(), &dng2b).unwrap();
    let id2b =
        import::import_files(doc.catalog(), std::slice::from_ref(&dng2b), &[], &AtomicBool::new(false), &|_, _, _| {})
            .unwrap()
            .added[0] as u64;
    doc.refresh_now().unwrap();
    doc.select(doc.index_of(id2b).unwrap());
    assert_eq!(doc.edit().origin().f64("exposure"), 0.75);
    doc.file_op(FileOp::Relink { id: id2b, path: nef.to_string_lossy().into_owned() }).unwrap();
    doc.refresh_now().unwrap();
    assert!(doc.photo_info(id2b).get("linear_raw").is_none());
    assert_eq!(doc.edit().origin().f64("exposure"), 1.5, "relinked NEF must not inherit linear DNG 0.75 EV");

    // Case C: commands::metadata::refresh_rows after linear DNG relinked to JPEG drops linear_raw while keeping 0.7.0 keys!
    let dng3 = temp.path().join("photo3.dng");
    std::fs::copy(linear_fixture(), &dng3).unwrap();
    let id3 =
        import::import_files(doc.catalog(), std::slice::from_ref(&dng3), &[], &AtomicBool::new(false), &|_, _, _| {})
            .unwrap()
            .added[0] as u64;
    grainy_library::library::relink(doc.catalog(), id3 as i64, jpg.to_str().unwrap()).unwrap();
    let (rows, _failures) = crate::commands::metadata::refresh_rows(doc.catalog(), &|| false).unwrap();
    let (_, refreshed_meta) = rows.iter().find(|(rid, _)| *rid == id3 as i64).expect("refreshed row");
    assert_eq!(refreshed_meta["raw_default_applied"], json!(["RAW 기본 현상"]));
    assert!(
        refreshed_meta.get("linear_raw").is_none(),
        "refresh_rows kept stale linear_raw after relink to JPEG: {refreshed_meta}"
    );
    assert!(
        refreshed_meta.get("preview_color_space").is_some(),
        "refresh_rows must preserve preview_color_space as in 0.7.0: {refreshed_meta}"
    );
}

#[test]
fn p5_repro_late_frame_after_relink_must_not_write_stale_linear_raw() {
    use crate::context::AppContext;
    use crate::document::catalog::files::FileOp;
    use crate::render::{Frame, Preview, PreviewJob, Renderer, Reply, Resolution, ThumbnailJob, Waker};
    use std::sync::Mutex;

    struct ScriptedRenderer {
        replies: Arc<Mutex<Vec<Reply>>>,
    }
    impl Renderer for ScriptedRenderer {
        fn set_waker(&mut self, _waker: Waker) {}
        fn preview(&mut self, _job: PreviewJob) {}
        fn thumbnail(&mut self, _job: ThumbnailJob) {}
        fn poll(&mut self) -> Vec<Reply> {
            std::mem::take(&mut *self.replies.lock().unwrap())
        }
        fn idle(&self) -> bool {
            self.replies.lock().unwrap().is_empty()
        }
    }

    let temp = tempfile::tempdir().unwrap();
    let dng1 = temp.path().join("old-linear.dng");
    let dng2 = temp.path().join("new-mosaic.dng");
    std::fs::copy(linear_fixture(), &dng1).unwrap();
    std::fs::copy(linear_fixture(), &dng2).unwrap();

    let catalog = Catalog::new(temp.path().join("library")).unwrap();
    let info = json!({"format":"DNG","raw_default_applied":["RAW 기본 현상"]});
    let id = catalog.add(dng1.to_str().unwrap(), None, Some(&info), false).unwrap() as u64;

    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.refresh_now().unwrap();
    let replies = Arc::new(Mutex::new(Vec::new()));
    let renderer = ScriptedRenderer { replies: Arc::clone(&replies) };
    let mut cx = AppContext::new(&eframe::egui::Context::default(), Box::new(renderer), Box::new(doc));

    // Request preview #1 for old-linear.dng.
    cx.request_preview();
    let old_req_id = 1u64;

    // Relink id to new-mosaic.dng (same photo id = 1, different path!) and reload.
    cx.doc.file_op(FileOp::Relink { id, path: dng2.to_string_lossy().into_owned() }).unwrap();
    cx.photo_changed();
    cx.doc.refresh().unwrap();

    // Put a controlled pending exposure on the reopened relinked photo (simulating unknown new DNG).
    let slot = Arc::new(std::sync::OnceLock::new());
    cx.doc.edit_mut().pending_exposure = Some(origin::DngExposure::with_slot(dng2.clone(), slot, 0.75, 1.5));

    // Late Reply::Frame from old-linear.dng arrives with old_req_id and linear_raw = Some(true)!
    replies.lock().unwrap().push(Reply::Frame(Arc::new(Frame {
        id: old_req_id,
        photo: id,
        resolution: Resolution::Fit,
        preview: Preview { width: 4, height: 4, rgba: vec![0; 4 * 4 * 4] },
        bins: [[0; 128]; 3],
        channels: ([false; 3], [false; 3]),
        clipping: vec![0; 16],
        scale: 1.0,
        original: (4, 4),
        millis: 1.0,
        hits: 0,
        misses: 0,
        hdr: None,
        native_hdr: None,
        gpu: None,
        tile_uv: None,
        full_size: (4, 4),
        linear_raw: Some(true),
    })));
    cx.poll_picture(false);
    assert!(
        cx.doc.edit().pending_exposure.as_ref().is_some_and(origin::DngExposure::is_pending),
        "late Reply::Frame from before relink resolved linear_raw on the relinked photo!"
    );

    // Late store_metadata_for_path / set_linear_raw_for_path for old_path (after relink or reused ID) MUST be ignored!
    let stale_meta = json!({"format":"DNG","linear_raw":true,"preview_color_space":"ProPhoto RGB"});
    cx.doc.store_metadata_for_path(id, &dng1, &stale_meta).unwrap();
    assert!(cx.doc.photo_info(id).get("linear_raw").is_none());
    cx.doc.set_linear_raw_for_path(id, &dng1, true);
    assert!(cx.doc.edit().pending_exposure.as_ref().is_some_and(origin::DngExposure::is_pending));
}

#[test]
fn p5_late_metadata_after_id_reuse_or_library_switch_never_corrupts_other_photo() {
    use crate::{context::AppContext, render::TestCard};

    let temp = tempfile::tempdir().unwrap();
    let dng1 = temp.path().join("first-linear.dng");
    let dng2 = temp.path().join("reused-mosaic.dng");
    std::fs::copy(linear_fixture(), &dng1).unwrap();
    std::fs::copy(linear_fixture(), &dng2).unwrap();

    let catalog = Catalog::new(temp.path().join("lib1")).unwrap();
    let info_linear = json!({"format":"DNG","linear_raw":true,"raw_default_applied":["RAW 기본 현상"]});
    let id1 = catalog.add(dng1.to_str().unwrap(), None, Some(&info_linear), false).unwrap() as u64;
    // Delete photo 1 and add a brand-new photo reusing SQLite rowid 1 with a different path and no linear_raw.
    catalog.remove_photos(&[id1 as i64]).unwrap();
    let info_unknown = json!({"format":"DNG","raw_default_applied":["RAW 기본 현상"]});
    let id_reused = catalog.add(dng2.to_str().unwrap(), None, Some(&info_unknown), false).unwrap() as u64;
    assert_eq!(id_reused, id1, "SQLite reuses rowid when table becomes empty");

    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.refresh_now().unwrap();
    let slot = Arc::new(std::sync::OnceLock::new());
    doc.edit_mut().pending_exposure = Some(origin::DngExposure::with_slot(dng2.clone(), slot, 0.75, 1.5));

    // Late metadata & linear_raw arriving for old dng1 with the reused ID must be rejected.
    doc.store_metadata_for_path(id_reused, &dng1, &info_linear).unwrap();
    doc.set_linear_raw_for_path(id_reused, &dng1, true);
    assert!(doc.photo_info(id_reused).get("linear_raw").is_none());
    assert!(doc.edit().pending_exposure.as_ref().is_some_and(origin::DngExposure::is_pending));

    // Also verify library switch discards any in-flight document metadata job for the old library!
    let mut cx = AppContext::new(&eframe::egui::Context::default(), Box::new(TestCard::default()), Box::new(doc));
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let expected_path = dng2.clone();
    cx.spawn_document_job(
        "metadata",
        "",
        move |_| {
            let _ = rx.recv();
            Ok(json!({"format":"DNG","linear_raw":true}))
        },
        move |cx, res| {
            if let Ok(val) = res {
                let _ = cx.doc.store_metadata_for_path(id_reused, &expected_path, &val);
            }
        },
    );
    // Switch to library 2 that ALSO has a photo with id = 1 at the exact same path!
    let cat2 = Catalog::new(temp.path().join("lib2")).unwrap();
    let id_lib2 = cat2.add(dng2.to_str().unwrap(), None, Some(&info_unknown), false).unwrap() as u64;
    assert_eq!(id_lib2, id_reused);
    let mut doc2 = CatalogDocument::with_catalog(cat2).unwrap();
    doc2.refresh_now().unwrap();
    assert!(cx.set_document(Box::new(doc2)));

    // Unblock old library 1's metadata job and drain jobs -> MUST NOT write into library 2!
    tx.send(()).unwrap();
    while !cx.jobs.jobs_idle() {
        for done in cx.jobs.poll() {
            done(&mut cx);
        }
        std::thread::yield_now();
    }
    for done in cx.jobs.poll() {
        done(&mut cx);
    }
    assert!(
        cx.doc.photo_info(id_lib2).get("linear_raw").is_none(),
        "late metadata job from library 1 corrupted library 2!"
    );
}

#[test]
fn p6_auto_sync_whole_reset_all_copy_group_variants_and_undo() {
    use crate::commands::sync::{default_copy_keys, SyncState};
    use crate::dialogs::copy_items::keys_of;
    use crate::{context::AppContext, render::TestCard};

    let temp = tempfile::tempdir().unwrap();
    let catalog = Catalog::new(temp.path().join("library")).unwrap();
    let open_nef = temp.path().join("open.nef");
    let nef_info = json!({
        "format": "NEF",
        "make": "NIKON",
        "camera": "Z6",
        "iso": 800,
        "raw_default_applied": ["RAW 기본 현상", "RAW 기본값: Z6 Base"]
    });
    // Custom RAW rule for Nikon Z6 so open RAW and peer linear DNG have genuinely different starting points.
    let rule = json!({
        "scope": "model",
        "camera": grainy_raw::raw_defaults::camera_key(&nef_info),
        "enabled": true,
        "name": "Z6 Base",
        "values": {"exposure": 0.25, "contrast": 12, "clarity": 8, "sharpen": 45}
    });
    catalog.save_preference("raw_defaults_v1", &json!([rule])).unwrap();
    let (open_start, _) = grainy_raw::raw_defaults::resolve(&nef_info, &[rule], Some(&open_nef), None).unwrap();
    let open_id = catalog.add(open_nef.to_str().unwrap(), Some(&open_start), Some(&nef_info), false).unwrap() as u64;

    let peer1_dng = temp.path().join("peer1.dng");
    std::fs::copy(linear_fixture(), &peer1_dng).unwrap();
    let peer1_id =
        import::import_files(&catalog, std::slice::from_ref(&peer1_dng), &[], &AtomicBool::new(false), &|_, _, _| {})
            .unwrap()
            .added[0] as u64;

    // Peer 2: already at its own starting point -> MUST NOT change or add history/undo!
    let peer2_nef = temp.path().join("peer2-unchanged.nef");
    let peer2_info = json!({"format": "NEF", "iso": 400, "raw_default_applied": ["RAW 기본 현상"]});
    let (peer2_start, _) = grainy_raw::raw_defaults::resolve(&peer2_info, &[], Some(&peer2_nef), None).unwrap();
    let peer2_id =
        catalog.add(peer2_nef.to_str().unwrap(), Some(&peer2_start), Some(&peer2_info), false).unwrap() as u64;

    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.refresh_now().unwrap();
    let peer1_start = doc.stored_settings_of(peer1_id).unwrap();
    assert_eq!(open_start.f64("exposure"), 0.25);
    assert_eq!(peer1_start.f64("exposure"), 0.75);

    let mut cx = AppContext::new(&eframe::egui::Context::default(), Box::new(TestCard::default()), Box::new(doc));

    // Helper: seed open photo + peer1 with edits in included & excluded groups, masks, healing, crop, turned-off panels.
    let seed = |cx: &mut AppContext| {
        cx.state::<SyncState>().auto = false;
        let mut o = open_start.clone();
        o.set("exposure", 2.0);
        o.set("contrast", -25);
        o.set("sharpen", 90);
        o.set("masks", json!([{"name": "open-mask"}]));
        o.set("retouch", json!([{"type": "heal", "radius": 0.08}]));
        o.set("crop", json!([0.05, 0.05, 0.95, 0.95]));
        o.set("panels_off", json!(["detail"]));
        let o = grainy_core::normalized(&o.0);

        let mut p1 = peer1_start.clone();
        p1.set("exposure", -1.75);
        p1.set("contrast", 40);
        p1.set("clarity", 33); // NOT changed on open photo -> must stay 33!
        p1.set("sharpen", 85);
        p1.set("masks", json!([{"name": "peer1-mask"}]));
        p1.set("retouch", json!([{"type": "clone", "radius": 0.15}]));
        p1.set("crop", json!([0.1, 0.2, 0.85, 0.9]));
        p1.set("panels_off", json!(["curve", "masks", "healing", "detail"]));
        let p1 = grainy_core::normalized(&p1.0);

        cx.doc.edit_photos(&[open_id, peer1_id], &[o.clone(), p1.clone()], "Seed").unwrap();
        cx.doc.select(cx.doc.index_of(open_id).unwrap());
        cx.doc.toggle_selected(cx.doc.index_of(peer1_id).unwrap());
        cx.doc.toggle_selected(cx.doc.index_of(peer2_id).unwrap());
        cx.flush();
        (o, p1)
    };

    // 1) Default copy groups (masks, healing, crop excluded).
    let (o_before, p1_before) = seed(&mut cx);
    let peer1_hist_before = cx.doc.metadata_catalog().unwrap().develop_history(peer1_id as i64).unwrap().len();
    let peer2_hist_before = cx.doc.metadata_catalog().unwrap().develop_history(peer2_id as i64).unwrap().len();
    cx.state::<SyncState>().copy_keys = default_copy_keys();
    cx.state::<SyncState>().auto = true;
    cx.run("develop.reset");
    cx.flush();

    // Open photo fully reset to Z6 custom start.
    assert!(settings_eq(cx.settings(), &crate::state::full_reset_settings(open_start.clone())));
    // Peer 1: ONLY exposure, contrast, sharpen (and detail panel switch which moved on open photo) reset to peer1_start!
    let mut expected_p1_default = p1_before.clone();
    expected_p1_default.set("exposure", peer1_start.f64("exposure"));
    expected_p1_default.set("contrast", peer1_start.f64("contrast"));
    expected_p1_default.set("sharpen", peer1_start.f64("sharpen"));
    expected_p1_default.set("panels_off", json!(["curve", "masks", "healing"]));
    let expected_p1_default = grainy_core::normalized(&expected_p1_default.0);
    let actual_p1 = cx.doc.stored_settings_of(peer1_id).unwrap();
    assert!(
        settings_eq(&actual_p1, &expected_p1_default),
        "default groups diff: {:?}",
        crate::state::changed_keys(&expected_p1_default, &actual_p1)
    );
    // Peer 2: unchanged (0 new history entries) and exact changed count = 2!
    assert!(settings_eq(&cx.doc.stored_settings_of(peer2_id).unwrap(), &peer2_start));
    assert_eq!(
        cx.status(),
        "Auto Sync · 2장 변경 · 실행 취소는 열린 사진에만 적용됩니다. 다른 사진은 각 사진의 보정 기록에서 복원하세요."
    );
    let peer1_hist = cx.doc.metadata_catalog().unwrap().develop_history(peer1_id as i64).unwrap();
    assert_eq!(peer1_hist.len(), peer1_hist_before + 1);
    assert_eq!(peer1_hist[0]["label"], "Auto Sync");
    assert_eq!(cx.doc.metadata_catalog().unwrap().develop_history(peer2_id as i64).unwrap().len(), peer2_hist_before);

    // Undo on open photo restores o_before without affecting peer1; Undo on peer1 restores p1_before!
    assert!(cx.doc.edit_mut().undo());
    cx.flush();
    assert!(settings_eq(cx.settings(), &o_before));
    assert!(settings_eq(&cx.doc.stored_settings_of(peer1_id).unwrap(), &expected_p1_default));
    cx.doc.select(cx.doc.index_of(peer1_id).unwrap());
    let depth_before_undo = cx.doc.edit().depth();
    assert!(cx.doc.edit_mut().undo());
    cx.flush();
    assert!(
        settings_eq(cx.settings(), &p1_before),
        "peer1 undo diff (depth={depth_before_undo:?}): {:?}",
        crate::state::changed_keys(&p1_before, cx.settings())
    );

    // 2) Masks, healing, and crop INCLUDED in copy groups.
    let (_o2, p1_before2) = seed(&mut cx);
    let mut with_locals = default_copy_keys();
    with_locals.extend(keys_of(&[("크롭·회전", true), ("마스크", true), ("복구", true)]));
    cx.state::<SyncState>().copy_keys = with_locals;
    cx.state::<SyncState>().auto = true;
    cx.run("develop.reset");
    cx.flush();
    let mut expected_p1_locals = p1_before2.clone();
    expected_p1_locals.set("exposure", peer1_start.f64("exposure"));
    expected_p1_locals.set("contrast", peer1_start.f64("contrast"));
    expected_p1_locals.set("sharpen", peer1_start.f64("sharpen"));
    expected_p1_locals.set("masks", json!([]));
    expected_p1_locals.set("retouch", json!([]));
    expected_p1_locals.set("crop", Value::Null);
    expected_p1_locals.set("panels_off", json!(["curve"]));
    let actual_p1_locals = cx.doc.stored_settings_of(peer1_id).unwrap();
    assert!(
        settings_eq(&actual_p1_locals, &expected_p1_locals),
        "with locals diff: {:?}",
        crate::state::changed_keys(&expected_p1_locals, &actual_p1_locals)
    );

    // 3) Narrow group: ONLY 디테일 selected -> only sharpen and detail panel switch change on peer1!
    let (_o3, p1_before3) = seed(&mut cx);
    cx.state::<SyncState>().copy_keys = keys_of(&[("디테일", true)]);
    cx.state::<SyncState>().auto = true;
    cx.run("develop.reset");
    cx.flush();
    let mut expected_p1_detail = p1_before3.clone();
    expected_p1_detail.set("sharpen", peer1_start.f64("sharpen"));
    expected_p1_detail.set("panels_off", json!(["curve", "masks", "healing"]));
    let expected_p1_detail = grainy_core::normalized(&expected_p1_detail.0);
    let actual_p1_detail = cx.doc.stored_settings_of(peer1_id).unwrap();
    assert!(
        settings_eq(&actual_p1_detail, &expected_p1_detail),
        "detail-only diff: {:?}",
        crate::state::changed_keys(&expected_p1_detail, &actual_p1_detail)
    );

    // 4) Empty copy groups -> peer1 MUST be 100% identical!
    let (_o4, p1_before4) = seed(&mut cx);
    cx.state::<SyncState>().copy_keys.clear();
    cx.state::<SyncState>().auto = true;
    cx.set_status("");
    cx.run("develop.reset");
    cx.flush();
    let actual_p1_none = cx.doc.stored_settings_of(peer1_id).unwrap();
    assert!(
        settings_eq(&actual_p1_none, &p1_before4),
        "empty groups must leave peer identical: {:?}",
        crate::state::changed_keys(&p1_before4, &actual_p1_none)
    );
    assert!(!cx.status().contains("Auto Sync"));
}

#[test]
fn p6_auto_sync_whole_reset_mixed_both_directions_jpeg_only_and_loose_files() {
    use crate::commands::sync::{auto_changes, auto_synced, default_copy_keys, fitted, SyncState};
    use crate::session::Session;
    use crate::{context::AppContext, render::TestCard};

    let temp = tempfile::tempdir().unwrap();
    let catalog = Catalog::new(temp.path().join("library")).unwrap();

    let dng = temp.path().join("photo.dng");
    std::fs::copy(linear_fixture(), &dng).unwrap();
    let dng_id = import::import_files(&catalog, std::slice::from_ref(&dng), &[], &AtomicBool::new(false), &|_, _, _| {})
        .unwrap()
        .added[0] as u64;

    let jpg1 = temp.path().join("a.jpg");
    let jpg2 = temp.path().join("b.jpg");
    image::RgbImage::from_pixel(16, 16, image::Rgb([100, 110, 120])).save(&jpg1).unwrap();
    image::RgbImage::from_pixel(16, 16, image::Rgb([130, 140, 150])).save(&jpg2).unwrap();
    let jpg1_id =
        import::import_files(&catalog, std::slice::from_ref(&jpg1), &[], &AtomicBool::new(false), &|_, _, _| {})
            .unwrap()
            .added[0] as u64;
    let jpg2_id =
        import::import_files(&catalog, std::slice::from_ref(&jpg2), &[], &AtomicBool::new(false), &|_, _, _| {})
            .unwrap()
            .added[0] as u64;

    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.refresh_now().unwrap();
    let dng_start = doc.stored_settings_of(dng_id).unwrap();
    let mut cx = AppContext::new(&eframe::egui::Context::default(), Box::new(TestCard::default()), Box::new(doc));

    // A) RAW open -> JPEG peer: when RAW exposure is already at its starting value (+0.75),
    //    resetting RAW MUST NOT change JPEG's exposure (-1.4)! Only contrast changes on JPEG!
    let mut dng_edited = dng_start.clone();
    dng_edited.set("contrast", 28); // exposure stays 0.75!
    let mut jpg_edited = grainy_core::defaults();
    jpg_edited.set("exposure", -1.4);
    jpg_edited.set("contrast", 35);
    jpg_edited.set("masks", json!([{"name": "jpg-mask"}]));
    jpg_edited.set("crop", json!([0.1, 0.1, 0.9, 0.9]));
    cx.doc.edit_photos(&[dng_id, jpg1_id], &[dng_edited, jpg_edited.clone()], "SeedA").unwrap();
    cx.doc.select(cx.doc.index_of(dng_id).unwrap());
    cx.doc.toggle_selected(cx.doc.index_of(jpg1_id).unwrap());
    cx.flush();
    cx.state::<SyncState>().copy_keys = default_copy_keys();
    cx.state::<SyncState>().auto = true;
    cx.run("develop.reset");
    cx.flush();

    let mut expected_jpg_a = jpg_edited.clone();
    expected_jpg_a.set("contrast", 0);
    let actual_jpg_a = cx.doc.stored_settings_of(jpg1_id).unwrap();
    assert!(
        settings_eq(&actual_jpg_a, &expected_jpg_a),
        "RAW->JPEG must not touch exposure when RAW exposure was already at start: {:?}",
        crate::state::changed_keys(&expected_jpg_a, &actual_jpg_a)
    );

    // B) JPEG open -> RAW peer: resetting open JPEG (exposure + contrast + masks edited) resets ONLY
    //    exposure (to +0.75 linear DNG start!) and contrast (to 0) on peer RAW, keeping peer RAW's masks/crop!
    cx.state::<SyncState>().auto = false;
    let mut jpg_open = grainy_core::defaults();
    jpg_open.set("exposure", 1.1);
    jpg_open.set("contrast", -20);
    jpg_open.set("masks", json!([{"name": "j-mask"}]));
    let mut dng_peer = dng_start.clone();
    dng_peer.set("exposure", -2.2);
    dng_peer.set("contrast", 45);
    dng_peer.set("clarity", 22);
    dng_peer.set("masks", json!([{"name": "dng-mask"}]));
    dng_peer.set("crop", json!([0.2, 0.2, 0.8, 0.8]));
    cx.doc.edit_photos(&[jpg1_id, dng_id], &[jpg_open, dng_peer.clone()], "SeedB").unwrap();
    cx.doc.select(cx.doc.index_of(jpg1_id).unwrap());
    cx.doc.toggle_selected(cx.doc.index_of(dng_id).unwrap());
    cx.flush();
    cx.state::<SyncState>().auto = true;
    cx.run("develop.reset");
    cx.flush();

    let mut expected_dng_b = dng_peer.clone();
    expected_dng_b.set("exposure", 0.75);
    expected_dng_b.set("contrast", 0);
    let actual_dng_b = cx.doc.stored_settings_of(dng_id).unwrap();
    assert!(
        settings_eq(&actual_dng_b, &expected_dng_b),
        "JPEG->RAW diff: {:?}",
        crate::state::changed_keys(&expected_dng_b, &actual_dng_b)
    );

    // C) JPEG-only selection: MUST match exact 0.7.0 / 97f5c1cd path!
    cx.state::<SyncState>().auto = false;
    let mut j1 = grainy_core::defaults();
    j1.set("exposure", 0.9);
    j1.set("contrast", 15);
    j1.set("grain", 20);
    j1.set("panels_off", json!(["effects"]));
    let mut j2 = grainy_core::defaults();
    j2.set("exposure", -0.8);
    j2.set("contrast", -30);
    j2.set("grain", 40);
    j2.set("masks", json!([{"name": "j2-mask"}]));
    j2.set("panels_off", json!(["effects", "curve"]));
    cx.doc.edit_photos(&[jpg1_id, jpg2_id], &[j1.clone(), j2.clone()], "SeedC").unwrap();
    cx.doc.select(cx.doc.index_of(jpg1_id).unwrap());
    cx.doc.toggle_selected(cx.doc.index_of(jpg2_id).unwrap());
    cx.flush();
    let keys = default_copy_keys();
    let expected_commit = crate::state::Commit {
        label: "보정 변경".into(),
        whole_reset: true,
        slider_reset: None,
        sync_scope: crate::state::SyncScope::Live,
        previous: j1,
        settings: grainy_core::defaults(),
    };
    let (changes, panels) = auto_changes(&expected_commit, &keys);
    let info2 = cx.doc.photo_info(jpg2_id);
    let expected_j2 =
        fitted(&auto_synced(&changes, &panels, &expected_commit.settings, &j2, &info2).unwrap(), &info2).unwrap();

    cx.state::<SyncState>().auto = true;
    cx.run("develop.reset");
    cx.flush();
    let actual_j2 = cx.doc.stored_settings_of(jpg2_id).unwrap();
    assert!(
        settings_eq(&actual_j2, &expected_j2),
        "JPEG->JPEG diverged from 0.7.0/97f5c1cd: {:?}",
        crate::state::changed_keys(&expected_j2, &actual_j2)
    );

    // D) Direct photo.reset / sync.reset_selected resets EVERY selected photo completely (including masks/crop!)
    //    and skips already-unchanged photos in the changed-photo count.
    cx.state::<SyncState>().auto = false;
    cx.doc
        .edit_photos(&[jpg1_id, dng_id, jpg2_id], &[grainy_core::defaults(), dng_peer.clone(), j2.clone()], "SeedD")
        .unwrap();
    cx.doc.select(cx.doc.index_of(jpg1_id).unwrap());
    cx.doc.toggle_selected(cx.doc.index_of(dng_id).unwrap());
    cx.doc.toggle_selected(cx.doc.index_of(jpg2_id).unwrap());
    cx.flush();
    cx.run("photo.reset");
    cx.flush();
    // jpg1 was already at defaults -> only dng and jpg2 changed -> exact count = 2!
    assert!(settings_eq(
        &cx.doc.stored_settings_of(dng_id).unwrap(),
        &crate::state::full_reset_settings(dng_start.clone())
    ));
    assert!(settings_eq(&cx.doc.stored_settings_of(jpg2_id).unwrap(), &grainy_core::defaults()));
    assert_eq!(
        cx.status(),
        "보정 초기화 · 2장 변경 · 실행 취소는 열린 사진에만 적용됩니다. 다른 사진은 각 사진의 보정 기록에서 복원하세요."
    );
    // Undo on dng_id restores dng_peer completely (including masks & crop).
    cx.doc.select(cx.doc.index_of(dng_id).unwrap());
    assert_eq!(cx.doc.history_rows()[0].label, "보정 초기화 이전");
    assert!(cx.doc.edit_mut().undo());
    cx.flush();
    assert!(settings_eq(cx.settings(), &dng_peer));

    // E) Loose files without a library (`Session`): Auto Sync whole reset respects copy groups,
    //    reports loose-file Undo advice, and Undo on each photo restores exact prior settings!
    let mut session = Session::default();
    session.add([dng.clone(), jpg1.clone()]);
    let mut scx = AppContext::new(&eframe::egui::Context::default(), Box::new(TestCard::default()), Box::new(session));
    let sid0 = scx.doc.photos()[0].id;
    let sid1 = scx.doc.photos()[1].id;
    let mut s0 = grainy_core::defaults();
    s0.set("contrast", 25);
    s0.set("masks", json!([{"name": "s0-mask"}]));
    let mut s1 = grainy_core::defaults();
    s1.set("exposure", -1.2);
    s1.set("contrast", 40);
    s1.set("masks", json!([{"name": "s1-mask"}]));
    s1.set("crop", json!([0.1, 0.1, 0.9, 0.9]));
    scx.doc.edit_photos(&[sid0, sid1], &[s0.clone(), s1.clone()], "SeedLoose").unwrap();
    scx.doc.select(0);
    scx.doc.toggle_selected(1);
    scx.flush();
    scx.state::<SyncState>().copy_keys = default_copy_keys();
    scx.state::<SyncState>().auto = true;
    scx.run("develop.reset");
    scx.flush();

    let mut expected_s1 = s1.clone();
    expected_s1.set("contrast", 0); // exposure stayed 0 on s0, masks/crop left out of default groups!
    let actual_s1 = scx.doc.stored_settings_of(sid1).unwrap();
    assert!(
        settings_eq(&actual_s1, &expected_s1),
        "loose Session Auto Sync diff: {:?}",
        crate::state::changed_keys(&expected_s1, &actual_s1)
    );
    assert_eq!(
        scx.status(),
        "Auto Sync · 2장 변경 · 실행 취소는 열린 사진에만 적용됩니다. 다른 사진은 한 장씩 열어 실행 취소하세요."
    );
    // Undo on loose open photo & peer photo restore exact prior settings.
    assert!(scx.doc.edit_mut().undo());
    scx.flush();
    assert!(settings_eq(scx.settings(), &s0));
    scx.doc.select(1);
    assert!(scx.doc.edit_mut().undo());
    scx.flush();
    assert!(settings_eq(scx.settings(), &s1));
}

#[test]
fn p6_apply_relinks_and_real_mosaic_dng_replacement_drop_stale_linear_raw() {
    use crate::document::catalog::files::FileOp;
    use grainy_library::folder_locations::Plan;

    let temp = tempfile::tempdir().unwrap();
    let old_dir = temp.path().join("old");
    let new_dir = temp.path().join("new");
    std::fs::create_dir_all(&old_dir).unwrap();
    std::fs::create_dir_all(&new_dir).unwrap();

    let old_dng = old_dir.join("shot.dng");
    let new_jpg = new_dir.join("shot.jpg");
    std::fs::copy(linear_fixture(), &old_dng).unwrap();
    image::RgbImage::from_pixel(16, 16, image::Rgb([80, 90, 100])).save(&new_jpg).unwrap();

    let catalog = Catalog::new(temp.path().join("library")).unwrap();
    let id = import::import_files(&catalog, std::slice::from_ref(&old_dng), &[], &AtomicBool::new(false), &|_, _, _| {})
        .unwrap()
        .added[0] as u64;
    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.refresh_now().unwrap();
    assert_eq!(doc.photo_info(id)["linear_raw"], json!(true));
    assert!(doc.photo_info(id).get("preview_color_space").is_some());

    let plan = Plan {
        source: old_dir.to_string_lossy().into_owned(),
        destination: new_dir.to_string_lossy().into_owned(),
        updates: vec![(new_jpg.to_string_lossy().into_owned(), id as i64)],
        found: 1,
        missing: 0,
    };
    doc.file_op(FileOp::ApplyRelinks { plans: vec![plan] }).unwrap();
    doc.refresh_now().unwrap();
    let stored = doc.photo_info(id);
    assert_eq!(stored["raw_default_applied"], json!(["RAW 기본 현상"]));
    assert!(stored.get("linear_raw").is_none(), "ApplyRelinks kept stale linear_raw: {stored}");
    assert!(
        stored.get("preview_color_space").is_some(),
        "ApplyRelinks must keep preview_color_space (0.7.0 parity): {stored}"
    );
    assert!(
        stored.get("file_fingerprint").is_some(),
        "ApplyRelinks must keep file_fingerprint (0.7.0 parity): {stored}"
    );
    assert!(doc.edit().raw_origin().is_none());

    // If a real mosaic DNG sample is available (GRAINY_RESET_SAMPLES), verify replacing a linear DNG
    // on disk with a real mosaic DNG updates linear_raw to false and origin exposure from 0.75 to 1.5!
    if let Ok(samples_dir) = std::env::var("GRAINY_RESET_SAMPLES") {
        let mosaic_sample = std::fs::read_dir(&samples_dir).ok().and_then(|rd| {
            rd.filter_map(Result::ok).map(|e| e.path()).find(|p| {
                p.extension().is_some_and(|e| e.eq_ignore_ascii_case("dng"))
                    && grainy_raw::raw_defaults::dng_linear_kind(p) == Some(false)
            })
        });
        if let Some(mosaic_src) = mosaic_sample {
            let swap_dng = temp.path().join("swap.dng");
            std::fs::copy(linear_fixture(), &swap_dng).unwrap();
            let swap_id = import::import_files(
                doc.catalog(),
                std::slice::from_ref(&swap_dng),
                &[],
                &AtomicBool::new(false),
                &|_, _, _| {},
            )
            .unwrap()
            .added[0] as u64;
            doc.refresh_now().unwrap();
            doc.select(doc.index_of(swap_id).unwrap());
            assert_eq!(doc.photo_info(swap_id)["linear_raw"], json!(true));
            assert_eq!(doc.edit().origin().f64("exposure"), 0.75);

            // Replace linear DNG bytes on disk with the real mosaic DNG!
            std::fs::copy(&mosaic_src, &swap_dng).unwrap();
            let (rows, _) = crate::commands::metadata::refresh_rows(doc.catalog(), &|| false).unwrap();
            crate::commands::metadata::store_rows(doc.catalog(), &rows).unwrap();
            doc.reload_open_origin();
            assert_eq!(doc.photo_info(swap_id)["linear_raw"], json!(false));
            assert_eq!(doc.edit().origin().f64("exposure"), 1.5);
        }
    }
}
