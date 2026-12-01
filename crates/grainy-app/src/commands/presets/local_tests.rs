use super::*;
use crate::commands::sync;
use crate::document::catalog::CatalogDocument;
use crate::render::TestCard;
use std::time::{Duration, Instant};

fn library() -> (tempfile::TempDir, AppContext) {
    let dir = tempfile::tempdir().unwrap();
    let catalog = Catalog::new(dir.path()).unwrap();
    for i in 1..=3 {
        let path = dir.path().join(format!("photo-{i}.png"));
        image::RgbImage::new(8, 8).save(&path).unwrap();
        catalog.add(path.to_str().unwrap(), None, Some(&json!({"format":"png"})), false).unwrap();
    }
    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.refresh_now().unwrap();
    doc.select(0);
    (dir, AppContext::new(&eframe::egui::Context::default(), Box::<TestCard>::default(), Box::new(doc)))
}

fn finish(cx: &mut AppContext) {
    let start = Instant::now();
    while !cx.jobs.jobs_idle() {
        for done in cx.jobs.poll() {
            done(cx);
        }
        assert!(start.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(2));
    }
    cx.doc.flush().unwrap();
    sync::after_flush(cx);
}

fn local_settings(mask: bool, heal: bool, source: bool) -> Settings {
    let mut value = defaults();
    if mask {
        value.set("masks", json!([{"name": if source {"saved"} else {"own"}}]));
    }
    if heal {
        value.set("retouch", json!([{"type":"heal", "radius": if source {0.2} else {0.1}}]));
    }
    value.set("panels_off", if source { json!(["masks"]) } else { json!(["healing"]) });
    value.set("contrast", if source { 30 } else { -20 });
    value
}

fn check_locals(result: &Settings, base: &Settings, preset: &Value) {
    for (key, panel) in [("masks", "masks"), ("retouch", "healing")] {
        let owner =
            if preset[key].as_array().is_some_and(|v| !v.is_empty()) { preset } else { &Value::Object(base.0.clone()) };
        assert_eq!(result.value(key), &owner[key], "{key}");
        let disabled = |v: &Value| v.as_array().unwrap().contains(&json!(panel));
        assert_eq!(disabled(result.value("panels_off")), disabled(&owner["panels_off"]), "{panel} switch");
    }
}

#[test]
fn built_in_records_never_supply_local_items() {
    for (name, preset) in built_in().iter().chain(grainy_mcp::headless::built_in_presets().iter()) {
        for key in ["masks", "retouch"] {
            assert_eq!(preset[key], json!([]), "{name}: {key}");
        }
    }
}

#[test]
fn native_hover_apply_amount_and_recovery() {
    let (dir, mut cx) = library();
    let mut store = Store::open(Some(dir.path()), &[]).unwrap();
    for m in [false, true] {
        for h in [false, true] {
            store.save(&format!("saved-{m}-{h}"), &local_settings(m, h, true)).unwrap();
        }
    }
    cx.state::<PresetState>().user = store.list().unwrap();
    for (name, record) in all_presets(&store.list().unwrap()) {
        for m in [false, true] {
            for h in [false, true] {
                let base = local_settings(m, h, false);
                cx.doc.edit_mut().replace(base.clone(), "base");
                finish(&mut cx);
                hover(&mut cx, Some(&format!("preset:{name}")));
                let preview = cx.state::<PresetState>().hover_settings.clone().unwrap();
                check_locals(&preview, &base, &record);
                hover(&mut cx, None);
                assert_eq!(cx.settings(), &base);
                apply(&mut cx, &name);
                finish(&mut cx);
                assert_eq!(cx.settings(), &preview);
                for percent in [1., 150., 0., 50.] {
                    change_amount(&mut cx, percent, true);
                    finish(&mut cx);
                    if percent == 0. {
                        assert_eq!(cx.settings(), &base);
                    } else {
                        check_locals(cx.settings(), &base, &record);
                    }
                }
                let last = cx.settings().clone();
                assert!(cx.run("develop.undo"));
                finish(&mut cx);
                assert_eq!(cx.settings(), &base);
                assert!(cx.run("develop.redo"));
                finish(&mut cx);
                assert_eq!(cx.settings(), &last);
                let index =
                    cx.doc.history_rows().iter().position(|row| row.settings.as_ref() == Some(&preview)).unwrap();
                assert!(cx.doc.restore_history(index));
                finish(&mut cx);
                assert_eq!(cx.settings(), &preview);
            }
        }
    }
}

