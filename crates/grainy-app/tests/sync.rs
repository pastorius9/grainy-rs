//! Work package 12: sync and copy settings, against the oracle (`golden/app/sync`, built by
//! `tools/golden/gen_app_sync.py` with the Python Grainy's own `paste_edits`, `choose_copy`, `sync_selected`,
//! `after_commit`, `previous_edits` and `reset_selected` run on a stand-in for the window).
//!
//! The model tests drive the context without a window (what the window runs every frame after it stored the edits
//! is `commands::sync::after_flush`); the window tests render the real application headless and write
//! `tests/snapshots/sync-*`. Every test works on copies and generated photos in temporary folders.

#[path = "common/batch_feedback.rs"]
mod batch_feedback;
mod common;

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use eframe::egui;
use egui_kittest::{Harness, HarnessBuilder};
use grainy_app::commands::sync::{self, SyncState};
use grainy_app::commands::Invocation;
use grainy_app::dialogs::copy_items::{keys_of, CopyItems, EDIT_GROUPS};
use grainy_app::document::catalog::CatalogDocument;
use grainy_app::document::Document;
use grainy_app::render::TestCard;
use grainy_app::session::Session;
use grainy_app::{AppContext, GrainyApp, Mode};
use grainy_catalog::rusqlite::Connection;
use grainy_catalog::{Catalog, Sources};
use grainy_i18n::Language;
use grainy_testkit::Case;
use serde_json::{json, Map, Value};

fn case() -> Value {
    Case::open("app", "sync").json().clone()
}

// ---- the oracle's library -----------------------------------------------------------------------------------

fn golden_library(name: &str) -> (PathBuf, AppContext) {
    let meta = case();
    let dir = common::temp_dir(name);
    std::fs::copy(grainy_testkit::root().join("golden/app/sync/start.sqlite"), dir.join("catalog.sqlite"))
        .expect("copy the library");
    let stamp = meta["stamp"].as_str().unwrap().to_owned();
    let token = meta["token"].as_str().unwrap().to_owned();
    let catalog = Catalog::with_sources(&dir, Sources::new(move || stamp.clone(), move || token.clone())).unwrap();
    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.refresh_now().unwrap();
    (dir.clone(), context(doc))
}

fn context(doc: impl Document + 'static) -> AppContext {
    AppContext::new(&egui::Context::default(), Box::new(TestCard::default()), Box::new(doc))
}

/// The settings as the generator stores them: the keys that differ from the defaults, and how many keys.
fn sparse(settings: &Value) -> Value {
    let defaults = grainy_core::defaults();
    let map = settings.as_object().expect("settings are an object");
    let changed: Map<String, Value> = map
        .iter()
        .filter(|(k, v)| defaults.0.get(*k).is_none_or(|d| !grainy_core::settings::equivalent(v, d)))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    json!({"keys": map.len(), "changed": changed})
}

fn parse(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

/// The catalogue rows the actions write (the generator's `project`).
fn project(path: &Path) -> Value {
    let db = Connection::open(path).unwrap();
    let mut photos = Map::new();
    let mut statement = db.prepare("SELECT id,edits,extras FROM photos ORDER BY id").unwrap();
    let rows = statement
        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?)))
        .unwrap();
    for row in rows {
        let (id, edits, extras) = row.unwrap();
        let extras = extras.filter(|e| !e.is_empty()).map_or(json!({}), |e| parse(&e));
        photos.insert(id.to_string(), json!({"settings": sparse(&parse(&edits)), "extras": extras}));
    }
    let mut statement = db.prepare("SELECT id,photo_id,label,edits,created FROM history ORDER BY id").unwrap();
    let history: Vec<Value> = statement
        .query_map([], |r| {
            Ok(json!({"id": r.get::<_, i64>(0)?, "photo": r.get::<_, i64>(1)?, "label": r.get::<_, String>(2)?,
                      "settings": sparse(&parse(&r.get::<_, String>(3)?)), "created": r.get::<_, String>(4)?}))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let mut preferences = Map::new();
    let mut statement = db.prepare("SELECT key,value FROM preferences ORDER BY key").unwrap();
    let rows = statement.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).unwrap();
    for row in rows {
        let (key, text) = row.unwrap();
        let mut value = parse(&text);
        if key.starts_with("undo:") && value.get("undo").is_some() {
            let list = |name: &str| -> Value {
                Value::Array(value[name].as_array().map(|a| a.iter().map(sparse).collect()).unwrap_or_default())
            };
            let mut shown = Map::new();
            shown.insert("undo".into(), list("undo"));
            shown.insert("redo".into(), list("redo"));
            for (k, v) in value.as_object().unwrap() {
                if k != "undo" && k != "redo" {
                    shown.insert(k.clone(), v.clone());
                }
            }
            value = Value::Object(shown);
        }
        preferences.insert(key, value);
    }
    json!({"photos": photos, "history": history, "preferences": preferences})
}

fn equal(actual: &Value, expected: &Value, at: &str) {
    if actual == expected {
        return;
    }
    match (actual, expected) {
        (Value::Object(a), Value::Object(b)) => {
            for (k, v) in b {
                let actual = a.get(k).unwrap_or_else(|| panic!("{at}: missing key {k}"));
                equal(actual, v, &format!("{at}.{k}"));
            }
            assert_eq!(
                a.len(),
                b.len(),
                "{at}: keys {:?} vs {:?}",
                a.keys().collect::<Vec<_>>(),
                b.keys().collect::<Vec<_>>()
            );
        }
        (Value::Array(a), Value::Array(b)) => {
            for (i, (x, y)) in a.iter().zip(b).enumerate() {
                equal(x, y, &format!("{at}[{i}]"));
            }
            assert_eq!(a.len(), b.len(), "{at}: length");
        }
        _ => panic!("{at}\n  rust:   {actual}\n  oracle: {expected}"),
    }
}

#[test]
#[should_panic(expected = "missing key profile")]
fn oracle_comparison_distinguishes_an_absent_property_from_null() {
    equal(&json!({"unrelated": 1}), &json!({"profile": null}), "catalogue row");
}

// ---- the scripted steps ---------------------------------------------------------------------------------------

/// What the window does every frame after it changed something: the edits are stored, then Auto Sync and the
/// previous photo are looked at.
fn frame(cx: &mut AppContext) {
    cx.doc.flush().unwrap();
    sync::after_flush(cx);
}

fn open(cx: &mut AppContext, id: u64) {
    let index = cx.doc.index_of(id).unwrap_or_else(|| panic!("photo {id} is listed"));
    cx.select_photo(index);
}

fn select_ids(cx: &mut AppContext, ids: &[u64]) {
    let current = cx.doc.current_index().unwrap();
    cx.doc.select(current);
    for id in ids {
        if *id != cx.doc.current_id() {
            let index = cx.doc.index_of(*id).unwrap();
            cx.doc.toggle_selected(index);
        }
    }
}

/// The dialog's answer: the titles ticked, every other group cleared.
fn choose(cx: &mut AppContext, ticked: &[&str]) {
    let keys = cx.state::<SyncState>().copy_keys.clone();
    let mut dialog = CopyItems::new(&keys);
    for (title, _) in EDIT_GROUPS {
        dialog.set(title, ticked.contains(&title));
    }
    let checks = dialog.checks().to_vec();
    sync::choose_done(cx, &checks);
}

fn run_step(cx: &mut AppContext, step: &Value) {
    let a = step.as_array().unwrap();
    match a[0].as_str().unwrap() {
        "open" => open(cx, a[1].as_u64().unwrap()),
        "set" => cx.doc.edit_mut().set(a[1].as_str().unwrap(), a[2].clone()),
        "commit" => {
            cx.doc.edit_mut().commit(a.get(1).and_then(Value::as_str).unwrap_or("보정 변경"));
        }
        "select" => {
            let ids: Vec<u64> = a[1].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
            select_ids(cx, &ids);
        }
        "copy" => assert!(cx.run("develop.copy_edits")),
        "paste" => assert!(cx.run("develop.paste_edits")),
        "choose" => {
            let titles: Vec<String> = a[1].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_owned()).collect();
            let titles: Vec<&str> = titles.iter().map(String::as_str).collect();
            choose(cx, &titles);
        }
        "copy_crop" => assert!(cx.run_with("sync.copy_crop", &Invocation::value(a[1].as_bool().unwrap()))),
        "sync" => assert!(cx.run("sync.selected")),
        "auto" => assert!(cx.run_with("sync.auto", &Invocation::value(a[1].as_bool().unwrap()))),
        "previous" => assert!(cx.run("develop.paste_previous")),
        "reset_selected" => assert!(cx.run("sync.reset_selected")),
        "undo" => assert!(cx.run("develop.undo")),
        "redo" => assert!(cx.run("develop.redo")),
        other => panic!("unknown step {other}"),
    }
    frame(cx);
}

