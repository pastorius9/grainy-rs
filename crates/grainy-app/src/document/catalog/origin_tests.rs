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
        let mut doc = CatalogDocument::with_catalog(Catalog::new(scratch.path()).unwrap()).unwrap();
        let mut edit = doc.load(report.added[0] as u64).unwrap();
        assert!(edit.changed().is_empty(), "{path:?}");
        edit.set("exposure", -2);
        edit.commit("Exposure");
        edit.reset();
        assert!(crate::state::settings_eq(edit.settings(), &initial), "{path:?}");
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
fn virtual_raw_copy_retains_import_defaults_after_source_removal() {
    let scratch = tempfile::tempdir().unwrap();
    let cat = Catalog::new(scratch.path().join("library")).unwrap();
    let file = scratch.path().join("photo.dng");
    let path = file.to_str().unwrap();
    let mut base = grainy_core::defaults();
    base.set("raw_kelvin", 4090.0);
    let extras = origin::recipe(&json!({}), &file, &base).unwrap();
    let id = cat.add(path, Some(&base), None, false).unwrap();
    origin::store(cat.connection(), id, &extras).unwrap();
    assert_eq!(cat.add(path, None, None, false).unwrap(), id);
    let copy = cat.virtual_copy(id).unwrap();
    cat.remove_photos(&[id]).unwrap();
    let mut doc = CatalogDocument::with_catalog(cat).unwrap();
    let edit = doc.load(copy as u64).unwrap();
    assert_eq!(edit.origin().f64("raw_kelvin"), 4090.0);
    assert!(!edit.changed().contains_key("raw_kelvin"));
}

#[test]
fn rule_changes_duplicate_import_and_reused_id_cannot_reassign_a_start() {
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
    let mut edited = initial.clone();
    edited.set("exposure", -4);
    catalog.edit(id, &edited, "Exposure").unwrap();
    catalog.clear_history(id).unwrap();
    let mut changed = rule.clone();
    changed["values"]["exposure"] = json!(3);
    let mut disabled = rule.clone();
    disabled["enabled"] = false.into();
    for rules in [
        json!([changed]),
        json!([disabled]),
        json!([]),
        json!([{"name":"Added","scope":"master","values":{"raw_kelvin":7000}}]),
    ] {
        catalog.save_preference("raw_defaults_v1", &rules).unwrap();
        assert!(run_import().is_empty());
        let base = origin::read(&catalog, &catalog.photo(id).unwrap().unwrap()).unwrap().unwrap();
        assert!(settings_eq(&base.settings, &initial));
    }
    let backup = catalog.backup(temp.path().join("backup.sqlite")).unwrap();
    catalog.remove_photos(&[id]).unwrap();
    // A development preference survives deletion by an older release.
    let stale = format!("raw_import_origin:{id}");
    catalog.save_preference(&stale, &json!({"exposure":-4})).unwrap();
    catalog.save_preference("raw_defaults_v1", &json!([])).unwrap();
    assert_eq!(run_import(), vec![id]);
    let row = catalog.photo(id).unwrap().unwrap();
    assert_eq!(origin::read(&catalog, &row).unwrap().unwrap().settings.f64("exposure"), 0.75);
    assert_eq!(catalog.preference(&stale, Value::Null).unwrap(), json!({"exposure":-4}));
    catalog.restore_from(&rusqlite::Connection::open(backup).unwrap()).unwrap();
    let restored = catalog.photo(id).unwrap().unwrap();
    assert!(settings_eq(&origin::read(&catalog, &restored).unwrap().unwrap().settings, &initial));
    assert_eq!(restored["settings"]["exposure"], -4);
}