#[test]
fn import_preset_uses_the_imported_photos_own_edits() {
    let (dir, _cx) = library();
    let cat = Catalog::new(dir.path()).unwrap();
    let own = local_settings(true, true, false);
    let saved = local_settings(false, true, true);
    cat.save_preset("healing only", &saved).unwrap();
    let presets = all_presets(&Store::open(Some(dir.path()), &[]).unwrap().list().unwrap());
    for (name, record) in &presets {
        cat.set_settings(2, &own).unwrap();
        let extras = crate::dialogs::import_copy::Extras { preset: name.clone(), ..Default::default() };
        let mut errors = Vec::new();
        let value =
            crate::commands::import::apply_import_extras(&cat, 2, &extras, &presets, &mut errors).unwrap().unwrap();
        assert!(errors.is_empty());
        check_locals(&value, &own, record);
        assert_eq!(value, grainy_catalog::settings(&cat.photo(2).unwrap().unwrap()["settings"]).unwrap());
    }
}

#[test]
fn save_new_preset_excludes_both_items_by_default() {
    let (dir, mut cx) = library();
    cx.doc.edit_mut().replace(local_settings(true, true, true), "base");
    save_named(&mut cx, "look");
    finish(&mut cx);
    let p = &Catalog::new(dir.path()).unwrap().presets().unwrap()["look"];
    assert_eq!(p["masks"], json!([]));
    assert_eq!(p["retouch"], json!([]));
}

fn mcp_caller(folder: &Path) -> impl Fn(&str, Value) -> Value {
    use grainy_mcp::headless::{Headless, Mode};
    use grainy_mcp::service::{Config, McpService};
    use grainy_mcp::{GrainyTools, Tools};
    let service = McpService::new(Config {
        directory: folder.into(),
        settings_folder: folder.join("home"),
        program_folders: vec![],
        pictures: folder.into(),
    });
    let host = Headless::new(Catalog::new(folder).unwrap(), Mode::Threaded);
    let tools = GrainyTools::new(service, Some(host)).with_develop_tools();
    move |name: &str, args: Value| tools.call(name, &args, false, Instant::now() + Duration::from_secs(30)).unwrap()
}

#[test]
fn mcp_presets_on_two_photos() {
    let (dir, cx) = library();
    drop(cx);
    let cat = Catalog::new(dir.path()).unwrap();
    let targets = [local_settings(true, true, false), local_settings(false, true, false)];
    for (id, s) in (2..=3).zip(&targets) {
        cat.set_settings(id, s).unwrap();
    }
    let mut store = Store::open(Some(dir.path()), &[]).unwrap();
    for m in [false, true] {
        for h in [false, true] {
            store.save(&format!("saved-{m}-{h}"), &local_settings(m, h, true)).unwrap();
        }
    }
    let call = mcp_caller(dir.path());
    let get = |id| grainy_catalog::settings(&cat.photo(id).unwrap().unwrap()["settings"]).unwrap();
    for (name, p) in all_presets(&store.list().unwrap()) {
        let r = call("apply_edits", json!({"edits":[{"ids":[2,3],"preset":name}]}));
        assert_ne!(r["isError"], true, "{r}");
        for (id, s) in (2..=3).zip(&targets) {
            check_locals(&get(id), s, &p);
        }
        call("undo_last_batch", json!({}));
        for (id, s) in (2..=3).zip(&targets) {
            assert_eq!(&get(id), s);
        }
    }
    for file in ["adobe look.xmp", "warm film.lrtemplate"] {
        let path = grainy_testkit::root().join("golden/app/presets/files").join(file);
        let Outcome::Review(review) = import_file(&mut store, &path).unwrap() else { panic!() };
        add_reviewed(&mut store, &review).unwrap();
        let r = call("apply_edits", json!({"edits":[{"ids":[2,3],"preset":review.name}]}));
        assert_eq!(r["isError"], true);
        assert!(r.to_string().contains("NotImplementedError"));
        for (id, s) in (2..=3).zip(&targets) {
            assert_eq!(&get(id), s);
        }
    }
}