/// A scenario of the generator through the Rust commands: after every step the messages, the copy set and the
/// previous photo equal the oracle's; at every checkpoint (and at the end) the catalogue equals the oracle's.
// The Python fixtures predate the RS denoiser and the process-version group choices.
fn rs_copy_keys(legacy: &Value) -> Vec<String> {
    let mut keys: std::collections::BTreeSet<String> = serde_json::from_value(legacy.clone()).unwrap();
    if keys.contains("sharpen") {
        keys.extend(["ai_denoise".to_owned(), "detail_version".to_owned()]);
    }
    if keys.contains("exposure") {
        keys.insert("tone_version".to_owned());
    }
    keys.into_iter().collect()
}

/// Intentional divergence from the Python oracle: Grainy RS leaves `"masks"` and `"retouch"` out of the app's
/// initial default copy/sync set so default Sync and Paste do not erase a target photo's masks and healing.
/// Kept narrow to the initial default only; once `choose` explicitly selects groups, RS matches `rs_copy_keys`.
fn rs_default_copy_keys(legacy: &Value) -> Vec<String> {
    let mut keys = rs_copy_keys(legacy);
    let original_len = keys.len();
    keys.retain(|k| k != "masks" && k != "retouch");
    assert_eq!(original_len - keys.len(), 2, "the Python default must include both masks and retouch");
    keys
}

#[test]
fn oracle_comparison_requires_both_local_keys_before_the_first_choice() {
    let oracle = &case()["sessions"]["main"]["steps"][0]["copy_keys"];
    for missing in ["masks", "retouch"] {
        let mut changed = oracle.clone();
        changed.as_array_mut().unwrap().retain(|key| key != missing);
        assert!(std::panic::catch_unwind(|| rs_default_copy_keys(&changed)).is_err(), "accepted missing {missing}");
    }
}

fn run_session(name: &str) {
    // The interface language is process-wide and the status lines are compared in Korean: not while a window test
    // renders in English.
    let _turn = common::language_lock();
    grainy_i18n::set_language(Language::Korean);
    let meta = case();
    let session = &meta["sessions"][name];
    let (dir, mut cx) = golden_library(&format!("sync-{name}"));
    let path = dir.join("catalog.sqlite");
    let adapt_raw_reset = |cx: &AppContext, mut expected: Value| {
        // Python Grainy / 0.7.0 reset RAW photo 5 (`r2.nef`) to general defaults; RAW reset
        // now restores its calculated RAW development while non-RAW photos stay identical.
        let info = cx.doc.photo_info(5);
        let path = Path::new("Z:\\GrainySync\\r2.nef");
        let (raw_base, _) = grainy_raw::raw_defaults::resolve(&info, &[], Some(path), None).unwrap();
        expected["photos"]["5"]["settings"] = sparse(&Value::Object(raw_base.0));
        expected
    };
    let mut steps = session["steps"].as_array().unwrap().iter();
    let mut chosen = false;
    for step in session["script"].as_array().unwrap() {
        let a = step.as_array().unwrap();
        if a[0] == "check" {
            cx.doc.edit_mut().commit("보정 변경");
            frame(&mut cx);
            let label = a[1].as_str().unwrap();
            let mut expected = session["checkpoints"][label].clone();
            if matches!(label, "reset" | "reset_undo_open") {
                expected = adapt_raw_reset(&cx, expected);
            }
            equal(&project(&path), &expected, label);
            println!("checkpoint {label}: the catalogue equals the oracle's");
            continue;
        }
        if a[0] == "choose" {
            chosen = true;
        }
        let expected = steps.next().expect("one record per step");
        assert_eq!(&expected["step"], step);
        let photos_before = batch_feedback::Before::capture(&cx);
        cx.set_status("");
        run_step(&mut cx, step);
        let at = format!("{name} {step}");
        if let Some(message) = expected["messages"].as_array().and_then(|m| m.last()).and_then(Value::as_str) {
            assert_eq!(
                cx.status(),
                photos_before.rs_batch_feedback(&cx, a[0].as_str().unwrap(), message),
                "{at}: the status line"
            );
        }
        if let Some(error) = expected["error"].as_str() {
            assert_eq!(cx.status(), format!("처리하지 못했습니다: {error}"), "{at}: the error");
        }
        let state = cx.state::<SyncState>().clone();
        let keys: Vec<String> = state.copy_keys.iter().cloned().collect();
        let expected_keys =
            if chosen { rs_copy_keys(&expected["copy_keys"]) } else { rs_default_copy_keys(&expected["copy_keys"]) };
        assert_eq!(keys, expected_keys, "{at}: the copy set");
        assert_eq!(state.copy_crop, expected["copy_crop"].as_bool().unwrap(), "{at}: crop and rotation");
        assert_eq!(state.previous, expected["previous"].as_u64(), "{at}: the previous photo");
    }
    cx.doc.edit_mut().commit("보정 변경");
    frame(&mut cx);
    let mut final_expected = session["final"].clone();
    if name == "main" {
        final_expected = adapt_raw_reset(&cx, final_expected);
    }
    equal(&project(&path), &final_expected, "final");
}

#[test]
fn the_scripted_session_writes_what_the_oracle_writes() {
    run_session("main");
}

#[test]
fn the_previous_photo_is_unknown_until_another_photo_was_open() {
    run_session("no_previous");
}

#[test]
fn the_copy_groups_and_the_default_copy_set_are_the_oracle_s() {
    let _turn = common::language_lock();
    let meta = case();
    let groups = meta["groups"].as_object().unwrap();
    assert_eq!(groups.len(), EDIT_GROUPS.len());
    for (title, keys) in EDIT_GROUPS {
        let mut expected: Vec<&str> = groups[title].as_array().unwrap().iter().map(|k| k.as_str().unwrap()).collect();
        match title {
            "빛" => expected.insert(0, "tone_version"),
            "디테일" => {
                let index = expected.iter().position(|k| *k == "noise_luma").unwrap();
                expected.splice(index..index, ["detail_version", "ai_denoise"]);
            }
            _ => {}
        }
        assert_eq!(keys, expected.as_slice(), "{title}");
    }
    // The dialog lists the groups in the oracle's order (`EDIT_GROUPS` is a dict in the oracle's source order).
    let titles: Vec<&str> = EDIT_GROUPS.iter().map(|(t, _)| *t).collect();
    assert_eq!(
        titles,
        [
            "작업 색공간",
            "빛",
            "HDR",
            "화이트 밸런스",
            "RAW 프로파일",
            "색상",
            "필름",
            "컬러 필터",
            "커브",
            "디테일",
            "효과",
            "네거티브 반전",
            "렌즈·원근",
            "크롭·회전",
            "마스크",
            "복구"
        ]
    );
    // Intentional divergence from the Python oracle: Grainy RS omits masks and healing from the app's default copy
    // set so default Sync and Paste do not erase target photos' masks and healing.
    let default = rs_default_copy_keys(&meta["default_copy_keys"]);
    let state = SyncState::default();
    assert_eq!(
        state.copy_keys.iter().cloned().collect::<Vec<_>>(),
        default,
        "everything except crop/rotation, masks and healing"
    );
    assert!(!state.copy_crop && !state.auto && state.previous.is_none());
    // Every group of the default set shows ticked; crop/rotation, masks and healing do not.
    let dialog = CopyItems::new(&state.copy_keys);
    for (title, on) in dialog.checks() {
        assert_eq!(*on, !sync::DEFAULT_EXCLUDED_GROUPS.contains(title), "{title}");
    }
    let grouped: usize =
        EDIT_GROUPS.iter().filter(|(t, _)| !sync::DEFAULT_EXCLUDED_GROUPS.contains(t)).map(|(_, k)| k.len()).sum();
    assert_eq!(keys_of(dialog.checks()).len(), grouped, "the ticked groups: no crop, masks or healing keys");
}

// ---- documents without a catalogue and read-only libraries ------------------------------------------------

fn three_photos(name: &str) -> Vec<PathBuf> {
    let dir = common::temp_dir(name);
    common::eight_photos(&dir)[..3].to_vec()
}