#[test]
fn mixed_selection_commands_restore_each_start_and_keep_individual_history() {
    use crate::{context::AppContext, render::TestCard};
    let temp = tempfile::tempdir().unwrap();
    let catalog = Catalog::new(temp.path().join("library")).unwrap();
    let mut expected = Vec::new();
    for (i, ext) in ["nef", "dng", "jpg", "tif", "png"].iter().enumerate() {
        let path = temp.path().join(format!("photo-{i}.{ext}"));
        let mut initial = grainy_core::defaults();
        if i < 2 {
            initial.set("exposure", 0.75 + i as f64);
            initial.set("blacks", -30);
            initial.set("raw_kelvin", 4100 + i);
        }
        let id = if i < 2 {
            catalog.add(path.to_str().unwrap(), Some(&initial), None, false).unwrap()
        } else {
            image::RgbImage::from_pixel(48, 32, image::Rgb([80, 120, 140])).save(&path).unwrap();
            let result = import::import_files(
                &catalog,
                std::slice::from_ref(&path),
                &[],
                &AtomicBool::new(false),
                &|_, _, _| {},
            )
            .unwrap();
            assert!(result.errors.is_empty(), "{:?}", result.errors);
            result.added[0]
        };
        if i < 2 {
            origin::store(catalog.connection(), id, &origin::recipe(&json!({}), &path, &initial).unwrap()).unwrap();
        }
        expected.push((id, initial));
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
fn legacy_dng_after_history_loss_resolves_off_thread_or_preserves_offline_exposure() {
    let temp = tempfile::tempdir().unwrap();
    for online in [false, true] {
        let path = temp.path().join(format!("source-{online}.dng"));
        if online {
            std::fs::copy(linear_fixture(), &path).unwrap();
        }
        let cat = Catalog::new(temp.path().join(format!("library-{online}"))).unwrap();
        let info = json!({"format":"DNG","raw_default_applied":["RAW 기본 현상"]});
        let id = cat.add(path.to_str().unwrap(), None, Some(&info), false).unwrap();
        let mut edited = grainy_core::defaults();
        edited.set("exposure", -1.375);
        edited.set("contrast", 40);
        cat.set_settings(id, &edited).unwrap();
        let mut doc = CatalogDocument::with_catalog(cat).unwrap();
        doc.refresh_now().unwrap();
        if doc.edit.pending_exposure.is_some() {
            assert!(!doc.edit.changed().contains_key("exposure"));
        }
        doc.reset_open().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while doc.edit.pending_exposure.is_some() || !doc.deferred_resets.is_empty() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
            doc.flush().unwrap();
        }
        assert_eq!(doc.edit.settings().f64("exposure"), if online { 0.75 } else { -1.375 });
        assert_eq!(doc.edit.settings().f64("contrast"), 0.);
        assert!(doc.edit.changed().is_empty());
        assert!(doc.edit.undo());
        assert_eq!(doc.edit.settings().f64("contrast"), 40.);
    }
}

#[test]
fn copy_import_preset_is_part_of_the_finished_raw_import() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("copy.dng");
    std::fs::copy(linear_fixture(), &path).unwrap();
    let catalog = Catalog::new(temp.path().join("library")).unwrap();
    let id = import::import_files(&catalog, std::slice::from_ref(&path), &[], &AtomicBool::new(false), &|_, _, _| {})
        .unwrap()
        .added[0];
    let extras = crate::dialogs::import_copy::Extras { preset: "Imported".into(), keywords: String::new() };
    let mut errors = Vec::new();
    let mut preset = grainy_core::defaults();
    preset.set("contrast", 27);
    preset.set("masks", json!([{"adjustments":{"exposure":0.5}}]));
    preset.set("retouch", json!([{"opacity":0.5}]));
    let initial = crate::commands::import::apply_import_extras(
        &catalog,
        id,
        &extras,
        &[("Imported".into(), Value::Object(preset.0))],
        &mut errors,
    )
    .unwrap()
    .unwrap();
    assert!(errors.is_empty());
    assert_eq!(initial.i64("contrast"), 27);
    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    let mut edit = doc.load(id as u64).unwrap();
    assert!(edit.changed().is_empty());
    edit.set("contrast", -30);
    edit.reset();
    assert!(!initial.value("masks").as_array().unwrap().is_empty());
    assert!(settings_eq(edit.settings(), &crate::state::full_reset_settings(initial)));
    assert!(edit.changed().is_empty());
}