#[test]
fn batch_feedback_distinguishes_other_photos_from_no_change() {
    let (_dir, mut cx) = library();
    cx.doc.edit_mut().replace(local_settings(true, true, false), "seed");
    finish(&mut cx);
    cx.doc.toggle_selected(1);
    cx.doc.toggle_selected(2);
    assert!(cx.run("sync.selected"));
    assert!(cx.status().contains(&tr("다른 사진은 각 사진의 보정 기록에서 복원하세요.")), "{}", cx.status());
    assert!(cx.status().contains('2'));
    assert!(cx.run("sync.selected"));
    assert!(!cx.status().contains(&tr("다른 사진은 각 사진의 보정 기록에서 복원하세요.")));
    assert!(cx.status().contains('0'), "{}", cx.status());
}

#[test]
fn native_auto_sync_strength_restores_each_targets_own_base() {
    let (dir, mut cx) = library();
    let cat = Catalog::new(dir.path()).unwrap();
    let saved = local_settings(true, false, true);
    cat.save_preset("local", &saved).unwrap();
    cx.state::<PresetState>().user = Store::open(Some(dir.path()), &[]).unwrap().list().unwrap();
    let base = local_settings(false, true, false);
    cx.doc.edit_mut().replace(base.clone(), "base");
    finish(&mut cx);
    let mut own = local_settings(true, true, false);
    own.set("contrast", 7);
    own.set("exposure", 0.42);
    own.set("crop", json!([0.1, 0.2, 0.8, 0.9]));
    cat.set_settings(2, &own).unwrap();
    let mut own3 = local_settings(false, true, false);
    own3.set("contrast", -11);
    own3.set("exposure", -0.25);
    own3.set("panels_off", json!(["basic", "masks", "healing"]));
    cat.set_settings(3, &own3).unwrap();
    cx.doc.toggle_selected(1);
    cx.doc.toggle_selected(2);
    let sync = cx.state::<sync::SyncState>();
    sync.auto = true;
    sync.copy_keys.extend(["masks".into(), "retouch".into()]);
    apply(&mut cx, "local");
    finish(&mut cx);
    let row = |id| grainy_catalog::settings(&cat.photo(id).unwrap().unwrap()["settings"]).unwrap();
    check_locals(&row(2), &own, &Value::Object(saved.0.clone()));
    check_locals(&row(3), &own3, &Value::Object(saved.0.clone()));
    for percent in [50., 0., 150., 0.] {
        change_amount(&mut cx, percent, false);
        change_amount(&mut cx, percent, true);
        finish(&mut cx);
        if percent == 0. {
            assert_eq!(row(2), own);
            assert_eq!(row(3), own3);
            assert_eq!(cx.settings(), &base);
        } else {
            check_locals(&row(2), &own, &Value::Object(saved.0.clone()));
            check_locals(&row(3), &own3, &Value::Object(saved.0.clone()));
        }
    }
    // Changing the copy dialog between amount adjustments takes effect immediately.
    cx.state::<sync::SyncState>().copy_keys.remove("masks");
    change_amount(&mut cx, 50., true);
    finish(&mut cx);
    check_locals(&row(2), &own, &json!({}));
    check_locals(&row(3), &own3, &json!({}));
    cx.state::<sync::SyncState>().copy_keys.insert("masks".into());
    change_amount(&mut cx, 150., true);
    finish(&mut cx);
    let included2 = row(2);
    let included3 = row(3);
    check_locals(&included2, &own, &Value::Object(saved.0.clone()));
    check_locals(&included3, &own3, &Value::Object(saved.0.clone()));
    cx.state::<sync::SyncState>().copy_keys.remove("masks");
    change_amount(&mut cx, 25., true);
    finish(&mut cx);
    check_locals(&row(2), &included2, &json!({}));
    check_locals(&row(3), &included3, &json!({}));
    // At 0%, every photo goes back to its exact pre-preset state even after copy groups changed.
    cx.state::<sync::SyncState>().copy_keys.clear();
    change_amount(&mut cx, 0., true);
    finish(&mut cx);
    assert_eq!(row(2), own);
    assert_eq!(row(3), own3);
    assert_eq!(cx.settings(), &base);
}