#[test]
fn a_session_pastes_syncs_follows_and_resets() {
    let _turn = common::language_lock();
    grainy_i18n::set_language(Language::Korean);
    let mut session = Session::default();
    session.add(three_photos("sync-session"));
    let mut cx = context(session);
    let setting = |cx: &AppContext, index: usize, key: &str| cx.doc.settings_of(index).f64(key);
    // The open photo is edited, three photos are selected, the current edits are synced.
    cx.doc.edit_mut().set("exposure", 0.7);
    cx.doc.edit_mut().set("contrast", 18.0);
    cx.doc.edit_mut().commit("보정 변경");
    frame(&mut cx);
    cx.doc.toggle_selected(1);
    cx.doc.toggle_selected(2);
    assert!(cx.run("sync.selected"));
    frame(&mut cx);
    assert_eq!(setting(&cx, 1, "exposure"), 0.7);
    assert_eq!(setting(&cx, 2, "contrast"), 18.0);
    assert_eq!(
        cx.status(),
        "보정 동기화 · 2장 변경 · 실행 취소는 열린 사진에만 적용됩니다. 다른 사진은 한 장씩 열어 실행 취소하세요."
    );
    // Two groups only.
    choose(&mut cx, &["빛"]);
    cx.doc.edit_mut().set("exposure", -0.4);
    cx.doc.edit_mut().set("saturation", 33.0);
    cx.doc.edit_mut().commit("보정 변경");
    assert!(cx.run("sync.selected"));
    frame(&mut cx);
    assert_eq!(setting(&cx, 1, "exposure"), -0.4);
    assert_eq!(setting(&cx, 1, "saturation"), 0.0, "colour is not in the ticked group");
    // Auto Sync: a commit follows the selection.
    assert!(cx.run_with("sync.auto", &Invocation::value(true)));
    cx.doc.edit_mut().set("exposure", 1.5);
    cx.doc.edit_mut().commit("보정 변경");
    frame(&mut cx);
    assert_eq!(setting(&cx, 2, "exposure"), 1.5, "Auto Sync");
    assert!(cx.run_with("sync.auto", &Invocation::value(false)));
    cx.doc.edit_mut().set("exposure", 2.0);
    cx.doc.edit_mut().commit("보정 변경");
    frame(&mut cx);
    assert_eq!(setting(&cx, 2, "exposure"), 1.5, "Auto Sync off");
    // The previous photo.
    cx.select_photo(1);
    frame(&mut cx);
    assert_eq!(cx.state::<SyncState>().previous, Some(1));
    cx.doc.toggle_selected(2);
    assert!(cx.run("develop.paste_previous"));
    frame(&mut cx);
    assert_eq!(setting(&cx, 1, "exposure"), 2.0, "the photo left last, as the oracle remembers it");
    // Reset.
    assert!(cx.run("sync.reset_selected"));
    frame(&mut cx);
    assert_eq!(setting(&cx, 1, "exposure"), 0.0);
    assert_eq!(setting(&cx, 2, "exposure"), 0.0);
    assert_eq!(
        cx.status(),
        "보정 초기화 · 2장 변경 · 실행 취소는 열린 사진에만 적용됩니다. 다른 사진은 한 장씩 열어 실행 취소하세요."
    );
}

#[test]
fn a_read_only_library_syncs_in_memory_only() {
    let _turn = common::language_lock();
    let dir = common::temp_dir("sync-read-only");
    let library = dir.join("Library");
    std::fs::create_dir_all(&library).unwrap();
    std::fs::copy(grainy_testkit::root().join("golden/app/sync/start.sqlite"), library.join("catalog.sqlite")).unwrap();
    let original = std::fs::read(library.join("catalog.sqlite")).unwrap();
    let mut doc = CatalogDocument::open_read_only(&library, &dir.join("scratch")).unwrap();
    doc.refresh_now().unwrap();
    let mut cx = context(doc);
    open(&mut cx, 1);
    select_ids(&mut cx, &[1, 2, 3]);
    assert!(cx.run("sync.selected"));
    frame(&mut cx);
    assert_eq!(cx.doc.settings_of(1).f64("exposure"), cx.doc.settings_of(0).f64("exposure"));
    assert!(cx.run("sync.reset_selected"));
    frame(&mut cx);
    assert_eq!(cx.doc.settings_of(2).f64("exposure"), 0.0, "reset in memory");
    assert!(cx.status().contains("다른 사진은 한 장씩 열어 실행 취소하세요."));
    assert!(!cx.status().contains("보정 기록"));
    drop(cx);
    assert!(std::fs::read(library.join("catalog.sqlite")).unwrap() == original, "the catalogue file is unchanged");
}

// ---- windows -----------------------------------------------------------------------------------------------

fn builder() -> HarnessBuilder<GrainyApp> {
    grainy_app::context::FROZEN_TIMING.store(true, Ordering::Relaxed);
    Harness::builder().with_size(egui::vec2(1600.0, 1000.0)).with_pixels_per_point(1.0).with_context_setup(|ctx| {
        grainy_app::fonts::install(ctx);
        grainy_app::theme::apply(ctx);
    })
}

fn settle(harness: &mut Harness<'_, GrainyApp>) {
    common::snapshot::settle(harness);
}

fn save(harness: &mut Harness<'_, GrainyApp>, name: &str) {
    common::snapshot::save(harness, name);
}

/// The box 복사·동기화 항목 with the crop group ticked and two groups cleared.
fn dialog_snapshot(language: Language, name: &str) {
    let _turn = common::language_lock();
    grainy_i18n::set_language(language);
    let mut harness = builder().wgpu().build_eframe(|cc| {
        let mut app = GrainyApp::with_test_card(&cc.egui_ctx);
        let state = app.state::<SyncState>();
        state.set_copy_crop(true);
        for title in ["필름", "효과"] {
            for key in grainy_app::dialogs::copy_items::group(title) {
                state.copy_keys.remove(*key);
            }
        }
        assert!(app.run("sync.choose_items"));
        app
    });
    harness.run_steps(4);
    // A user can select either group independently, including when the source has nothing to copy.
    let phrases = match language {
        Language::Korean => ["체크한 항목만", "대상 사진에서도 지워집니다"],
        Language::English => ["Copying a checked item", "that item is cleared"],
    };
    assert!(
        harness.output().shapes.iter().any(|shape| match &shape.shape {
            egui::Shape::Text(text) => phrases.iter().all(|phrase| text.galley.text().contains(phrase)),
            _ => false,
        }),
        "the dialog must explain which item is replaced and when it is cleared"
    );
    save(&mut harness, name);
    grainy_i18n::set_language(Language::Korean);
}

#[test]
fn the_copy_items_box_korean() {
    dialog_snapshot(Language::Korean, "sync-dialog-ko");
}

#[test]
fn the_copy_items_box_english() {
    dialog_snapshot(Language::English, "sync-dialog-en");
}

/// A library of eight photos: the open photo graded, then synced to the selected ones; the grid shows the
/// synced thumbnails and the status line the message.
fn synced_snapshot(language: Language, name: &str, scene: &str) {
    let _turn = common::language_lock();
    grainy_i18n::set_language(language);
    let dir = common::temp_dir(scene);
    std::fs::create_dir_all(dir.join("source")).unwrap();
    let photos = common::eight_photos(&dir.join("source"));
    let library = dir.join("Library");
    let mut harness = builder().wgpu().build_eframe(move |cc| {
        let doc = CatalogDocument::open(&library).expect("library");
        let mut app =
            GrainyApp::with_document(&cc.egui_ctx, Box::new(grainy_app::worker::Worker::new()), Box::new(doc));
        app.open_paths(photos);
        app.set_mode(Mode::Library);
        app
    });
    settle(&mut harness);
    assert_eq!(harness.state().document().len(), 8, "{}", harness.state().status());
    {
        let app = harness.state_mut();
        let edit = app.edit_state_mut();
        edit.set("exposure", 0.9);
        edit.set("monochrome", true);
        edit.set("contrast", 35.0);
        edit.commit("보정 변경");
        for index in [2, 3, 5] {
            app.document_mut().toggle_selected(index);
        }
        assert!(app.run("sync.selected"));
    }
    settle(&mut harness);
    let status = harness.state().status();
    assert!(status.contains(&grainy_app::text::tr("다른 사진은 각 사진의 보정 기록에서 복원하세요.")), "{status}");
    assert!(status.contains('3'));
    common::snapshot::open_folders(harness.state_mut(), &[]);
    harness.run_steps(3);
    save(&mut harness, name);
    grainy_i18n::set_language(Language::Korean);
}

#[test]
fn synced_photos_korean() {
    synced_snapshot(Language::Korean, "sync-synced-ko", "sync-synced-ko");
}

#[test]
fn synced_photos_english() {
    synced_snapshot(Language::English, "sync-synced-en", "sync-synced-en");
}

// ---- masks and healing default protection (reproduction and behaviour) ----------------------------------------

fn sample_masks_one() -> Value {
    json!([{
        "name": "하늘",
        "enabled": true,
        "opacity": 1.0,
        "invert": false,
        "components": [{
            "type": "linear",
            "operation": "add",
            "enabled": true,
            "start": [0.5, 0.0],
            "end": [0.5, 0.45]
        }],
        "adjustments": {"exposure": -0.6, "highlights": -30.0}
    }])
}