#[test]
fn refreshed_metadata_cannot_reassign_high_iso_development() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("original.nef");
    let cat = Catalog::new(dir.path()).unwrap();
    let inputs = json!({"iso":25600,"linear_raw":false});
    let (initial, _) = grainy_raw::raw_defaults::resolve(&inputs, &[], Some(&path), None).unwrap();
    assert!(initial.f64("noise_luma") > 0.);
    let recipe = origin::recipe(&inputs, &path, &initial).unwrap();
    assert_eq!(recipe, json!({"iso":25600.0}));
    let id = cat.add(path.to_str().unwrap(), Some(&initial), Some(&json!({"iso":100})), false).unwrap();
    origin::store(cat.connection(), id, &recipe).unwrap();
    let mut doc = CatalogDocument::with_catalog(cat).unwrap();
    let mut edit = doc.load(id as u64).unwrap();
    assert!(edit.changed().is_empty());
    edit.set("noise_luma", 1);
    edit.reset();
    assert!(settings_eq(edit.settings(), &initial));
}

#[test]
fn lightroom_uses_the_archived_current_develop_row_after_grainy_history_is_cleared() {
    use crate::commands::lightroom::import as lr;
    let dir = tempfile::tempdir().unwrap();
    let cat = Catalog::new(dir.path()).unwrap();
    let db = cat.connection();
    for statement in lr::SCHEMA {
        db.execute_batch(statement).unwrap();
    }
    db.execute(
        "INSERT INTO lightroom_archive VALUES('test','Adobe_images','100','image',?)",
        [json!({"id_local":100,"orientation":"AB","touchTime":100}).to_string()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO lightroom_archive VALUES('test','Adobe_imageDevelopSettings','1','develop',?)",
        [json!({"id_local":1,"image":100,"text":"s = { Exposure2012 = 1.25 }"}).to_string()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO lightroom_import_runs VALUES('run','','','test',?)",
        [json!({"convert_edits":true}).to_string()],
    )
    .unwrap();
    let reference = json!({"source":"test","id":"1","digest":"develop","orientation":"AB"});
    let initial = lr::raw_start(&cat, &reference).unwrap();
    assert_eq!(initial.f64("exposure"), 1.25);
    let id = cat.add(dir.path().join("lightroom.dng").to_str().unwrap(), Some(&initial), None, false).unwrap();
    db.execute("INSERT INTO lightroom_import_items VALUES('test','100','state',?)", [id]).unwrap();
    let mut changed = initial.clone();
    changed.set("exposure", -3.5);
    cat.set_settings(id, &changed).unwrap();
    for legacy in [true, false] {
        if !legacy {
            origin::store(db, id, &json!({"lightroom":reference})).unwrap();
        }
        let recovered = origin::read(&cat, &cat.photo(id).unwrap().unwrap()).unwrap().unwrap();
        assert!(settings_eq(&recovered.settings, &initial));
    }
    origin::store(db, id, &json!({"lightroom":null})).unwrap();
    let unconverted = origin::read(&cat, &cat.photo(id).unwrap().unwrap()).unwrap().unwrap();
    assert!(settings_eq(&unconverted.settings, &grainy_core::defaults()));
}

#[test]
fn legacy_rule_import_prefers_its_before_state_then_only_the_recorded_rule_name() {
    let dir = tempfile::tempdir().unwrap();
    let cat = Catalog::new(dir.path()).unwrap();
    let path = dir.path().join("older.nef");
    let info = json!({"format":"NEF","iso":1600,"raw_default_applied":["RAW 기본 현상","RAW 기본값: Saved"]});
    let mut rule = json!({"scope":"master","name":"Saved","enabled":true,"values":{"exposure":0.1875}});
    let (initial, _) = grainy_raw::raw_defaults::resolve(&info, &[rule.clone()], Some(&path), None).unwrap();
    let id = cat.add(path.to_str().unwrap(), Some(&initial), Some(&info), false).unwrap();
    let mut changed = initial.clone();
    changed.set("exposure", -4);
    cat.edit(id, &changed, "Edit").unwrap();
    rule["values"]["exposure"] = 2.375.into();
    rule["enabled"] = false.into();
    let added = json!({"scope":"master","name":"Later","values":{"exposure":4}});
    cat.save_preference("raw_defaults_v1", &json!([added, rule])).unwrap();
    let base = || origin::read(&cat, &cat.photo(id).unwrap().unwrap()).unwrap().unwrap().settings;
    assert!(settings_eq(&base(), &initial));
    cat.clear_history(id).unwrap();
    assert_eq!(base().f64("exposure"), 2.375);
    cat.save_preference("raw_defaults_v1", &json!([added])).unwrap();
    assert_eq!(base().f64("exposure"), 1.5);
}