#[test]
fn built_in_auto_sync_preserves_peer_locals_even_when_local_copy_groups_are_checked() {
    let (dir, mut cx) = library();
    let cat = Catalog::new(dir.path()).unwrap();
    let base = local_settings(true, true, false);
    cx.doc.edit_mut().replace(base.clone(), "base");
    finish(&mut cx);
    let mut own = local_settings(true, true, false);
    own.set("exposure", 0.35);
    own.set("panels_off", json!(["masks", "healing"]));
    cat.set_settings(2, &own).unwrap();
    cx.doc.toggle_selected(1);
    let sync = cx.state::<sync::SyncState>();
    sync.auto = true;
    sync.copy_keys.extend(["masks".into(), "retouch".into()]);
    apply(&mut cx, "Soft daylight");
    finish(&mut cx);
    let row = || grainy_catalog::settings(&cat.photo(2).unwrap().unwrap()["settings"]).unwrap();
    for percent in [100., 50., 150., 0.] {
        if percent != 100. {
            change_amount(&mut cx, percent, true);
            finish(&mut cx);
        }
        check_locals(&row(), &own, &json!({}));
        check_locals(cx.settings(), &base, &json!({}));
        if percent == 0. {
            assert_eq!(row(), own);
            assert_eq!(cx.settings(), &base);
        }
    }
}

#[test]
fn session_auto_sync_strength_restores_peer_at_zero_and_replaces_in_memory() {
    let dir = tempfile::tempdir().unwrap();
    let mut paths = Vec::new();
    for i in 1..=2 {
        let path = dir.path().join(format!("s-{i}.png"));
        image::RgbImage::new(8, 8).save(&path).unwrap();
        paths.push(path);
    }
    let mut session = crate::session::Session::default();
    session.add(paths);
    let mut cx = AppContext::new(&eframe::egui::Context::default(), Box::<TestCard>::default(), Box::new(session));
    let mut saved = local_settings(true, true, true);
    saved.set("panels_off", json!(["masks", "healing"]));
    save_choice(&mut cx, "mem", saved.clone(), [true, false], None);
    finish(&mut cx);
    let stored = cx.state::<PresetState>().user.iter().find(|(n, _)| n == "mem").unwrap().1.clone();
    assert_eq!(&stored["masks"], saved.value("masks"));
    assert_eq!(stored["retouch"], json!([]));
    assert_eq!(stored["panels_off"], json!(["masks"]));
    // Same-name save in memory opens the replacement dialog without overwriting first.
    save_choice(&mut cx, "mem", local_settings(false, false, true), [false, false], None);
    finish(&mut cx);
    assert!(cx.dialog_open("preset_name"));
    assert_eq!(cx.state::<PresetState>().user.iter().find(|(n, _)| n == "mem").unwrap().1, stored);
    cx.close_dialog("preset_name");
    // Auto Sync strength in Session restores peer at 0% and mentions per-photo Undo (no edit history).
    let base = local_settings(false, true, false);
    let mut peer_own = local_settings(true, true, false);
    peer_own.set("contrast", 9);
    cx.doc.edit_mut().replace(base.clone(), "base");
    cx.doc.edit_photos_changed(&[2], std::slice::from_ref(&peer_own), "seed").unwrap();
    finish(&mut cx);
    cx.doc.toggle_selected(1);
    cx.state::<sync::SyncState>().auto = true;
    apply(&mut cx, "mem");
    finish(&mut cx);
    assert!(cx.status().contains(&tr("다른 사진은 한 장씩 열어 실행 취소하세요.")), "{}", cx.status());
    assert!(!cx.status().contains(&tr("다른 사진은 각 사진의 보정 기록에서 복원하세요.")));
    assert_eq!(cx.doc.stored_settings_of(2).unwrap().value("masks"), peer_own.value("masks"));
    change_amount(&mut cx, 0., true);
    finish(&mut cx);
    assert_eq!(cx.doc.stored_settings_of(2).unwrap(), peer_own);
    assert_eq!(cx.settings(), &base);
}