fn sample_retouch_one() -> Value {
    json!([
        {
            "type": "heal",
            "version": 2,
            "points": [[0.2, 0.3], [0.22, 0.31]],
            "source": [0.35, 0.3],
            "radius": 0.015,
            "feather": 60.0
        },
        {
            "type": "dust",
            "spots": [[0.7, 0.2, 0.004]]
        }
    ])
}

fn sample_masks_two() -> Value {
    json!([{
        "name": "피사체",
        "enabled": true,
        "opacity": 0.85,
        "invert": false,
        "components": [{
            "type": "radial",
            "operation": "add",
            "enabled": true,
            "center": [0.5, 0.5],
            "rx": 0.25,
            "ry": 0.3,
            "feather": 50.0,
            "angle": 0.0
        }],
        "adjustments": {"exposure": 0.4, "clarity": 15.0}
    }])
}

fn sample_retouch_two() -> Value {
    json!([{
        "type": "clone",
        "version": 2,
        "points": [[0.6, 0.7]],
        "source": [0.5, 0.7],
        "radius": 0.02,
        "feather": 50.0
    }])
}

fn three_photo_catalog(name: &str) -> (PathBuf, AppContext) {
    let dir = common::temp_dir(name);
    let photos_dir = dir.join("photos");
    std::fs::create_dir_all(&photos_dir).unwrap();
    let photos = common::eight_photos(&photos_dir)[..3].to_vec();
    let library = dir.join("Library");
    let mut doc = CatalogDocument::open(&library).unwrap();
    assert_eq!(doc.add_files(photos, &[]).unwrap(), 3);
    doc.refresh_now().unwrap();
    (library, context(doc))
}

fn seed_three_photos(cx: &mut AppContext) -> (Value, Value, Value, Value) {
    let m1 = sample_masks_one();
    let r1 = sample_retouch_one();
    let m2 = sample_masks_two();
    let r2 = sample_retouch_two();

    // Photo 1: its own masks and healing.
    open(cx, 1);
    cx.doc.edit_mut().set("masks", m1.clone());
    cx.doc.edit_mut().set("retouch", r1.clone());
    cx.doc.edit_mut().commit("부분 보정");
    frame(cx);

    // Photo 2: different masks and healing.
    open(cx, 2);
    cx.doc.edit_mut().set("masks", m2.clone());
    cx.doc.edit_mut().set("retouch", r2.clone());
    cx.doc.edit_mut().commit("부분 보정");
    frame(cx);

    // Photo 3: global edits only, neither masks nor healing.
    open(cx, 3);
    cx.doc.edit_mut().set("exposure", 0.75);
    cx.doc.edit_mut().set("contrast", 20.0);
    cx.doc.edit_mut().commit("보정 변경");
    frame(cx);

    (m1, r1, m2, r2)
}

#[test]
fn default_sync_from_plain_photo_preserves_target_masks_and_healing() {
    let _turn = common::language_lock();
    grainy_i18n::set_language(Language::Korean);
    let (_lib, mut cx) = three_photo_catalog("sync-default-keeps-masks-healing");
    let (m1, r1, m2, r2) = seed_three_photos(&mut cx);

    open(&mut cx, 3);
    select_ids(&mut cx, &[3, 1, 2]);
    assert!(cx.run("sync.selected"));
    frame(&mut cx);

    let p1 = cx.doc.stored_settings_of(1).unwrap();
    let p2 = cx.doc.stored_settings_of(2).unwrap();
    assert_eq!(p1.f64("exposure"), 0.75, "global exposure synced to photo 1");
    assert_eq!(p1.f64("contrast"), 20.0, "global contrast synced to photo 1");
    assert_eq!(p2.f64("exposure"), 0.75, "global exposure synced to photo 2");
    assert_eq!(p2.f64("contrast"), 20.0, "global contrast synced to photo 2");

    assert_eq!(p1.value("masks"), &m1, "photo 1 keeps its exact masks after default Sync");
    assert_eq!(p1.value("retouch"), &r1, "photo 1 keeps its exact healing after default Sync");
    assert_eq!(p2.value("masks"), &m2, "photo 2 keeps its exact masks after default Sync");
    assert_eq!(p2.value("retouch"), &r2, "photo 2 keeps its exact healing after default Sync");
}

#[test]
fn default_paste_from_plain_photo_preserves_target_masks_and_healing() {
    let _turn = common::language_lock();
    grainy_i18n::set_language(Language::Korean);
    let (_lib, mut cx) = three_photo_catalog("paste-default-keeps-masks-healing");
    let (m1, r1, m2, r2) = seed_three_photos(&mut cx);

    open(&mut cx, 3);
    assert!(cx.run("develop.copy_edits"));
    frame(&mut cx);

    open(&mut cx, 1);
    select_ids(&mut cx, &[1, 2]);
    assert!(cx.run("develop.paste_edits"));
    frame(&mut cx);

    let p1 = cx.doc.stored_settings_of(1).unwrap();
    let p2 = cx.doc.stored_settings_of(2).unwrap();
    assert_eq!(p1.f64("exposure"), 0.75);
    assert_eq!(p2.f64("exposure"), 0.75);
    assert_eq!(p1.value("masks"), &m1, "photo 1 keeps its exact masks after default Paste");
    assert_eq!(p1.value("retouch"), &r1, "photo 1 keeps its exact healing after default Paste");
    assert_eq!(p2.value("masks"), &m2, "photo 2 keeps its exact masks after default Paste");
    assert_eq!(p2.value("retouch"), &r2, "photo 2 keeps its exact healing after default Paste");

    // Direct Document::paste / session::pasted_settings must follow the same default.
    let mut session = Session::default();
    session.add(three_photos("session-paste-default-keeps"));
    session.select(0);
    session.edit.set("masks", m1.clone());
    session.edit.set("retouch", r1.clone());
    session.edit.commit("부분 보정");
    session.select(1);
    session.edit.set("masks", m2.clone());
    session.edit.set("retouch", r2.clone());
    session.edit.commit("부분 보정");
    session.select(2);
    session.edit.set("exposure", 0.75);
    session.edit.commit("보정 변경");
    assert!(session.copy());
    assert_eq!(session.paste(&[0, 1]), Ok(2));
    assert_eq!(session.settings_of(0).f64("exposure"), 0.75);
    assert_eq!(session.settings_of(1).f64("exposure"), 0.75);
    assert_eq!(session.settings_of(0).value("masks"), &m1);
    assert_eq!(session.settings_of(0).value("retouch"), &r1);
    assert_eq!(session.settings_of(1).value("masks"), &m2);
    assert_eq!(session.settings_of(1).value("retouch"), &r2);
}

#[test]
fn explicit_masks_and_healing_sync_replaces_targets_and_undo_is_per_photo() {
    let _turn = common::language_lock();
    grainy_i18n::set_language(Language::Korean);
    let (_lib, mut cx) = three_photo_catalog("sync-explicit-erasure-undo-history");
    let (m1, r1, m2, r2) = seed_three_photos(&mut cx);

    // Tick every group including Masks and Healing, then Sync from photo 3 (which has neither).
    open(&mut cx, 3);
    let all_titles: Vec<&str> = EDIT_GROUPS.iter().map(|(t, _)| *t).collect();
    choose(&mut cx, &all_titles);
    frame(&mut cx);
    select_ids(&mut cx, &[3, 1, 2]);
    assert!(cx.run("sync.selected"));
    frame(&mut cx);

    // Both targets lost their masks and healing (replaced with photo 3's empty lists).
    assert_eq!(cx.doc.stored_settings_of(1).unwrap().value("masks"), &json!([]));
    assert_eq!(cx.doc.stored_settings_of(1).unwrap().value("retouch"), &json!([]));
    assert_eq!(cx.doc.stored_settings_of(2).unwrap().value("masks"), &json!([]));
    assert_eq!(cx.doc.stored_settings_of(2).unwrap().value("retouch"), &json!([]));

    // One undo while still on photo 3 undoes photo 3's own edit, NOT photo 1 or photo 2.
    assert!(cx.run("develop.undo"));
    frame(&mut cx);
    assert_eq!(cx.doc.stored_settings_of(3).unwrap().f64("exposure"), 0.0, "one undo reverted photo 3 instead");
    assert_eq!(cx.doc.stored_settings_of(1).unwrap().value("masks"), &json!([]), "photo 1 still missing masks");
    assert_eq!(cx.doc.stored_settings_of(1).unwrap().value("retouch"), &json!([]), "photo 1 still missing healing");
    assert_eq!(cx.doc.stored_settings_of(2).unwrap().value("masks"), &json!([]), "photo 2 still missing masks");
    assert_eq!(cx.doc.stored_settings_of(2).unwrap().value("retouch"), &json!([]), "photo 2 still missing healing");

    // Opening photo 1: its edit history row for "보정 동기화" still holds the pre-sync state, and per-photo undo restores it.
    open(&mut cx, 1);
    let rows1 = cx.doc.history_rows().into_owned();
    assert_eq!(rows1[0].label, "보정 동기화 이전");
    let pre_sync_1 = rows1[0].settings.as_ref().expect("catalog history holds pre-sync settings");
    assert_eq!(pre_sync_1.value("masks"), &m1);
    assert_eq!(pre_sync_1.value("retouch"), &r1);
    assert!(cx.run("develop.undo"));
    frame(&mut cx);
    assert_eq!(cx.doc.stored_settings_of(1).unwrap().value("masks"), &m1);
    assert_eq!(cx.doc.stored_settings_of(1).unwrap().value("retouch"), &r1);
    // Photo 2 is still missing its masks and healing until opened and restored separately.
    assert_eq!(cx.doc.stored_settings_of(2).unwrap().value("masks"), &json!([]));
    assert_eq!(cx.doc.stored_settings_of(2).unwrap().value("retouch"), &json!([]));

    // Opening photo 2: restoring from edit history ("보정 동기화" row) brings everything back.
    open(&mut cx, 2);
    let rows2 = cx.doc.history_rows().into_owned();
    assert_eq!(rows2[0].label, "보정 동기화 이전");
    assert!(cx.doc.restore_history(0));
    frame(&mut cx);
    assert_eq!(cx.doc.stored_settings_of(2).unwrap().value("masks"), &m2);
    assert_eq!(cx.doc.stored_settings_of(2).unwrap().value("retouch"), &r2);
}

