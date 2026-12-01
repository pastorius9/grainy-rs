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