#[test]
fn mcp_default_and_named_copy_groups() {
    let (dir, cx) = library();
    drop(cx);
    let cat = Catalog::new(dir.path()).unwrap();
    let targets = [local_settings(true, true, false), local_settings(false, true, false)];
    for (id, s) in (2..=3).zip(&targets) {
        cat.set_settings(id, s).unwrap();
    }
    let call = mcp_caller(dir.path());
    let get = |id| grainy_catalog::settings(&cat.photo(id).unwrap().unwrap()["settings"]).unwrap();
    for groups in [Value::Null, json!(["masks"]), json!(["retouch"]), json!(["masks", "retouch"])] {
        let mut entry = json!({"ids":[2,3],"copy_from":1});
        if !groups.is_null() {
            entry["groups"] = groups.clone();
        }
        let r = call("apply_edits", json!({"edits":[entry]}));
        assert_ne!(r["isError"], true, "{r}");
        for (id, s) in (2..=3).zip(&targets) {
            let result = get(id);
            for (key, panel) in [("masks", "masks"), ("retouch", "healing")] {
                let selected = groups.as_array().is_some_and(|a| a.contains(&json!(key)));
                let want = if selected { defaults() } else { s.clone() };
                assert_eq!(result.value(key), want.value(key));
                let off = |s: &Settings| s.value("panels_off").as_array().unwrap().contains(&json!(panel));
                assert_eq!(off(&result), off(&want));
            }
        }
        call("undo_last_batch", json!({}));
    }
    // Explicit null or empty groups stay schema errors in MCP (as in 0.7.0) and change nothing.
    for bad_groups in [Value::Null, json!([])] {
        let r = call("apply_edits", json!({"edits":[{"ids":[2,3],"copy_from":1,"groups":bad_groups}]}));
        assert_eq!(r["isError"], true, "{r}");
        for (id, s) in (2..=3).zip(&targets) {
            assert_eq!(&get(id), s);
        }
    }
    // Service copy_keys keeps the 0.7.0 rule that empty groups equal missing groups, with the new default.
    assert_eq!(grainy_service::edits::copy_keys(None).unwrap(), grainy_service::edits::copy_keys(Some(&[])).unwrap());
}

#[test]
fn mcp_contact_sheet_preset_variants_preserve_absent_locals() {
    let (dir, cx) = library();
    drop(cx);
    let cat = Catalog::new(dir.path()).unwrap();
    let own = local_settings(true, true, false);
    cat.set_settings(2, &own).unwrap();
    cat.save_preset("saved-neither", &local_settings(false, false, true)).unwrap();
    cat.save_preset("saved-masks", &local_settings(true, false, true)).unwrap();
    let call = mcp_caller(dir.path());
    let reply = call(
        "contact_sheet",
        json!({"ids":[2],"variants":[{"preset":"Soft daylight"},{"preset":"saved-neither"},{"preset":"saved-masks"}]}),
    );
    assert_eq!(reply["isError"], false, "{reply}");
    // contact_sheet previews never modify the stored photo settings.
    assert_eq!(grainy_catalog::settings(&cat.photo(2).unwrap().unwrap()["settings"]).unwrap(), own);
}