fn six_photo_catalog(name: &str) -> AppContext {
    let dir = common::temp_dir(name);
    let photos_dir = dir.join("photos");
    std::fs::create_dir_all(&photos_dir).unwrap();
    let photos = common::eight_photos(&photos_dir)[..6].to_vec();
    let library = dir.join("Library");
    let mut doc = CatalogDocument::open(&library).unwrap();
    assert_eq!(doc.add_files(photos, &[]).unwrap(), 6);
    doc.refresh_now().unwrap();
    context(doc)
}

fn titles_with_choices(masks: bool, healing: bool) -> Vec<&'static str> {
    EDIT_GROUPS
        .iter()
        .map(|(t, _)| *t)
        .filter(|t| match *t {
            "크롭·회전" => false,
            "마스크" => masks,
            "복구" => healing,
            _ => true,
        })
        .collect()
}

#[test]
fn copy_choice_combinations_across_sources_and_several_targets() {
    let _turn = common::language_lock();
    grainy_i18n::set_language(Language::Korean);

    let m_src = sample_masks_one();
    let r_src = sample_retouch_one();
    let m_t2 = sample_masks_two();
    let r_t3 = sample_retouch_two();
    let m_t4 = json!([{
        "name": "배경",
        "enabled": true,
        "opacity": 0.7,
        "invert": true,
        "components": [{"type": "linear", "operation": "add", "enabled": true, "start": [0.0, 0.2], "end": [1.0, 0.8]}],
        "adjustments": {"saturation": -25.0}
    }]);
    let r_t4 = json!([{"type": "inpaint", "version": 2, "points": [[0.4, 0.4]], "radius": 0.01, "feather": 40.0}]);
    let empty = json!([]);

    // Exercise all 4 (masks, healing) choices, plus turning them back off, for both sources
    // (source 1 with masks & healing; source 2 with neither) across 4 distinct targets (3..=6)
    // and both Sync and Paste.
    let scenarios = [
        (false, false, false), // initial default (without opening dialog)
        (true, false, true),   // masks on, healing off
        (false, true, true),   // masks off, healing on
        (true, true, true),    // both on
        (false, false, true),  // turned back off after being on
    ];

    for use_paste in [false, true] {
        for (source_id, source_has_local) in [(1u64, true), (2u64, false)] {
            for (idx, &(copy_masks, copy_healing, explicit_choose)) in scenarios.iter().enumerate() {
                let mut cx = six_photo_catalog(&format!("sync-matrix-{use_paste}-{source_id}-{idx}"));

                // Seed sources (1: with masks+healing, 2: plain) and targets (3: none, 4: masks only,
                // 5: healing only, 6: both).
                let target_initial: [(u64, &Value, &Value); 4] =
                    [(3, &empty, &empty), (4, &m_t2, &empty), (5, &empty, &r_t3), (6, &m_t4, &r_t4)];
                open(&mut cx, 1);
                cx.doc.edit_mut().set("exposure", 0.8);
                cx.doc.edit_mut().set("masks", m_src.clone());
                cx.doc.edit_mut().set("retouch", r_src.clone());
                cx.doc.edit_mut().commit("보정 변경");
                frame(&mut cx);

                open(&mut cx, 2);
                cx.doc.edit_mut().set("exposure", -0.5);
                cx.doc.edit_mut().commit("보정 변경");
                frame(&mut cx);

                for &(tid, tm, tr_ops) in &target_initial {
                    open(&mut cx, tid);
                    if tm != &empty {
                        cx.doc.edit_mut().set("masks", tm.clone());
                    }
                    if tr_ops != &empty {
                        cx.doc.edit_mut().set("retouch", tr_ops.clone());
                    }
                    cx.doc.edit_mut().commit("부분 보정");
                    frame(&mut cx);
                }

                open(&mut cx, source_id);
                if explicit_choose && !copy_masks && !copy_healing {
                    choose(&mut cx, &titles_with_choices(true, true));
                    let keys = &cx.state::<SyncState>().copy_keys;
                    assert!(
                        keys.contains("masks") && keys.contains("retouch"),
                        "both groups must be on before turning them off"
                    );
                }
                if explicit_choose {
                    let titles = titles_with_choices(copy_masks, copy_healing);
                    choose(&mut cx, &titles);
                    frame(&mut cx);
                }

                if use_paste {
                    assert!(cx.run("develop.copy_edits"));
                    frame(&mut cx);
                    open(&mut cx, 3);
                    select_ids(&mut cx, &[3, 4, 5, 6]);
                    assert!(cx.run("develop.paste_edits"));
                    frame(&mut cx);
                } else {
                    select_ids(&mut cx, &[source_id, 3, 4, 5, 6]);
                    assert!(cx.run("sync.selected"));
                    frame(&mut cx);
                }

                let expected_exposure = if source_has_local { 0.8 } else { -0.5 };
                let src_m = if source_has_local { &m_src } else { &empty };
                let src_r = if source_has_local { &r_src } else { &empty };

                for &(tid, orig_m, orig_r) in &target_initial {
                    let s = cx.doc.stored_settings_of(tid).unwrap();
                    let tag =
                        format!("paste={use_paste} src={source_id} choice=({copy_masks},{copy_healing}) target={tid}");
                    assert_eq!(s.f64("exposure"), expected_exposure, "{tag}: exposure");
                    let want_m = if copy_masks { src_m } else { orig_m };
                    let want_r = if copy_healing { src_r } else { orig_r };
                    assert_eq!(s.value("masks"), want_m, "{tag}: masks");
                    assert_eq!(s.value("retouch"), want_r, "{tag}: retouch");
                }
            }
        }
    }
}

#[test]
fn default_sync_and_paste_across_different_cameras_and_raw_formats() {
    let _turn = common::language_lock();
    grainy_i18n::set_language(Language::Korean);
    let dir = common::temp_dir("sync-different-cameras");
    let dcp_path = grainy_testkit::root().join("golden/raw/_files/profile_test-camera/profile.dcp");
    let dcp_record = grainy_raw::dcp::load_profile(&dcp_path).expect("load test DCP profile");

    let catalog = Catalog::new(dir.join("Library")).unwrap();
    let p1 = dir.join("a.nef");
    let p2 = dir.join("b.nef");
    let p3 = dir.join("c.cr2");
    let p4 = dir.join("d.jpg");
    let id1 = catalog
        .add(
            p1.to_str().unwrap(),
            None,
            Some(&json!({"format": "nef", "make": "Test", "camera": "Test Camera", "width": 24, "height": 16})),
            false,
        )
        .unwrap() as u64;
    let id2 = catalog
        .add(
            p2.to_str().unwrap(),
            None,
            Some(&json!({"format": "nef", "make": "Test", "camera": "Test Camera", "width": 24, "height": 16})),
            false,
        )
        .unwrap() as u64;
    let id3 = catalog
        .add(
            p3.to_str().unwrap(),
            None,
            Some(&json!({"format": "cr2", "make": "Other", "camera": "Other Camera", "width": 24, "height": 16})),
            false,
        )
        .unwrap() as u64;
    let id4 = catalog
        .add(
            p4.to_str().unwrap(),
            None,
            Some(&json!({"format": "jpg", "make": "Other", "camera": "Other Camera", "width": 24, "height": 16})),
            false,
        )
        .unwrap() as u64;

    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.refresh_now().unwrap();
    let mut cx = context(doc);

    let m1 = sample_masks_one();
    let r1 = sample_retouch_one();
    let m2 = sample_masks_two();
    let r2 = sample_retouch_two();

    // Source RAW (Test Camera) with DCP profile, sampled RAW WB, exposure, and no masks/healing.
    open(&mut cx, id1);
    cx.doc.edit_mut().set("exposure", 0.6);
    cx.doc.edit_mut().set("raw_mode", "sample");
    cx.doc.edit_mut().set("raw_kelvin", 5200.0);
    cx.doc.edit_mut().set("raw_neutral", json!([0.5, 1.0, 0.7]));
    cx.doc.edit_mut().set("dcp_profile", dcp_record.clone());
    cx.doc.edit_mut().commit("RAW 보정");
    frame(&mut cx);

    // Target RAW (same camera), Target RAW (different camera), Target JPEG — each with distinct masks & healing.
    for &(id, masks, retouch) in &[(id2, &m1, &r1), (id3, &m2, &r2), (id4, &m1, &r2)] {
        open(&mut cx, id);
        cx.doc.edit_mut().set("masks", masks.clone());
        cx.doc.edit_mut().set("retouch", retouch.clone());
        cx.doc.edit_mut().commit("부분 보정");
        frame(&mut cx);
    }

    // Default Sync from Test Camera RAW onto same-camera RAW, different-camera RAW and JPEG.
    open(&mut cx, id1);
    select_ids(&mut cx, &[id1, id2, id3, id4]);
    assert!(cx.run("sync.selected"));
    frame(&mut cx);

    let s2 = cx.doc.stored_settings_of(id2).unwrap();
    let s3 = cx.doc.stored_settings_of(id3).unwrap();
    let s4 = cx.doc.stored_settings_of(id4).unwrap();

    // Camera retargeting worked as expected...
    assert_eq!(s2.value("dcp_profile"), &dcp_record, "same camera keeps matching DCP");
    assert_eq!(s2.str("raw_mode"), "custom", "sampled RAW WB retargets to custom");
    assert!(s2.value("raw_neutral").is_null());
    assert!(s3.value("dcp_profile").is_null(), "different camera drops incompatible DCP");
    assert_eq!(s3.str("raw_mode"), "custom");
    assert!(s4.value("dcp_profile").is_null(), "non-RAW drops DCP");
    assert_eq!(s4.str("raw_mode"), "legacy", "non-RAW stays legacy");
    for s in [&s2, &s3, &s4] {
        assert_eq!(s.f64("exposure"), 0.6);
    }
    // ...and every target kept its exact own masks and healing.
    assert_eq!(s2.value("masks"), &m1);
    assert_eq!(s2.value("retouch"), &r1);
    assert_eq!(s3.value("masks"), &m2);
    assert_eq!(s3.value("retouch"), &r2);
    assert_eq!(s4.value("masks"), &m1);
    assert_eq!(s4.value("retouch"), &r2);

    // Default Paste when source now has its own masks and healing still preserves every target's own.
    open(&mut cx, id1);
    cx.doc.edit_mut().set("exposure", -0.3);
    cx.doc.edit_mut().set("masks", m2.clone());
    cx.doc.edit_mut().set("retouch", r1.clone());
    cx.doc.edit_mut().commit("보정 변경");
    frame(&mut cx);
    assert!(cx.run("develop.copy_edits"));
    frame(&mut cx);
    open(&mut cx, id2);
    select_ids(&mut cx, &[id2, id3, id4]);
    assert!(cx.run("develop.paste_edits"));
    frame(&mut cx);

    for &(id, orig_m, orig_r) in &[(id2, &m1, &r1), (id3, &m2, &r2), (id4, &m1, &r2)] {
        let s = cx.doc.stored_settings_of(id).unwrap();
        assert_eq!(s.f64("exposure"), -0.3);
        assert_eq!(s.value("masks"), orig_m, "photo {id} keeps exact masks after cross-camera default Paste");
        assert_eq!(s.value("retouch"), orig_r, "photo {id} keeps exact healing after cross-camera default Paste");
    }
}

#[test]
fn switched_off_panels_respect_masks_and_healing_choices() {
    let _turn = common::language_lock();
    grainy_i18n::set_language(Language::Korean);
    let (_lib, mut cx) = three_photo_catalog("sync-switched-off-panels");
    let (m1, r1, m2, r2) = seed_three_photos(&mut cx);

    // Photo 1: both masks and healing panels switched off.
    open(&mut cx, 1);
    cx.doc.edit_mut().switch_panel("masks", false);
    cx.doc.edit_mut().switch_panel("healing", false);
    frame(&mut cx);

    // Photo 2: both masks and healing panels on.
    // Photo 3 (source): basic switched off and masks switched off, healing on.
    open(&mut cx, 3);
    cx.doc.edit_mut().switch_panel("basic", false);
    cx.doc.edit_mut().switch_panel("masks", false);
    frame(&mut cx);

    // Default Sync: "basic" off state carries over; target "masks" and "healing" panel switches are preserved.
    select_ids(&mut cx, &[3, 1, 2]);
    assert!(cx.run("sync.selected"));
    frame(&mut cx);

    let p1 = cx.doc.stored_settings_of(1).unwrap();
    let p2 = cx.doc.stored_settings_of(2).unwrap();
    assert_eq!(p1.value("panels_off"), &json!(["basic", "masks", "healing"]));
    assert_eq!(p2.value("panels_off"), &json!(["basic"]));
    assert_eq!(p1.value("masks"), &m1);
    assert_eq!(p1.value("retouch"), &r1);
    assert_eq!(p2.value("masks"), &m2);
    assert_eq!(p2.value("retouch"), &r2);

    // Default Paste preserves the same panel state too.
    open(&mut cx, 3);
    assert!(cx.run("develop.copy_edits"));
    frame(&mut cx);
    open(&mut cx, 1);
    select_ids(&mut cx, &[1, 2]);
    assert!(cx.run("develop.paste_edits"));
    frame(&mut cx);
    assert_eq!(cx.doc.stored_settings_of(1).unwrap().value("panels_off"), &json!(["basic", "masks", "healing"]));
    assert_eq!(cx.doc.stored_settings_of(2).unwrap().value("panels_off"), &json!(["basic"]));

    // Tick Masks only: source's "masks" off state and empty masks carry over; healing value and switch stay intact.
    open(&mut cx, 3);
    choose(&mut cx, &titles_with_choices(true, false));
    frame(&mut cx);
    select_ids(&mut cx, &[3, 1, 2]);
    assert!(cx.run("sync.selected"));
    frame(&mut cx);

    let p1 = cx.doc.stored_settings_of(1).unwrap();
    let p2 = cx.doc.stored_settings_of(2).unwrap();
    assert_eq!(p1.value("panels_off"), &json!(["basic", "masks", "healing"]));
    assert_eq!(
        p2.value("panels_off"),
        &json!(["basic", "masks"]),
        "masks panel switch follows source when Masks ticked"
    );
    assert_eq!(p1.value("masks"), &json!([]));
    assert_eq!(p2.value("masks"), &json!([]));
    assert_eq!(p1.value("retouch"), &r1, "healing untouched when only Masks ticked");
    assert_eq!(p2.value("retouch"), &r2, "healing untouched when only Masks ticked");

    // Tick Healing only: source's "healing" ON state removes "healing" from photo 1's panels_off and clears retouch.
    open(&mut cx, 3);
    choose(&mut cx, &titles_with_choices(false, true));
    frame(&mut cx);
    select_ids(&mut cx, &[3, 1, 2]);
    assert!(cx.run("sync.selected"));
    frame(&mut cx);

    let p1 = cx.doc.stored_settings_of(1).unwrap();
    assert_eq!(
        p1.value("panels_off"),
        &json!(["basic", "masks"]),
        "healing panel switch follows source when Healing ticked"
    );
    assert_eq!(p1.value("retouch"), &json!([]));
}