#[test]
fn save_dialog_choices_and_same_name_replacement() {
    use egui_kittest::{
        kittest::{NodeT, Queryable},
        Harness,
    };
    let (dir, cx) = library();
    let cat = Catalog::new(dir.path()).unwrap();
    let mut h = Harness::builder()
        .with_context_setup(|ctx| {
            crate::fonts::install(ctx);
            crate::theme::apply(ctx);
        })
        .build_ui_state(
            |ui, cx: &mut AppContext| {
                cx.egui = ui.ctx().clone();
                crate::dialogs::show_all(ui.ctx(), cx);
            },
            cx,
        );
    let start = |h: &mut Harness<'_, AppContext>, name: &str| {
        assert!(h.state_mut().run("presets.save"));
        h.run_steps(3);
        h.event(eframe::egui::Event::Text(name.to_owned()));
        h.run_steps(2);
    };
    let click = |h: &mut Harness<'_, AppContext>, key: &str| {
        h.get_by_label(&tr(key)).click();
        h.run_steps(3);
    };
    for (m, h_on) in [(false, false), (true, false), (false, true), (true, true)] {
        let mut source = local_settings(m, h_on, true);
        source.set("panels_off", json!(["curve", "masks", "healing"]));
        h.state_mut().doc.edit_mut().replace(source.clone(), "base");
        let name = format!("choice-{m}-{h_on}");
        start(&mut h, &name);
        for (label, on) in [("마스크 포함", m), ("복구 포함", h_on)] {
            assert_eq!(h.get_by_label(&tr(label)).accesskit_node().is_disabled(), !on);
            if on {
                click(&mut h, label);
            }
        }
        click(&mut h, "확인");
        finish(h.state_mut());
        let saved = cat.presets().unwrap();
        for key in ["masks", "retouch"] {
            assert_eq!(&saved[&name][key], source.value(key));
        }
        let mut want_off: Vec<Value> = vec![json!("curve")];
        if m {
            want_off.push(json!("masks"));
        }
        if h_on {
            want_off.push(json!("healing"));
        }
        assert_eq!(saved[&name]["panels_off"], Value::Array(want_off));
    }
    let name = "choice-true-true";
    let before = cat.presets().unwrap()[name].clone();
    // A second save with both boxes off needs a separate choice, including on Enter.
    start(&mut h, name);
    click(&mut h, "확인");
    finish(h.state_mut());
    h.run_steps(3);
    assert_eq!(cat.presets().unwrap()[name], before);
    click(&mut h, "취소");
    assert_eq!(cat.presets().unwrap()[name], before);
    // Replacing from a photo with neither item disables both boxes; cancel keeps existing, confirm drops both.
    h.state_mut().doc.edit_mut().replace(local_settings(false, false, true), "plain");
    start(&mut h, name);
    click(&mut h, "확인");
    finish(h.state_mut());
    h.run_steps(3);
    assert!(h.get_by_label(&tr("마스크 포함")).accesskit_node().is_disabled());
    assert!(h.get_by_label(&tr("복구 포함")).accesskit_node().is_disabled());
    click(&mut h, "취소");
    assert_eq!(cat.presets().unwrap()[name], before);
    // Replacing from a photo with both items allows choosing only healing and strips masks + its switch.
    let mut source_both = local_settings(true, true, true);
    source_both.set("panels_off", json!(["masks", "healing"]));
    h.state_mut().doc.edit_mut().replace(source_both, "both");
    start(&mut h, name);
    click(&mut h, "확인");
    finish(h.state_mut());
    h.run_steps(3);
    click(&mut h, "복구 포함");
    click(&mut h, "교체");
    finish(h.state_mut());
    let saved = cat.presets().unwrap();
    assert_eq!(saved[name]["masks"], json!([]));
    assert_eq!(saved[name]["retouch"], before["retouch"]);
    assert_eq!(saved[name]["panels_off"], json!(["healing"]));
    // Native JSON import colliding with an existing preset opens the replacement dialog; cancel preserves it.
    let imported = dir.path().join("import-collision.json");
    let imported_settings = local_settings(true, false, true);
    std::fs::write(&imported, json!({"name": name, "settings": imported_settings.0}).to_string()).unwrap();
    let before_import = cat.presets().unwrap()[name].clone();
    import_path(h.state_mut(), imported.clone());
    finish(h.state_mut());
    h.run_steps(3);
    assert!(h.state().dialog_open("preset_name"));
    click(&mut h, "취소");
    assert_eq!(cat.presets().unwrap()[name], before_import);
    import_path(h.state_mut(), imported);
    finish(h.state_mut());
    h.run_steps(3);
    click(&mut h, "교체");
    finish(h.state_mut());
    let replaced = cat.presets().unwrap();
    assert_eq!(&replaced[name]["masks"], imported_settings.value("masks"));
    assert_eq!(replaced[name]["retouch"], json!([]));
    // Exporting a preset strips unchecked items and their panel switches.
    let exported = dir.path().join("export-check.luma.json");
    export_to(h.state_mut(), exported.clone());
    h.run_steps(3);
    click(&mut h, "마스크 포함");
    click(&mut h, "확인");
    finish(h.state_mut());
    let out: Value = serde_json::from_slice(&std::fs::read(&exported).unwrap()).unwrap();
    assert_eq!(out["settings"]["masks"], before["masks"]);
    assert_eq!(out["settings"]["retouch"], json!([]));
    assert_eq!(out["settings"]["panels_off"], json!(["masks"]));
}