#[test]
fn auto_sync_never_erases_masks_or_healing_by_default_and_follows_choices() {
    let _turn = common::language_lock();
    grainy_i18n::set_language(Language::Korean);
    let (_lib, mut cx) = three_photo_catalog("auto-sync-masks-healing");
    let (m1, r1, m2, r2) = seed_three_photos(&mut cx);

    open(&mut cx, 1);
    cx.doc.edit_mut().switch_panel("healing", false);
    frame(&mut cx);

    open(&mut cx, 3);
    select_ids(&mut cx, &[3, 1, 2]);
    assert!(cx.run_with("sync.auto", &Invocation::value(true)));
    frame(&mut cx);

    // 1. Editing a global slider syncs exposure without touching masks, healing, or their panel switches.
    cx.doc.edit_mut().set("exposure", 0.5);
    cx.doc.edit_mut().commit("보정 변경");
    frame(&mut cx);
    assert_eq!(cx.doc.stored_settings_of(1).unwrap().f64("exposure"), 0.5);
    assert_eq!(cx.doc.stored_settings_of(2).unwrap().f64("exposure"), 0.5);
    assert_eq!(cx.doc.stored_settings_of(1).unwrap().value("masks"), &m1);
    assert_eq!(cx.doc.stored_settings_of(1).unwrap().value("retouch"), &r1);
    assert_eq!(cx.doc.stored_settings_of(1).unwrap().value("panels_off"), &json!(["healing"]));
    assert_eq!(cx.doc.stored_settings_of(2).unwrap().value("masks"), &m2);
    assert_eq!(cx.doc.stored_settings_of(2).unwrap().value("retouch"), &r2);

    // 2. Adding and deleting masks and healing on the open photo never touches targets under the default set.
    cx.doc.edit_mut().set("masks", sample_masks_two());
    cx.doc.edit_mut().commit("마스크");
    frame(&mut cx);
    cx.doc.edit_mut().set("masks", json!([]));
    cx.doc.edit_mut().commit("마스크 삭제");
    frame(&mut cx);
    cx.doc.edit_mut().set("retouch", sample_retouch_two());
    cx.doc.edit_mut().commit("부분 보정");
    frame(&mut cx);
    cx.doc.edit_mut().set("retouch", json!([]));
    cx.doc.edit_mut().commit("부분 보정 삭제");
    frame(&mut cx);

    // 3. Toggling masks/healing panels on the open photo never changes targets' panels_off under the default set.
    cx.doc.edit_mut().switch_panel("masks", false);
    cx.doc.edit_mut().switch_panel("healing", false);
    frame(&mut cx);

    // 4. Resetting the open photo while Auto Sync is on resets exposure on targets, never their masks/healing.
    assert!(cx.run("develop.reset"));
    frame(&mut cx);

    assert_eq!(cx.doc.stored_settings_of(1).unwrap().f64("exposure"), 0.0);
    assert_eq!(cx.doc.stored_settings_of(2).unwrap().f64("exposure"), 0.0);
    assert_eq!(cx.doc.stored_settings_of(1).unwrap().value("masks"), &m1);
    assert_eq!(cx.doc.stored_settings_of(1).unwrap().value("retouch"), &r1);
    assert_eq!(cx.doc.stored_settings_of(1).unwrap().value("panels_off"), &json!(["healing"]));
    assert_eq!(cx.doc.stored_settings_of(2).unwrap().value("masks"), &m2);
    assert_eq!(cx.doc.stored_settings_of(2).unwrap().value("retouch"), &r2);
    assert_eq!(cx.doc.stored_settings_of(2).unwrap().value("panels_off"), &json!([]));

    // 5. Turning Masks on in copy items makes Auto Sync follow the choice for masks while leaving healing safe.
    choose(&mut cx, &titles_with_choices(true, false));
    frame(&mut cx);
    select_ids(&mut cx, &[3, 1, 2]);
    // Unrelated slider edit still does not overwrite targets' masks.
    cx.doc.edit_mut().set("contrast", 15.0);
    cx.doc.edit_mut().commit("보정 변경");
    frame(&mut cx);
    assert_eq!(cx.doc.stored_settings_of(1).unwrap().value("masks"), &m1);
    assert_eq!(cx.doc.stored_settings_of(2).unwrap().value("masks"), &m2);
    // Changing masks on the open photo now syncs masks, while healing stays untouched.
    let shared_mask =
        json!([{"name": "공통", "enabled": true, "opacity": 1.0, "components": [], "adjustments": {"exposure": 0.2}}]);
    cx.doc.edit_mut().set("masks", shared_mask.clone());
    cx.doc.edit_mut().commit("마스크");
    frame(&mut cx);
    cx.doc.edit_mut().set("retouch", sample_retouch_two());
    cx.doc.edit_mut().commit("부분 보정");
    frame(&mut cx);
    assert_eq!(cx.doc.stored_settings_of(1).unwrap().value("masks"), &shared_mask);
    assert_eq!(cx.doc.stored_settings_of(2).unwrap().value("masks"), &shared_mask);
    assert_eq!(cx.doc.stored_settings_of(1).unwrap().value("retouch"), &r1);
    assert_eq!(cx.doc.stored_settings_of(2).unwrap().value("retouch"), &r2);

    // With both boxes checked, clearing masks copies only masks. The source's empty healing stays local.
    cx.doc.edit_mut().set("retouch", json!([]));
    cx.doc.edit_mut().commit("복구");
    frame(&mut cx);
    choose(&mut cx, &titles_with_choices(true, true));
    cx.doc.edit_mut().set("masks", json!([]));
    cx.doc.edit_mut().commit("마스크 삭제");
    frame(&mut cx);
    for (id, healing) in [(1, r1), (2, r2)] {
        let target = cx.doc.stored_settings_of(id).unwrap();
        assert_eq!(target.value("masks"), &json!([]));
        assert_eq!(target.value("retouch"), &healing);
    }
}

#[test]
fn previous_edits_and_undo_redo_history_preserve_exact_masks_and_healing() {
    let _turn = common::language_lock();
    grainy_i18n::set_language(Language::Korean);
    let (_lib, mut cx) = three_photo_catalog("sync-previous-undo-redo-history");
    let (m1, r1, m2, r2) = seed_three_photos(&mut cx);

    // Move from photo 3 (plain, exposure 0.75) to photo 1 and run Previous Edits on [1, 2].
    open(&mut cx, 3);
    frame(&mut cx);
    open(&mut cx, 1);
    frame(&mut cx);
    assert_eq!(cx.state::<SyncState>().previous, Some(3));
    select_ids(&mut cx, &[1, 2]);
    assert!(cx.run("develop.paste_previous"));
    frame(&mut cx);

    assert_eq!(cx.doc.stored_settings_of(1).unwrap().f64("exposure"), 0.75);
    assert_eq!(cx.doc.stored_settings_of(2).unwrap().f64("exposure"), 0.75);
    assert_eq!(cx.doc.stored_settings_of(1).unwrap().value("masks"), &m1);
    assert_eq!(cx.doc.stored_settings_of(1).unwrap().value("retouch"), &r1);
    assert_eq!(cx.doc.stored_settings_of(2).unwrap().value("masks"), &m2);
    assert_eq!(cx.doc.stored_settings_of(2).unwrap().value("retouch"), &r2);

    // Undo and Redo on photo 1: global edit toggles while masks and healing stay identical at every step.
    assert!(cx.run("develop.undo"));
    frame(&mut cx);
    assert_eq!(cx.doc.stored_settings_of(1).unwrap().f64("exposure"), 0.0);
    assert_eq!(cx.doc.stored_settings_of(1).unwrap().value("masks"), &m1);
    assert_eq!(cx.doc.stored_settings_of(1).unwrap().value("retouch"), &r1);
    assert!(cx.run("develop.redo"));
    frame(&mut cx);
    assert_eq!(cx.doc.stored_settings_of(1).unwrap().f64("exposure"), 0.75);
    assert_eq!(cx.doc.stored_settings_of(1).unwrap().value("masks"), &m1);
    assert_eq!(cx.doc.stored_settings_of(1).unwrap().value("retouch"), &r1);

    // History row on photo 1 holds pre-paste state with exact masks and healing, and restores cleanly.
    let rows1 = cx.doc.history_rows().into_owned();
    assert_eq!(rows1[0].label, "이전 사진 보정 이전");
    assert_eq!(rows1[0].settings.as_ref().unwrap().value("masks"), &m1);
    assert_eq!(rows1[0].settings.as_ref().unwrap().value("retouch"), &r1);
    assert!(cx.doc.restore_history(0));
    frame(&mut cx);
    assert_eq!(cx.doc.stored_settings_of(1).unwrap().f64("exposure"), 0.0);
    assert_eq!(cx.doc.stored_settings_of(1).unwrap().value("masks"), &m1);
    assert_eq!(cx.doc.stored_settings_of(1).unwrap().value("retouch"), &r1);

    // Explicit Masks + Healing ticked: Sync -> Undo restores -> Redo reapplies.
    open(&mut cx, 3);
    choose(&mut cx, &titles_with_choices(true, true));
    frame(&mut cx);
    select_ids(&mut cx, &[3, 2]);
    assert!(cx.run("sync.selected"));
    frame(&mut cx);
    assert_eq!(cx.doc.stored_settings_of(2).unwrap().value("masks"), &json!([]));
    assert_eq!(cx.doc.stored_settings_of(2).unwrap().value("retouch"), &json!([]));
    open(&mut cx, 2);
    assert!(cx.run("develop.undo"));
    frame(&mut cx);
    assert_eq!(cx.doc.stored_settings_of(2).unwrap().value("masks"), &m2);
    assert_eq!(cx.doc.stored_settings_of(2).unwrap().value("retouch"), &r2);
    assert!(cx.run("develop.redo"));
    frame(&mut cx);
    assert_eq!(cx.doc.stored_settings_of(2).unwrap().value("masks"), &json!([]));
    assert_eq!(cx.doc.stored_settings_of(2).unwrap().value("retouch"), &json!([]));

    // In-memory Session: history rows store labels only (no settings), while per-photo undo/redo works.
    let mut session = Session::default();
    session.add(three_photos("session-undo-history-masks"));
    let mut scx = context(session);
    open(&mut scx, 1);
    scx.doc.edit_mut().set("masks", m1.clone());
    scx.doc.edit_mut().set("retouch", r1.clone());
    scx.doc.edit_mut().commit("부분 보정");
    frame(&mut scx);
    open(&mut scx, 2);
    scx.doc.edit_mut().set("exposure", 0.5);
    scx.doc.edit_mut().commit("보정 변경");
    frame(&mut scx);
    choose(&mut scx, &titles_with_choices(true, true));
    frame(&mut scx);
    select_ids(&mut scx, &[2, 1]);
    assert!(scx.run("sync.selected"));
    frame(&mut scx);
    open(&mut scx, 1);
    assert_eq!(scx.doc.stored_settings_of(1).unwrap().value("masks"), &json!([]));
    assert!(scx.doc.history_rows()[0].settings.is_none(), "session history stores labels only");
    assert!(!scx.doc.restore_history(0));
    assert!(scx.run("develop.undo"));
    frame(&mut scx);
    assert_eq!(scx.doc.stored_settings_of(1).unwrap().value("masks"), &m1);
    assert_eq!(scx.doc.stored_settings_of(1).unwrap().value("retouch"), &r1);
    assert!(scx.run("develop.redo"));
    frame(&mut scx);
    assert_eq!(scx.doc.stored_settings_of(1).unwrap().value("masks"), &json!([]));
}

#[test]
fn app_and_mcp_share_the_default_copy_set() {
    let keys = grainy_service::edits::copy_keys(None).unwrap();
    assert_eq!(keys, sync::default_copy_keys());
    assert!(!keys.contains("masks"));
    assert!(!keys.contains("retouch"));
}

#[test]
fn batch_status_reports_exact_counts_and_advice_in_library_and_session() {
    let _turn = common::language_lock();
    for language in [Language::Korean, Language::English] {
        grainy_i18n::set_language(language);
        let undo_scope = grainy_app::text::tr("실행 취소는 열린 사진에만 적용됩니다.");
        let lib_advice = grainy_app::text::tr("다른 사진은 각 사진의 보정 기록에서 복원하세요.");
        let mem_advice = grainy_app::text::tr("다른 사진은 한 장씩 열어 실행 취소하세요.");
        let one_photo = |label: &str| grainy_app::text::tr_with("{0} · 1장 변경", &[&grainy_app::text::tr(label)]);
        let n_photos = |label: &str, n: usize| {
            grainy_app::text::tr_with("{0} · {1}장 변경", &[&grainy_app::text::tr(label), &n.to_string()])
        };

        // 1. Writable library.
        let (_lib, mut cx) = three_photo_catalog(&format!("batch-status-lib-{language:?}"));
        open(&mut cx, 1);
        cx.doc.edit_mut().set("exposure", 0.6);
        cx.doc.edit_mut().commit("보정 변경");
        frame(&mut cx);
        assert!(cx.run("develop.copy_edits"));
        frame(&mut cx);

        // Open photo only (already identical): 0 changed, no Undo notice.
        select_ids(&mut cx, &[1]);
        assert!(cx.run("develop.paste_edits"));
        frame(&mut cx);
        assert_eq!(cx.status(), n_photos("보정 붙여넣기", 0));
        assert!(!cx.status().contains(&undo_scope));

        // Open photo only changed (photo 2 already matches? no, photo 2 has exposure 0.0, select only photo 2 first):
        open(&mut cx, 2);
        select_ids(&mut cx, &[2]);
        assert!(cx.run("develop.paste_edits"));
        frame(&mut cx);
        assert_eq!(cx.status(), one_photo("보정 붙여넣기"));
        assert!(!cx.status().contains(&undo_scope), "only the open photo changed: {}", cx.status());

        // Multiple selected, only open photo changed (photo 1 & 2 already have 0.6; change photo 2 to 0.2 and paste to [2, 1]):
        cx.doc.edit_mut().set("exposure", 0.2);
        cx.doc.edit_mut().commit("보정 변경");
        frame(&mut cx);
        select_ids(&mut cx, &[2, 1]);
        assert!(cx.run("develop.paste_edits"));
        frame(&mut cx);
        assert_eq!(cx.status(), one_photo("보정 붙여넣기"));
        assert!(!cx.status().contains(&undo_scope), "peer 1 was already identical: {}", cx.status());

        // Sync to 2 peers where only photo 3 differs (photo 2 already has 0.6): count is 1 AND Undo notice IS shown.
        open(&mut cx, 1);
        select_ids(&mut cx, &[1, 2, 3]);
        assert!(cx.run("sync.selected"));
        frame(&mut cx);
        assert!(cx.status().starts_with(&one_photo("보정 동기화")), "{}", cx.status());
        assert!(cx.status().contains(&undo_scope), "{}", cx.status());
        assert!(cx.status().contains(&lib_advice), "{}", cx.status());
        assert!(!cx.status().contains(&mem_advice), "{}", cx.status());

        // Second Sync changes 0 photos: count is 0, no Undo notice.
        assert!(cx.run("sync.selected"));
        frame(&mut cx);
        assert_eq!(cx.status(), n_photos("보정 동기화", 0));
        assert!(!cx.status().contains(&undo_scope));

        // Reset Selected on all 3 photos: 3 changed, mentions library edit history.
        assert!(cx.run("sync.reset_selected"));
        frame(&mut cx);
        assert!(cx.status().starts_with(&n_photos("보정 초기화", 3)), "{}", cx.status());
        assert!(cx.status().contains(&undo_scope), "{}", cx.status());
        assert!(cx.status().contains(&lib_advice), "{}", cx.status());

        // Previous Edits on 2 photos (open=2, previous=1 after switching):
        open(&mut cx, 1);
        cx.doc.edit_mut().set("contrast", 22.0);
        cx.doc.edit_mut().commit("보정 변경");
        frame(&mut cx);
        open(&mut cx, 2);
        select_ids(&mut cx, &[2, 3]);
        assert!(cx.run("develop.paste_previous"));
        frame(&mut cx);
        assert!(cx.status().starts_with(&n_photos("이전 사진 보정", 2)), "{}", cx.status());
        assert!(cx.status().contains(&undo_scope), "{}", cx.status());
        assert!(cx.status().contains(&lib_advice), "{}", cx.status());

        // 2. Loose-file Session (no library): must NOT mention edit history; per-photo Undo works.
        let sdir = common::temp_dir(&format!("batch-status-session-{language:?}"));
        let photos = common::eight_photos(&sdir)[..3].to_vec();
        let mut session = Session::default();
        session.add(photos);
        let mut scx = context(session);
        open(&mut scx, 1);
        scx.doc.edit_mut().set("exposure", 0.5);
        scx.doc.edit_mut().commit("보정 변경");
        frame(&mut scx);
        select_ids(&mut scx, &[1, 2, 3]);
        assert!(scx.run("sync.selected"));
        frame(&mut scx);
        assert!(scx.status().starts_with(&n_photos("보정 동기화", 2)), "{}", scx.status());
        assert!(scx.status().contains(&undo_scope), "{}", scx.status());
        assert!(scx.status().contains(&mem_advice), "{}", scx.status());
        assert!(!scx.status().contains(&lib_advice), "session must not mention edit history: {}", scx.status());
        assert!(!scx.status().contains("보정 기록") && !scx.status().contains("edit history"), "{}", scx.status());

        // Following the session advice actually restores photo 2.
        open(&mut scx, 2);
        assert_eq!(scx.doc.edit().settings().f64("exposure"), 0.5);
        assert!(scx.run("develop.undo"));
        frame(&mut scx);
        assert_eq!(scx.doc.edit().settings().f64("exposure"), 0.0);

        // Single-photo Reset Selected in Session: 1 changed (open only), no Undo notice.
        open(&mut scx, 1);
        select_ids(&mut scx, &[1]);
        assert!(scx.run("sync.reset_selected"));
        frame(&mut scx);
        assert_eq!(scx.status(), one_photo("보정 초기화"));
        assert!(!scx.status().contains(&undo_scope));
    }
    grainy_i18n::set_language(Language::Korean);
}