/// Exercise the released reader as well when its offline test driver is available.
/// Otherwise cover the same catalog payload and the legacy native replacement contract.
#[test]
fn catalog_round_trip_with_070_presets() {
    let outer = tempfile::tempdir().unwrap();
    let first = outer.path().join("old");
    let next = outer.path().join("new");
    let back = outer.path().join("back");
    let driver = std::env::var_os("GRAINY_TEST_PRESET_070");
    let run = |mode, folder: &Path| {
        assert!(std::process::Command::new(driver.as_ref().unwrap()).arg(mode).arg(folder).status().unwrap().success());
    };
    let original = local_settings(true, true, false);
    {
        let cat = Catalog::new(&first).unwrap();
        let photo = outer.path().join("photo.png");
        image::RgbImage::new(8, 8).save(&photo).unwrap();
        cat.add(photo.to_str().unwrap(), Some(&original), Some(&json!({"format":"png"})), false).unwrap();
        if driver.is_none() {
            let mut legacy = defaults();
            legacy.set("masks", json!([{"name":"legacy"}]));
            legacy.set("panels_off", json!(["masks"]));
            legacy.set("contrast", 27);
            cat.save_preset("legacy", &legacy).unwrap();
        }
    }
    if driver.is_some() {
        run("write", &first);
    }
    std::fs::rename(first, &next).unwrap();
    {
        let mut doc = CatalogDocument::with_catalog(Catalog::new(&next).unwrap()).unwrap();
        doc.refresh_now().unwrap();
        doc.select(0);
        let mut cx = AppContext::new(&eframe::egui::Context::default(), Box::<TestCard>::default(), Box::new(doc));
        ensure_loaded(&mut cx);
        finish(&mut cx);
        apply(&mut cx, "legacy");
        finish(&mut cx);
        let current = cx.settings().clone();
        assert_eq!(current.value("masks"), &json!([{"name":"legacy"}]));
        assert_eq!(current.value("retouch"), original.value("retouch"));
        for panel in ["masks", "healing"] {
            assert!(current.value("panels_off").as_array().unwrap().contains(&json!(panel)));
        }
        for (name, include) in [
            ("new-neither", [false, false]),
            ("new-masks", [true, false]),
            ("new-healing", [false, true]),
            ("new-both", [true, true]),
        ] {
            save_choice(&mut cx, name, current.clone(), include, None);
            finish(&mut cx);
        }
    }
    std::fs::rename(next, &back).unwrap();
    if driver.is_some() {
        run("read", &back);
    }
    let cat = Catalog::new(back).unwrap();
    if driver.is_some() {
        let old_edit = cat.photo(1).unwrap().unwrap();
        for key in ["masks", "retouch"] {
            assert_eq!(old_edit["settings"][key], json!([]), "reopen the edit written by 0.7.0");
        }
    }
    let saved = cat.presets().unwrap();
    for (name, m, h) in [
        ("new-neither", false, false),
        ("new-masks", true, false),
        ("new-healing", false, true),
        ("new-both", true, true),
    ] {
        assert_eq!(saved[name]["masks"].as_array().unwrap().len(), usize::from(m));
        assert_eq!(saved[name]["retouch"].as_array().unwrap().len(), usize::from(h));
    }
}

#[test]
fn film_and_adobe_keep_local_edits_at_every_amount() {
    let (dir, mut cx) = library();
    let mut store = Store::open(Some(dir.path()), &[]).unwrap();
    for file in ["adobe look.xmp", "warm film.lrtemplate"] {
        let path = grainy_testkit::root().join("golden/app/presets/files").join(file);
        let Outcome::Review(review) = import_file(&mut store, &path).unwrap() else { panic!() };
        add_reviewed(&mut store, &review).unwrap();
    }
    let base = local_settings(true, true, false);
    cx.state::<PresetState>().user = store.list().unwrap();
    let film_id = &grainy_film::catalog()[0].id;
    let mut looks = vec![(format!("film:{film_id}"), film_id.clone())];
    looks.extend(store.list().unwrap().into_iter().map(|(n, _)| (format!("preset:{n}"), n)));
    for (key, name) in looks {
        cx.doc.edit_mut().replace(base.clone(), "base");
        finish(&mut cx);
        hover(&mut cx, Some(&key));
        let preview = cx.state::<PresetState>().hover_settings.clone().unwrap();
        if key.starts_with("film:") {
            film(&mut cx, &name);
        } else {
            apply(&mut cx, &name);
        }
        finish(&mut cx);
        assert_eq!(&preview, cx.settings());
        for percent in [100., 50., 150., 0.] {
            change_amount(&mut cx, percent, true);
            finish(&mut cx);
            check_locals(cx.settings(), &base, &json!({}));
            if percent == 0. {
                assert_eq!(cx.settings(), &base);
            }
        }
    }
}
